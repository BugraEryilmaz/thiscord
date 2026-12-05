//! Bounded, single-process audio SFU. One WebRTC transport per participant.
pub(crate) mod moderation;
use crate::access;
mod bots;
mod browser;
mod diagnostics;
mod egress;
mod huddles;
mod ice;
mod layers;
mod logging;
mod membership;
mod red;
mod refusal;
mod resumption;
mod retransmission;
mod shard;
mod store;
mod viewing;
pub use shard::{SHARDS_VAR, TRANSPORT_VAR, Transport};

/// Validates `THISCORD_VOICE_TRANSPORT`/`THISCORD_VOICE_SHARDS` and fixes the
/// SFU transport for this process. Call at startup.
pub fn configure_transport() -> Result<Transport, crate::BoxError> {
    let transport = Transport::from_env()?;
    shard::configure(transport)?;
    ice::validate()?;
    Ok(transport)
}
use crate::{auth::Failure, db::DbPool};
use axum::{
    Extension, Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, HeaderValue},
    response::{IntoResponse, Response},
    routing::get,
};
use rtc::{
    media_stream::MediaStreamTrack,
    rtp,
    rtp_transceiver::rtp_sender::{
        RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
    },
};
use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use thiscord_shared::{ChannelId, GuildId, RequestId, voice::*};
use tokio::sync::{Mutex, Notify, RwLock, Semaphore, mpsc, watch};
use webrtc::{
    media_stream::{
        track_local::{TrackLocal, static_rtp::TrackLocalStaticRTP},
        track_remote::{TrackRemote, TrackRemoteEvent},
    },
    peer_connection::*,
};

#[derive(Clone)]
struct Member {
    resumption: Option<resumption::Handle>,
    request_id: RequestId,
    call_id: Option<RequestId>,
    replaced: watch::Sender<bool>,
    network: Arc<RwLock<thiscord_shared::admin::NetworkMetrics>>,
    info: Participant,
    source_id: uuid::Uuid,
    screen_started: Instant,
    microphone_started: Instant,
    // Admission reserves a slot before SDP succeeds; it is not a legacy peer.
    negotiated: bool,
    packet_redundancy: bool,
    expected_sender_generation: Option<u64>,
    restricted_sender_generation: Option<u64>,
    red: red::Barrier,
    camera_started: Instant,
    outgoing: [egress::Sender; 4],
    keyframes: mpsc::Sender<(MediaKind, u32, Option<u8>)>,
    last_keyframe: [Option<Instant>; 2],
    feedback_enabled: bool,
    subscriptions_enabled: bool,
    screen_layers: bool,
    /// Sends per-view decoder capability and accepts a planned encoder profile.
    screen_profiles: bool,
    screen_quality: thiscord_shared::screen::Quality,
    screen_routes: Arc<std::sync::Mutex<[layers::Route; ROOM_CAPACITY]>>,
    views: [Option<viewing::View>; ROOM_CAPACITY * 2],
    generation: Arc<AtomicU64>,
    access: Arc<access::Access>,
    metrics: Arc<[AtomicU64; 5]>,
    active: Arc<AtomicBool>,
}
struct Delivery {
    epoch: u64,
    receiver_epoch: u64,
    source_access: Arc<access::Access>,
    slot: usize,
    source: uuid::Uuid,
    source_active: Arc<AtomicBool>,
    packet: rtp::Packet,
    // Server-observed ingress track, never publisher bitrate metadata. Retained
    // through the queue so final delivery can re-evaluate current layer demand.
    screen_layer: Option<usize>,
    queued_at: Instant,
}
/// An authorized soundboard play, fanned out to every opted-in room member.
#[derive(Clone, Copy)]
struct SoundPlay {
    sound_id: thiscord_shared::SoundId,
    account_id: thiscord_shared::AccountId,
    /// The player's huddle while the room was split; only that huddle hears it.
    huddle: Option<u8>,
}
struct Room {
    notification_target: Option<(GuildId, ChannelId)>,
    screen_epoch: AtomicU32,
    microphone_epoch: AtomicU32,
    changed: watch::Sender<()>,
    members: RwLock<HashMap<usize, Member>>,
    soundboard: tokio::sync::broadcast::Sender<SoundPlay>,
    /// Locked only while holding `members` for writing (huddles.rs).
    huddles: std::sync::Mutex<huddles::Plan>,
}
impl Default for Room {
    fn default() -> Self {
        Self {
            notification_target: None,
            screen_epoch: AtomicU32::new(0),
            microphone_epoch: AtomicU32::new(0),
            changed: watch::channel(()).0,
            members: RwLock::new(HashMap::new()),
            soundboard: tokio::sync::broadcast::channel(16).0,
            huddles: Default::default(),
        }
    }
}
/// Minimum spacing between one connection's soundboard plays.
const SOUNDBOARD_INTERVAL: Duration = Duration::from_millis(1000);
/// Periodic database reauthorization for expiry-only changes (session expiry,
/// profile edits). Every access-changing commit closes this connection's epoch
/// and triggers an immediate check, so the per-second roster reuses the last
/// authorized result while that epoch is current (as chat voice rosters do).
const VOICE_AUTHORIZATION_RECHECK: Duration = Duration::from_secs(10);
/// Transient database trouble during a recheck keeps the connection only while
/// its last successful check is this recent. Packets still need a current epoch,
/// so an access commit during the trouble pauses media until a check succeeds.
const VOICE_TRANSIENT_GRACE: Duration = Duration::from_secs(30);
/// Bounds an ICE restart offer's gathering (host candidates are kept, so the
/// description is usually complete at once).
const ICE_RESTART_GATHERING: Duration = Duration::from_secs(2);
/// A client must answer an ICE restart offer within this time.
const ICE_RESTART_ANSWER: Duration = Duration::from_secs(15);
/// Minimum spacing between one session's ICE restarts.
const ICE_RESTART_INTERVAL: Duration = Duration::from_secs(2);
struct VoiceAccess {
    bot: Option<bots::Context>,
    access: Arc<access::Access>,
    pool: DbPool,
    token: String,
    guild: GuildId,
    channel: ChannelId,
    voice_revision: i64,
    generation: Arc<AtomicU64>,
    active: Arc<AtomicBool>,
    refusal: Arc<refusal::Refusal>,
}
impl VoiceAccess {
    async fn failed(&self, socket: &mut logging::Socket, id: RequestId, error: Failure) {
        // Refused media also fails the recheck (`active` is false); access did
        // not change. The loop's tail reports the refusal instead of Revoked.
        if self.refusal.reason().is_some() {
            socket.end("media_refused");
            return;
        }
        let pool = self.pool.clone();
        let token = self.token.clone();
        let (guild, channel, revision) = (self.guild, self.channel, self.voice_revision);
        let destination = crate::performance::blocking(move || {
            moderation::destination(&pool, &token, guild, channel, revision)
        })
        .await
        .ok()
        .flatten();
        if let Some(channel_id) = destination {
            socket.end("moderator_move");
            let _ = send(socket, ServerEvent::Moved { channel_id }).await;
        } else {
            access_failed(socket, id, error).await;
        }
    }
    async fn current_roster(&self, room: &Room) -> Option<Vec<Participant>> {
        let members = room.members.read().await;
        let epoch = self.generation.load(Ordering::Acquire);
        let _permit = self.access.packet(epoch, epoch)?;
        self.active
            .load(Ordering::Acquire)
            .then(|| viewing::participants(&members))
    }

    async fn refresh(
        &self,
        room: &Room,
        slot: usize,
        changed: &mut watch::Receiver<u64>,
    ) -> Result<Vec<Participant>, Failure> {
        let result = self
            .access
            .authorize(changed, || {
                let pool = self.pool.clone();
                let token = self.token.clone();
                let (guild, channel) = (self.guild, self.channel);
                let bot = self.bot.clone();
                async move {
                    crate::performance::blocking(move || {
                        bots::authorize(&pool, &token, guild, channel, bot.as_ref())
                    })
                    .await
                    .unwrap_or(Err(Failure::Unavailable))
                }
            })
            .await;
        let mut members = room.members.write().await;
        let result = result.and_then(|((info, voice_revision), epoch)| {
            if !self.active.load(Ordering::Acquire) {
                return Err(Failure::Forbidden);
            }
            let member = members.get_mut(&slot).ok_or(Failure::Forbidden)?;
            // Speak controls native microphone setup in the negotiated offer.
            // A changed grant requires a fresh join; unrelated grants do not.
            if voice_revision != self.voice_revision
                || info.account_id != member.info.account_id
                || info.can_speak != member.info.can_speak
            {
                return Err(Failure::Forbidden);
            }
            let moderation_changed = member.info.publication_revision != info.publication_revision
                || member.info.server_muted != info.server_muted
                || member.info.server_deafened != info.server_deafened;
            if moderation_changed {
                if !red::moderation_boundary(room, member) {
                    return Err(Failure::Forbidden);
                }
                member.screen_started = Instant::now();
                member.camera_started = Instant::now();
                member.info.server_muted = info.server_muted;
                member.info.server_deafened = info.server_deafened;
                member.info.publication_revision = info.publication_revision;
                // Even a restrict/release pair unseen by this connection retires
                // existing publications. Release requires an explicit new start.
                member.views = [None; ROOM_CAPACITY * 2];
                member.info.sharing_screen = false;
                member.info.sharing_audio = false;
                member.info.camera_active = false;
                room.changed.send_replace(());
            }
            member.info.username = info.username;
            member.info.display_name = info.display_name;
            member.info.avatar_id = info.avatar_id;
            if self.generation.load(Ordering::Acquire) != epoch
                && !moderation_changed
                && !red::boundary(room, member)
            {
                return Err(Failure::Forbidden);
            }
            self.generation.store(epoch, Ordering::Release);
            if moderation_changed {
                red::challenge_publishers(&mut members, slot);
            }
            Ok(viewing::participants(&members))
        });
        if result.as_ref().is_err_and(|error| !error.transient()) {
            self.active.store(false, Ordering::Release);
        }
        result
    }
}
static ROOMS: OnceLock<Mutex<HashMap<ChannelId, Weak<Room>>>> = OnceLock::new();
fn profile_hints() -> &'static tokio::sync::broadcast::Sender<thiscord_shared::AccountId> {
    static HINTS: OnceLock<tokio::sync::broadcast::Sender<thiscord_shared::AccountId>> =
        OnceLock::new();
    HINTS.get_or_init(|| tokio::sync::broadcast::channel(64).0)
}
/// Call after a profile (name, avatar) commit. That account's voice connections
/// recheck now, so rosters show the change within a second instead of waiting
/// for the ten-second recheck. A hint only; it carries no authorization.
pub(crate) fn profile_changed(account: thiscord_shared::AccountId) {
    let _ = profile_hints().send(account);
}
/// Callers must authorize channel visibility and fence delivery against revocation.
pub(crate) async fn roster(channels: Vec<ChannelId>) -> Vec<thiscord_shared::voice::ChannelRoster> {
    let rooms: Vec<_> = {
        let registry = ROOMS.get_or_init(Default::default).lock().await;
        channels
            .into_iter()
            .map(|id| (id, registry.get(&id).and_then(Weak::upgrade)))
            .collect()
    };
    let mut result = Vec::with_capacity(rooms.len());
    for (channel_id, room) in rooms {
        let mut members = Vec::new();
        if let Some(room) = room {
            for member in room.members.read().await.values() {
                let epoch = member.generation.load(Ordering::Acquire);
                if member.negotiated
                    && member.active.load(Ordering::Acquire)
                    && member.access.packet(epoch, epoch).is_some()
                {
                    members.push(red::participant(member));
                }
            }
        }
        members.sort_by_key(|m| m.account_id);
        result.push(thiscord_shared::voice::ChannelRoster {
            channel_id,
            members,
        });
    }
    result.sort_by_key(|c| c.channel_id);
    result
}
async fn room(guild: GuildId, id: ChannelId) -> Arc<Room> {
    let mut rooms = ROOMS.get_or_init(Default::default).lock().await;
    rooms.retain(|_, r| r.strong_count() > 0);
    if let Some(room) = rooms.get(&id).and_then(Weak::upgrade) {
        return room;
    }
    let room = Arc::new(Room {
        notification_target: Some((guild, id)),
        ..Default::default()
    });
    rooms.insert(id, Arc::downgrade(&room));
    room
}
/// Voice connections run on their own Tokio runtime: signaling, the SFU relay
/// and egress writers, and the webrtc-rs tasks they spawn. A chat message wakes
/// hundreds of socket tasks at once; on shared workers those queued ahead of
/// packet forwarding and stretched audio latency while the CPU was far from
/// busy. Database work still goes through each runtime's blocking pool and the
/// shared connection pool; access fences and room state are runtime-agnostic.
fn media_runtime() -> &'static tokio::runtime::Handle {
    static MEDIA: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    MEDIA
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .thread_name("thiscord-media")
                .enable_all()
                .build()
                .expect("media runtime")
        })
        .handle()
}
pub fn router(origins: Vec<HeaderValue>) -> Router<Option<DbPool>> {
    router_with_limit(origins, crate::limits::DEFAULT_VOICE)
}
pub(crate) async fn diagnostics()
-> HashMap<ChannelId, Vec<thiscord_shared::admin::ParticipantDiagnostics>> {
    diagnostics::snapshot().await
}
/// Channels with a live room, used only to look up diagnostic room names.
pub(crate) async fn live_channels() -> Vec<ChannelId> {
    let rooms = ROOMS.get_or_init(Default::default).lock().await;
    rooms
        .iter()
        .filter(|(_, room)| room.strong_count() > 0)
        .map(|(id, _)| *id)
        .collect()
}
pub(crate) fn router_with_limit(
    origins: Vec<HeaderValue>,
    connections: usize,
) -> Router<Option<DbPool>> {
    Router::new()
        .route(VOICE_PATH, get(upgrade))
        .merge(huddles::router())
        .merge(bots::router())
        .layer(Extension(Arc::new(origins)))
        .layer(Extension(crate::limits::Admission::new(
            connections,
            crate::limits::Caps::VOICE,
        )))
}
// Each axum extractor is an argument.
#[allow(clippy::too_many_arguments)]
async fn upgrade(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    Extension(origins): Extension<Arc<Vec<HeaderValue>>>,
    Extension(admission): Extension<crate::limits::Admission>,
    peer: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    Extension(shutdown): Extension<crate::shutdown::Shutdown>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !headers.get("origin").is_some_and(|v| origins.contains(v)) {
        return Failure::Forbidden.response(id);
    }
    // A restarting server admits nothing new; clients retry the 503 and reach
    // the next process.
    let Some(pool) = pool.filter(|_| !shutdown.draining()) else {
        return Failure::Unavailable.response(id);
    };
    let Ok(ws) = ws else {
        return Failure::Invalid("Invalid voice socket upgrade").response(id);
    };
    // A pending slot until `Join` or `Resume` is authorized (see `limits`).
    let Some(ticket) = admission.pending(peer.map(|p| p.0.0), &headers) else {
        return Failure::Limited.response(id);
    };
    // Web client: cookie-derived bearer, used only when the frame token is empty.
    let upgrade_token = crate::auth::bearer(&headers);
    ws.max_message_size(128 * 1024)
        .max_frame_size(128 * 1024)
        .on_upgrade(move |socket| async move {
            let mut socket = logging::Socket::new(socket, id);
            socket.permit = Some(ticket);
            // The connection, its relay/egress tasks and its webrtc-rs tasks all
            // live on the media runtime from here on.
            let _ = media_runtime()
                .spawn(serve(socket, pool, id, upgrade_token, shutdown))
                .await;
        })
        .into_response()
}
async fn send(socket: &mut logging::Socket, event: ServerEvent) -> Result<(), ()> {
    let text = serde_json::to_string(&ServerFrame {
        version: VOICE_VERSION,
        event,
    })
    .map_err(|_| {
        socket.end("signaling_serialize_failed");
    })?;
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        socket.send(Message::Text(text.into())),
    )
    .await;
    if result.is_err() && socket.recoverable {
        socket.end("signaling_send_timeout");
        socket.detach();
        return Ok(());
    }
    result.map_err(|_| {
        socket.end("signaling_send_timeout");
        tracing::warn!(request_id = %socket.id, stage = socket.stage, "voice signaling send timed out");
    })?
    .map_err(|_| ())
}
fn parse(message: Message) -> Option<ClientEvent> {
    let Message::Text(text) = message else {
        return None;
    };
    let frame: ClientFrame = serde_json::from_str(&text).ok()?;
    (frame.version == VOICE_VERSION).then_some(frame.event)
}
async fn fail(socket: &mut logging::Socket, id: RequestId, failure: Failure) {
    let reason = match &failure {
        Failure::Unauthorized => "unauthorized",
        Failure::Forbidden | Failure::Reauthenticate => "forbidden",
        Failure::NotFound => "not_found",
        Failure::Invalid(_) => "invalid_request",
        Failure::Conflict => "conflict",
        Failure::Capacity(_) => "limit_exceeded",
        Failure::Limited | Failure::Throttled(_) => "rate_limited",
        Failure::Unavailable => "unavailable",
        Failure::Configuration(_) => "configuration",
        Failure::Database(_) => "database",
    };
    socket.end(reason);
    let response = failure.response(id);
    if let Ok(body) = axum::body::to_bytes(response.into_body(), 8192).await
        && let Ok(error) = serde_json::from_slice(&body)
    {
        let _ = send(socket, ServerEvent::Error { error }).await;
    }
}
async fn access_failed(socket: &mut logging::Socket, id: RequestId, failure: Failure) {
    match failure {
        Failure::Unauthorized | Failure::Forbidden => {
            socket.end("access_revoked");
            tracing::info!(request_id = %id, "voice session or channel access revoked");
            let _ = send(socket, ServerEvent::Revoked {}).await;
        }
        error => {
            tracing::warn!(request_id = %id, "voice authorization check failed");
            fail(socket, id, error).await;
        }
    }
}
struct Ingress {
    epoch: u64,
    kind: MediaKind,
    packet: rtp::Packet,
    arrived: Instant,
}
struct Handler {
    request_id: RequestId,
    metrics: Arc<[AtomicU64; 5]>,
    gathered: Arc<Notify>,
    packets: mpsc::Sender<Ingress>,
    media_packets: mpsc::Sender<Ingress>,
    active: Arc<AtomicBool>,
    refusal: Arc<refusal::Refusal>,
    generation: Arc<AtomicU64>,
    track_seen: [AtomicBool; 5],
    screen_rate: Arc<std::sync::Mutex<layers::IngressBudget>>,
    /// Browsers cannot choose RTP SSRCs; their tracks are identified by the
    /// own-slot m-line that received them instead (see `browser.rs`).
    browser: Arc<browser::Publisher>,
    slot: usize,
}
#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, s: RTCIceGatheringState) {
        if s == RTCIceGatheringState::Complete {
            self.gathered.notify_one();
        }
    }
    async fn on_connection_state_change(&self, s: RTCPeerConnectionState) {
        tracing::info!(request_id = %self.request_id, state = ?s, "voice peer state changed");
        if matches!(
            s,
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
        ) {
            self.active.store(false, Ordering::Release);
        }
    }
    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let Some(ssrc) = track.ssrcs().await.first().copied() else {
            self.refusal
                .refuse(&self.active, refusal::Reason::UnexpectedTrack);
            return;
        };
        let Some(codec) = track.codec(ssrc).await else {
            return;
        };
        let browser = self.browser.enabled();
        let browser_kind = if browser {
            // Any SSRC on the member's own microphone, screen, shared-audio or
            // camera m-line. Tracks on other m-lines stay unread (their bounded
            // receive queue drops) instead of ending the call; never forwarded.
            let kind = self.browser.kind(&track, self.slot).await;
            if kind.is_none() {
                tracing::info!(request_id = %self.request_id, "ignored browser track outside its own media lines");
                return;
            }
            kind
        } else {
            None
        };
        let low_layer = !browser && ssrc == thiscord_shared::screen::LOW_LAYER_SSRC;
        let Some(kind) = (if browser {
            // The codec check below admits Opus audio or H.264 video, and
            // `track_seen` admits one track per kind and connection.
            browser_kind
        } else if low_layer {
            Some(MediaKind::ScreenVideo)
        } else {
            MediaKind::from_publisher_ssrc(ssrc)
        }) else {
            self.refusal
                .refuse(&self.active, refusal::Reason::UnexpectedTrack);
            return;
        };
        let mime = if kind.is_video() {
            "video/H264"
        } else {
            "audio/opus"
        };
        if !(codec.mime_type.eq_ignore_ascii_case(mime)
            || (kind == MediaKind::Microphone
                && !browser
                && codec
                    .mime_type
                    .eq_ignore_ascii_case(thiscord_shared::rtp_red::MIME)))
            || codec.clock_rate != kind.clock_rate()
            || self.track_seen[if low_layer { 4 } else { kind as usize }]
                .swap(true, Ordering::AcqRel)
        {
            self.refusal
                .refuse(&self.active, refusal::Reason::UnexpectedTrack);
            return;
        }
        if browser {
            self.browser.publishing(kind, ssrc, &track);
        }
        let tx = if kind == MediaKind::Microphone {
            self.packets.clone()
        } else {
            self.media_packets.clone()
        };
        let metrics = self.metrics.clone();
        let active = self.active.clone();
        let refusal = self.refusal.clone();
        let generation = self.generation.clone();
        let screen_rate = self.screen_rate.clone();
        tokio::spawn(async move {
            let mut since = Instant::now();
            let mut count = 0;
            let mut bytes = 0;
            while let Some(event) = track.poll().await {
                if !active.load(Ordering::Acquire) {
                    break;
                }
                if let TrackRemoteEvent::OnRtpPacket(packet) = event {
                    if packet.header.ssrc != ssrc {
                        continue;
                    }
                    if kind == MediaKind::ScreenVideo
                        && !screen_rate.lock().unwrap().admit(packet.payload.len())
                    {
                        refusal.refuse(&active, refusal::Reason::MediaRate);
                        break;
                    }
                    if since.elapsed() > Duration::from_secs(1) {
                        since = Instant::now();
                        count = 0;
                        bytes = 0;
                    }
                    count += 1;
                    bytes += packet.payload.len();
                    if let Some(reason) =
                        refusal::ingress_limit(kind, count, bytes, packet.payload.len())
                    {
                        refusal.refuse(&active, reason);
                        break;
                    }
                    if kind.is_video() {
                        metrics[0].fetch_add(1, Ordering::Relaxed);
                    }
                    if tx
                        .try_send(Ingress {
                            epoch: generation.load(Ordering::Acquire),
                            kind,
                            packet,
                            arrived: Instant::now(),
                        })
                        .is_err()
                        && kind.is_video()
                    {
                        metrics[1].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        });
    }
}
fn local_bind() -> Result<String, String> {
    if let Ok(bind) = std::env::var("THISCORD_VOICE_BIND") {
        return Ok(bind);
    }
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    socket.connect("192.0.2.1:9").map_err(|e| e.to_string())?;
    Ok(format!(
        "{}:0",
        socket.local_addr().map_err(|e| e.to_string())?.ip()
    ))
}
/// Codecs and RTP interceptors, identical for both transports.
fn media_setup() -> (MediaEngine, rtc::interceptor::Registry) {
    let mut engine = MediaEngine::default();
    engine
        .register_codec(
            rtc::rtp_transceiver::rtp_sender::RTCRtpCodecParameters {
                rtp_codec: rtc::rtp_transceiver::rtp_sender::RTCRtpCodec {
                    mime_type: "video/H264".into(),
                    clock_rate: 90_000,
                    sdp_fmtp_line: thiscord_shared::screen::H264_FMTP.into(),
                    ..Default::default()
                },
                payload_type: MediaKind::ScreenVideo.payload_type(),
            },
            rtc::rtp_transceiver::rtp_sender::RtpCodecKind::Video,
        )
        .expect("valid screen codec");
    let _ = engine.register_default_codecs();
    red::register(&mut engine);
    let registry = register_default_interceptors(rtc::interceptor::Registry::new(), &mut engine)
        .expect("default RTP interceptors")
        .with(
            rtc::interceptor::Slot::NackResponder,
            retransmission::Responder::default(),
        );
    (engine, registry)
}
fn local_track(slot: usize) -> Arc<TrackLocalStaticRTP> {
    Arc::new(TrackLocalStaticRTP::new(local_media_track(slot)))
}
/// The relay track for a `MediaKind` track index, with its fixed SSRC and codec.
fn local_media_track(slot: usize) -> MediaStreamTrack {
    let (kind, _) = MediaKind::from_track(slot).expect("negotiated track index");
    let video = kind.is_video();
    MediaStreamTrack::new(
        format!("speaker-{slot}"),
        format!("speaker-{slot}"),
        format!("speaker-{slot}"),
        if video {
            RtpCodecKind::Video
        } else {
            RtpCodecKind::Audio
        },
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters {
                ssrc: Some(media_ssrc(slot)),
                ..Default::default()
            },
            codec: RTCRtpCodec {
                mime_type: if video { "video/H264" } else { "audio/opus" }.into(),
                clock_rate: if video { 90_000 } else { 48_000 },
                channels: if video { 0 } else { 2 },
                sdp_fmtp_line: if video {
                    thiscord_shared::screen::H264_FMTP
                } else {
                    "minptime=10;useinbandfec=1"
                }
                .into(),
                ..Default::default()
            },
            ..Default::default()
        }],
    )
}
fn media_ssrc(index: usize) -> u32 {
    let (kind, slot) = MediaKind::from_track(index).expect("negotiated track index");
    kind.relay_ssrc(slot)
}
fn may_publish(info: &Participant, kind: MediaKind) -> bool {
    info.can_speak
        && !info.is_deafened()
        && !info.server_muted
        && match kind {
            MediaKind::Microphone => !info.is_muted(),
            MediaKind::ScreenVideo => info.sharing_screen,
            MediaKind::Camera => info.camera_active,
            MediaKind::SystemAudio => info.sharing_screen && info.sharing_audio,
        }
}
fn may_relay(member: &Member, kind: MediaKind, arrived: Instant) -> bool {
    may_publish(&member.info, kind)
        && (if kind == MediaKind::Microphone {
            arrived >= member.microphone_started
        } else {
            arrived
                >= if kind == MediaKind::Camera {
                    member.camera_started
                } else {
                    member.screen_started
                }
        })
}
async fn update_voice_state(
    room: &Room,
    slot: usize,
    muted: bool,
    deafened: bool,
    owner: &AtomicBool,
) -> bool {
    if let Some(member) = room
        .members
        .write()
        .await
        .get_mut(&slot)
        .filter(|_| owner.load(Ordering::Acquire))
    {
        let was_restricted = member.info.muted || member.info.deafened;
        let restricted = muted || deafened;
        if member.packet_redundancy
            && was_restricted
            && !restricted
            && member.restricted_sender_generation.is_some_and(|previous| {
                member
                    .expected_sender_generation
                    .is_none_or(|current| current <= previous)
            })
        {
            return false;
        }
        if (member.info.muted != muted || member.info.deafened != deafened)
            && !red::boundary(room, member)
        {
            return false;
        }
        if restricted && !was_restricted {
            member.restricted_sender_generation = member.expected_sender_generation;
        }
        if member.info.deafened != deafened {
            member.red.receiver_started = Instant::now();
        }
        member.info.muted = muted;
        member.info.deafened = deafened;
        if deafened {
            member.views = [None; ROOM_CAPACITY * 2];
            member.info.camera_active = false;
            member.info.sharing_screen = false;
            member.info.sharing_audio = false;
        }
        return true;
    }
    false
}
async fn update_screen_state(
    room: &Room,
    slot: usize,
    active: bool,
    audio: bool,
    owner: &AtomicBool,
) -> Result<(), ()> {
    let mut members = room.members.write().await;
    if !owner.load(Ordering::Acquire) {
        return Err(());
    }
    let member = members.get_mut(&slot).ok_or(())?;
    if active
        && (!member.info.can_speak
            || member.info.is_deafened()
            || member.info.server_muted
            || !member.subscriptions_enabled)
    {
        return Err(());
    }
    if active && !member.info.sharing_screen {
        member.screen_started = Instant::now();
        member.info.screen_epoch = room
            .screen_epoch
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
    }
    member.info.sharing_screen = active;
    member.info.sharing_audio = active && audio;
    Ok(())
}
async fn handle_signal(
    socket: &mut logging::Socket,
    room: &Room,
    slot: usize,
    event: Option<ClientEvent>,
    owner: &AtomicBool,
) -> Result<(), &'static str> {
    match event {
        Some(ClientEvent::MicrophoneBoundary { generation }) => {
            let (source_epoch, microphone_epoch) = {
                let mut members = room.members.write().await;
                let member = members
                    .get_mut(&slot)
                    .ok_or("microphone_boundary_missing_member")?;
                if !owner.load(Ordering::Acquire) || !red::accept_boundary(room, member, generation)
                {
                    return Err("microphone_boundary_rejected");
                }
                let epochs = (member.info.microphone_epoch, member.red.receiver_floor);
                red::challenge_publishers(&mut members, slot);
                epochs
            };
            send(
                socket,
                ServerEvent::MicrophoneBoundaryAccepted {
                    generation,
                    microphone_epoch,
                    source_epoch,
                    challenge: None,
                    accepted: true,
                },
            )
            .await
            .map_err(|_| "microphone_boundary_ack_failed")
        }
        Some(ClientEvent::MicrophoneRefresh {
            generation,
            challenge,
        }) => {
            let (accepted, source_epoch, microphone_epoch) = {
                let mut members = room.members.write().await;
                let member = members
                    .get_mut(&slot)
                    .ok_or("microphone_refresh_missing_member")?;
                if !owner.load(Ordering::Acquire) || !member.packet_redundancy {
                    return Err("microphone_refresh_rejected");
                }
                let accepted = red::accept_refresh(room, member, generation, challenge);
                (
                    accepted,
                    member.info.microphone_epoch,
                    member.red.receiver_floor,
                )
            };
            send(
                socket,
                ServerEvent::MicrophoneBoundaryAccepted {
                    generation,
                    microphone_epoch,
                    source_epoch,
                    challenge: Some(challenge),
                    accepted,
                },
            )
            .await
            .map_err(|_| "microphone_refresh_ack_failed")
        }
        Some(ClientEvent::MicrophoneRefreshReady {
            generation,
            challenge,
        }) => {
            let mut members = room.members.write().await;
            let member = members
                .get_mut(&slot)
                .ok_or("microphone_ready_missing_member")?;
            if !owner.load(Ordering::Acquire) || !member.packet_redundancy {
                return Err("microphone_ready_rejected");
            }
            // Stale readiness can race a newer full boundary; ignore it without
            // granting service or extending the outstanding timeout.
            red::ready(member, generation, challenge, Instant::now());
            Ok(())
        }
        Some(ClientEvent::Ping {}) => send(socket, ServerEvent::Pong {})
            .await
            .map_err(|_| "pong_send_failed"),
        Some(ClientEvent::State { muted, deafened }) => {
            if update_voice_state(room, slot, muted, deafened, owner).await {
                Ok(())
            } else {
                Err("voice_state_generation_rejected")
            }
        }
        Some(ClientEvent::Camera { active }) => {
            let mut members = room.members.write().await;
            let member = members.get_mut(&slot).ok_or("camera_missing_member")?;
            if !owner.load(Ordering::Acquire)
                || (active
                    && (!member.info.can_speak
                        || member.info.is_deafened()
                        || member.info.server_muted
                        || !member.subscriptions_enabled))
            {
                return Err("camera_state_rejected");
            }
            if active && !member.info.camera_active {
                member.camera_started = Instant::now();
                member.info.camera_epoch = room
                    .screen_epoch
                    .fetch_add(1, Ordering::Relaxed)
                    .wrapping_add(1);
            }
            member.info.camera_active = active;
            Ok(())
        }
        Some(ClientEvent::Screen {
            active,
            audio,
            quality,
        }) => {
            if let Some(quality) = quality {
                if !quality.valid() {
                    return Err("screen_quality_rejected");
                }
                let mut members = room.members.write().await;
                let member = members.get_mut(&slot).ok_or("screen_state_rejected")?;
                if !owner.load(Ordering::Acquire) || !member.screen_layers {
                    return Err("screen_quality_rejected");
                }
                member.screen_quality = quality;
            }
            update_screen_state(room, slot, active, audio, owner)
                .await
                .map_err(|_| "screen_state_rejected")
        }
        Some(ClientEvent::ScreenViews { views }) => {
            if viewing::update(room, slot, views, owner).await {
                Ok(())
            } else {
                Err("screen_views_rejected")
            }
        }
        Some(ClientEvent::ScreenKeyframe {
            kind,
            slot: publisher,
            epoch,
        }) => {
            request_keyframe(room, slot, publisher, kind, epoch, owner).await;
            Ok(())
        }
        Some(ClientEvent::Leave {}) => Err("client_leave"),
        None => Err("invalid_frame"),
        _ => Err("unexpected_event"),
    }
}
async fn request_keyframe(
    room: &Room,
    viewer: usize,
    publisher: usize,
    kind: MediaKind,
    epoch: u32,
    owner: &AtomicBool,
) {
    let mut members = room.members.write().await;
    if !kind.is_video() || !owner.load(Ordering::Acquire) {
        return;
    }
    let Some(viewer_epoch) = members
        .get(&viewer)
        .map(|m| m.generation.load(Ordering::Acquire))
    else {
        return;
    };
    let Some(_permit) = members[&viewer].access.packet(viewer_epoch, viewer_epoch) else {
        return;
    };
    if viewer == publisher
        || !members
            .get(&viewer)
            .is_some_and(|m| m.active.load(Ordering::Acquire) && !m.info.is_deafened())
    {
        return;
    }
    if !members.get(&publisher).is_some_and(|source| {
        members
            .get(&viewer)
            .is_some_and(|receiver| viewing::receives(receiver, source, kind, Instant::now()))
    }) {
        return;
    }
    let layer = members
        .get(&publisher)
        .filter(|s| s.screen_layers && kind == MediaKind::ScreenVideo)
        .map(|s| {
            viewing::layer_plan(&members, s).layer(
                members[&viewer].views[kind.view_index(publisher)]
                    .unwrap()
                    .subscription
                    .bitrate,
            ) as u8
        });
    let Some(source) = members.get_mut(&publisher) else {
        return;
    };
    let source_epoch = source.generation.load(Ordering::Acquire);
    let Some(_source_permit) = source.access.packet(source_epoch, source_epoch) else {
        return;
    };
    if !source.feedback_enabled
        || !source.active.load(Ordering::Acquire)
        || !may_publish(&source.info, kind)
        || source.info.video_epoch(kind) != epoch
    {
        return;
    }
    if source.last_keyframe[kind.view_index(0) / ROOM_CAPACITY]
        .is_some_and(|at| at.elapsed() < Duration::from_millis(250))
    {
        return;
    }
    source.last_keyframe[kind.view_index(0) / ROOM_CAPACITY] = Some(Instant::now());
    let _ = source.keyframes.try_send((kind, epoch, layer));
}
/// One connection's media transport: a webrtc-rs `PeerConnection` with its own
/// driver task and socket, or a connection inside a shard (see `shard`).
enum MediaPeer {
    WebRtc(Arc<dyn PeerConnection>),
    Shard(shard::Peer),
}
enum StatsSource {
    WebRtc(Arc<dyn PeerConnection>),
    Shard(shard::Link),
}
impl StatsSource {
    async fn sample(&self) -> Option<rtc::statistics::report::RTCStatsReport> {
        let report = async {
            match self {
                Self::WebRtc(pc) => Some(
                    pc.get_stats(Instant::now(), rtc::statistics::StatsSelector::None)
                        .await,
                ),
                Self::Shard(link) => link.stats().await,
            }
        };
        tokio::time::timeout(Duration::from_millis(100), report)
            .await
            .ok()
            .flatten()
    }
}
impl MediaPeer {
    fn stats_source(&self) -> StatsSource {
        match self {
            Self::WebRtc(pc) => StatsSource::WebRtc(pc.clone()),
            Self::Shard(peer) => StatsSource::Shard(peer.link()),
        }
    }
    async fn log_selected_route(&self, id: RequestId) -> bool {
        match self {
            Self::WebRtc(pc) => log_selected_route(pc.as_ref(), id).await,
            Self::Shard(peer) => {
                let Some((local, remote)) = peer
                    .link()
                    .stats()
                    .await
                    .as_ref()
                    .and_then(shard::selected_route)
                else {
                    return false;
                };
                tracing::info!(
                    request_id = %id,
                    local_candidate_type = %local,
                    remote_candidate_type = %remote,
                    "voice media route selected"
                );
                true
            }
        }
    }
    /// An ICE restart offer for the negotiated session: fresh local ICE
    /// credentials, with tracks, DTLS and SRTP unchanged. The session waits in
    /// have-local-offer until `restart_answer`.
    async fn restart_offer(&self, gathered: &Notify) -> Result<RTCSessionDescription, ()> {
        match self {
            Self::WebRtc(pc) => {
                let offer = pc
                    .create_offer(Some(rtc::peer_connection::configuration::RTCOfferOptions {
                        ice_restart: true,
                    }))
                    .await
                    .map_err(|_| ())?;
                pc.set_local_description(offer).await.map_err(|_| ())?;
                // Host candidates are kept across the restart; any re-gathering is
                // bounded like the first offer's, and the description is used as is.
                let _ = tokio::time::timeout(ICE_RESTART_GATHERING, gathered.notified()).await;
                pc.local_description().await.ok_or(())
            }
            Self::Shard(peer) => peer.restart_offer().await,
        }
    }
    async fn restart_answer(&self, answer: RTCSessionDescription, browser: bool) -> Result<(), ()> {
        match self {
            Self::WebRtc(pc) => pc.set_remote_description(answer).await.map_err(|_| ()),
            Self::Shard(peer) => peer.answer(answer, browser).await,
        }
    }
    async fn close(self) {
        match self {
            Self::WebRtc(pc) => {
                let _ = tokio::time::timeout(Duration::from_secs(2), pc.close()).await;
            }
            // Dropping the handle closes the connection on its shard.
            Self::Shard(peer) => drop(peer),
        }
    }
}
async fn log_selected_route(pc: &dyn PeerConnection, id: RequestId) -> bool {
    for sender in pc.get_senders().await {
        if let Ok(Some(dtls)) = sender.transport().await
            && let Ok(Some(pair)) = dtls.ice_transport().get_selected_candidate_pair().await
        {
            // Candidate types explain direct versus TURN routing without logging
            // addresses, SDP, ICE credentials or packet contents.
            tracing::info!(
                request_id = %id,
                local_candidate_type = %pair.local().typ,
                remote_candidate_type = %pair.remote().typ,
                "voice media route selected"
            );
            return true;
        }
    }
    false
}
async fn serve(
    mut socket: logging::Socket,
    pool: DbPool,
    id: RequestId,
    upgrade_token: String,
    shutdown: crate::shutdown::Shutdown,
) {
    // A restart waits (bounded) for every tracked connection to end.
    let _tracked = shutdown.track();
    let bot = socket.bot.clone();
    let Ok(Some(Ok(first))) = tokio::time::timeout(Duration::from_secs(5), socket.recv()).await
    else {
        socket.end("join_timeout");
        return;
    };
    let first = parse(first);
    if let Some(ClientEvent::Resume {
        token,
        guild_id,
        channel_id,
        resume_token,
        sequence,
    }) = first
    {
        resumption::attach(
            socket,
            &pool,
            crate::auth::socket_token(token, &upgrade_token),
            guild_id,
            channel_id,
            resume_token,
            sequence,
            shutdown.rejoining(),
        )
        .await;
        return;
    }
    let Some(ClientEvent::Join {
        token,
        guild_id,
        channel_id,
        attempt,
    }) = first
    else {
        fail(
            &mut socket,
            id,
            Failure::Invalid("Join voice with version 1 first"),
        )
        .await;
        return;
    };
    if shutdown.draining() {
        restarting_close(&mut socket, id, false).await;
        return;
    }
    let token = crate::auth::socket_token(token, &upgrade_token);
    // A 1:1 or group call room (the call ID as scope and room); not a test bot.
    let call_room = guild_id.as_uuid() == channel_id.as_uuid() && bot.is_none();
    let hold_pool = pool.clone();
    socket.stage = "authorize";
    let connection_access = match access::identify(&pool, &token, Some(guild_id)).await {
        Ok((identity, access)) => match &bot {
            Some(bot) => access::register_guarded(identity, Some(bot.authority.clone())),
            None => access,
        },
        Err(error) => {
            fail(&mut socket, id, error).await;
            return;
        }
    };
    let mut changed = connection_access.subscribe();
    let authorized = connection_access
        .authorize(&mut changed, || {
            let p = pool.clone();
            let t = token.clone();
            let bot = bot.clone();
            async move {
                crate::performance::blocking(move || {
                    bots::authorize(&p, &t, guild_id, channel_id, bot.as_ref())
                })
                .await
                .unwrap_or(Err(Failure::Unavailable))
            }
        })
        .await;
    let ((mut info, voice_revision), epoch) = match authorized {
        Ok(info) => info,
        Err(error) => {
            fail(&mut socket, id, error).await;
            return;
        }
    };
    // Rate-limit once per join, not once per optimistic authorization retry.
    let p = pool.clone();
    let account = info.account_id;
    match crate::performance::blocking(move || {
        crate::auth::store::rate_limit(
            &p,
            &format!("voice:{account}"),
            Some(&format!("voice:{account}")),
            true,
        )
    })
    .await
    .unwrap_or(Err(Failure::Unavailable))
    {
        Ok(()) => {}
        Err(error) => {
            fail(&mut socket, id, error).await;
            return;
        }
    }
    // Authorized: take a main voice slot counted against the account. In-process
    // test bots never went through an upgrade and hold no admission.
    if let Some(ticket) = &mut socket.permit
        && !ticket.promote(account)
    {
        fail(&mut socket, id, Failure::Limited).await;
        return;
    }
    let generation = Arc::new(AtomicU64::new(epoch));
    let ice_servers = match ice::servers(info.account_id) {
        Ok(servers) => servers,
        Err(_) => {
            fail(&mut socket, id, Failure::Unavailable).await;
            return;
        }
    };
    let room = room(guild_id, channel_id).await;
    let active = Arc::new(AtomicBool::new(true));
    let refusal = Arc::new(refusal::Refusal::default());
    let (out_tx, out_rx) = egress::channel(MediaKind::Microphone);
    let (video_tx, video_rx) = egress::channel(MediaKind::ScreenVideo);
    let (audio_tx, audio_rx) = egress::channel(MediaKind::SystemAudio);
    let (camera_tx, camera_rx) = egress::channel(MediaKind::Camera);
    let metrics: Arc<[AtomicU64; 5]> = Arc::new(std::array::from_fn(|_| AtomicU64::new(0)));
    let (keyframe_tx, mut keyframe_rx) = mpsc::channel(2);
    let source_id = uuid::Uuid::new_v4();
    let network = Arc::new(RwLock::new(Default::default()));
    info.screen_epoch = room
        .screen_epoch
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    let Some((source_epoch, privacy_epoch)) = red::next_epoch(&room).zip(red::next_epoch(&room))
    else {
        fail(&mut socket, id, Failure::Unavailable).await;
        return;
    };
    info.microphone_epoch = privacy_epoch;
    info.microphone_source_epoch = source_epoch;
    let (replaced_tx, mut replaced) = watch::channel(false);
    let (resume_handle, mut resumes) = resumption::channel(guild_id);
    let resume_token = resume_handle.secret.clone();
    let rejoin = attempt.is_some_and(|a| a.reconnect);
    let slot = match membership::admit_with(
        &room,
        Member {
            resumption: Some(resume_handle),
            request_id: id,
            call_id: attempt.map(|a| a.call_id),
            replaced: replaced_tx,
            network: network.clone(),
            info: info.clone(),
            source_id,
            screen_started: Instant::now(),
            microphone_started: Instant::now(),
            negotiated: false,
            packet_redundancy: false,
            expected_sender_generation: None,
            restricted_sender_generation: None,
            red: red::Barrier::default(),
            camera_started: Instant::now(),
            outgoing: [out_tx, video_tx, audio_tx, camera_tx],
            keyframes: keyframe_tx,
            last_keyframe: [None; 2],
            feedback_enabled: false,
            subscriptions_enabled: false,
            screen_layers: false,
            screen_profiles: false,
            screen_quality: Default::default(),
            screen_routes: Default::default(),
            views: [None; ROOM_CAPACITY * 2],
            generation: generation.clone(),
            access: connection_access.clone(),
            metrics: metrics.clone(),
            active: active.clone(),
        },
        rejoin,
        rejoin && shutdown.rejoining(),
    )
    .await
    {
        Ok(slot) => slot,
        Err(membership::Rejected::Replaced) => {
            replaced_close(&mut socket).await;
            return;
        }
        Err(membership::Rejected::Full) => {
            fail(&mut socket, id, Failure::Limited).await;
            return;
        }
        Err(membership::Rejected::StaleGrant) => {
            fail(&mut socket, id, Failure::Unavailable).await;
            return;
        }
    };
    let gathered = Arc::new(Notify::new());
    let browser_publisher = Arc::new(browser::Publisher::default());
    let (in_tx, mut in_rx) = mpsc::channel::<Ingress>(8);
    let (media_in_tx, mut media_in_rx) = mpsc::channel::<Ingress>(4096);
    socket.stage = "peer_build";
    let built = match shard::transport() {
        shard::Transport::WebRtc => {
            let (engine, registry) = media_setup();
            PeerConnectionBuilder::new()
                .with_configuration(ice::configuration(&ice_servers))
                .with_interceptor_registry(registry)
                .with_media_engine(engine)
                .with_handler(Arc::new(Handler {
                    request_id: id,
                    metrics: metrics.clone(),
                    gathered: gathered.clone(),
                    packets: in_tx,
                    media_packets: media_in_tx,
                    active: active.clone(),
                    refusal: refusal.clone(),
                    generation: generation.clone(),
                    track_seen: std::array::from_fn(|_| AtomicBool::new(false)),
                    screen_rate: Default::default(),
                    browser: browser_publisher.clone(),
                    slot,
                }))
                .with_udp_addrs(vec![local_bind().unwrap_or_else(|_| "127.0.0.1:0".into())])
                .build()
                .await
                .map(|pc| MediaPeer::WebRtc(Arc::new(pc)))
                .map_err(|_| ())
        }
        shard::Transport::Shard { .. } => shard::Peer::create(
            channel_id,
            shard::PeerContext {
                request_id: id,
                room: room.clone(),
                slot,
                source_id,
                access: connection_access.clone(),
                generation: generation.clone(),
                active: active.clone(),
                refusal: refusal.clone(),
                metrics: metrics.clone(),
            },
        )
        .await
        .map(MediaPeer::Shard),
    };
    let Ok(peer) = built else {
        active.store(false, Ordering::Release);
        release_member(&room, slot, source_id, false).await;
        if *replaced.borrow() {
            replaced_close(&mut socket).await;
        } else {
            fail(&mut socket, id, Failure::Unavailable).await;
        }
        return;
    };
    let stats_peer = peer.stats_source();
    let mut stats_task = diagnostics::Sampler(tokio::spawn(async move {
        loop {
            if let Some(report) = stats_peer.sample().await {
                *network.write().await = diagnostics::network(&report);
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }));
    socket.stage = "negotiate";
    let mut tracks = Vec::new();
    let mut screen_feedback = false;
    let mut remote_audio = false;
    let mut video_diagnostics = false;
    // Guild channels only: private calls and synthetic bots have no soundboard.
    let soundboard_offered = bot.is_none() && guild_id.as_uuid() != channel_id.as_uuid();
    let mut soundboard = false;
    let mut restart_notice = false;
    let mut ice_restart = false;
    let mut browser_session = false;
    let negotiation_started = Instant::now();
    let negotiated = async {
        tokio::time::timeout(Duration::from_secs(15), async {
            let local = match &peer {
                MediaPeer::WebRtc(pc) => {
                    socket.stage = "add_tracks";
                    for slot in 0..MediaKind::TRACK_COUNT {
                        let track = local_track(slot);
                        pc.add_track(track.clone() as Arc<dyn TrackLocal>)
                            .await
                            .map_err(|_| ())?;
                        tracks.push(track);
                    }
                    socket.stage = "create_offer";
                    let offer = pc.create_offer(None).await.map_err(|_| ())?;
                    socket.stage = "local_description";
                    pc.set_local_description(offer).await.map_err(|_| ())?;
                    socket.stage = "ice_gathering";
                    gathered.notified().await;
                    let local = pc.local_description().await.ok_or(())?;
                    browser_publisher.bind(pc, &local.sdp);
                    local
                }
                // Tracks, offer and the shard's host candidate in one step.
                MediaPeer::Shard(peer) => {
                    socket.stage = "create_offer";
                    peer.offer().await?
                }
            };
            let sdp = serde_json::to_string(&local).map_err(|_| ())?;
            socket.stage = "offer_send";
            send(
                &mut socket,
                ServerEvent::Offer {
                    remote_audio: true,
                    packet_redundancy: true,
                    sdp,
                    slot,
                    can_speak: info.can_speak,
                    screen_video: true,
                    camera_video: true,
                    screen_feedback: true,
                    screen_subscriptions: true,
                    screen_layers: true,
                    screen_profiles: true,
                    restart_notice: true,
                    ice_restart: true,
                    video_diagnostics: true,
                    soundboard: soundboard_offered,
                    ice_servers,
                    resume_token: Some(resume_token),
                },
            )
            .await?;
            tracing::info!(request_id = %id, elapsed_ms = negotiation_started.elapsed().as_millis(), "voice offer sent");
            socket.stage = "answer";
            let Some(Ok(answer)) = socket.recv().await else {
                return Err(());
            };
            tracing::info!(request_id = %id, elapsed_ms = negotiation_started.elapsed().as_millis(), "voice answer received");
            let Some(ClientEvent::Answer {
                browser_publisher: browser,
                sdp,
                screen_feedback: enabled,
                screen_subscriptions,
                screen_layers,
                remote_audio: audio_enabled,
                packet_redundancy,
                video_diagnostics: video_enabled,
                soundboard: soundboard_enabled,
                screen_profiles,
                restart_notice: notice_enabled,
                ice_restart: restart_enabled,
            }) = parse(answer)
            else {
                return Err(());
            };
            let answer: RTCSessionDescription = serde_json::from_str(&sdp).map_err(|_| ())?;
            // Browser publishers send plain Opus only; their RED (if any) does
            // not follow the authenticated sender-generation protocol.
            let packet_redundancy = packet_redundancy
                && !browser
                && thiscord_shared::rtp_red::negotiated(&answer.sdp);
            // Tracks open only after the remote description; classify first.
            browser_publisher.enabled.store(browser, Ordering::Release);
            screen_feedback = enabled;
            remote_audio = audio_enabled;
            video_diagnostics = video_enabled;
            soundboard = soundboard_offered && soundboard_enabled;
            restart_notice = notice_enabled;
            ice_restart = restart_enabled;
            browser_session = browser;
            if answer.sdp_type != RTCSdpType::Answer {
                return Err(());
            }
            socket.stage = "remote_description";
            match &peer {
                MediaPeer::WebRtc(pc) => pc.set_remote_description(answer).await.map_err(|_| ())?,
                MediaPeer::Shard(peer) => peer.answer(answer, browser).await?,
            }
            if let Some(member) = room
                .members
                .write()
                .await
                .get_mut(&slot)
                .filter(|m| m.source_id == source_id)
            {
                member.feedback_enabled = enabled;
                member.packet_redundancy = packet_redundancy;
                member.subscriptions_enabled = screen_subscriptions;
                // Browsers publish one encoding: never plan or wait for a low layer.
                member.screen_layers = screen_layers && screen_subscriptions && enabled && !browser;
                member.screen_profiles = screen_profiles && screen_subscriptions;
                member.negotiated = true;
                tracing::info!(request_id = %id, slot, packet_redundancy, browser_publisher = browser,
                    microphone_source_epoch = member.info.microphone_source_epoch,
                    "voice source negotiated");
                room.changed.send_replace(());
            }
            Ok(())
        })
        .await
    };
    let mut restarting = false;
    let negotiated = tokio::select! { biased;
        _ = async { let _ = replaced.wait_for(|value| *value).await; } => None,
        _ = shutdown.drained() => { restarting = true; None }
        result = negotiated => Some(result),
    };
    if matches!(negotiated, Some(Ok(Ok(())))) {
        socket.recoverable = true;
        socket.stage = "active";
        tracing::info!(request_id = %id, "voice signaling negotiated");
        // The shard transport relays and writes inside its own loop.
        let shard_peer = match &peer {
            MediaPeer::Shard(peer) => Some(peer),
            MediaPeer::WebRtc(_) => None,
        };
        if let Some(peer) = shard_peer {
            peer.activate();
        }
        let relay_room = room.clone();
        let relay_active = active.clone();
        let relay_generation = generation.clone();
        let relay_access = connection_access.clone();
        let relay_browser = browser_publisher.clone();
        let relay = shard_peer.is_none().then(|| tokio::spawn(async move {
            let mut performance_sample = 0_u64;
            while let Some(Ingress {
                epoch,
                kind,
                mut packet,
                arrived,
            }) = tokio::select! { biased; packet = in_rx.recv() => packet, packet = media_in_rx.recv() => packet }
            {
                if !relay_active.load(Ordering::Acquire) {
                    break;
                }
                let Some(_permit) =
                    relay_access.packet(epoch, relay_generation.load(Ordering::Acquire))
                else {
                    continue;
                };
                performance_sample = performance_sample.wrapping_add(1);
                let sampled = performance_sample.is_multiple_of(64);
                if sampled {
                    crate::performance::SFU_QUEUE.observe(arrived.elapsed());
                }
                // Packet-only parsing needs no room state; keep it outside the lock.
                // A browser-chosen SSRC can equal the native low-layer SSRC.
                let layer = usize::from(
                    !relay_browser.enabled()
                        && packet.header.ssrc == thiscord_shared::screen::LOW_LAYER_SSRC,
                );
                let layer_packet = thiscord_shared::screen::LayerPacket::parse(&packet.header.csrc);
                let lock_timing = sampled.then(|| crate::performance::SFU_LOCK.start());
                let members = relay_room.members.read().await;
                drop(lock_timing);
                let fanout_timing = sampled.then(|| crate::performance::SFU_FANOUT.start());
                let Some(source) = members.get(&slot) else {
                    break;
                };
                if source.source_id != source_id || !relay_active.load(Ordering::Acquire) {
                    break;
                }
                if !may_relay(source, kind, arrived) {
                    continue;
                }
                if kind == MediaKind::Microphone
                    && (!red::valid_ingress(&packet, source.packet_redundancy)
                        || !red::sender_generation(&packet, source))
                {
                    continue;
                }
                if kind == MediaKind::ScreenVideo
                    && ((layer == 1 && !source.screen_layers)
                        || (source.screen_layers
                            && layer_packet.is_none_or(|p| p.epoch != source.info.screen_epoch)))
                {
                    continue;
                }
                packet.header = rtp::header::Header {
                    version: 2,
                    payload_type: if kind == MediaKind::Microphone {
                        packet.header.payload_type
                    } else {
                        kind.payload_type()
                    },
                    ssrc: media_ssrc(kind.track_index(slot)),
                    marker: packet.header.marker,
                    csrc: if kind == MediaKind::Microphone {
                        vec![
                            source.info.microphone_source_epoch,
                            source.info.microphone_epoch,
                        ]
                    } else if kind == MediaKind::ScreenVideo && source.screen_layers {
                        layer_packet.unwrap().csrc()
                    } else {
                        vec![source.info.video_epoch(kind)]
                    },
                    sequence_number: packet.header.sequence_number,
                    timestamp: packet.header.timestamp,
                    ..Default::default()
                };
                let layered = kind == MediaKind::ScreenVideo && source.screen_layers;
                let plan = if layered {
                    viewing::layer_plan(&members, source)
                } else {
                    Default::default()
                };
                // Admission (authorization, filtering, permits, route and budget
                // state) happens under the lock; queue sends happen after it.
                let mut admitted = Vec::with_capacity(ROOM_CAPACITY);
                let mut recovery = Vec::new();
                for (&other, m) in members.iter() {
                    if other != slot {
                        let receiver_epoch = m.generation.load(Ordering::Acquire);
                        let screen = kind == MediaKind::ScreenVideo;
                        let single = (!screen).then(|| (packet.clone(), arrived));
                        let packets = if screen {
                            let mut routes = m.screen_routes.lock().unwrap();
                            if !viewing::receives(m, source, kind, arrived) {
                                routes[slot].clear();
                                continue;
                            }
                            let view = m.views[kind.view_index(slot)].unwrap();
                            let identity = (
                                source_id,
                                source.info.screen_epoch,
                                view.since,
                                epoch,
                                receiver_epoch,
                            );
                            let packets = if layered {
                                routes[slot].push_at(
                                    identity,
                                    plan.layer(view.subscription.bitrate),
                                    layer,
                                    packet.clone(),
                                    arrived,
                                )
                            } else {
                                routes[slot].push_legacy_at(identity, packet.clone(), arrived)
                            };
                            let queued_at = routes[slot].released_at.unwrap_or(arrived);
                            packets.into_iter().map(|p| (p, queued_at)).collect()
                        } else {
                            Vec::new()
                        };
                        let tx = &m.outgoing[kind as usize];
                        for (selected, queued_at) in packets.into_iter().chain(single) {
                            let result = tx.admit(
                                source,
                                m,
                                Delivery {
                                    epoch,
                                    receiver_epoch,
                                    source_access: relay_access.clone(),
                                    slot: kind.track_index(slot),
                                    source: source_id,
                                    source_active: relay_active.clone(),
                                    packet: selected,
                                    screen_layer: layered.then_some(layer),
                                    queued_at,
                                },
                            );
                            // Video congestion asks the publisher for a keyframe.
                            let congested = || {
                                kind.is_video().then(|| {
                                    (
                                        other,
                                        source.info.video_epoch(kind),
                                        m.active.clone(),
                                        m.metrics.clone(),
                                    )
                                })
                            };
                            match result {
                                Ok(Some(delivery)) => admitted.push((delivery, congested())),
                                Ok(None) => {}
                                Err(()) => recovery.extend(congested()),
                            }
                        }
                    }
                }
                drop(members);
                drop(fanout_timing);
                // No await until these enqueues finish: the source permit and the
                // per-delivery permits still hold off access-mutation drains.
                for (delivery, congested) in admitted {
                    if delivery.send().is_err() {
                        recovery.extend(congested);
                    }
                }
                for (_, _, _, metrics) in &recovery {
                    metrics[2].fetch_add(1, Ordering::Relaxed);
                }
                drop(_permit);
                for (viewer, epoch, viewer_active, _) in recovery {
                    request_keyframe(&relay_room, viewer, slot, kind, epoch, &viewer_active).await;
                }
            }
        }));
        let tracks = Arc::new(tracks);
        let mut writers = tokio::task::JoinSet::new();
        for (kind, rx) in [
            (MediaKind::Microphone, out_rx),
            (MediaKind::ScreenVideo, video_rx),
            (MediaKind::SystemAudio, audio_rx),
            (MediaKind::Camera, camera_rx),
        ]
        .into_iter()
        .filter(|_| shard_peer.is_none())
        {
            let writer = egress::Writer {
                access: connection_access.clone(),
                room: room.clone(),
                receiver_slot: slot,
                active: active.clone(),
                generation: generation.clone(),
                metrics: metrics.clone(),
            };
            let tracks = tracks.clone();
            writers.spawn(writer.run(kind, rx, move |slot, packet| {
                let track = tracks[slot].clone();
                async move { track.write_rtp(packet).await.map_err(|_| ()) }
            }));
        }
        {
            let mut members = room.members.write().await;
            red::challenge_new_publisher(&mut members, slot);
        }
        let mut challenge_tick = tokio::time::interval(Duration::from_millis(250));
        challenge_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut room_changed = room.changed.subscribe();
        let mut sound_plays = room.soundboard.subscribe();
        let mut last_sound: Option<Instant> = None;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let access = VoiceAccess {
            bot,
            access: connection_access.clone(),
            pool,
            token,
            guild: guild_id,
            channel: channel_id,
            voice_revision,
            generation,
            active: active.clone(),
            refusal: refusal.clone(),
        };
        let (_audio_registration, mut audio_requests) = if remote_audio {
            let (guard, receiver) =
                crate::admin::audio::register(id, access.bot.is_some(), video_diagnostics);
            (Some(guard), receiver)
        } else {
            (None, mpsc::channel(1).1)
        };
        let mut audio_call: Option<crate::admin::audio::Call> = None;
        let mut budget = 0;
        let mut audio_reply_budget = 0;
        let mut route_logged = false;
        let mut diagnostic_tick = 0;
        // Join authorized against the database just before negotiation.
        let mut authorized_at = Instant::now();
        let mut profiles = profile_hints().subscribe();
        // Jittered backoff for rechecks during transient database trouble.
        let mut trouble = crate::retry::Backoff::default();
        let mut recheck_after = None::<Instant>;
        let profile_account = info.account_id;
        // An offered ICE restart awaiting its answer, and the last one offered.
        let mut ice_pending = None::<Instant>;
        let mut ice_offered = None::<Instant>;
        loop {
            tokio::select! {biased;
                           _ = async { let _ = replaced.wait_for(|value| *value).await; } => break,
                           // Planned restart: the tail sends the notice and closes with 1012.
                           _ = shutdown.drained() => { restarting = true; break; },
                           Some(mut resume) = resumes.recv() => {
                               if socket.recovery_expired() {
                                   let _ = send(&mut resume.socket, ServerEvent::ResumeUnavailable {}).await;
                                   break;
                               }
                               if !resumption::current(&room, slot, source_id, resume.sequence).await { continue; }
                               if let Err(error) = access.refresh(&room, slot, &mut changed).await {
                                   let request_id = resume.socket.id;
                                   access.failed(&mut resume.socket, request_id, error).await;
                                   break;
                               }
                               authorized_at = Instant::now();
                               if socket.recovery_expired() {
                                   let _ = send(&mut resume.socket, ServerEvent::ResumeUnavailable {}).await;
                                   break;
                               }
                               let challenge = {
                                   let mut members = room.members.write().await;
                                   members.get_mut(&slot)
                                       .filter(|member| member.source_id == source_id && member.active.load(Ordering::Acquire))
                                       .and_then(|member| member.red.resume(socket.detached_at(), Instant::now()))
                               };
                               socket.end("signaling_reattached");
                               tracing::info!(request_id = %resume.socket.id, media_request_id = %id, sequence = resume.sequence, "voice signaling reattached");
                               // The same media connection continues: keep its main slot.
                               resume.socket.permit = socket.permit.take();
                               socket = resume.socket;
                               socket.stage = "active";
                               socket.recoverable = true;
                               budget = 0;
                               audio_reply_budget = 0;
                               if let Some(call) = audio_call.take() { call.reject(Failure::Unavailable); }
                               if send(&mut socket, ServerEvent::Resumed {}).await.is_err() { break; }
                               if let Some(challenge) = challenge
                                   && send(&mut socket, ServerEvent::MicrophoneRefreshRequired { challenge }).await.is_err() { break; }
                           },
                           hint = profiles.recv() => {
                               use tokio::sync::broadcast::error::RecvError;
                               // Missed hints are covered by rechecking now as well.
                               if matches!(hint, Ok(account) if account == profile_account) || matches!(hint, Err(RecvError::Lagged(_))) {
                                   match access.refresh(&room,slot,&mut changed).await {
                                       Ok(_) => authorized_at = Instant::now(),
                                       Err(error) if error.transient() && authorized_at.elapsed() < VOICE_TRANSIENT_GRACE => {}
                                       Err(error) => { access.failed(&mut socket,id,error).await; break; }
                                   }
                               }
                           },
                           result=changed.changed()=>{
                               if result.is_err(){socket.end("access_watcher_closed");break;}
                               match access.refresh(&room,slot,&mut changed).await {
                                   Ok(_) => { authorized_at = Instant::now(); trouble.clear(); recheck_after = None; }
                                   // Media for the old epoch is already refused; the tick retries
                                   // after the backoff.
                                   Err(error) if error.transient() && authorized_at.elapsed() < VOICE_TRANSIENT_GRACE => {
                                       recheck_after = trouble.failed().map(|delay| Instant::now() + delay);
                                   }
                                   Err(error) => { access.failed(&mut socket,id,error).await; break; }
                               }
                           },
                           Some((kind, epoch, layer))=keyframe_rx.recv()=>{
                               // Revalidate the publisher and generation after queued feedback.
                               let allowed = connection_access.packet(access.generation.load(Ordering::Acquire), access.generation.load(Ordering::Acquire)).is_some()
                                   && room.members.read().await.get(&slot).is_some_and(|m| m.source_id == source_id && m.feedback_enabled && m.active.load(Ordering::Acquire) && m.info.video_active(kind) && m.info.video_epoch(kind) == epoch);
                               if allowed && browser_publisher.enabled() {
                                   // Browsers answer RTCP PLI on their media SSRC with an IDR.
                                   match &peer {
                                       MediaPeer::WebRtc(_) => { browser_publisher.keyframe(kind, slot).await; }
                                       MediaPeer::Shard(peer) => peer.keyframe(kind),
                                   }
                               } else if allowed && send(&mut socket, ServerEvent::ScreenKeyframe { kind, epoch, layer }).await.is_err() { break; }
                           },
                           Some(call)=audio_requests.recv()=>{
                               if socket.detached() { call.reject(Failure::Unavailable); continue; }
                               if audio_call.as_ref().is_some_and(|c| !c.expired()) { call.reject(Failure::Limited); continue; }
                               if call.expired() { continue; }
                               let Some(_admin_delivery) = call.authorized.clone().deliver() else { call.reject(Failure::Forbidden); continue; };
                               let epoch = access.generation.load(Ordering::Acquire);
                               let Some(_target_delivery) = connection_access.packet(epoch, epoch) else { call.reject(Failure::Forbidden); continue; };
                               if !active.load(Ordering::Acquire) { call.reject(Failure::Conflict); continue; }
                               if send(&mut socket, ServerEvent::AudioCommand { request_id: call.id, command: call.command.clone() }).await.is_err() { break; }
                               tracing::info!(request_id = %call.id, connection_id = %id, "admin audio command dispatched");
                               audio_call = Some(call);
                           },
                           message=socket.recv()=>{
                               let Some(Ok(message))=message else{break;};
                               let event = parse(message);
                               if let Some(ClientEvent::AudioReply { request_id, chunk, done }) = event {
                                   audio_reply_budget += 1;
                                   if audio_reply_budget > 20 { socket.end("audio_reply_rate_limit"); break; }
                                   if let Some(mut call) = audio_call.take() {
                                       if call.id != request_id { audio_call = Some(call); continue; }
                                       if call.expired() { continue; }
                                       if let Err(error) = call.chunk(&chunk) { call.reject(error); }
                                       else if done { call.finish(); }
                                       else { audio_call = Some(call); }
                                   }
                                   continue;
                               }
                               budget += 1;
                               // 14 video subscriptions can each request recovery twice/second,
                               // alongside state, subscription, keepalive and publication changes.
                               if budget > 64 { socket.end("signaling_rate_limit"); break; }
                               if let Some(ClientEvent::Soundboard { sound_id }) = event {
                                   if !soundboard { socket.end("soundboard_not_negotiated"); break; }
                                   if last_sound.is_some_and(|at| at.elapsed() < SOUNDBOARD_INTERVAL) { continue; }
                                   last_sound = Some(Instant::now());
                                   let epoch = access.generation.load(Ordering::Acquire);
                                   let (account_id, huddle) = match room.members.read().await.get(&slot) {
                                       Some(m) if m.source_id == source_id && m.active.load(Ordering::Acquire)
                                           && m.info.can_speak && !m.info.server_muted && !m.info.is_deafened() => (m.info.account_id, m.info.split.then_some(m.info.huddle)),
                                       _ => continue,
                                   };
                                   let (pool, token) = (access.pool.clone(), access.token.clone());
                                   let authorized = crate::performance::blocking(move || {
                                       crate::soundboard::authorize_play(&pool, &token, guild_id, channel_id, sound_id)
                                   }).await.unwrap_or(Err(Failure::Unavailable));
                                   // Revocation during the check closes this epoch; the access
                                   // watcher then ends the connection on its own schedule.
                                   // Hold the access permit through the broadcast so a revocation
                                   // cannot commit between this check and delivery to the room.
                                   if authorized.is_ok() && active.load(Ordering::Acquire)
                                       && let Some(_permit) = connection_access.packet(epoch, access.generation.load(Ordering::Acquire)) {
                                       tracing::info!(request_id = %id, "soundboard sound played");
                                       let _ = room.soundboard.send(SoundPlay { sound_id, account_id, huddle });
                                   }
                                   continue;
                               }
                               if let Some(ClientEvent::IceRestart {}) = event {
                                   if !ice_restart { socket.end("ice_restart_not_negotiated"); break; }
                                   // One restart at a time; bursts of requests coalesce.
                                   if ice_pending.is_some() || ice_offered.is_some_and(|at| at.elapsed() < ICE_RESTART_INTERVAL) { continue; }
                                   // Fresh relay credentials: a restart also refreshes them.
                                   let Ok(ice_servers) = ice::servers(profile_account) else { socket.end("ice_configuration_failed"); break; };
                                   let Ok(sdp) = peer.restart_offer(&gathered).await.and_then(|local| serde_json::to_string(&local).map_err(|_| ())) else {
                                       socket.end("ice_restart_failed"); break;
                                   };
                                   ice_offered = Some(Instant::now());
                                   ice_pending = ice_offered;
                                   tracing::info!(request_id = %id, "voice ICE restart offered");
                                   if send(&mut socket, ServerEvent::IceRestart { sdp, ice_servers }).await.is_err() { break; }
                                   continue;
                               }
                               if let Some(ClientEvent::IceRestartAnswer { sdp }) = event {
                                   if ice_pending.take().is_none() { socket.end("unexpected_ice_restart_answer"); break; }
                                   let answer = serde_json::from_str::<RTCSessionDescription>(&sdp).ok().filter(|answer| answer.sdp_type == RTCSdpType::Answer);
                                   let Some(answer) = answer else { socket.end("invalid_ice_restart_answer"); break; };
                                   if peer.restart_answer(answer, browser_session).await.is_err() { socket.end("ice_restart_failed"); break; }
                                   tracing::info!(request_id = %id, elapsed_ms = ice_offered.map_or(0, |at| at.elapsed().as_millis()), "voice ICE restart answered");
                                   // Log the new route once it is selected.
                                   route_logged = false;
                                   continue;
                               }
                               if let Err(reason)=handle_signal(&mut socket, &room, slot, event, &active).await { socket.end(reason); break; }
                           },
                           play = sound_plays.recv(), if soundboard => {
                               let SoundPlay { sound_id, account_id, huddle } = match play {
                                   Ok(play) => play,
                                   Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                                   Err(tokio::sync::broadcast::error::RecvError::Closed) => { socket.end("soundboard_closed"); break; }
                               };
                               if socket.detached() { continue; }
                               let epoch = access.generation.load(Ordering::Acquire);
                               let Some(_delivery) = connection_access.packet(epoch, epoch) else { continue; };
                               let listening = room.members.read().await.get(&slot).is_some_and(|m| m.source_id == source_id
                                   && m.active.load(Ordering::Acquire) && !m.info.is_deafened()
                                   && m.info.hears_from(huddle));
                               if listening && send(&mut socket, ServerEvent::Soundboard { sound_id, account_id }).await.is_err() { break; }
                           },
                           _=tick.tick()=>{
                               if audio_call.as_ref().is_some_and(|c| c.expired()) { audio_call = None; }
                               diagnostic_tick += 1;
                               viewing::prune_routes(&room, slot).await;
                               if screen_feedback && diagnostic_tick % 5 == 0 {
                                   let counters = ["sfu_video_ingress_packets", "sfu_video_ingress_dropped", "sfu_video_egress_dropped", "sfu_video_sent_packets", "sfu_video_send_timeouts"].into_iter().enumerate().map(|(i,n)| (n.to_owned(), metrics[i].load(Ordering::Relaxed))).collect();
                                   if send(&mut socket, ServerEvent::MediaDiagnostics { counters }).await.is_err() { break; }
                               }
                               budget=0;
                               audio_reply_budget=0;
                               if socket.recovery_expired(){socket.end("signaling_recovery_expired");break;}
                               // An unanswered restart leaves the session without a usable
                               // path; end it so the client reconnects in full.
                               if ice_pending.is_some_and(|at| at.elapsed() > ICE_RESTART_ANSWER) { socket.end("ice_restart_timeout"); break; }
                               if socket.silent_for()>Duration::from_secs(20){socket.detach();}
                               if !active.load(Ordering::Acquire){socket.end("media_inactive");break;}
                               // Reuse the current epoch's database result between rechecks.
                               // Database trouble backs rechecks off; an epoch closed meanwhile
                               // keeps media paused until a recheck succeeds.
                               let backing_off = recheck_after.is_some_and(|at| Instant::now() < at);
                               let reused = if authorized_at.elapsed() < VOICE_AUTHORIZATION_RECHECK || backing_off { access.current_roster(&room).await } else { None };
                               let members=match reused {
                                   Some(members)=>members,
                                   None if backing_off => continue,
                                   None=>match access.refresh(&room,slot,&mut changed).await {
                                       Ok(members)=>{authorized_at = Instant::now(); trouble.clear(); recheck_after = None; members},
                                       Err(error) if error.transient() && authorized_at.elapsed() < VOICE_TRANSIENT_GRACE => {
                                           recheck_after = trouble.failed().map(|delay| Instant::now() + delay);
                                           // Keep the fenced roster while the database recovers.
                                           match access.current_roster(&room).await { Some(members) => members, None => continue }
                                       }
                                       Err(error)=>{access.failed(&mut socket,id,error).await;break;}
                                   }
                               };
                               for kind in [MediaKind::ScreenVideo, MediaKind::Camera] {
                                   if let Some((epoch, bitrate)) = viewing::target(&room, slot, kind).await
                                       && send(&mut socket, ServerEvent::ScreenTarget { kind, epoch, bitrate, layers: viewing::layer_target(&room, slot, kind).await, profile: viewing::profile_target(&room, slot, kind).await }).await.is_err() { active.store(false, Ordering::Release); break; }
                               }
                               if !route_logged { route_logged=peer.log_selected_route(id).await; }
                           if send(&mut socket,ServerEvent::Participants{members}).await.is_err(){break;}
                           },
                           _=challenge_tick.tick()=>{
                               // Detached sends are intentionally discarded. Do not spend
                               // proof attempts or expire Ready while no signaling exists.
                               if socket.detached() { continue; }
                               let (expired, challenge) = {
                                   let mut members = room.members.write().await;
                                   if let Some(member) = members.get_mut(&slot).filter(|member| member.source_id == source_id && member.active.load(Ordering::Acquire)) {
                                       let now = Instant::now();
                                       let expired = red::expire(&room, member, now);
                                       (expired, if expired { None } else { red::request(member, now) })
                                   } else { (false, None) }
                               };
                               if expired {
                                   socket.end("microphone_refresh_timeout");
                                   let _ = send(&mut socket, ServerEvent::Error { error: thiscord_shared::ApiError {
                                       code: thiscord_shared::ErrorCode::ServiceUnavailable,
                                       message: "Microphone privacy refresh timed out. Rejoin voice to retry.".into(),
                                       request_id: id, fields: vec![],
            reauthenticate: false,
                                   }}).await;
                                   break;
                               }
                               if let Some(challenge) = challenge
                                   && send(&mut socket, ServerEvent::MicrophoneRefreshRequired { challenge }).await.is_err() { break; }
                           },
                           result=room_changed.changed()=>{
                               if result.is_err(){socket.end("room_watcher_closed");break;}
                               // Roster/privacy changes do not alter authorization. Reuse only
                               // the current access epoch; mutations close it before DB commit.
                               // The independent watcher and periodic DB check remain authoritative.
                               let members = match access.current_roster(&room).await {
                                   Some(members) => members,
                                   None => match access.refresh(&room,slot,&mut changed).await {
                                       Ok(members)=>{authorized_at = Instant::now(); members},
                                       Err(error) if error.transient() && authorized_at.elapsed() < VOICE_TRANSIENT_GRACE => continue,
                                       Err(error)=>{access.failed(&mut socket,id,error).await;break;}
                                   }
                               };
                               if send(&mut socket,ServerEvent::Participants{members}).await.is_err(){break;}
                           }
                       }
        }
        if let Some(reason) = refusal.reason() {
            // Whichever check noticed the cleared `active` first ended the loop;
            // name the actual cause. A final error also stops the client from
            // resuming a session that no longer exists.
            socket.replace_end("media_refused");
            tracing::warn!(request_id = %id, reason = reason.code(), "voice media refused");
            if !*replaced.borrow() && !restarting {
                refused_close(&mut socket, id, reason).await;
            }
        }
        active.store(false, Ordering::Release);
        if let Some(relay) = &relay {
            relay.abort();
        }
        writers.abort_all();
        if let Some(relay) = relay {
            let _ = relay.await;
        }
        while writers.join_next().await.is_some() {}
    } else if !*replaced.borrow() && !restarting {
        socket.end(if matches!(negotiated, Some(Err(_))) {
            "negotiation_timeout"
        } else {
            "negotiation_failed"
        });
    }
    if *replaced.borrow() {
        replaced_close(&mut socket).await;
    } else if restarting {
        // Tell the client before releasing media, so it starts rejoining at once.
        let notice = restart_notice && !socket.detached();
        if notice {
            shutdown.notified();
        }
        restarting_close(&mut socket, id, notice).await;
        // A call's lease lapses 60 s after signaling stops renewing it; hold it
        // through the restart so members can rejoin the same call.
        if call_room {
            let account = info.account_id;
            let held = tokio::time::timeout(
                Duration::from_secs(1),
                crate::performance::blocking(move || {
                    crate::friends::store::hold_for_restart(&hold_pool, account, channel_id)
                }),
            )
            .await;
            if !matches!(held, Ok(Ok(Ok(())))) {
                tracing::warn!(request_id = %id, "call lease not held for restart");
            }
        }
    }
    active.store(false, Ordering::Release);
    // A restart's departures are not announced: everyone rejoins shortly.
    release_member(&room, slot, source_id, shutdown.draining()).await;
    tracing::info!(request_id = %id, "voice membership released");
    stats_task.0.abort();
    let _ = (&mut stats_task.0).await;
    peer.close().await;
    if !*replaced.borrow() && !restarting {
        let _ =
            tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
    }
}

async fn release_member(room: &Room, slot: usize, source_id: uuid::Uuid, quiet: bool) {
    moderation::remove(source_id);
    let mut members = room.members.write().await;
    if members
        .get(&slot)
        .is_some_and(|member| member.source_id == source_id)
        && let Some(member) = members.remove(&slot)
    {
        room.changed.send_replace(());
        if !quiet {
            voice_notification(
                room,
                &members,
                &member.info,
                thiscord_shared::notifications::Kind::VoiceLeave,
            );
        }
    }
}

fn voice_notification(
    room: &Room,
    members: &HashMap<usize, Member>,
    actor: &Participant,
    kind: thiscord_shared::notifications::Kind,
) {
    let Some((guild_id, channel_id)) = room.notification_target else {
        return;
    };
    // Private rooms use the call namespace. Resolve their conversation during delivery.
    let target = thiscord_shared::notifications::Target::Channel {
        guild_id,
        channel_id,
    };
    let verb = if kind == thiscord_shared::notifications::Kind::VoiceJoin {
        "joined voice"
    } else {
        "left voice"
    };
    let mut event = crate::notifications::Candidate::new(
        target,
        kind,
        format!("{} {verb}", actor.display_name()),
        Some(actor.account_id),
    );
    event.recipients = Some(
        members
            .values()
            .filter(|m| m.active.load(Ordering::Acquire))
            .map(|m| m.info.account_id)
            .collect(),
    );
    crate::notifications::publish(event);
}

/// Ends a connection for a planned restart, closing with `RESTART_CLOSE_CODE`.
/// A session that negotiated `restart_notice` hears `Restarting` first; a join
/// that has not negotiated gets a retryable service error, which older clients
/// retry as well.
async fn restarting_close(socket: &mut logging::Socket, id: RequestId, notice: bool) {
    socket.end("server_restart");
    let event = if notice {
        ServerEvent::Restarting {
            retry_after_ms: crate::shutdown::Shutdown::retry_after_ms(),
        }
    } else {
        ServerEvent::Error {
            error: thiscord_shared::ApiError {
                code: thiscord_shared::ErrorCode::ServiceUnavailable,
                message: "Thiscord is restarting. Reconnecting shortly.".into(),
                request_id: id,
                fields: vec![],
                reauthenticate: false,
            },
        }
    };
    let _ = send(socket, event).await;
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code: RESTART_CLOSE_CODE,
            reason: "Server restarting".into(),
        }))),
    )
    .await;
}

/// The error names the cause; the policy close keeps clients from treating the
/// end of signaling as a drop to resume.
async fn refused_close(socket: &mut logging::Socket, id: RequestId, reason: refusal::Reason) {
    let _ = send(
        socket,
        ServerEvent::Error {
            error: reason.error(id),
        },
    )
    .await;
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code: axum::extract::ws::close_code::POLICY,
            reason: "Voice media refused".into(),
        }))),
    )
    .await;
}
async fn replaced_close(socket: &mut logging::Socket) {
    socket.end("replaced");
    let _ = send(socket, ServerEvent::Replaced {}).await;
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code: REPLACED_CLOSE_CODE,
            reason: "Voice connection replaced".into(),
        }))),
    )
    .await;
}

/// Both endpoints participate in the drain. Epochs belong to each connection,
/// so an unrelated change to one endpoint must not require the other to refresh.
fn delivery_permits(
    source: &Arc<access::Access>,
    source_epoch: u64,
    receiver: &Arc<access::Access>,
    receiver_epoch: u64,
    receiver_authorized: u64,
) -> Option<(access::Packet, access::Packet)> {
    let source = source.packet(source_epoch, source_epoch)?;
    let receiver = receiver.packet(receiver_epoch, receiver_authorized)?;
    Some((source, receiver))
}

/// Poll the bounded transport send only while authorization is current. No lock
/// or mutation permit survives Pending; queue capacity wakes us to revalidate.
/// write_rtp enqueues atomically on its final poll (pinned webrtc 0.21).
async fn authorized_write<F, T, P>(
    room: &Room,
    permit: impl Fn() -> Option<P>,
    allowed: impl Fn(&HashMap<usize, Member>) -> bool,
    send: F,
) -> Result<T, ()>
where
    F: std::future::Future<Output = T>,
{
    use std::{future::Future, task::Poll};
    let mut send = std::pin::pin!(send);
    // A queued read only when the lock is contended: an uncontended packet takes
    // it synchronously without allocating a waiter. `try_read` fails while a
    // writer is queued, so writers keep their priority.
    let mut lock = None;
    std::future::poll_fn(|cx| {
        let members = match room.members.try_read() {
            Ok(members) => {
                lock = None;
                members
            }
            Err(_) => {
                let read = lock.get_or_insert_with(|| Box::pin(room.members.read()));
                match read.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(members) => {
                        lock = None;
                        members
                    }
                }
            }
        };
        let Some(_permit) = permit() else {
            return Poll::Ready(Err(()));
        };
        if !allowed(&members) {
            return Poll::Ready(Err(()));
        }
        send.as_mut().poll(cx).map(Ok)
    })
    .await
}

#[cfg(test)]
mod send_tests {
    use super::*;

    #[tokio::test]
    async fn roster_only_refresh_requires_current_authorization_without_database_checkout() {
        let room = Room::default();
        let identity = access::Identity {
            account: thiscord_shared::AccountId::from_uuid(uuid::Uuid::new_v4()),
            session: thiscord_shared::SessionId::from_uuid(uuid::Uuid::new_v4()),
            guild: None,
        };
        let connection_access = access::register(identity);
        // No connections or valid database URL: roster-only work must never
        // acquire a connection. Authorization refresh retains its separate path.
        let pool = diesel::r2d2::Pool::builder()
            .max_size(1)
            .min_idle(Some(0))
            .build_unchecked(
                diesel::r2d2::ConnectionManager::<diesel::PgConnection>::new("unused"),
            );
        let access = VoiceAccess {
            bot: None,
            access: connection_access.clone(),
            pool,
            token: String::new(),
            guild: GuildId::from_uuid(uuid::Uuid::new_v4()),
            channel: ChannelId::from_uuid(uuid::Uuid::new_v4()),
            voice_revision: 0,
            generation: Arc::new(AtomicU64::new(0)),
            active: Arc::new(AtomicBool::new(true)),
            refusal: Default::default(),
        };
        assert_eq!(access.current_roster(&room).await, Some(vec![]));
        assert_eq!(access.pool.state().connections, 0);
        let mutation = access::pause(access::Scope::Session(identity.session));
        assert!(access.current_roster(&room).await.is_none());
        drop(mutation);
        assert!(
            access.current_roster(&room).await.is_none(),
            "completed mutation still requires DB authorization"
        );
        access
            .generation
            .store(connection_access.snapshot().unwrap(), Ordering::Release);
        assert!(access.current_roster(&room).await.is_some());
        access.active.store(false, Ordering::Release);
        assert!(access.current_roster(&room).await.is_none());
    }

    #[test]
    fn queued_media_requires_current_epochs_for_both_endpoints() {
        let identity = || access::Identity {
            account: thiscord_shared::AccountId::from_uuid(uuid::Uuid::new_v4()),
            session: thiscord_shared::SessionId::from_uuid(uuid::Uuid::new_v4()),
            guild: None,
        };
        let publisher = identity();
        let listener = identity();
        let source = access::register(publisher);
        let receiver = access::register(listener);
        assert!(delivery_permits(&source, 0, &receiver, 0, 0).is_some());
        let mutation = access::pause(access::Scope::Session(publisher.session));
        assert!(delivery_permits(&source, 0, &receiver, 0, 0).is_none());
        drop(mutation);
        let source_epoch = source.snapshot().unwrap();
        assert_ne!(source_epoch, 0);
        assert!(
            delivery_permits(&source, 0, &receiver, 0, 0).is_none(),
            "old publisher queue survived"
        );
        assert!(
            delivery_permits(&source, source_epoch, &receiver, 0, 0).is_some(),
            "independent epochs prevented forwarding"
        );
        let mutation = access::pause(access::Scope::Session(listener.session));
        assert!(delivery_permits(&source, source_epoch, &receiver, 0, 0).is_none());
        drop(mutation);
        let receiver_epoch = receiver.snapshot().unwrap();
        assert!(
            delivery_permits(&source, source_epoch, &receiver, 0, receiver_epoch).is_none(),
            "old receiver queue survived reauthorization"
        );
        assert!(
            delivery_permits(&source, source_epoch, &receiver, receiver_epoch, 0).is_none(),
            "stale receiver authorization admitted new packet"
        );
        assert!(
            delivery_permits(
                &source,
                source_epoch,
                &receiver,
                receiver_epoch,
                receiver_epoch
            )
            .is_some()
        );
    }

    #[tokio::test]
    async fn keyframe_feedback_checks_membership_epoch_deafen_speak_and_coalescing() {
        let room = Room::default();
        let connection_access = access::Access::new();
        let epoch = connection_access.snapshot().unwrap();
        let mut receivers = Vec::new();
        for slot in 0..2 {
            let (keyframes, rx) = mpsc::channel(1);
            receivers.push(rx);
            room.members.write().await.insert(
                slot,
                Member {
                    resumption: None,
                    request_id: RequestId::from_uuid(uuid::Uuid::new_v4()),
                    call_id: None,
                    replaced: watch::channel(false).0,
                    network: Arc::new(RwLock::new(Default::default())),
                    info: Participant {
                        server_muted: false,
                        server_deafened: false,
                        publication_revision: 0,
                        test_bot: false,
                        account_id: uuid::Uuid::new_v4().to_string().parse().unwrap(),
                        username: "test".into(),
                        display_name: String::new(),
                        avatar_id: None,
                        slot,
                        muted: false,
                        deafened: false,
                        can_speak: true,
                        sharing_screen: slot == 1,
                        sharing_audio: false,
                        screen_epoch: 7,
                        microphone_epoch: 7,
                        microphone_source_epoch: 7,
                        camera_active: false,
                        camera_epoch: 0,
                        screen_viewers: vec![],
                        camera_viewers: vec![],
                        huddle: 0,
                        split: false,
                        split_by: None,
                    },
                    source_id: uuid::Uuid::new_v4(),
                    screen_started: Instant::now(),
                    microphone_started: Instant::now(),
                    negotiated: true,
                    packet_redundancy: false,
                    expected_sender_generation: None,
                    restricted_sender_generation: None,
                    red: red::Barrier::default(),
                    camera_started: Instant::now(),
                    outgoing: [
                        egress::channel(MediaKind::Microphone).0,
                        egress::channel(MediaKind::ScreenVideo).0,
                        egress::channel(MediaKind::SystemAudio).0,
                        egress::channel(MediaKind::Camera).0,
                    ],
                    keyframes,
                    last_keyframe: [None; 2],
                    feedback_enabled: true,
                    subscriptions_enabled: true,
                    screen_layers: false,
                    screen_profiles: false,
                    screen_quality: Default::default(),
                    screen_routes: Default::default(),
                    views: [None; ROOM_CAPACITY * 2],
                    generation: Arc::new(AtomicU64::new(epoch)),
                    access: connection_access.clone(),
                    active: Arc::new(AtomicBool::new(true)),
                    metrics: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
                },
            );
        }
        let owner = room.members.read().await[&1].info.account_id;
        assert!(
            viewing::update(
                &room,
                0,
                vec![thiscord_shared::screen::Subscription {
                    kind: thiscord_shared::voice::MediaKind::ScreenVideo,
                    slot: 1,
                    owner,
                    epoch: 7,
                    bitrate: 2_500_000,
                    h264_high: false,
                }],
                &AtomicBool::new(true)
            )
            .await
        );
        for (viewer, publisher, stream_epoch) in [(7, 1, 7), (0, 7, 7), (1, 1, 7), (0, 1, 6)] {
            request_keyframe(
                &room,
                viewer,
                publisher,
                MediaKind::ScreenVideo,
                stream_epoch,
                &AtomicBool::new(true),
            )
            .await;
            assert!(receivers[1].try_recv().is_err());
        }
        room.members
            .write()
            .await
            .get_mut(&0)
            .unwrap()
            .info
            .deafened = true;
        request_keyframe(
            &room,
            0,
            1,
            MediaKind::ScreenVideo,
            7,
            &AtomicBool::new(true),
        )
        .await;
        assert!(receivers[1].try_recv().is_err());
        room.members
            .write()
            .await
            .get_mut(&0)
            .unwrap()
            .info
            .deafened = false;
        request_keyframe(
            &room,
            0,
            1,
            MediaKind::ScreenVideo,
            7,
            &AtomicBool::new(true),
        )
        .await;
        assert_eq!(
            receivers[1].try_recv().unwrap(),
            (MediaKind::ScreenVideo, 7, None)
        );
        request_keyframe(
            &room,
            0,
            1,
            MediaKind::ScreenVideo,
            7,
            &AtomicBool::new(true),
        )
        .await;
        assert!(receivers[1].try_recv().is_err());
        {
            let mut members = room.members.write().await;
            let publisher = members.get_mut(&1).unwrap();
            publisher.last_keyframe = [None; 2];
            publisher.info.can_speak = false;
        }
        request_keyframe(
            &room,
            0,
            1,
            MediaKind::ScreenVideo,
            7,
            &AtomicBool::new(true),
        )
        .await;
        assert!(receivers[1].try_recv().is_err());
    }
    #[tokio::test]
    async fn blocked_transport_releases_room_and_revalidates_before_enqueue() {
        let room = Arc::new(Room::default());
        let allowed = Arc::new(AtomicBool::new(true));
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(1).await.unwrap();
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let connection_access = access::Access::new();
        let epoch = connection_access.snapshot().unwrap();
        let task_room = room.clone();
        let task_allowed = allowed.clone();
        let writer = tokio::spawn(async move {
            authorized_write(
                &task_room,
                || connection_access.packet(epoch, epoch),
                |_| task_allowed.load(Ordering::Acquire),
                async {
                    entered.send(()).unwrap();
                    tx.send(2).await
                },
            )
            .await
        });
        waiting.await.unwrap();
        // A waiting room writer and subsequent readers must not wait for the
        // congested transport. Change state before releasing queue capacity.
        let members = tokio::time::timeout(Duration::from_millis(100), room.members.write())
            .await
            .expect("transport held room lock");
        allowed.store(false, Ordering::Release);
        drop(members);
        drop(
            tokio::time::timeout(Duration::from_millis(100), room.members.read())
                .await
                .unwrap(),
        );
        assert_eq!(rx.recv().await, Some(1));
        assert!(writer.await.unwrap().is_err());
        assert_eq!(rx.recv().await, None, "revoked packet was enqueued");
    }
}
