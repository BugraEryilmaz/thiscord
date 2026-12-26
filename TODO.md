# Thiscord roadmap

Foundation and account-management code are implemented; provider/platform acceptance
checks are tracked below. Work roughly in order; the early
media compatibility spike can happen before chat to expose platform constraints.

## Languages

- [x] English/Turkish selectors on login, settings and browser administration, system-language detection and device-local persistence.
- [x] Reactive UI translations, translated wire errors with request IDs, localized local-time dates and catalog/format compatibility tests.
- [ ] Native Windows/macOS/Linux acceptance of persisted language and overlay/notification-window synchronization during active voice.
- [ ] Localize account emails/recovery web pages and native tray/OS text.

## Friends and private conversations

- [x] Friends homepage with online/all/request filters and partial display name/username search.
- [x] Mutual friend requests, accept/decline/cancel/remove, and account-wide online presence.
- [x] Persistent private messages with authorized history, keyset paging and idempotent retries.
- [x] Private voice invitations, acceptance, decline/hang-up, native audio reuse and media revocation.
- [x] PostgreSQL/socket and loopback WebRTC tests for private access and lifecycle.
- [ ] Validate physical private calls and incoming-call controls on Windows/macOS/Linux.
- [x] DM unread badges, expiring typing, revision-checked edit/delete and tombstone-safe retries.
- [x] Private attachment upload/view/download with ownership/consent checks, bounded storage and cleanup.
- [x] Persistent blocking/unblocking, private access revocation and explicit new friendship consent.
- [x] User/message reporting, scoped immutable evidence, instance/channel review and revision-checked resolution.
- [x] Group conversations (up to eight members) with friend pickers, owner removal/transfer, renames, system notices, 1:1 feature parity and block-aware membership rules.
- [x] Group calls with ringing, join/leave while ongoing and membership-revoked media.
- [ ] Group icons, and physical three-platform validation of group calls.
- [ ] Validate private attachment codecs/downloads and safety UI interactively on Windows/macOS/Linux.

## Notifications

- [x] Authenticated server push subscriptions for guild/DM messages, incoming calls, voice membership and release announcements.
- [x] Persistent event defaults and per-source overrides for mode, sound, banner and volume; cross-device synchronization.
- [x] Channel/DM context-menu mute and banner snooze for 15 minutes, 1 hour, 1 day, 30 days and forever.
- [x] App-owned desktop banners with call actions, native tones and in-browser previews; event-driven updater discovery/status.
- [x] Authorization, deduplication, preference revision, expiry and socket integration tests.
- [x] Account-wide Do Not Disturb with expiry, cross-device sync and ribbon status (not shown to others).
- [ ] Physical Windows/macOS/Linux banner focus/fullscreen, sound-device and call-action acceptance.
- [ ] Configure production release announcement URL/admin session and verify release workflow delivery.
- [ ] OS notification-center integration and alerts while the app is fully closed.

## 0. Foundation

- [x] Remote audio settings and diagnostic JSON downloads for connected desktop participants, with instance authorization and stale-edit checks.
- [ ] Verify remote hardware changes, shortcut/overlay behavior and downloads with real Windows/macOS/Linux desktop clients.
- [ ] Play desktop mute/deafen and huddle cues through the selected voice output (a native cue bank that also plays while deafened) instead of the WebView's default output, and validate the cues and the "You’re muted" hint on Windows/macOS/Linux.
- [x] On-demand video playback diagnostics in `/admin`: local WebView bridge records, automatic self-tests, OS/WebView/policy, adapter and firewall summaries (docs/screen-sharing.md).
- [x] Automatic voice diagnostic reports: admin watch list, desktop join/call recorder with network and machine probes, classified report tabs and recent voice connections in `/admin` (docs/diagnostic-reports.md).
- [ ] Deploy the backend and release a desktop client with voice reports, then read a watched account's first real reports and tune the classification thresholds.
- [ ] Echo probes for macOS and Linux desktops in voice reports (Windows only today).
- [ ] Use a failing viewer's report to fix "Connecting video..." stalls; consider interface-bound bridge candidates if only the loopback self-test fails.
- [x] Browser `/admin` dashboard with current instance-owner/admin authorization, host metrics and live voice diagnostics.
- [x] Backend for the `/app` web client: HttpOnly cookie sessions with Origin-based CSRF rules, cookie socket authentication, bundle hosting/deploy and browser Opus microphone publishers in the SFU (docs/web.md).
- [ ] Accept the `/app` web client and browser voice interactively in desktop and mobile Chrome, Safari and Firefox.
- [x] Prioritized performance audit with bounded backend timings and automatic desktop UI counters accessible through `/admin` (docs/performance-audit.md).
- [x] Follow-up performance changes: friends history reuse, configurable pool size, shorter SFU locked fan-out, capped unread counts, indexed friend rows and lighter admin room names (docs/performance-audit.md).
- [x] UI load, switching, live-update, idle and memory costs with a browser benchmark, budgets and behaviour checks (docs/client-performance.md).
- [x] Desktop calls on prioritized threads and browser voice activation that fails open on a busy computer, measured with every available processor in use (docs/audio.md, docs/client-performance.md).
- [ ] Give Linux call and audio-worker threads a raised priority through rtkit, and confirm the macOS scheduling class on hardware.
- [ ] Measure the UI benchmark in Safari, Firefox and the macOS/Linux WebViews.
- [ ] Measure the 2026-11-03 performance follow-ups under production load (friends, pool checkout, SFU fan-out, unread, UI lookup counters) and record results.
- [ ] Deploy the admin bundle to the VPS and verify production password/Google login and real-client telemetry.

- [x] Three-package workspace with shared Serde communication contracts.
- [x] Leptos UI and Tauri launcher in one frontend package.
- [x] Persistent opt-in close-to-tray setting with Open/Quit tray actions and macOS Dock restore.
- [ ] Verify close-to-tray, active calls/screen sharing, restore, restart persistence and explicit quit interactively on Windows/macOS/Linux (including Linux without a tray host).
- [x] Remember the main window's size, position and maximized state per device, clamped onto a present monitor.
- [ ] Verify remembered window placement with monitor changes and mixed scale factors (Windows mixed-DPI setups, macOS, Linux).
- [x] Tailwind CSS styling through Trunk, with Rust source scanning and shared theme tokens.
- [x] Device-local appearance settings: dark and light theme presets, every app color customizable, shareable theme codes.
- [x] Axum health endpoint consumed by the UI, optional Diesel pool and migration setup.
- [x] Setup documentation and project rules in AGENTS.md.
- [x] Set up local PostgreSQL in WSL and verify connectivity/first migration.
- [x] Add typed IDs, wire errors, validation, pagination and timestamps as needed.
- [x] CI: format/Clippy, backend/shared tests, WASM build and native desktop matrix.
- [x] Shared Cargo intermediates across development worktrees, stable CI runner slots and preview-first legacy cache cleanup.
- [x] Smaller debug information, non-incremental CI, per-job storage reports and explicit idle-only build-cache maintenance.
- [ ] Measure cold/warm CI timings and storage on all runners after adopting the smaller profiles; review cache budgets weekly.
- [x] Database readiness endpoint and request IDs, separate from process liveness.

## 1. Accounts and login: backend and frontend

- [x] Immediate unclipped sidebar tooltips, consistent rail icons, persistent account/connection ribbon, accessible icon controls and permission-filtered sidebar voice rosters before joining.
- [x] Direct sidebar voice joins, brief connection hover diagnostics and backdrop dismissal for server/channel/screen-picker dialogs.
- [x] Separate account/app and server settings modal views, focused sections, explicit save/reset controls, unsaved-edit dismissal guards, and collapsed advanced audio tools.
- [x] Server/channel/participant context menus with permission-filtered management, personal persistent channel pins/mutes, mark-as-read, local participant volume and server settings in the header.
- [ ] Validate the expanded account ribbon and screen picker on native Windows/macOS/Linux clients.

- [x] Migrations for accounts, unique usernames/emails, credential identities and sessions.
- [x] Registration, standard password login, logout and current-user API/UI.
- [x] Argon2id password hashing, input validation and registration/login rate limits.
- [x] Email verification, password change, forgotten-password and reset flows.
- [x] Browser password-reset links with an in-app backup code and shared single-use lifecycle.
- [x] Session expiry, rotation, revocation, multi-device management and logout-all.
- [x] Desktop session storage using OS credential storage through Rust integration.
- [x] Google OIDC authorization-code login with PKCE, state and nonce validation.
- [x] System-browser login and secure desktop loopback implementation targeting
  on all three OSes, including cancellation, failures and replay rejection.
- [x] Validate provider issuer/audience/signature; keep Google secrets on backend.
- [x] Link/unlink login identities after reauthentication; prevent takeover through
  unverified email matching and removal of the last usable login method.
- [x] Profile/settings and account deletion behavior (display name/bio; identifiers immutable).
- [x] Upload, replace and remove profile pictures in Settings; persist normalized images and display them in live voice rosters and the overlay.
- [x] Test invalid credentials, expired/replayed sessions, throttling and OAuth failures.
- [ ] Configure Google web-client credentials and Resend; complete live provider acceptance.
- [ ] Verify browser handoff and OS-store prompts interactively on Windows/macOS/Linux.
  Windows credential-store round trip and Windows/Linux loopback tests pass locally;
  macOS execution remains a CI/manual check. See docs/accounts.md.
- [x] Pending (unverified) accounts see only a verification screen with automatic detection, resend cooldown, address correction and sign-out; they are hidden from friend search and requests.
- [ ] Accept the verification screen interactively (desktop and `/app`), including verifying on a phone while the desktop waits.
- [x] Reauthenticated username changes and link-confirmed email changes with resend/cancel and old-address notice.
- [x] In-place identity confirmation dialog that retries the refused action.
- [ ] Future: account export.

## 2. Membership and detailed permissions

**Instance** means the hosted deployment; **server/guild** means a community.
A main/instance role administers the deployment. Each guild has independent
roles assigned to its memberships; a user can have different roles in each guild.

- [x] Instance owner/admin/user permissions and secure first-owner bootstrap.
- [x] Extensible instance roles with separate authority and configurable owner-based
  server/channel/member/role quotas, assignment UI and transactional enforcement.
- [x] Guild ownership, memberships, role definitions and membership-role assignments.
- [x] Everyone/default role, multiple-role composition and owner/admin behavior.
- [x] Role hierarchy, grant/edit restrictions and privilege-escalation prevention.
- [x] Channel role/member overrides with deterministic allow/deny precedence.
- [x] Shared permission identifiers for guild/channel/role management, invites, history, sending,
  editing/deleting messages, moderation and voice join/speak/mute/deafen/move.
- [x] Central backend permission evaluator; shared permission identifiers/types.
- [x] Authorize every implemented membership/role/channel-management HTTP operation.
- [x] Authorize chat HTTP operations and WebSocket subscriptions/deliveries.
- [x] Authorize signaling admission and every SFU publisher/receiver route.
- [x] Invalidate active sockets on membership/role/session changes (single backend process).
- [x] Revoke active voice access after membership/role/session changes.
- [x] Role editors, assignment UI and effective-permissions preview.
- [x] Test cross-guild isolation, overrides, hierarchy, ownership transfer,
  last-owner protection, stale access and concurrent updates.

See docs/permissions.md for local owner bootstrap, precedence, bounded guild sizes
and single-process chat/media enforcement.

## 3. Server and channel management

- [x] Create/edit/delete guild HTTP commands, list memberships, join by ID/password and leave.
- [x] Joined-server rail with circular initials avatars, names on hover, create/join dialogs.
- [x] Servers open at the last text channel read there (per account, per device; docs/navigation.md).
- [x] Launch reopens the last server, conversation or Home, falling back silently when access is gone.
- [x] Server rail ordered by how often each server is opened on this device, fixed for the session.
- [x] Rail unread pill and mention count per server (muted channels excluded), Mark server as read.
- [x] Sidebar voice channels show n/8 occupancy and a Full state; full rooms explain instead of failing to join.
- [x] DM list: unread first, then by use on this device (fixed for the session).
- [x] Phone web layout: browser Back closes the member drawer, then returns from content to the list.
- [x] Custom server icons: upload/replace/remove with ManageGuild, live rail/header/banner updates.
- [x] Server join-password change/removal in Overview (ManageGuild, revision-checked).
- [x] Invite links with optional expiry/use limits, revocation and join validation.
- [x] Username invitations that the invitee accepts or declines (no direct add; blocks suppress them).
- [ ] Outgoing server invitation list and cancellation for ManageInvites holders.
- [x] Browser invite landing with desktop handoff, web client handoff, installer links and unlimited invite copying.
- [ ] Validate installed invite activation on Windows, macOS and Linux (cold start, running/tray and signed out).
- [x] Ownership transfer, kick/ban/unban and per-server moderation controls.
- [x] Timeouts with expiry/removal, chat/voice enforcement and join-bypass protection.
- [x] Guild moderation audit events and reasons (1000-row retention, authorized keyset history).
- [x] Create/edit/delete/reorder text and voice channels and organizational categories.
- [x] Guild navigation, channel/member lists and settings views.
- [x] Live guild member list (online/offline, presence, custom status, block filtering) with profile cards, member menus and a phone/tablet drawer.
- [x] Member list sections for roles shown separately (highest-ranked first, then Online, then Offline) with role tags on rows and profile cards.
- [x] Account custom status with emoji, expiry presets, cross-device sync and friend/guild/DM/voice-tooltip display.
- [x] Role display settings: colours (presets, custom picker, none) with theme-readable names, and a per-role "show separately" toggle (docs/permissions.md#role-colors-sections-and-nicknames).
- [x] Per-server nicknames (ChangeNickname/ManageNicknames, hierarchy, audit) shown in chat, member list, voice, mentions and profile cards.
- [ ] Accept role colours, member sections and nickname editing interactively on Windows/macOS/Linux and mobile browsers.
- [ ] Accept the member list drawer, profile cards and custom status dialog interactively on Windows/macOS/Linux and mobile browsers.
- [x] Desktop game activity ("Playing …") from local process detection, with League/TFT mode lookup, a device setting and live friend/member display (docs/activity.md).
- [ ] Verify game detection with real games on Windows/macOS/Linux (including Proton and a TFT match) and compile/run the macOS libproc path.
- [x] Device-local added games (running-program picker or program name) and hidden built-in games.
- [ ] Future: broader game table; validate the program picker on macOS/Linux hardware.
- [x] Shared confirmation dialog for destructive operations; current cascades documented.
- [ ] Archive (soft-delete/restore) behavior for destructive operations.
- [ ] Transaction and authorization tests for management operations.

## 4. Text chat and real-time transport

- [x] Shared versioned client/server socket event envelopes and errors.
- [x] Socket authentication, authorized subscriptions and event rate limits.
- [x] Heartbeats, disconnect cleanup, reconnect/backoff and resynchronization.
- [x] Persist/send messages, server IDs/ordering and client deduplication.
- [x] Cursor-paginated history, permission-checked edit/delete and live updates.
- [x] Bounded message cache, ID lookup, batched history merges and keyed chat rows with native scroll anchoring.
- [x] History/composer UI with pending/failed/retry states and scroll behavior.
- [x] Unread markers, mentions, typing indicators and online presence.
- [x] Guild mention autocomplete by public profile name or username, showing both names with keyboard and pointer selection.
- [ ] Measure unread fan-out under production subscriber counts with capped counts; re-evaluate maintained aggregates only if it remains costly (see docs/unread-performance.md).
- [x] Safe message rendering, bounded payloads and spam controls.
- [x] Clickable web links in guild/private messages, opening in the default desktop browser.
- [x] Reconnect, duplicate delivery, channel isolation and channel deletion tests.
- [x] Access-controlled text-channel attachments, drag/drop and file picker, image/video viewer and downloads.
- [ ] Verify attachment drag/drop, downloads and media codec playback interactively on Windows/macOS/Linux clients.
- [x] Guild replies, emoji reactions, safe Markdown/code blocks and moderator message pins.
- [x] Voice messages in channels and DMs (native CPAL/Opus recorder and player, browser MediaRecorder), `||spoiler||` text and spoiler attachments, bounded edit history.
- [ ] Verify voice-message recording/playback, microphone permission prompts and output-device routing interactively on macOS and Linux, and in Safari/Firefox.
- [x] Authorized guild/private search API with filters; inline Ctrl+F conversation search, keyset result pages and jumps to original messages in channel/DM history.
- [x] Integrate private search with DM deletion/blocking and pair_access; validate combined block/unblock, renewed consent, deletion and revocation behavior (docs/search.md).
- [x] Per-channel/DM in-memory drafts, pasted attachments, emoji picker and Unicode reaction palette (20 kinds per message).
- [x] Grouped messages with profile pictures, local "Today/Yesterday" times, "New messages" divider and Up Arrow to edit.
- [ ] Verify paste, emoji rendering and grouped layout interactively on Windows/macOS/Linux clients.
- [ ] Later: configurable attachment storage quotas.

## 5. Frontend audio and media feasibility

- [x] Native CPAL capture/playback, per-stream SPSC ring buffers and Opus codecs.
- [x] Preserve microphone media time across capture/queue drops and device recovery;
  bound outgoing age to 100 ms plus fixed automatic-gate delay (at most 60 ms),
  with control invalidation and distinct drop counters.
- [x] Consume RTP timestamps in native audio playout, with bounded gap concealment,
  stale-queue recovery and acknowledged per-source PCM/decoder resets.
- [ ] Validate end-to-end stall recovery, urgent controls and device-clock drift on
  physical three-platform clients.
- [x] Explicit microphone Opus in-band FEC (fixed 5% loss hint), deadline-bounded
  successor recovery/PLC, honest attempt counters and deterministic loss regressions.
- [x] Optional live adaptive Opus FEC from authenticated microphone uplink RTCP,
  with bounded smoothing, stale/default fallback, persisted local/remote settings
  and numeric diagnostics; see `docs/audio.md` for limitations and integration.
- [x] Optional negotiated RFC2198 microphone RED with two bounded previous frames,
  legacy Opus fallback and challenge-bound source/receiver privacy fencing.
- [ ] Validate RED bandwidth, control-boundary interruptions and recovery quality
  with physical Windows/macOS/Linux clients on adverse real networks.
- [ ] Validate FEC speech/bitrate tradeoffs with listening and physical clients
  on Windows/macOS/Linux under real packet loss and jitter.
- [x] Windows/Linux encrypted WebRTC software probes; three-OS CI build/test matrix.
- [x] Select Rust media libraries and document native dependencies in docs/audio.md.
- [x] Enumerate/select devices, persist settings and refresh device lists.
- [x] Bound device recovery to three selected-device and three default-device attempts;
  retain voice during retries and show best-effort Windows audio-session processes.
- [x] Resolve missing saved devices to the system default independently on join/recovery;
  preserve preferences and announce first-open fallback, with deterministic regression tests.
- [x] Quarantine potentially blocked stream cleanup, separate control/media queues,
  use native voice heartbeats and bound worker panic restarts.
- [x] Persist rotating audio diagnostics, callback/watchdog/cleanup state and safe
  panic metadata; expose a logs-folder button independent of the audio worker.
- [x] Make local diagnostic logging opt-in through a persistent Audio & voice toggle.
- [x] Correlate desktop/backend voice failures by request ID; log safe socket errors,
  close codes, connection exit reasons and typed audio processing failures.
- [ ] Validate recovery/default microphone fallback and busy-device diagnostics on
  real Windows, macOS and Linux hardware, including exclusive-mode conflicts.
- [x] Microphone permission/error UX, input levels and bounded playback/loopback tests.
- [x] Mute/deafen, independent speaker volume, voice activation and in-app push-to-talk.
- [x] Replace peak activation with a tested pre-AGC energy gate, hysteresis,
  60 ms bounded pre-roll and restriction-safe capture/transport invalidation.
- [x] Configurable, persisted microphone boost before activation and automatic gain.
- [ ] Listen-test activation/sensitivity and the added 60 ms delay with physical
  microphones on Windows/macOS/Linux, including quiet Turkish/English speech,
  typing, fans, TV voices and rapid mute/PTT transitions.
- [x] Optional Rust echo cancellation, noise suppression and automatic gain processing.
- [x] Optional global push-to-talk integration with conflict/error reporting; the key is configurable with the other shortcuts.
- [x] Click-to-record shortcut controls (live modifier preview, Escape/Tab, clear) instead of typed combinations.
- [x] Recordable navigation/app shortcuts (quick switcher, reference, search, channel/unread/server cycling) stored per device; the reference shows current keys.
- [ ] Accept recording, global push-to-talk key changes during a call, and OS-consumed combinations on Windows/macOS/Linux/X11.
- [x] Retire devices on leave/logout/window destruction and lease expiry; stop retired
  callbacks while potentially blocked driver cleanup runs separately.
- [ ] Physical microphone/headset, suspend and acoustic acceptance on all three OSes.
- [ ] macOS runtime/permission spike; Wayland global shortcut portal integration.
- [x] Negotiate reported PCM formats from 8-384 kHz for capture/playback, with
  bounded sample-rate conversion, continuous timing and post-conversion echo reference.
- [ ] Automatic Bluetooth mode switching and headset hardware acceptance.
- [x] Timestamp-aware adaptive receive playout, combined packet/PCM budgeting,
  bounded fractional clock correction, deadline FEC/PLC and deterministic traces;
  preserve exact capture gaps and acknowledged PCM flushes through rate correction.
- [x] Keep and play speech delayed by an interruption, catch up in pauses or faster
  without a pitch change, and offer every part of it as an option
  (docs/audio-playout.md#playback-options).
- [x] Size receive refills/decode deadlines for device callback batches and expire
  ambiguous RTP epochs after long inactivity; test variable callbacks and overnight deafen.
- [ ] Adaptive playout listening/long-call acceptance with physical devices on
  Windows/macOS/Linux, loaded workers and real jitter/loss; see docs/audio-playout.md.

## 5a. Voice isolation and speech quality

Research, model costs and proposed acceptance budgets: [voice-isolation.md](docs/voice-isolation.md).
DeepFilterNet3, RNNoise and GTCRN denoising are available as optional models,
with a shared strength setting ([noise-suppression.md](docs/noise-suppression.md)).
Personalized speaker isolation and physical acoustic acceptance remain future work.

- [ ] Establish reproducible acoustic/listening baselines against current Sonora
  processing and Discord, with matched devices, levels and processing settings.
- [ ] Build an opt-in fixture/benchmark harness for fan/keyboard/music noise,
  nearby/TV speech, overlapping speakers, target absence and acoustic double-talk;
  include Turkish/English, quiet speech and different microphones/rooms.
- [x] Add optional DeepFilterNet3 at 48 kHz behind replaceable ordered capture
  stages, with Sonora fallback selection, live bypass and persisted model choice.
- [x] Add deterministic noise/speech, reset, bypass, composition and queue-gap
  regressions; offline CPU/latency/quality benchmarks and three-OS CI artifacts.
- [x] Add nnnoiseless (RNNoise) and GTCRN as selectable prewarmed stages, plus
  a live Light/Balanced/Strong/Maximum strength for every model, with synthetic
  attenuation, alignment, reset, switch and long-silence regressions.
- [ ] Compare nnnoiseless and GTCRN against the measured DeepFilterNet3 baseline
  by listening tests on real microphones/rooms, including resampling delay and
  lost high frequencies; only synthetic waveform measurements exist so far.
- [x] Audit public SpeakerBeam-SS sources/checkpoints for live integration; record
  the streaming and model-availability blockers in [voice-isolation.md](docs/voice-isolation.md#speakerbeam-ss-feasibility-review-2026-09-30).
- [ ] Obtain a compatible streaming extractor/enrollment checkpoint and reference
  with redistribution terms; the reviewed public reimplementation uses global
  time normalization and lacks a stateful inference path. No live integration yet.
- [ ] Integrate an optional personalized `CaptureStage` with local enrollment,
  bounded resampling/state and independently selectable DeepFilterNet3 composition.
- [ ] Verify reference parity, prefix causality, chunk-size invariance, target
  absence/overlap, resets/bypass and urgent controls; benchmark enrollment and
  continuous extraction separately on all three desktop OSes.
- [ ] Evaluate reference-aware neural echo suppression/AEC against AEC3 for
  double-talk and nonlinear speaker echo; keep external background speech tests separate.
- [x] Apply device/model changes during voice without reconnecting; retain transport,
  roster and volumes, with bounded background preparation and failure/cancellation tests.
- [ ] Validate live device/model switching and audible adaptation on Windows, macOS
  and Linux hardware, including exclusive drivers and unplugging during a change.
- [x] Add opt-in bounded echo debug recording of playback, raw microphone and
  gated encoder input, timing/settings metadata and offline Rust DSP replay.
- [ ] Validate diagnostic capture/replay with consented real echo samples on
  Windows, macOS and Linux; compare warmup, double-talk and local speech retention.
- [x] Extend Sonora with a mono residual-estimator injection point and add optional
  Rust REE v2 inference, local model selection, reset/bypass and failure handling.
- [x] Validate recurrent inference against LiteRT; add neural echo regressions and
  conventional/neural AEC + DeepFilterNet3 comparison benchmarks.
- [ ] Verify neural residual model provenance and distribution terms for the
  owner-requested bundled model; hash-pinning does not establish a model license.
- [ ] Compare neural/conventional residual estimates for double-talk, nonlinear
  echo, path changes and resets; benchmark full pipeline cost on three platforms.
- [ ] Record pinned model/runtime versions, weight hashes, code/weight licenses,
  training-data terms, maintenance status and Windows/macOS/Linux compatibility.
- [ ] Compare release-build CPU/RTF, p50/p95/p99 processing times, algorithmic delay,
  peak memory, startup, underruns and battery/thermal behavior on all three OSes.
- [x] Integrate DeepFilterNet3 on the bounded native capture worker; preserve
  AEC reference timing, per-stream rings, urgent mute/PTT/leave and SFU forwarding.
- [ ] Add optional local voice-profile enrollment, quality checks, re-enrollment
  and deletion; protect embeddings and keep samples out of logs, IPC and backend.
- [ ] Add explicit noise-suppression versus personal-isolation modes, strength
  controls and bounded listening tests; handle missing profiles, model failures,
  CPU overload and target absence without silently transmitting unintended speech.
- [ ] Test state resets, silence, clipping, queue gaps, device changes, suspend,
  simultaneous speakers and eight-participant calls under CPU contention.
- [ ] Set release quality/performance gates from measurements; run blind A/B
  acceptance and an opt-in rollout before changing defaults or claiming improvement.
- [ ] Later: evaluate quantization/distillation and microphone-array beamforming
  only where measured costs or compatible hardware justify the extra complexity.

## 6. WebRTC transport and signaling

- [x] Shared versioned authenticated join/leave/offer/answer/state/error contracts.
- [x] Bounded peer negotiation, gathered SDP ICE candidates and disconnect cleanup.
- [x] Opus negotiation and per-hop DTLS-SRTP; encrypted two-hop probe.
- [x] Microphone Opus DTX with retained comfort-noise updates, sample-clock RTP
  timestamps, timestamp-aware bounded playout, protected pre-roll and stale-send
  rejection; integrated with adaptive playout, 60 ms activation pre-roll and FEC;
  synthetic traffic benchmark and long-silence encrypted transport tests.
- [ ] Validate DTX onset/listening quality, mixed-client rollout, clock drift,
  public NAT/TURN stability and full wire/CPU savings on Windows/macOS/Linux.
- [x] Configurable STUN/TURN and backend-generated short-lived TURN credentials.
- [x] Validate current sessions/voice permissions; replace previous same-account channel membership.
- [x] Replace existing same-account voice connections atomically; fence stale media/cleanup, stop displaced retries and reuse local connected/recovering jobs.
- [x] Document WSL/Windows UDP addressing and firewall requirements.
- [x] Automatic full peer reconnection with fresh offers and relay credentials.
- [x] Authenticated signaling reattachment preserves media across brief socket loss,
  with bounded grace, cancellation, sequence fencing and permission revalidation.
- [x] In-place ICE restart (lost path, browser back online) with full-reconnect fallback
  and proactive relayed-call TURN credential refresh, on both SFU transports and
  desktop/web clients (docs/restarts.md).
- [ ] Physical acceptance of ICE restarts, network changes and hour-long relayed calls
  on Windows/macOS/Linux and browsers over a real off-site TURN path.
- [x] Docker coturn deployment, shared-secret configuration and local relay tests.
- [ ] Restrictive NAT, forced WebRTC relay fallback and off-site public UDP acceptance.
- [x] Bounded local voice-quality metrics, separate transport/CPU/buffer causes,
  compact status and advanced diagnostics (docs/audio-quality.md), integrated with
  capture-age transport deadlines, Opus FEC/DTX and adaptive playout.
- [x] Default-on automatic network adaptation: congestion-driven microphone bitrate
  (32/24/16/12 kbit/s) from uplink RTCP loss/jitter and ICE RTT with hysteresis,
  automatic DRED on random loss, per-stream DRED receive recovery and OSCE
  LACE/bandwidth-extension decoding; see docs/audio.md.
- [ ] Packet-loss/jitter network trials of network adaptation thresholds on
  physical Windows/macOS/Linux clients; 40/60 ms frames are not implemented.
- [ ] Physical multi-user acceptance of quality attribution, overhead and device
  behavior on Windows/macOS/Linux, including inactivity/DTX and CPU contention.

## 7. Backend Rust SFU

- [x] Native Rust WebRTC SFU architecture recorded in docs/audio.md.
- [x] Optional experimental Opus DRED with bundled models, bounded recovery,
  source/receiver privacy fences and complete neural-state initialization.
  Legacy sources use ordinary Opus; see docs/deep-redundancy.md for measurements.
- [ ] Validate DRED intelligibility, CPU contention and end-to-end latency on
  physical Windows/macOS/Linux clients and adverse real networks.
- [x] In-memory rooms, publisher/subscriber slots and participant lifecycle.
- [x] Forward encoded audio without transcoding; per-hop RTCP interceptors.
- [x] Bounded ingress/egress, slow-receiver deadlines and eight-person room limits.
- [x] Permission-controlled admission and eviction tied to channel/session changes.
- [x] Abandoned connection cleanup and account/session/guild-scoped access invalidation.
- [x] Document bandwidth estimate and transport encryption versus E2EE.
- [ ] Sustained multi-party load tests and measured capacity/congestion budgets.
- [x] Opt-in sharded sans-I/O SFU transport (`THISCORD_VOICE_TRANSPORT=shard`) with
  in-loop fan-out and batched UDP, plus vendored webrtc-rs hot-path patches; about
  half the SFU CPU on the VPS (off-host: 128 audio users 68-69% vs 136-143% of one
  vCPU, 160 users clean; docs/sfu-transport.md).
- [ ] Before making the shard transport the default: TURN-relayed clients, browsers,
  off-host video and mixed chat load on the VPS, and the 192-user onset (per-shard CPU).
- [x] Opt-in Rust voice load generator and disposable benchmark server; per-stream
  delivery/latency reports and loopback smoke checks (docs/voice-load.md).
- [x] Camera video and text chat load generators with single-host VPS capacity
  measurements, epoch-fenced authorization reuse, shared channel reads and
  configurable connection limits (docs/load-benchmarks.md).
- [ ] Measure with chat clients off the server host as well (only voice generators
  ran off-host; chat sockets cannot share one SSH tunnel), over TURN, and with
  real clients and networks (see docs/load-benchmarks.md caveats).
- [x] Coordinated graceful room draining on planned restarts: restart notices, 1012
  closes, bounded drain, quiet automatic rejoin with fresh admission, graceful
  systemd/deploy stop (docs/restarts.md).
- [ ] Production metrics (beyond drain summary logs and the admin dashboard).
- [ ] Observe a real VPS deploy with desktop and web clients in calls (rejoin time
  is dominated by the pre-activation database backup).

## 8. Voice channels end to end

- [x] Instance-owner voice test bots from channel context menus, distinct Opus loops,
  multiple real WebRTC peers, connection profiles, admin audio controls and revocation tests.
- [x] Headless bot camera/screen/shared-audio reception, bounded H.264 decoding,
  normal viewer leases, recovery/bitrate feedback and owner diagnostics.
- [x] Bot native AudioEngine parity, shared voice settings panel, RED/DRED recovery
  diagnostics, virtual devices/PTT and repeatable speech/noise/echo scenarios.
- [x] Bundle twelve distinct English/Turkish speech passages with quiet-room,
  fan, keyboard, café, traffic and rain backgrounds for owner voice test bots.
- [ ] Physically listen to bot profiles and verify menus/admin edits on Windows/macOS/Linux.

- [x] Join/leave and move yourself between voice channels; live participant list.
- [x] Browser web-client voice for guild channels and private calls: browser WebRTC
  Opus publisher on the own microphone m-line, mute/deafen/PTT, speaking rings,
  device/processing settings, resume and backoff.
- [x] Browser WebAudio playback/send graph: per-speaker and stream-audio volume up to
  200%, master volume/deafen, limiter, output selection (AudioContext or element
  sink), microphone boost, device tests, getStats connection tooltip, soundboard
  playback/sending and per-person soundboard volume, focused-tab mute/deafen/PTT keys.
- [ ] Browser voice end-to-end acceptance against the browser-publisher SFU on desktop
  and mobile Chrome, Safari and Firefox (audio both ways, autoplay unlock, iOS
  background behavior, output selection, moves/revocation).
- [x] Browser screen sharing and cameras: viewing in the call grid (recvonly baseline
  H.264, ScreenViews demand, receiver budgets, keyframe requests) and publishing with
  getDisplayMedia/getUserMedia on own-slot m-lines (replaceTrack, ScreenTarget
  bitrate/pause, PLI keyframes from the SFU, tab/system audio in Chromium).
- [ ] Browser screen sharing/camera acceptance on physical devices: Firefox, Safari
  (macOS/iOS) and Android Chrome cameras, real displays/webcams, front/back camera
  switching, mobile background behavior and multi-viewer bandwidth.
- [ ] Physically verify browser echo cancellation with WebAudio playback, Firefox
  element-sink output routing and iOS interruption recovery.
- [x] Connect native capture/playback to SFU streams with per-speaker volume sliders.
- [x] User mute/deafen enforced locally and by the server; persistent voice controls.
- [x] Capacity, join/speak permissions and live permission-change enforcement.
- [x] Real-peer forwarding, channel isolation, self-mute/deafen, revocation,
  Speak denial, publisher slot reuse, deleted-channel and cleanup integration tests.
- [x] Device failures use bounded local recovery; access failures stop audio;
  transient network/ICE/signaling failures
  reconnect with bounded backoff, fresh authorization and cancellable media leases.
- [x] Moderator voice disconnect with hierarchy enforcement and targeted transport revocation.
- [x] Moderator mute/deafen/move-to-channel controls with hierarchy enforcement.
- [x] Guild soundboard: bundled CC0 built-in sounds, server-normalized uploads (24 per
  server), Use soundboard permission with channel overrides, signaling-relayed plays,
  native clip mixing and local per-person soundboard volume.
- [x] Soundboard Add button and dialog with in-app trimming to a 5 s clip and preview;
  players light up in the voice list and overlay while their sound plays.
- [ ] Physical Windows/macOS/Linux soundboard acceptance (uploads of real MP3/Ogg/FLAC files, overlap, deafen).
- [ ] Physical Windows/macOS/Linux acceptance of moderator moves, capture shutdown and self-state preservation.
- [x] Voice huddles: ManageHuddles permission, drag/keyboard planner, split/regroup button and recordable global shortcut, SFU voice separation without reconnecting, sidebar grouping; drag-to-move between voice channels.
- [ ] Physical Windows/macOS/Linux acceptance of the huddle global shortcut during a fullscreen game, and huddle plans surviving a backend restart.
- [x] Desktop voice overlay with participant roster, speaking activity and focus visibility.
- [x] Customizable global mute/deafen shortcuts and clickable self controls on overlay hover.
- [x] Overlay corner/display/offset settings, drag positioning mode, optional hide/show button and overlay shortcuts.
- [x] Huddle groups in the overlay: your huddle first, other huddles labelled and dimmed.
- [ ] Native Windows/macOS/Linux acceptance of overlay dragging, corner rotation and per-display placement.
- [x] Compact connection-quality UI with local failure attribution and unavailable values.
- [x] In-app remote speaking indicators in the voice sidebar.
- [ ] Overlay runtime acceptance in games, mixed-DPI monitors, macOS Spaces and Linux compositors.
- [x] Automatic media transport reconnection after failure; signaling recovery
  preserves existing media, while expired/missing sessions require an explicit join.
- [x] Automatic desktop recovery for legacy voice source slot transitions, with
  fresh-session audio fences, cancellable backoff and negotiated-source diagnostics.
- [ ] Validate real network switching/server outages across native hosts; support
  explicit local device suspend/resume recovery without unexpected capture.
- [ ] Multi-user acceptance on Windows/macOS/Linux with real microphones.

## 8a. Screen sharing

- [ ] Resolve the October 22 Windows 0.1.42 native crash during screen sharing
  with test bots; the saved dump points toward the NVIDIA Media Foundation path
  but does not yet establish its cause. See the incident notes in docs/screen-sharing.md.

- [x] Native Windows screen/window capture, explicit source picker and persistent stop control.
- [x] Selectable 720p/1080p/1440p/4K and 15/30/60 fps targets, default 1080p/30.
- [x] Windows system-audio loopback excluding Thiscord, separate from microphone mute/PTT.
- [x] H.264/Opus WebRTC tracks, permission-gated SFU forwarding and WebView video player.
- [x] In-app fullscreen viewing and separate saved screen share volume/mute controls.
- [x] Bounded media queues, loss recovery, stop/reconnect cleanup and wire/codec/SFU regression tests.
- [x] Isolate SFU screen backpressure from microphone writes, bound egress bytes/age
  including in-flight packets, and recover video without disconnecting voice.
- [ ] Two-client Windows capture/audio acceptance, mixed-DPI/protected windows and suspend/network checks.
- [x] macOS (ScreenCaptureKit + VideoToolbox) and Linux (portal/PipeWire + GStreamer
  VA/NVENC) publishing and system audio on the shared encode worker; synthetic
  encoder validation on Apple M2 and WSL NVENC.
- [ ] Live macOS capture/audio with Screen Recording permission, Linux portal capture
  on GNOME/KDE/wlroots, VA-API/DMA-BUF hardware and Linux system-audio acceptance.
- [x] Explicit viewer subscriptions with lease expiry and receiver-driven bitrate/resolution/FPS adaptation; pause video with no viewers.
- [x] Negotiated two-quality screen encoding with demand-driven low layer, per-viewer
  IDR-gated SFU selection, RTP continuity and legacy single-layer fallback.
- [ ] Stereo system audio, measured multi-share capacity and constrained-network/hardware acceptance for adaptive video.
- [x] Continuous Windows Graphics Capture and WebRTC video-element presentation without JPEGs.
- [x] GPU FP16 capture/copy, scaling, HDR-to-SDR tone mapping, NV12 conversion and
  same-adapter Media Foundation surface encoding; synthetic NVIDIA GPU validation.
- [x] Native/SFU/browser diagnostics, measured FPS and copyable bounded event history.
- [x] Bounded packet reordering, negotiated/authenticated keyframe feedback, byte
  pacing and bounded recovery queues with loss/wrap/backlog/permission tests.
- [x] Correct H.264 HRD buffer units, report driver acceptance and gate raw encoding
  on queued/in-flight bytes; synthetic large-frame backlog regression and NVIDIA probe.
- [x] Reproducible 4K capture/playback, GPU headroom and fidelity probes; coarse-timer,
  UDP-burst and encoder-event regressions, plus SFU 32/64 Mbit/s load validation.
- [x] SDR single-blit BGRA8 -> NV12 capture path with HDR-on restart to FP16, display
  calibration off the encoder threads, MMCSS encoder/pacer threads and a
  high-resolution-timer pacer; synthetic NVIDIA and 4K60 WGC pipeline validation.
- [x] Negotiated stream-wide H.264 Constrained High (one plan for both layers, baseline
  fallback for any non-High viewer), adaptive encoder speed hint and request-driven
  camera keyframes (docs/video-codecs.md).
- [ ] Live HDR/SDR capture acceptance across Intel/AMD/NVIDIA and mixed-HDR displays,
  including the SDR fast path on an SDR monitor and High decode in WKWebView/WebKitGTK.
- [ ] SFU temporal-layer dropping for weak viewers (NVIDIA H.264 base layer verified
  decodable in `--codecs`); LTR recovery is unavailable on the tested NVIDIA MFT.
- [ ] AV1 primary layer with H.264 low-layer fallback, scoped in docs/video-codecs.md.
- [ ] Measured end-to-end 30/60 fps, high-resolution performance and real WebView
  hardware-decoder verification on Windows/macOS/Linux.

- [x] WebView webcam capture through a native H.264 bridge in guild/private calls.
- [x] Simultaneous camera/screen grid, self previews, fullscreen, hide/restore and contextual audio controls.
- [x] Camera epochs, viewer leases, permission fences and independent recovery/bitrate feedback.
- [ ] Physical camera/WebView acceptance on Windows/macOS/Linux and measured eight-person mixed-media capacity.
- [x] In-app webcam selection for the desktop app and `/app`: device-local choice,
  settings preview, voice-bar quick switch, in-call track replacement and a
  one-time missing-camera fallback notice (docs/cameras.md#choosing-a-camera).
- [ ] Physically verify camera selection, hot-plug and in-call switching on
  Windows/macOS/Linux WebViews and browsers (device IDs, WebKit single-capture).

See [screen-sharing.md](docs/screen-sharing.md) for limits and remaining platform checks.

## 8b. Scripting bots

- [x] Rust command registration, live mentioned-message subscriptions and text actions under `bots/`.
- [x] Guild-scoped bot credentials, provisioning/rotation/revocation and authoritative channel permissions.
- [x] Server settings bot management, desktop credential storage and permission-filtered text/voice channel lookup by name.
- [x] Lightweight outgoing Opus/WebRTC playback without microphone/DSP; echo and music examples.
- [x] `/video` YouTube screen sharing with H.264/Opus, shared stop/replacement controls and bounded process cleanup.
- [ ] Live YouTube extraction, OS credential-store and audible playback acceptance on Windows/macOS/Linux.
- [ ] Visual and audible bot video playback acceptance in desktop clients on all three platforms.

## 9. Hosting and releases

- [x] Public welcome page with responsive design, latest GitHub installer links,
  failure fallback, and a separate web bundle integrated into CI/VPS deployment.
- [x] Web client shell at `/app/`: HttpOnly cookie sessions, phone/tablet layout,
  long-press menus, browser invite handoff, web manifest and a same-origin Trunk proxy.
- [ ] Hands-on web client acceptance on iOS Safari, Android Chrome and desktop
  Firefox/Safari (keyboard and safe areas, Google sign-in popups, installed home-screen app).
- [x] Optional browser `Notification` system notifications for background alerts
  (permission from Settings only; DND, mutes and banner preferences apply).

- [x] Direct backend HTTPS/WSS using Let's Encrypt PEM files, TLS tests and SIGHUP reload.
- [ ] Finalize public hostname/DNS, browser hosting and certificate renewal automation.
- [ ] Reverse proxy, WSL service startup/supervision, Windows networking/firewall,
  SFU/TURN UDP exposure; keep PostgreSQL private.
- [ ] OAuth redirect registration and per-environment CORS/CSP configuration.
- [x] Daily VPS database dumps with a verified off-server workstation copy (`scripts/pull-vps-backup.ps1`, docs/vps.md); manual scratch restore checked.
- [ ] Automated periodic restore tests and migration/rollback deployment procedures.
- [ ] Logs/metrics, resource/disk limits and operations runbook.
- [x] Installer metadata/configuration and tagged Windows/Linux/macOS release pipeline.
- [x] Signed updater artifacts, complete release feed and verification before publishing.
- [x] Automatic launch/periodic checks with explicit install/restart and voice protection.
- [ ] Configure GitHub signing secrets and run the first installer release pipeline.
- [ ] Windows Authenticode and Apple Developer ID/notarization configuration.
- [ ] Initial-install and version-to-version update acceptance on all three OSes.
- [x] Keyboard navigation and accessibility: Ctrl/⌘+K quick switcher, channel/unread/server
  shortcuts, Esc to mark read, shortcut reference, roving focus in lists/grids, focus-managed
  modal dialogs, landmarks, live announcements, focus rings, reduced motion and muted-text
  contrast checks (docs/accessibility.md).
- [ ] Screen-reader acceptance with NVDA (Windows), VoiceOver (macOS, iOS Safari) and Orca
  (Linux), plus keyboard-only passes in all three desktop WebViews and non-US layouts.
- [ ] Failure recovery and platform smoke tests.
- [ ] Review session security, authorization, file access and media permissions.
