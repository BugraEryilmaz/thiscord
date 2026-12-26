//! The part of a call that shares locks with ordinary threads: the status the UI
//! polls, screen and camera state (which capture and display threads touch for every
//! frame) and the soundboard. It runs on the app's runtime. The call loop passes it
//! notes and never waits for it: on a busy computer one of those threads can be
//! paused while it holds a lock, and call audio must not be paused with it.
use super::*;

/// Notes waiting while the app is short of processor time. Each is small and
/// replaceable, so a full queue costs nothing but a repeat (see `Desk::repeat`).
const NOTES: usize = 64;

/// The current roster and what follows from it.
#[derive(Clone)]
pub(super) struct Roster {
    pub members: Vec<Participant>,
    /// This account may publish its screen and camera.
    pub allowed: bool,
    /// The server ended this account's publications since the last roster.
    pub retired: bool,
    pub deafened: bool,
}
pub(super) enum Note {
    Status(Box<dyn FnOnce(&mut VoiceStatus) + Send>),
    /// Audio runs: screen and camera may use the connection.
    Started {
        screen: Option<Box<crate::native_screen::Binding>>,
        camera: Option<Box<crate::native_screen::Binding>>,
    },
    Roster(Roster),
    /// A server event about screens, cameras or sounds.
    Event(Box<ServerEvent>),
    /// Signaling resumed: the server forgot what it was told.
    Resumed,
}

/// The call loop's end. Nothing here blocks.
pub(super) struct Desk {
    notes: mpsc::Sender<Note>,
    /// What did not fit and must arrive; the newest roster replaces an older one.
    started: Option<Note>,
    roster: Option<Roster>,
    resumed: bool,
}
impl Desk {
    fn new() -> (Self, mpsc::Receiver<Note>) {
        let (notes, received) = mpsc::channel(NOTES);
        let desk = Self {
            notes,
            started: None,
            roster: None,
            resumed: false,
        };
        (desk, received)
    }
    /// Starts the worker; it ends once the returned `Desk` is dropped.
    pub fn open(worker: Worker) -> (Self, tauri::async_runtime::JoinHandle<()>) {
        let (desk, notes) = Self::new();
        (desk, tauri::async_runtime::spawn(worker.run(notes)))
    }
    /// For notes that a later one of the same kind makes obsolete.
    pub fn tell(&self, note: Note) {
        let _ = self.notes.try_send(note);
    }
    pub fn started(
        &mut self,
        screen: Option<Box<crate::native_screen::Binding>>,
        camera: Option<Box<crate::native_screen::Binding>>,
    ) {
        self.started = Some(Note::Started { screen, camera });
        self.repeat();
    }
    pub fn status(&self, change: impl FnOnce(&mut VoiceStatus) + Send + 'static) {
        self.tell(Note::Status(Box::new(change)));
    }
    pub fn roster(&mut self, mut roster: Roster) {
        roster.retired |= self.roster.take().is_some_and(|missed| missed.retired);
        self.roster = Some(roster);
        self.repeat();
    }
    pub fn resumed(&mut self) {
        self.resumed = true;
        self.repeat();
    }
    /// Delivers what did not fit earlier; also called with the loop's regular tick.
    pub fn repeat(&mut self) {
        use mpsc::error::TrySendError::Full;
        if let Some(note) = self.started.take()
            && let Err(Full(note)) = self.notes.try_send(note)
        {
            self.started = Some(note);
        }
        if self.resumed {
            self.resumed = self.notes.try_send(Note::Resumed).is_err();
        }
        if let Some(roster) = self.roster.take()
            && let Err(Full(Note::Roster(roster))) = self.notes.try_send(Note::Roster(roster))
        {
            self.roster = Some(roster);
        }
    }
}

pub(super) struct Worker {
    pub app: tauri::AppHandle,
    pub engine: AudioEngine,
    pub connection: Connection,
    pub signals: crate::native_signaling::recovery::Signals,
    pub status: Arc<Mutex<VoiceStatus>>,
    pub settings: Arc<Mutex<AudioSettings>>,
    pub own_slot: usize,
    pub camera_video: bool,
    pub screen_feedback: bool,
    pub screen_subscriptions: bool,
    pub screen_layers: bool,
    pub soundboard: bool,
    pub sounds: crate::native_soundboard::Player,
    pub guild_id: GuildId,
    pub channel_id: ChannelId,
    /// Lost video that needs a keyframe, from the received tracks.
    pub keyframes: mpsc::Receiver<(MediaKind, usize, u32)>,
}
/// What the worker learned from notes.
struct Known {
    started: bool,
    roster: Roster,
    shares: ShareSignaling,
    views: Refresh<Vec<thiscord_shared::screen::Subscription>>,
}
impl Worker {
    async fn run(mut self, mut notes: mpsc::Receiver<Note>) {
        let mut known = Known {
            started: false,
            roster: Roster {
                members: vec![],
                allowed: false,
                retired: false,
                deafened: true,
            },
            shares: ShareSignaling {
                screen: Some((false, false)),
                camera: Some(false),
            },
            // Views expire after VIEW_LEASE_SECS (3 s) without renewal.
            views: Refresh::new(Duration::from_secs(1)),
        };
        let app = self.app.clone();
        let sound_state = app.state::<crate::native_soundboard::SoundboardState>();
        // Registered only for a negotiated call; dropping it rejects later UI requests.
        let (_registration, mut sound_requests) = if self.soundboard {
            let (registration, requests) = crate::native_soundboard::Registration::new(
                &sound_state,
                self.guild_id,
                self.channel_id,
            );
            (Some(registration), requests)
        } else {
            (None, mpsc::channel(1).1)
        };
        let mut ticker = tokio::time::interval(Duration::from_millis(500));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! { biased;
                note = notes.recv() => match note {
                    Some(note) => self.note(note, &mut known),
                    None => break,
                },
                Some(sound_id) = sound_requests.recv() => {
                    if known.started && !self.signals.recovering() {
                        self.signals.send(ClientEvent::Soundboard { sound_id });
                    }
                },
                Some(result) = self.sounds.tasks.join_next() => {
                    let listening = known.started && !self.deafened(&known);
                    self.sounds.fetched(&sound_state, &self.engine, &self.connection, result, listening);
                },
                Some((kind, slot, epoch)) = self.keyframes.recv() => {
                    let shown = known.roster.members.iter().any(|m| {
                        m.slot == slot && slot != self.own_slot && m.video_epoch(kind) == epoch && m.video_active(kind)
                    });
                    if self.screen_feedback && shown && crate::native_screen::video_state(&self.app, kind).watching(slot, epoch) {
                        self.signals.send(ClientEvent::ScreenKeyframe { kind, slot, epoch });
                    }
                },
                _ = ticker.tick() => self.tick(&mut known),
            }
        }
    }
    fn deafened(&self, known: &Known) -> bool {
        known.roster.deafened || self.settings.lock().map_or(true, |s| s.deafened)
    }
    /// Checked under the lock: the call's owner closes the connection before it
    /// writes its own last status, which must stay.
    fn status(&self, change: impl FnOnce(&mut VoiceStatus)) {
        if let Ok(mut status) = self.status.lock()
            && self.connection.active()
        {
            change(&mut status);
        }
    }
    fn own(&self, known: &Known, accepts: impl Fn(&Participant) -> bool) -> bool {
        let mut members = known.roster.members.iter();
        members.any(|m| m.slot == self.own_slot && accepts(m))
    }
    fn note(&mut self, note: Note, known: &mut Known) {
        let app = self.app.clone();
        let screen = app.state::<crate::native_screen::ScreenState>();
        let camera = app.state::<crate::native_camera::CameraState>();
        match note {
            Note::Status(change) => self.status(change),
            Note::Started {
                screen: share,
                camera: capture,
            } => {
                known.started = true;
                if let Some(binding) = share {
                    screen.bind(*binding);
                }
                if let Some(binding) = capture {
                    camera.bind(*binding);
                }
            }
            Note::Roster(roster) => {
                known
                    .shares
                    .publication(&screen, &camera, roster.allowed, roster.retired);
                screen.roster(&roster.members);
                camera.views.roster(&roster.members);
                let (members, own_slot) = (roster.members.clone(), self.own_slot);
                known.roster = roster;
                self.status(|s| {
                    s.participants = members;
                    s.own_slot = Some(own_slot);
                });
            }
            Note::Resumed => {
                known.shares.invalidate();
                known.views.invalidate();
            }
            Note::Event(event) => self.event(*event, known, &screen, &camera),
        }
    }
    fn event(
        &mut self,
        event: ServerEvent,
        known: &Known,
        screen: &crate::native_screen::ScreenState,
        camera: &crate::native_camera::CameraState,
    ) {
        match event {
            ServerEvent::ScreenTarget {
                kind,
                epoch,
                bitrate,
                layers,
                profile,
            } => {
                if self.own(known, |m| {
                    m.video_epoch(kind) == epoch && m.video_active(kind)
                }) {
                    if kind == MediaKind::Camera {
                        camera.target(bitrate);
                    } else {
                        screen.layer_target(bitrate, layers, profile);
                    }
                }
            }
            ServerEvent::ScreenKeyframe {
                kind: MediaKind::Camera,
                ..
            } => {
                camera.keyframe();
            }
            ServerEvent::ScreenKeyframe { epoch, layer, .. } => {
                if self.own(known, |m| m.screen_epoch == epoch && m.sharing_screen) {
                    if layer != Some(1) {
                        screen.keyframe();
                    }
                    if layer != Some(0) {
                        screen.layer_keyframe();
                    }
                }
            }
            ServerEvent::Soundboard {
                sound_id,
                account_id,
            } => {
                if self.soundboard && known.started && !self.deafened(known) {
                    let app = self.app.clone();
                    self.sounds.played(
                        &app.state::<crate::native_soundboard::SoundboardState>(),
                        &self.engine,
                        &self.connection,
                        sound_id,
                        account_id,
                    );
                }
            }
            ServerEvent::MediaDiagnostics { counters } => screen.server_diagnostics(counters),
            _ => {}
        }
    }
    fn tick(&mut self, known: &mut Known) {
        let app = self.app.clone();
        let screen = app.state::<crate::native_screen::ScreenState>();
        let camera = app.state::<crate::native_camera::CameraState>();
        known
            .shares
            .publication(&screen, &camera, known.roster.allowed, false);
        // A resumed publication no longer needs the restart's offer.
        self.status(|s| {
            if !s.resumable.is_empty() {
                let (sharing, _) = screen.sharing();
                let camera_on = camera.active();
                s.resumable.retain(|kind| match kind {
                    MediaKind::ScreenVideo => !sharing,
                    MediaKind::Camera => !camera_on,
                    _ => false,
                });
            }
        });
        known.shares.send_changes(
            screen.sharing(),
            self.camera_video.then(|| camera.active()),
            || self.screen_layers.then(|| screen.quality()),
            |event| self.signals.send(event),
        );
        if self.screen_subscriptions && !self.signals.recovering() {
            let mut views = screen.subscriptions();
            views.extend(camera.views.subscriptions());
            if known.views.due(&views, !views.is_empty(), Instant::now()) {
                self.signals.send(ClientEvent::ScreenViews { views });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roster(slots: usize, retired: bool) -> Roster {
        Roster {
            members: (0..slots)
                .map(|slot| {
                    serde_json::from_value(serde_json::json!({
                        "account_id":"00000000-0000-4000-8000-000000000001","username":"u","slot":slot,
                        "muted":false,"deafened":false,"can_speak":true
                    }))
                    .unwrap()
                })
                .collect(),
            allowed: true,
            retired,
            deafened: false,
        }
    }

    /// While the app gets no processor time the call loop never waits, and
    /// afterwards the desk still learns the latest roster and every retirement.
    #[test]
    fn a_stalled_desk_neither_blocks_the_call_nor_misses_a_roster() {
        let (mut desk, mut notes) = Desk::new();
        for _ in 0..NOTES * 3 {
            desk.status(|s| s.connected = true);
        }
        desk.started(None, None);
        desk.roster(roster(1, true));
        desk.roster(roster(2, false));
        desk.resumed();
        let mut seen = 0;
        while notes.try_recv().is_ok() {
            seen += 1;
        }
        assert_eq!(seen, NOTES);
        desk.repeat();
        assert!(matches!(notes.try_recv(), Ok(Note::Started { .. })));
        assert!(matches!(notes.try_recv(), Ok(Note::Resumed)));
        let Ok(Note::Roster(latest)) = notes.try_recv() else {
            panic!("the roster must follow");
        };
        assert_eq!(latest.members.len(), 2);
        assert!(latest.retired, "a missed retirement is not forgotten");
        desk.repeat();
        assert!(notes.try_recv().is_err(), "nothing is delivered twice");
    }
}
