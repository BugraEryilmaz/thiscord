//! Soundboard plays for the connected guild call. The UI only names a sound; PCM
//! is downloaded here with the call's credential and never crosses Tauri IPC.
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{Manager, State};
use thiscord_frontend::{
    audio::{
        AudioEngine, Command,
        clips::{self, Clip},
        connection::Connection,
    },
    soundboard::Activity,
};
const SHORT_HOLD_MS: u64 = Activity::SHORT_HOLD_MS;
use thiscord_shared::{
    AccountId, ChannelId, GuildId, SoundId,
    soundboard::{MAX_PCM_BYTES, SAMPLE_RATE, audio_path, decode_pcm},
};
use tokio::sync::mpsc;

/// Decoded clips kept for this call; about 0.5 MB each at most.
const CACHE: usize = 32;
const FETCHES: usize = 4;
/// Plays of one sound waiting for its download. The mixer overlaps at most four
/// clips (docs/soundboard.md); a larger simultaneous burst is intentionally dropped.
const WAITING: usize = 4;
/// A sound that arrives later than this would be out of context; it is only cached.
const LATE: Duration = Duration::from_secs(3);
/// Local per-person soundboard levels in percent, like voice volume. Only
/// non-default levels are stored, bounded so the file stays small.
const DEFAULT_VOLUME: u16 = 100;
const MAX_VOLUME: u16 = 200;
const VOLUMES: usize = 1000;
const VOLUMES_FILE: &str = "soundboard-volumes.json";

#[derive(Default)]
pub struct SoundboardState {
    requests: Mutex<Option<(GuildId, ChannelId, mpsc::Sender<SoundId>)>>,
    cache: Mutex<(HashMap<SoundId, Clip>, VecDeque<SoundId>)>,
    /// None until loaded from this installation's config directory.
    volumes: Mutex<Option<BTreeMap<AccountId, u16>>>,
    /// Serializes read-modify-write updates of the volumes file.
    file: Mutex<()>,
    /// Who is playing a sound on this device, for rosters and the overlay.
    /// Shared with the audio worker, which records a play once it is accepted.
    mixing: Arc<Mutex<Mixing>>,
}

/// What the output's mixer is playing: the slots its device callback publishes
/// and who started each recent clip (tags are unique per process).
#[derive(Default)]
struct Mixing {
    slots: Option<clips::Playing>,
    players: VecDeque<Play>,
}

/// A clip the mixer accepted: its tag, who played it, when it was accepted
/// (it starts at the next device callback), how long it lasts, and when a
/// status poll first saw that the mixer had started it, in ms.
#[derive(Clone, Copy)]
struct Play {
    tag: u64,
    account: AccountId,
    accepted: u64,
    duration: u64,
    seen: Option<u64>,
}

impl Play {
    /// The minimum display time for a sound shorter than the voice list's
    /// refresh: once the mixer has started it (`started`), it stays shown
    /// until 500 ms after the first poll that saw it started, so the poll
    /// after the one that missed it still catches it, even when a poll fell
    /// between acceptance and the first device callback. Never later than a
    /// second after acceptance (a poll comes every 500 ms), and never once the
    /// mixer forgot it (a deafen or a closed output clears `started`).
    fn held(&mut self, started: bool, now: u64) -> bool {
        if self.duration >= SHORT_HOLD_MS
            || !started
            || now >= self.accepted.saturating_add(2 * SHORT_HOLD_MS)
        {
            return false;
        }
        let seen = *self.seen.get_or_insert(now);
        now < seen.saturating_add(SHORT_HOLD_MS)
    }
}

impl Mixing {
    const PLAYERS: usize = 16;
    fn accepted(&mut self, slots: clips::Playing, play: Play) {
        self.slots = Some(slots);
        self.players.push_back(play);
        while self.players.len() > Self::PLAYERS {
            self.players.pop_front();
        }
    }
    fn who(&self, keep: impl Fn(&clips::Playing, &Play) -> bool) -> Vec<AccountId> {
        let Some(slots) = &self.slots else {
            return Vec::new();
        };
        let mut who: Vec<AccountId> = self
            .players
            .iter()
            .filter(|play| keep(slots, play))
            .map(|play| play.account)
            .collect();
        who.sort_unstable();
        who.dedup();
        who
    }
    /// Exactly what the mixer is playing now.
    fn playing(&self) -> Vec<AccountId> {
        self.who(|slots, play| clips::tags(slots).contains(&play.tag))
    }
    /// The minimum display time ([`Play::held`]) for sounds the mixer
    /// actually started (`clips::started`, so never one it discarded, and
    /// never past a deafen).
    fn held_short(&mut self, now: u64) -> Vec<AccountId> {
        let Some(slots) = self.slots.clone() else {
            return Vec::new();
        };
        let mut held: Vec<AccountId> = self
            .players
            .iter_mut()
            .filter_map(|play| {
                let started = clips::started(&slots, play.tag);
                play.held(started, now).then_some(play.account)
            })
            .collect();
        held.sort_unstable();
        held.dedup();
        held
    }
}

/// Milliseconds on a process-wide monotonic clock.
fn now() -> u64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let origin = ORIGIN.get_or_init(Instant::now);
    u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl SoundboardState {
    /// Starts `clip` for `account` at this device's level. They light up while
    /// the output's mixer plays it.
    fn start(
        &self,
        engine: &AudioEngine,
        connection: &Connection,
        account: AccountId,
        clip: Clip,
        gain: f32,
    ) {
        let duration = (clip.len() as u64 * 1000) / u64::from(SAMPLE_RATE);
        let mixing = self.mixing.clone();
        engine.notify(Command::Soundboard {
            connection: connection.clone(),
            clip,
            gain,
            started: Some(Box::new(move |started: clips::Started| {
                if let Ok(mut mixing) = mixing.lock() {
                    mixing.accepted(
                        started.playing,
                        Play {
                            tag: started.tag,
                            account,
                            accepted: now(),
                            duration,
                            seen: None,
                        },
                    );
                }
            })),
        });
    }
    /// Who this device's mixer is playing a sound for right now, read from the
    /// slots its device callback publishes (the overlay, polled every 100 ms).
    pub fn playing(&self) -> Vec<AccountId> {
        self.mixing
            .lock()
            .map(|mixing| mixing.playing())
            .unwrap_or_default()
    }
    /// [`Self::playing`], plus sounds shorter than the voice list's 500 ms
    /// refresh, held until 500 ms after the first call that saw the mixer
    /// start them ([`Play::held`]). Every `audio_status` caller (the call's
    /// status loop, and the audio settings pages while open) shares that
    /// first look: they all write the one status the voice list draws, so the
    /// first call that sees a sound is the one that puts it on screen.
    pub fn shown(&self) -> Vec<AccountId> {
        let now = now();
        let Ok(mut mixing) = self.mixing.lock() else {
            return Vec::new();
        };
        let mut shown = mixing.playing();
        shown.extend(mixing.held_short(now));
        shown.sort_unstable();
        shown.dedup();
        shown
    }
    fn cached(&self, sound: SoundId) -> Option<Clip> {
        self.cache.lock().ok()?.0.get(&sound).cloned()
    }
    fn insert(&self, sound: SoundId, clip: Clip) {
        if let Ok(mut cache) = self.cache.lock() {
            let (clips, order) = &mut *cache;
            if clips.insert(sound, clip).is_none() {
                order.push_back(sound);
            }
            while order.len() > CACHE {
                if let Some(oldest) = order.pop_front() {
                    clips.remove(&oldest);
                }
            }
        }
    }
    /// This device's level for a person's plays. Zero means their plays are
    /// ignored before any download.
    pub fn gain(&self, account: AccountId) -> f32 {
        let percent = self
            .volumes
            .lock()
            .ok()
            .and_then(|volumes| volumes.as_ref()?.get(&account).copied())
            .unwrap_or(DEFAULT_VOLUME);
        f32::from(percent.min(MAX_VOLUME)) / 100.0
    }
    /// Blocking file read; call from a blocking worker.
    pub fn load_volumes(&self, app: &tauri::AppHandle) -> Result<BTreeMap<AccountId, u16>, String> {
        let mut volumes = self
            .volumes
            .lock()
            .map_err(|_| "Soundboard settings unavailable")?;
        if volumes.is_none() {
            let path = volumes_path(app)?;
            let loaded: BTreeMap<AccountId, u16> = match std::fs::read(&path) {
                Ok(bytes) => serde_json::from_slice::<BTreeMap<AccountId, u16>>(&bytes)
                    .map(|map| {
                        map.into_iter()
                            .filter(|(_, v)| *v <= MAX_VOLUME && *v != DEFAULT_VOLUME)
                            .take(VOLUMES)
                            .collect()
                    })
                    .unwrap_or_default(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                Err(_) => return Err("Soundboard settings unavailable".into()),
            };
            *volumes = Some(loaded);
        }
        Ok(volumes.clone().unwrap_or_default())
    }
    /// Deafening discards the clips in the mixer, so nobody is playing any
    /// more and no short sound stays held (the callback also forgets them).
    pub fn silenced(&self) {
        if let Ok(mut mixing) = self.mixing.lock() {
            mixing.players.clear();
        }
    }
    pub fn clear(&self) {
        if let Ok(mut requests) = self.requests.lock() {
            *requests = None;
        }
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Default::default();
        }
        if let Ok(mut mixing) = self.mixing.lock() {
            *mixing = Mixing::default();
        }
    }
}

fn volumes_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app
        .path()
        .app_config_dir()
        .map_err(|_| "Settings directory unavailable")?
        .join(VOLUMES_FILE))
}

/// This device's soundboard level for one person, in percent (0-200).
#[tauri::command]
pub async fn soundboard_volume(
    app: tauri::AppHandle,
    account_id: AccountId,
) -> Result<u16, String> {
    tauri::async_runtime::spawn_blocking(move || {
        Ok(app
            .state::<SoundboardState>()
            .load_volumes(&app)?
            .get(&account_id)
            .copied()
            .unwrap_or(DEFAULT_VOLUME))
    })
    .await
    .map_err(|_| "Soundboard settings unavailable".to_string())?
}

/// Sets one person's soundboard level on this device only; 0% ignores their plays.
#[tauri::command]
pub async fn soundboard_set_volume(
    app: tauri::AppHandle,
    account_id: AccountId,
    volume: u16,
) -> Result<u16, String> {
    if volume > MAX_VOLUME {
        return Err("Volume must be between 0 and 200%".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<SoundboardState>();
        let _file = state
            .file
            .lock()
            .map_err(|_| "Soundboard settings unavailable")?;
        let mut volumes = state.load_volumes(&app)?;
        if volume == DEFAULT_VOLUME {
            volumes.remove(&account_id);
        } else {
            if volumes.len() >= VOLUMES && !volumes.contains_key(&account_id) {
                return Err(
                    "Too many custom soundboard volumes. Reset someone to 100% first.".into(),
                );
            }
            volumes.insert(account_id, volume);
        }
        let path = volumes_path(&app)?;
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory).map_err(|_| "Cannot save soundboard settings")?;
        }
        let temporary = path.with_extension("json.tmp");
        std::fs::write(
            &temporary,
            serde_json::to_vec(&volumes).map_err(|_| "Cannot save soundboard settings")?,
        )
        .and_then(|()| std::fs::rename(&temporary, &path))
        .map_err(|_| "Cannot save soundboard settings")?;
        *state
            .volumes
            .lock()
            .map_err(|_| "Soundboard settings unavailable")? = Some(volumes);
        Ok(volume)
    })
    .await
    .map_err(|_| "Soundboard settings unavailable".to_string())?
}

/// Plays a sound for everyone in the connected call, if the server allows it.
#[tauri::command]
pub fn voice_soundboard_play(
    state: State<'_, SoundboardState>,
    guild_id: GuildId,
    channel_id: ChannelId,
    sound_id: SoundId,
) -> Result<(), String> {
    let requests = state
        .requests
        .lock()
        .map_err(|_| "Soundboard unavailable")?;
    match requests.as_ref() {
        Some((guild, channel, sender)) if *guild == guild_id && *channel == channel_id => sender
            .try_send(sound_id)
            .map_err(|_| "Wait a moment before playing another sound".into()),
        _ => Err("Join this voice channel to use its soundboard".into()),
    }
}

/// Accepts play requests while this negotiated call is current.
pub(crate) struct Registration<'a> {
    state: &'a SoundboardState,
}
impl<'a> Registration<'a> {
    pub fn new(
        state: &'a SoundboardState,
        guild: GuildId,
        channel: ChannelId,
    ) -> (Self, mpsc::Receiver<SoundId>) {
        let (sender, receiver) = mpsc::channel(2);
        if let Ok(mut requests) = state.requests.lock() {
            *requests = Some((guild, channel, sender));
        }
        (Self { state }, receiver)
    }
}
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Ok(mut requests) = self.state.requests.lock() {
            *requests = None;
        }
    }
}

type Fetched = (SoundId, Result<Clip, String>);

pub(crate) struct Player {
    client: Option<reqwest::Client>,
    token: String,
    guild: GuildId,
    channel: ChannelId,
    /// Plays (time, player) waiting for each download in flight.
    pending: HashMap<SoundId, Vec<(Instant, AccountId)>>,
    pub tasks: tokio::task::JoinSet<Fetched>,
}

impl Player {
    pub fn new(token: &str, guild: GuildId, channel: ChannelId) -> Self {
        Self {
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .build()
                .ok(),
            token: token.into(),
            guild,
            channel,
            pending: HashMap::new(),
            tasks: tokio::task::JoinSet::new(),
        }
    }

    /// A participant played a sound; cached clips start immediately at this
    /// device's level for that person. A 0% level skips the download too.
    pub fn played(
        &mut self,
        state: &SoundboardState,
        engine: &AudioEngine,
        connection: &Connection,
        sound: SoundId,
        account: AccountId,
    ) {
        let gain = state.gain(account);
        if gain <= 0.0 {
            return;
        }
        if let Some(clip) = state.cached(sound) {
            state.start(engine, connection, account, clip, gain);
            return;
        }
        if let Some(waiting) = self.pending.get_mut(&sound) {
            // Expired plays would never be mixed; never let them crowd out a fresh one.
            waiting.retain(|(at, _)| at.elapsed() < LATE);
            if waiting.len() < WAITING {
                waiting.push((Instant::now(), account));
            }
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.tasks.len() >= FETCHES {
            return;
        }
        self.pending.insert(sound, vec![(Instant::now(), account)]);
        let base = option_env!("THISCORD_API_URL").unwrap_or("http://localhost:3000");
        let url = format!(
            "{}{}",
            base.trim_end_matches('/'),
            audio_path(self.guild, self.channel, sound)
        );
        let token = self.token.clone();
        self.tasks
            .spawn(async move { (sound, fetch(client, url, token).await) });
    }

    pub fn fetched(
        &mut self,
        state: &SoundboardState,
        engine: &AudioEngine,
        connection: &Connection,
        result: Result<Fetched, tokio::task::JoinError>,
        listening: bool,
    ) {
        let Ok((sound, result)) = result else {
            return;
        };
        let waiting = self.pending.remove(&sound).unwrap_or_default();
        match result {
            Ok(clip) => {
                state.insert(sound, clip.clone());
                for (at, account) in waiting {
                    let gain = state.gain(account);
                    if listening && at.elapsed() < LATE && gain > 0.0 {
                        state.start(engine, connection, account, clip.clone(), gain);
                    }
                }
            }
            Err(reason) => connection.event(
                "soundboard_fetch_failed",
                serde_json::json!({ "reason": reason }),
            ),
        }
    }
}

async fn fetch(client: reqwest::Client, url: String, token: String) -> Result<Clip, String> {
    let mut response = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| "request")?;
    if !response.status().is_success() {
        return Err(format!("status_{}", response.status().as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_PCM_BYTES as u64)
    {
        return Err("too_large".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "body")? {
        if body.len() + chunk.len() > MAX_PCM_BYTES {
            return Err("too_large".into());
        }
        body.extend_from_slice(&chunk);
    }
    // Conversion happens on this async task, never in the device callback.
    decode_pcm(&body)
        .map(Clip::from)
        .ok_or_else(|| "invalid_pcm".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(duration: u64) -> Play {
        Play {
            tag: 1,
            account: serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap(),
            accepted: 1_000,
            duration,
            seen: None,
        }
    }

    #[test]
    fn a_short_clip_is_caught_by_the_poll_after_one_that_missed_it() {
        // Accepted at 1000 ms; a poll at 1005 ms comes before the first device
        // callback, so the mixer has not started it yet.
        let mut short = play(200);
        assert!(!short.held(false, 1_005));
        // It played from about 1010 to 1210 ms. The next poll, at 1505 ms, is
        // past 500 ms after acceptance but still sees it.
        assert!(short.held(true, 1_505));
        assert!(short.held(true, 1_900));
        assert!(!short.held(true, 2_005));
        // Never a second after acceptance, however late the first poll.
        let mut late = play(200);
        assert!(!late.held(true, 2_000));
        // Not once the mixer forgot it (deafened), nor a long sound.
        let mut forgotten = play(200);
        assert!(forgotten.held(true, 1_100));
        assert!(!forgotten.held(false, 1_200));
        assert!(!play(800).held(true, 1_100));
    }
}
