# Cameras and the call grid

Join a voice room or accepted private call in the desktop app and press the camera
button in the voice bar. Grant the operating system/WebView camera permission.
The selected webcam (see below) starts at up to 1280×720, 30 FPS and 1.5 Mbit/s.
Microphone mute and PTT do not stop video. Press the camera button again to stop
capture. A missing, busy or denied device produces an error without ending voice or
screen sharing.

Cameras and screen shares appear together in a grid, including local previews.
Only active media gets a tile; voice-only participants remain in the sidebar.
The grid fills the available call area and sizes each tile to its stream's
shape (see [screen sharing](screen-sharing.md) for focus, rearranging and the
quality label). Clicking your connected voice channel opens its room view
without reconnecting. Private calls keep a compact video area above the chat,
leaving message history and the composer visible.
Click a tile to focus it; its Full screen button or F fills the screen and Escape
restores the grid. Right-click a tile, or use its ⋯ button, to hide it, move it or
change the participant's voice/shared-screen audio levels. Hiding a remote tile
unsubscribes its media; hiding your own tile keeps publishing. Click a hidden
stream in the bar above the grid to show it again. Clicking a camera/screen participant in a guild
sidebar opens that room's grid. Private-call grids appear in their conversation.

Small overlapping avatars on each video show its current remote viewers. Hover
or keyboard-focus any avatar to see all viewers' names for that stream. These
overlays use no extra layout space and work in fullscreen. Self-preview does not
count as a viewer. The backend
derives camera and screen audiences separately from authorized, live subscriptions;
hiding, disconnecting, expiry or permission loss removes the viewer. Deafen is
audio-only: a deafened viewer keeps watching and stays listed.
Presence updates arrive with the call roster, normally within one to two seconds;
abandoned subscriptions expire after three seconds. Viewer lists are only sent
inside the connected call, not in the outside-call sidebar roster.

## Choosing a camera

Settings → Voice & audio → **Camera** lists the webcams and offers **System
default**. **Preview camera** opens the chosen camera in a small local preview
(nothing is sent); while your call camera is on, the card shows that capture
instead. When several cameras are available, the chevron next to the voice-bar
camera button opens the same choice as a menu (arrow keys, Home/End and Escape
work; on touch browsers it also flips front/back cameras). The list refreshes on
`devicechange`.

The desktop app and the `/app` web client both capture in the page, so the list
comes from `navigator.mediaDevices.enumerateDevices` and the choice is passed as a
`deviceId: { exact }` constraint; no native camera API is involved. The choice is
saved device-locally in the WebView's or site's localStorage
(`thiscord.camera.v1`: the opaque device ID and its label, used only to name a
disconnected camera). It is not synced to the account; browsers scope device IDs
to the origin, and clearing site data forgets the choice.

Changing the camera while it is on in a call replaces the video track: the
desktop WebView's local bridge sender and the browser's own-slot camera sender
both use `replaceTrack`, keeping the same session, camera epoch and viewer leases
without renegotiation or a new `Camera` event. The same encoder continues with
the new source; WebRTC encoders normally send a keyframe when the source
resolution changes, and viewers otherwise rely on the existing recovery/PLI
requests (not verified with physical cameras). A switch that fails
leaves the previous camera publishing and shows an error. Because WebKit may end
the previous track as soon as another camera opens, the ended-track check is
suspended for the duration of a switch; if the switch then fails, the normal
"camera stopped" handling applies.

Before camera permission, browsers hide names and may hide or vary device IDs.
The card then says names appear after camera access is allowed. Such a list
cannot prove that the saved camera is gone, so the exact device is requested and,
on `NotFoundError`/`OverconstrainedError`, the system default is opened instead.
Once names are visible, a saved camera missing from the list opens the system
default directly. Either way the voice bar (and the settings card) shows a
one-time notice naming the missing camera. The preference is kept, so a
reconnected camera is used again on the next start, like the audio device
fallback in `docs/audio.md`. The notice is not repeated until that camera has
been seen again or a different camera is chosen. Denied permission, busy devices
and other failures keep their existing errors and do not fall back. Selection
rules (validation, listing bounds, the fallback plan and the one-time notice) are
unit-tested in `frontend/src/camera_choice.rs`.

## Transport and lifecycle

Rust/WASM calls getUserMedia with audio disabled and bounded video constraints.
The WebView encodes H.264 and sends it through a local encrypted WebRTC
connection to native Rust. Like the screen preview bridge, it binds loopback and
local interfaces because an enumerating WebView cannot reach loopback on Windows
(see `docs/screen-sharing.md`). No pixels or audio cross Tauri IPC. Native Rust
sends compressed video over the authenticated call's existing encrypted WebRTC session;
the SFU forwards without decoding or transcoding. The server can access media
because these hops terminate encryption; this is not end-to-end encryption.
No new application server, JavaScript pipeline or camera library is used.
The local main window's `main-commands` permission allows `camera_prepare`, `camera_open`,
`camera_keepalive` and `camera_stop`. Notification and voice-overlay windows have
no camera command access; camera transport still requires the active call's
authoritative media permissions. The WebView publisher renews its native lease with
`camera_keepalive` as a long-poll: given the budget it last applied, the command
answers when the viewer budget changes or after 1 s (the lease expires after 3 s),
so a returning viewer's demand reaches the encoder without a polling delay.

Camera tracks have separate publisher/relay SSRCs, publication epochs, viewer
leases, recovery feedback and bounded SFU egress queues. Speak permission grants
camera publication. Both ingress and egress check current access, membership,
Speak, server mute and publication state. Deafen (self or server) never stops,
blocks or hides cameras in either direction; you can turn your camera on while
deafened. Screen audio only follows screen subscriptions and is withheld from
deafened viewers.
The wire adds camera_active/camera_epoch and camera_video capability metadata;
old rosters/offers default these to off. Video subscription/feedback kinds default
to screen_video, omitted when serializing screen messages for compatibility.
Deploy the updated backend before enabling cameras in clients.

Camera receiver budgets start at 1.5 Mbit/s and decrease with loss or decoder
pressure. The lowest active viewer budget caps the WebView sender; no viewers
pauses network encoding while local preview continues. This is one common encode,
not simulcast or an aggregate link allocator. Native camera ingress and writes
are bounded. Unlike screens, the SFU answers camera NACKs from a retransmission
cache, deduplicated and capped per receiving connection at 200 packets/second (see
[screen-sharing.md](screen-sharing.md), retransmission cache paragraph); excess
loss relies on the existing keyframe recovery. Remote viewers reuse the screen
reorder/frame-age limits and native WebRTC-to-WebView playback bridge. Screens
retain their existing GPU encode path.
Local screen preview keeps capture alive but does not upload video without remote
viewers. Hiding it also stops local frame assembly and keyframe requests.

The receiver accepts baseline H.264 picture-order modes 0, 1 and 2, including
equivalent constrained-baseline profile identifiers from hardware encoders. It
still enforces coded dimension limits and a reference-picture budget equivalent
to four 4K frames. Smaller camera frames can use up to 16 references (including
the 5–9 reported by the Mac encoder), while 4K remains limited to four. A connected
player awaiting its first decoded frame shows "Waiting for video" and offers
"Copy video diagnostics"; rejected parameter sets appear in those counters.
Rejections identify the specific unsupported profile, invalid SPS field or decoder
budget (reference frames/dimensions), without including encoded data or SDP.

WebView encoders insert no periodic keyframes. Native Rust requests one keyframe
(PLI) when viewers first exist, then only for joins, resumed demand, SFU recovery
requests and local write failures, with a ten-second fallback matching screens. The
former one-second PLI spent a large share of the 1.5 Mbit/s budget on IDRs. The
relay has no periodic tick: a request wakes it through an atomic waker (no lock),
one pinned timer covers the fallback, and both are disabled while nobody watches.
Per-packet relay writes that complete on their first poll arm no timeout timer.

Camera negotiation selects baseline H.264 with packetization mode 1 explicitly.
Equivalent baseline offer profiles are registered exactly as offered; incompatible
profiles are removed before negotiation, avoiding the transport library's MIME-only
fallback. An unsupported camera offer fails with an error instead of publishing
video that the receiver cannot decode.

Capture stops on leaving, switching calls, disconnect/replacement, logout,
window destruction, lost device or expired UI lease. Cancellation stops acquired
tracks even during negotiation; permission requests that complete after cancellation
immediately release their tracks. Initial connection has a ten-second deadline and
prolonged disconnection a ten-second grace period. Camera state is not persisted
or automatically restarted on rejoin. Camera and screen recovery requests use
independent rate limits, with signaling capacity for a full eight-person grid.

The client reserves a native capture lease before requesting camera permission;
an abandoned permission/start attempt expires after 60 seconds. On macOS 12 and
newer, native stop, call teardown and lease expiry also tell WKWebView to stop
physical camera capture, even if its UI polling is suspended. Replacement starts
wait for that shutdown to finish, and delayed stops cannot close a replacement's
camera. Older WebKit versions retain the normal browser track cleanup.

## Platform requirements and checks

Windows requires WebView2 camera permission and H.264 WebRTC encoding/decoding.
macOS requires WKWebView media support; Info.plist declares camera usage and the
bundle entitlement permits camera access. Linux depends on the installed WebKitGTK,
GStreamer camera source and H.264/WebRTC codecs. Unsupported environments fail with
an error; there is no silent microphone capture or software application-server
fallback. Existing STUN/TURN configuration applies to the native remote media hop;
the local camera bridge uses neither.

No physical camera is required for the automated tests:

- Shared wire tests cover camera metadata, separate kinds and legacy defaults.
- Backend tests use real encrypted WebRTC peers and synthetic video packets in
  guild and private calls. They cover simultaneous camera/screen/audio delivery,
  hiding screen without losing camera, independent restart epochs and access fences.
- Native desktop tests send synthetic H.264 packets from an interface-bound
  browser stand-in through the actual camera bridge and onward to a receiving peer;
  they exercise cleanup/leases and permission rejection. Existing H.264
  decode/receive tests cover the common player.
  Receiver regressions cover restoring a hidden stream after a large RTP sequence
  gap and keeping camera congestion feedback within its encoder budget.
- Native lifecycle regressions cover cancellation before negotiation, stale stops,
  replacement during asynchronous camera shutdown, disconnect and pending lease expiry.
- A compiled Tauri ACL regression checks all four camera commands are available
  to the local main window and denied to auxiliary windows and remote pages.
- Camera selection rules are pure Rust tests: stored-preference validation,
  bounded/deduplicated listing, permission-dependent fallback and the one-time
  missing-camera notice. Enumeration, `replaceTrack` switching and hot-plug have
  no automated browser test.

Run the backend tests in WSL with TEST_DATABASE_URL for the dedicated test database
and THISCORD_VOICE_BIND=127.0.0.1:0. Do not import production STUN/TURN configuration
into these loopback tests. CI already runs the ignored PostgreSQL voice tests and
the native desktop tests on its Windows/macOS/Linux matrix.

Physical camera permission prompts, unplug/busy-device behavior, visual quality,
fullscreen/context-menu interaction and an eight-person mixed camera/4K-screen load
still require manual acceptance on Windows, macOS and Linux. Automated packet tests
do not establish those runtime or performance results. A virtual camera selected
as the system default (or chosen in the camera settings) can supply moving test
video on a machine without a webcam. In-app selection, hot-plug refresh and
switching between physical cameras during a call also need that manual acceptance,
including whether each WebView keeps device IDs across restarts.

## Browser cameras

In the `/app` web client the camera button calls `getUserMedia` (video only, up to
1280×720 at 30 fps, `facingMode: "user"` by default) and attaches the track to the
member's own camera m-line with `replaceTrack`, after sending `Camera { active: true }`.
It uses the camera chosen as described in [choosing a camera](#choosing-a-camera).
The browser encodes baseline H.264 itself (see
[browser screen sharing](screen-sharing.md#browser-screen-sharing) for codec
negotiation, `ScreenTarget` bitrate/pause and PLI keyframes); the camera ceiling is
the same 1.5 Mbit/s as the desktop camera. The camera chevron lists the cameras by
label and, on phones and tablets while the camera is on, flips between front and
back cameras (for the rest of that call, until another camera is chosen); switching
replaces the track without a new camera epoch or renegotiation. Your own tile shows a local
preview. A blocked, missing or busy camera shows an error and leaves voice running.
Server mute, lost Speak permission, an ended track, leaving and reconnecting
stop the camera (deafen does not); it is never restarted automatically.

Receiving cameras uses the same grid players and viewing demand as screens. Phone
browsers (iOS Safari, Android Chrome) can publish and watch cameras; Firefox,
Safari and mobile camera behavior still need physical acceptance.
