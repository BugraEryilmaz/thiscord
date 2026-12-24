# Thiscord

Create your own Rust scripting bots with registered `@botname /command args`
handlers, live mention subscriptions, channel text replies and lightweight voice
playback and YouTube video screen sharing. The [bot SDK and echo/music examples](bots/README.md) live in `bots/`.
Create and manage bots in **Server settings → Bots**. The examples find text and
voice channels by name; no channel IDs are needed for uniquely named channels.

The public welcome page provides Windows, macOS Apple Silicon and Linux downloads
from the latest GitHub client release, with a responsive introduction and an
illustrative voice room. See [welcome page build and hosting](docs/welcome.md).

The same client also runs in ordinary browsers at `https://thiscord.com.tr/app/`,
on desktop and phones; see [Web client](#web-client).

English and Turkish are available from the language selector on the login screen
and **Settings → Language** (also in the browser admin dashboard). The first launch
uses the first supported system language, falling back to English. The choice is
saved on this device, survives sign-out/restarts, and updates the UI without a
reload. Overlay and notification windows follow the choice through storage events.
If local storage is unavailable, switching still works for the current window.

Translations live in `frontend/locales/tr.json`, keyed by English source text.
The frontend build generates Rust lookups and checked formatting macros, with
English fallback for unknown text. Use reactive `i18n::t` calls for labels and
`localized_format!` for text with arguments; keep placeholders intact and pass
named arguments explicitly. Shared wire codes, user messages/names, credentials,
and machine-readable diagnostics are never translated. Dates display in the
selected locale and the device's local time zone; wire timestamps stay UTC. Unrecognized server errors use their
stable wire error code in Turkish and retain the request ID. External provider
pages, account emails/recovery web pages, and native OS/tray text remain English.

The home screen includes friends, online presence, friend requests, private text
conversations, group conversations of up to eight friends, and one-to-one or group
voice calls (desktop app or browser). **New group** (or **Add friends** in a 1:1
conversation) opens a friend picker. Use **Add friend** in the top
right to search by part of a display name or username. See [friends and private conversations](docs/friends.md)
for behavior, access rules and current limitations. Private conversations include
revision-checked editing/deletion, typing and private file/image/video attachments.
User menus and Friends offer block/report actions; **Settings → Safety & reports**
contains blocked accounts, submitted reports and authorized review inboxes.
See [safety and reports](docs/safety.md) for consent and evidence boundaries.

**Settings → Notifications** controls sounds, banners, volume and event filters.
Right-click channels or conversations for per-source settings and quick mute;
banners offer snooze and incoming-call actions. Alerts use authenticated server
subscriptions across all accessible chats, with preferences synced between devices.
See [notifications and release announcements](docs/notifications.md).

A browser dashboard at `/admin` provides instance-owner/admin-only CPU/RAM,
backend health, active voice rooms and per-participant network diagnostics.
Click a participant to adjust their connected desktop's audio settings using the
same controls as the desktop app, or download their technical diagnostic logs.
See [admin build, access and deployment](docs/admin.md).
Put accounts on the dashboard's watch list to have their desktop apps report their
next voice joins automatically, sorted into critical, bad-service and clean tabs:
see [automatic voice diagnostic reports](docs/diagnostic-reports.md).
Automatic backend and desktop UI counters support the prioritized
[performance audit](docs/performance-audit.md), without collecting user content.
[Client performance](docs/client-performance.md) has the UI benchmark and its budgets.
Voice, camera video and chat capacity on the 2-vCPU VPS, the load tools that
measure it and the connection limits (`THISCORD_MAX_SOCKETS`,
`THISCORD_MAX_VOICE_CONNECTIONS`) are in [load benchmarks](docs/load-benchmarks.md).

A personal Discord-style application built with Rust: Leptos/WASM inside Tauri,
an Axum backend running in WSL, and locally hosted PostgreSQL managed by Diesel.
HTML/CSS, configuration, SQL migrations and generated WASM JavaScript glue are
supporting assets. No Node.js or handwritten JavaScript/TypeScript is required.

The app includes account registration/login, recovery and verification, profile and
device management, OS-backed desktop sessions, and Google OIDC integration. Local
emails default to ignored `backend/.mail/`; Resend, SMTP and Google use provider
credentials configured in `backend/.env` (see `docs/accounts.md`).
Everyone can upload or remove a profile picture in **Settings > Profile**. Pictures
appear in voice chat and the desktop overlay, with initials when no picture is set.
Click any profile picture in the app to view it enlarged. **Account details** on the
same page changes your username, or your email through a link sent to the new address
(see [changing username or email](docs/accounts.md#changing-username-or-email)).
The bottom account ribbon spans the server rail and channel list, showing your
profile, authenticated socket status, custom status, mute/deafen and settings controls. It expands
during calls with the channel/server name, camera, screen sharing and disconnect controls.
Set a custom status (emoji, short text and an optional expiry) from the ribbon; friends
and fellow server members see it (see [custom status](docs/accounts.md#custom-status)).
The desktop app also shows the game you are playing (for example "Playing Factorio")
to the same audience while it runs. Settings → App behavior turns it off, adds games
from a running-program picker and hides games on that computer (see
[game activity](docs/activity.md)).
Text channels have a toggleable member list (a drawer on phones and tablets) with a
section for each role set to show separately, then Online and Offline, with role
colours and tags, profile cards and member actions (see
[member list](docs/chat.md#member-list-and-profile-cards)). Members can set a
per-server nickname, and role colours tint names in chat, voice and mentions
([role colors and nicknames](docs/permissions.md#role-colors-sections-and-nicknames)).
Thiscord reopens the last server or conversation at launch, servers open at
the text channel you last read there, and the server rail lists the servers you
open most first (fixed for the session), remembered per account on each device;
the DM list puts unread conversations first, then the ones you use most.
Rail icons show unread servers and mention counts, and a server's context menu
can mark it read (see [navigation memory](docs/navigation.md)).
The UI works from the keyboard: **Ctrl/⌘+K** opens a quick switcher for servers,
channels and friends, **Alt+↑/↓** (with Shift: unread only) moves between channels,
**Ctrl+Alt+↑/↓** between servers, **Esc** marks the open channel read and **Ctrl/⌘+/**
lists every shortcut. Lists use arrow keys, dialogs keep and restore focus, and screen
readers get landmarks and polite announcements (see [accessibility](docs/accessibility.md)).
Sidebar controls show immediate hover/focus hints
outside the scroll area. Visible voice channels show participants (n/8, or Full
at capacity) before joining;
clicking a voice channel joins directly while keeping the current text chat open.
Clicking that channel again opens its voice room without reconnecting.
Hover **Voice connected** for brief latency, health and drop diagnostics; click
the channel name in the ribbon to open call controls. Server/channel creation,
server joining and screen-picker dialogs close when clicking their backdrop.

Settings open in a focused modal over the current conversation. Account/app settings
and server settings have separate navigation. Profile, roles and channel permissions
have explicit save/reset controls; closing or switching sections confirms unsaved
changes. Audio changes save automatically, with diagnostics under **Advanced & troubleshooting**.
Use the account ribbon’s gear for app settings or the server-header gear for server
settings. Escape and outside clicks close the modal; keyboard focus stays inside it.

Guild memberships, role hierarchy, channel overrides and the role editor are
implemented. Right-click servers, channels or voice participants for relevant
actions; the browser context menu is suppressed. Server settings sit beside the
server name, and moderation is available through context menus. Channel pins and
notification mutes are saved per account on this device; muted channels hide unread
and mention badges without marking messages as read or changing voice playback.
Participant voice settings adjust local playback volume (0% mutes that person).
Each server has a **Moderation** panel for voice disconnects, server mute/deafen,
moves, timeouts, kicks, bans and unbans, with reasons, audit history and server-side
permission and hierarchy checks.
The server header and context menu offer **Copy invite link** to members with
invite permission: unlimited uses, no expiry, and revocation in **Server settings >
Invite links**. Settings also offer bounded invites, and inviting a username sends
a server invitation that person accepts or declines under Friends → Requests.
Invitation pages open or focus
the installed desktop app or continue in the web client (the primary action on
phones), preserve the invitation through sign-in, and offer the same installers
as the welcome page. A browser may require an explicit **Open the Thiscord app**
click. **Channel organization** supports rename/order, categories and
channel placement without changing permissions. See [guild permissions and
workflows](docs/permissions.md). Installed Windows/macOS/Linux link activation
remains a manual release check.
Verified Free accounts can own one server with two text and two voice channels.
In **Settings > Instance access**, the instance owner can create named tiers,
assign accounts and configure owned-server, channel, member and role limits.
Each server inherits its current owner's limits; larger tiers need not grant
administrator access. Downgrades preserve existing content and restrict new growth.
After verifying an account, run `./run-wsl.ps1 -BootstrapOwner YOUR_USERNAME`
from `backend/`, then open your server’s **Server settings > Roles**. See [permission rules and setup](docs/permissions.md).
Text chat includes persisted history, edits/deletes, unread mentions and authenticated
live sockets. Links in guild and private messages are clickable and open in the
default browser on desktop. Drop images, videos or files onto a text channel, or use the attachment
button, then send them with an optional message. Images and videos open in a
full-window viewer; videos have a play overlay and playback controls. Files and the
download buttons save attachments. Each message supports four files of up to 25 MiB
each. Record voice messages (up to five minutes) from the composer's microphone,
hide text with `||spoilers||` or mark attachments as spoilers, and open a
message's edit history from its "(edited)" marker. See [chat protocol and limits](docs/chat.md). Desktop voice channels
use native Rust audio, independent speaker volume controls and a Rust WebRTC SFU.
The browser web client joins the same voice channels and private calls with the
browser's own microphone processing and WebRTC (HTTPS required for the microphone),
with per-speaker volume up to 200%, microphone boost, device tests, the soundboard,
connection diagnostics, focused-tab shortcuts and optional browser notifications.
It also watches and publishes cameras and screen shares (screen sharing needs a
desktop browser; tab or system audio needs Chrome or Edge); see
[browser screen sharing](docs/screen-sharing.md#browser-screen-sharing).
Global shortcuts, the overlay and native audio processing remain desktop-only. See [browser voice](docs/audio.md#browser-voice).
Open **Settings > Voice & audio** to select devices and test audio, then join a
voice channel. Calls adapt to weak connections by default: congestion lowers the
microphone bitrate, packet loss adds Opus deep redundancy, and incoming voices use
Opus neural enhancement. See [audio setup, networking and remaining checks](docs/audio.md).
The voice dock's **Soundboard** button plays sounds for everyone in the call: four
built-in sounds (cricket, clap, sad horn, ba dum tss) plus up to 24 a server uploads in
**Server settings > Soundboard** (Manage server). The Use soundboard permission
controls who can play them, and right-clicking a participant offers a local
**Soundboard volume** for that person (0% mutes). See [soundboard](docs/soundboard.md).
**Huddles** split a voice channel into up to four private sub-calls without anyone
reconnecting: plan them in the voice dock's Huddles planner (drag people or press
1–4), then split and regroup with one button or a recordable global shortcut. It
needs the Split voice into huddles permission. People with Move members can also
drag someone in the sidebar onto another voice channel. See [huddles](docs/huddles.md).
Missing saved audio devices immediately fall back to the system default for that
direction on join or recovery, preserving the other selection and saved preferences.
Other device failures retry selected devices three times, then system defaults
three times; the voice bar reports recovery and the devices actually opened.
Windows can list possible conflicting audio-session processes after retries fail.
Desktop clients have an opt-in **Settings > App behavior > Keep Thiscord running when
I close the window** preference, saved on this computer. Closing hides the window
while calls and screen sharing continue. Use the Thiscord system tray icon
(Windows/Linux) or menu-bar icon (macOS) to **Open Thiscord** or **Quit Thiscord**.
Launching Thiscord again restores the running client, including when minimized or
hidden in the tray, instead of opening a second instance.
On macOS, clicking the Dock icon also restores the window. Linux minimizes to the
taskbar as well, keeping a recovery path on desktops without a tray host. Tray creation failures
disable the preference for that run. With the setting off, closing exits the app.
The main window reopens at its last size, position and maximized state on this
computer (`window-state.json` in the app config folder); if that monitor is gone or
the window would be off screen, it moves fully onto a present monitor. The voice
overlay and notification banners keep their own placement.
Ctrl/⌘ + `=`/`-`/`0` or **Settings > Appearance > Zoom** zoom the desktop app
between 50% and 200%, saved on this computer (see [accessibility](docs/accessibility.md#visual)).
The voice bar shows recent quality observations; Voice & audio has advanced
[voice-quality diagnostics](docs/audio-quality.md) for local buffering, timing,
clipping and packet handling. Metrics work without logging or recording audio.

Optional rotating audio diagnostics are off by default. Turn on **Settings > Voice & audio > Advanced & troubleshooting > Enable diagnostic logging** before reproducing a failure, then use **Open
diagnostic logs** to share the `audio-diagnostics*.jsonl` files. The preference
persists on this computer; disabling logging keeps existing files. Logs contain
technical events, not voice recordings or credentials, and are never auto-uploaded.
Voice failures include safe transport error categories, audio processing stages and
request IDs for correlation with backend logs; see [disconnect diagnostics](docs/audio.md#native-voice-connection-diagnostics).
If an older voice client triggers a slot compatibility transition, updated desktops
automatically reconnect after a brief interruption instead of requiring a manual join.
Server deploys and restarts do not end calls: the server says it is restarting and
desktop and web clients rejoin on their own with mute/deafen kept, showing a calm
"Reconnecting…" and offering to resume a paused screen share or camera. A lost
network path or expiring TURN credentials restart ICE in place first
([restarts.md](docs/restarts.md)).
Desktop calls and voice rooms show simultaneous webcams and screen shares in a
grid sized to each stream's shape, with local previews, live quality labels
(e.g. 1080p · 30 fps), focus, drag-to-rearrange, fullscreen and hide/restore.
The camera button uses the webcam chosen in Settings > Voice & audio > Camera or
the chevron beside it (system default unless chosen; up to 720p/30); right-click a
participant for separate voice and screen-audio volume/mute controls. Deafen
affects audio only: your screen share and camera keep running (and can be started
while deafened), and you keep seeing others' video while their audio is silent.
Camera publishing requires WebView H.264/WebRTC and device permissions. Screen sharing
works on Windows, macOS 12.3+ and Linux (xdg-desktop-portal + PipeWire) with
native capture, GPU hardware H.264 encoding and system audio that excludes
Thiscord's own playback. See [cameras and hardware-free tests](docs/cameras.md) and
[screen sharing requirements](docs/screen-sharing.md) for limits and platform checks.
For echo troubleshooting, Voice & audio can save a 60-second local debug recording
of playback, raw microphone and outgoing audio, with metadata for offline DSP replay.
Voice activation uses sustained energy before automatic gain, hysteresis and a
60 ms pre-roll delay to retain short quiet onsets. Push-to-talk bypasses the
automatic gate and its delay. See [activation behavior and limits](docs/voice-activation.md).
Quiet microphones can use the saved Microphone boost control (1×–10×, default 1×)
in Audio & voice to amplify audio before activation and automatic gain.
Noise suppression in Voice & audio offers Sonora, DeepFilterNet3, RNNoise and
GTCRN, with a shared Light/Balanced/Strong/Maximum strength setting; see
[models, strengths and measurements](docs/noise-suppression.md) and the
[DeepFilterNet3 integration](docs/deep-filter.md).
Experimental neural residual echo estimation is also available, independently
of denoising. Its model is bundled with native clients; enable echo cancellation
and the neural estimator to try it. See [setup and measured results](docs/voice-isolation.md#neural-residual-echo-estimator-extension-2026-10-02).
The main screen lists joined servers in a left rail. Use **+** (verified instance
owner/admin) to create a server with an optional password (it starts with a text and a
voice channel), or **Join** with a server
ID and password. Server selection shows its ID and permission-filtered channels.
See [account setup and security](docs/accounts.md). Liveness/readiness, request IDs,
shared API contracts and Diesel migrations underpin the backend. Remaining media
and chat work is tracked in [TODO.md](TODO.md). Contributor rules are in [AGENTS.md](AGENTS.md).

## Layout

Exactly three Cargo packages share a root lockfile:

| Directory | Responsibility |
| --- | --- |
| `frontend/` | Leptos `thiscord-ui` WASM binary and native `thiscord-desktop` Tauri binary |
| `backend/` | Axum API, Diesel pool, schema and migrations; run in WSL |
| `shared/` | Portable Serde communication contracts used by both sides |

Desktop voice includes a participant overlay with green speaking rings while
Thiscord is out of focus. Hover your own entry for mute/deafen controls; other
areas pass clicks through. Settings → Shortcuts & overlay chooses its corner,
display and edge distances, lets you drag it in positioning mode, and adds an
optional hide/show button. Global shortcuts toggle mute/deafen (Ctrl+Shift+M /
Ctrl+Shift+D by default) and, once set, hide/show, rotate corners or unlock the
overlay. Use windowed or borderless games. See [overlay behavior and platform limits](docs/audio.md#in-game-voice-overlay).

The root defaults to `shared` so plain `cargo check` needs neither desktop system
libraries nor PostgreSQL headers. Select other packages explicitly.

## Prerequisites

Install [Rust](https://rustup.rs/) separately on Windows and inside WSL.
`rust-toolchain.toml` pins Rust 1.98.1 (the latest stable release at this update),
rustfmt, Clippy, rust-analyzer and the WASM target. The exact pin keeps desktop
and WSL builds reproducible; update it when adopting a newer stable release.
Keep Windows and Linux build artifacts separate.
The workspace Cargo configuration increases compiler stack size for Leptos builds
on Windows. If Trunk rejects an inherited `NO_COLOR=1`, unset it or use
`$env:NO_COLOR = "true"` in PowerShell.

Install [Tauri platform prerequisites](https://v2.tauri.app/start/prerequisites/)
on each desktop host: MSVC C++ tools and WebView2 on Windows, Xcode tools on
macOS, and WebKitGTK/GTK development libraries on Linux. Native attachment downloads
require macOS 11.3 or newer. Build desktop releases
on their respective OSes. This template targets all three; runtime verification,
installer packaging, icons and signing remain roadmap work.
Native audio also needs CMake and a C compiler for bundled libopus; Linux needs
`libasound2-dev` and `pkg-config`. macOS uses CoreAudio and Windows uses WASAPI.
The native path accepts 8-384 kHz PCM devices with 1-32 channels and converts
capture/playback to the internal 48 kHz pipeline. Hardware acceptance,
macOS runtime and public STUN/TURN deployment remain open; see docs/audio.md.

Install frontend tools on the desktop host:

```sh
cargo install trunk --locked
cargo install tauri-cli --version 2.12.0 --locked
```

## Backend in WSL

Production hosting is documented in [VPS deployment and backups](docs/vps.md).
After the VPS cutover, the local `thiscord` database is a read-only rollback copy;
`thiscord_test` remains available for local integration tests.

For direct HTTPS with the existing Let's Encrypt certificate, see
[HTTPS setup and certificate renewal](docs/https.md).

The existing local PostgreSQL installation is **PostgreSQL 17 in `kali-linux`**,
cluster `17/main`, listening on `localhost:5432`. The application database and
role are both named `thiscord`; the separate test database is `thiscord_test`.
The role is not a superuser and cannot create roles or databases.

Credentials have been generated and saved only in ignored `backend/.env`.
Do not overwrite it with the example file. PostgreSQL is configured to start
with systemd in that WSL distribution; starting WSL is still required.

Start directly from PowerShell (the launcher uses Kali's Rust installation and
a separate Linux build directory):

```powershell
cd C:\thiscord\backend
.\run-wsl.ps1
# Apply migrations and exit:
.\run-wsl.ps1 -MigrateOnly
```

Or use **Tasks: Run Task > Backend: run in WSL** in the native VS Code workspace.
Plain `cargo run` in a Windows terminal launches a Windows executable; it does
not automatically run the backend in WSL.

To work interactively in WSL, from PowerShell:

```powershell
wsl -d kali-linux
```

Then in WSL:

```sh
source ~/.cargo/env
pg_lsclusters
# If the cluster is stopped:
sudo pg_ctlcluster 17 main start
export CARGO_TARGET_DIR="$HOME/.cache/thiscord-target"
cd /mnt/c/thiscord/backend
cargo run -p thiscord-backend --locked
```

Startup connects to PostgreSQL and applies pending embedded migrations. A
configured but unreachable database or failed migration prevents startup.
Ctrl-C or SIGTERM shuts down gracefully. To apply migrations without serving:

```sh
cargo run -p thiscord-backend --locked -- --migrate-only
```

```sh
curl -i http://localhost:3000/api/v1/health
curl -i http://localhost:3000/api/v1/ready
```

Liveness returns `{"status":"ok"}` even without a database. Readiness queries
the `instance` table and returns HTTP 200 with a stable installation ID and UTC
check timestamp, or HTTP 503 with a safe API error. Every response includes a
server-generated `x-request-id`, also included in errors and request logs.
The account UI connects to this same backend.

The legacy `public` and `tower_sessions` schemas were reset after a full backup.
The backup is retained in Kali at
`/var/backups/thiscord/legacy-20260927T105457Z.dump` (root-only). It contains the
previous tables/data, including 523 user rows and 7 sessions. No other database
was reset. See [database operations](docs/database.md) for inspection, restore,
new-machine setup and test instructions.

The first migration creates one `instance` record with a UUID and creation
timestamp; the second adds accounts, identities, sessions, email and OAuth state.
The third adds instance ownership, guild membership, roles, channels and overrides.
The fourth adds optional Argon2id-protected server joining.
The fifth adds messages, durable chat events, read markers and expiring presence.
Add subsequent models
with Diesel, from `backend/`:

```sh
diesel migration generate create_users
# Implement up.sql and down.sql before applying.
diesel migration run
diesel print-schema > src/schema.rs
```

The installed/CI Diesel CLI version is 2.3.13. Its `diesel.toml` configuration
updates `schema.rs` after migrations. Keep `up.sql`, `down.sql` and generated
schema changes together. Rollbacks are destructive and are not run on startup.

## Frontend

Start the WSL backend, then in a native Windows terminal:

```powershell
cd C:\thiscord\frontend
cargo tauri dev
```

On macOS/Linux, also run `cargo tauri dev` from `frontend/`, with access to the
backend. For the web client, use `trunk serve` and visit `http://127.0.0.1:1420`;
Trunk proxies `/api/` and the sockets to `localhost:3000`, so development is
same-origin like production (the backend's `ALLOWED_ORIGINS` must include
`http://127.0.0.1:1420`). Web sessions use an HttpOnly cookie the page cannot read;
desktop sessions use the OS credential store. Restart an existing backend and
desktop process after updating.

### Web client

The web build of the same Leptos UI is served at `/app/` (for example
`https://thiscord.com.tr/app/`). It targets current Chrome, Edge, Firefox and
Safari on desktop, Android and iOS/iPadOS. It covers sign-in (password and Google),
servers, channels, direct messages, friends, attachments, search, settings and
invitations; phones get a one-pane layout with a back button, long-press context
menus and full-screen settings. It shares screens (desktop browsers) and cameras
and watches both in the call grid. Global shortcuts, the in-game overlay, close-to-tray, native notification windows and installable updates
remain desktop-only; the web client shows **Get the desktop app** in Settings. It
has no service worker or offline mode. See [web client](docs/web.md#web-client).

Windows normally reaches WSL via `localhost:3000`; if forwarding is unavailable,
configure WSL networking and `BACKEND_BIND` deliberately. Remote machines need a
reachable backend address. Set the compile-time UI URL before starting Trunk/Tauri:

```powershell
$env:THISCORD_API_URL = "https://thiscord.com.tr"
cargo tauri dev
```

On macOS/Linux: `THISCORD_API_URL=https://api.thiscord.com.tr cargo tauri dev`.
This is a planned hostname, not a deployed API. Configure DNS, TLS, routing and
firewall access first. Align backend `ALLOWED_ORIGINS` and Tauri `connect-src`
with the endpoints in use. Development CSP currently allows only the local API;
add the remote origin there for remote development.

Run `cargo tauri build --no-bundle` in `frontend/` for a native release executable.
Installer bundling is disabled until metadata/icons and signing are configured.
The Tauri manifest lives directly in `frontend/`, avoiding a fourth `src-tauri`
package. Always run the Tauri CLI from that directory.

### Styling with Tailwind CSS

Tailwind CSS 4.3.3 is pinned in `frontend/Trunk.toml`. Trunk downloads the
standalone CLI on the first build, compiles `frontend/style.css`, and links the
generated stylesheet into the app. No Node.js/npm installation, extra terminal,
or JavaScript configuration is needed. The first build needs network access to
download the CLI; subsequent builds can reuse Trunk's tool cache.

Use the usual `trunk serve`, `trunk build`, or `cargo tauri dev` commands from
`frontend/`. Trunk rebuilds the stylesheet when frontend sources change;
`trunk build --release` also minifies the CSS. Tauri's existing build hook runs
that release command and embeds the generated assets.

Write utility classes directly in Leptos `view!` markup. `style.css` explicitly
scans `src/**/*.rs` and `index.html`; add `@source` entries there if components
move elsewhere. Keep conditional classes as complete strings (for example,
`"text-red-500"`), rather than assembling fragments with `format!`.
Shared color tokens live in its `@theme` block and produce utilities such as
`bg-brand`, `bg-surface`, and `text-content`.

Settings → Appearance lets each device start from a theme (five dark ones and
the light Daylight) and then change any of 15 colors: seven backgrounds, text,
secondary text, links, the accent, and the speaking, online, warning and danger
colors. The choice is saved on the device as a theme code that can be copied
and pasted elsewhere. `frontend/src/appearance.rs` lists the tokens and sets
them as `--color-*` variables on `<html>`.

Use those variables, never fixed hex values, so new UI follows the user's
choice. For translucent highlights and borders use the `--tint-N` variables
(N% of the strongest text color) instead of `#ffffffNN`. Accent shades come
from `--color-brand` through `color-mix`, and text on solid `bg-brand` fills
uses `--color-on-brand`. `--color-white` is the strongest text color, so
`text-white` and `bg-white/10` darken on light themes. Tailwind's red, amber,
emerald, sky, indigo and slate shades are only remapped once a related color
changes, except the status text utilities below.

The design-system block near the top of `style.css` defines the shared corner
radii, elevation (`--shadow-1` to `--shadow-3`, softened on light themes), the
56 px pane header height and per-theme status inks (`--success-ink`,
`--speaking-ink`, `--warning-ink`, `--danger-ink`). `text-emerald-*`,
`text-amber-*`, `text-red-*` and `text-white/50`–`/70` render with those inks or
the secondary text color, so status and secondary text meet WCAG AA on every
preset. Titles use the bundled Bricolage Grotesque display face
(`font-display`, shared with the website); UI text stays on the system face.
The default accent is Iris (`#9a48ec`); Blurple and the other presets remain in
Settings → Appearance.

See [Tailwind source detection](https://tailwindcss.com/docs/detecting-classes-in-source-files)
and [Trunk's asset pipeline](https://github.com/trunk-rs/trunk/blob/v0.21.14/guide/src/assets/index.md).

## Validation

### VS Code workspaces

Open these files in separate VS Code windows:

```sh
code --new-window thiscord-leptos.code-workspace
code --new-window thiscord-native.code-workspace
```

- **Leptos** analyzes `frontend/src/app.rs` and the shared contracts for
  `wasm32-unknown-unknown`. Its explicit Cargo commands build only `thiscord-ui`
  and its dependencies, including the procedural macros needed for `view!`.
- **Native** analyzes the backend, shared crate and Tauri launcher on the host
  target, with the `desktop` feature enabled. Edit `frontend/src/desktop.rs` here.

Both show the repository root so workspace manifests and documentation remain
accessible. Their analysis targets are intentionally different; edit the UI in
the Leptos window. Both editors, Trunk, Tauri and terminal Cargo builds share the
intermediate cache configured in `.cargo/config.toml`: `${CARGO_HOME}/thiscord`
(normally `~/.cargo/thiscord`). Final executables stay in each checkout's `target`
directory. This prevents a full compiler cache per T3 worktree or editor window.
Cargo serializes builds using that cache. See [build cache configuration](docs/ci.md)
for fixed parallel slots, CI isolation, storage budgets and preview-first cleanup.
Development/tests keep line-number backtraces and incremental compilation; CI
disables incremental state and reports build storage after each job.

Native checks require Tauri platform dependencies and PostgreSQL client development
libraries on the host running rust-analyzer. The backend still runs in WSL as
documented above. When opening the native workspace in WSL, install Linux Tauri
dependencies as well, since that workspace checks the launcher too. If using
both Windows and WSL, use separate Cargo homes and set WSL's `CARGO_TARGET_DIR`
to a Linux-only path for final outputs, as shown above. The intermediate cache
automatically follows the host's Cargo home; no editor target-directory override
is needed.

After switching workspaces, run **rust-analyzer: Restart server** if diagnostics
from the previous target remain. The original `thiscord.code-workspace` is
replaced by these two files.

### Command-line checks

For interactive voice testing without other people, the instance owner can
right-click a voice channel and choose **Voice test bots…**. Add multiple bots
with distinct microphone loops and good, low-bandwidth, lossy or unstable media
profiles; edit the normal voice settings by clicking them in `/admin`. Bots run
the desktop audio engine, including RED/DRED, noise/echo processing and diagnostics,
with twelve English/Turkish speech loops (quiet room, fan, keyboard, café, traffic
and rain), repeatable noise/echo scenarios and virtual PTT. Backend `run.sh` builds
the headless companion automatically. Bots also watch
cameras and screen shares (including shared audio), decode video, and report
receiver feedback and counters.
See [voice test bots](docs/voice-bots.md) for permissions and simulation limits.

For desktop/Pi voice capacity measurements from another machine, use the
[Rust voice load generator](docs/voice-load.md). It includes a disposable test
server and Mac instructions; measured capacity on real hardware remains pending.

```sh
cargo fmt --all -- --check
cargo test -p thiscord-shared --locked
cargo check -p thiscord-frontend --bin thiscord-ui --target wasm32-unknown-unknown --locked
# In WSL with libpq-dev:
cargo clippy -p thiscord-shared -p thiscord-backend --all-targets --locked -- -D warnings
cargo test -p thiscord-shared -p thiscord-backend --locked -- --include-ignored
# On a desktop host, from frontend/:
trunk build
cargo check -p thiscord-frontend --bin thiscord-desktop --features desktop --locked
```

Use Clippy with the same package/target/features. Do not build all workspace
features for WASM: backend and native launcher are native programs.

PostgreSQL integration tests load `TEST_DATABASE_URL` from the environment or
`backend/.env`, require a database name ending in `_test`, and create/drop only
a uniquely named test schema. They are ignored in a normal `cargo test`; use
`--include-ignored` to require them. Missing database configuration then fails
the test rather than silently skipping it.

[CI](.github/workflows/ci.yml) runs formatting, shared/backend Clippy and tests
against PostgreSQL 17, a generated-schema check, and a release WASM/Tailwind
build. A Windows/macOS/Linux matrix lints and builds native executables with
those web assets embedded, then uploads them as artifacts. Independent native audio
jobs run on all three platforms. CI runs on pull requests, pushes to `main`, and
manual dispatch; feature-branch pushes do not duplicate PR runs. Tagged client
releases build Windows x64, Linux x64 and macOS Apple Silicon installers alongside
checks once the WASM assets are ready. Publication waits for every check and build.
See [CI caching and runner setup](docs/ci.md). Clients check automatically
but install/restart only on request. See [release setup and signing secrets](docs/releases.md)
before pushing the first `client-vMAJOR.MINOR.PATCH` tag. GUI/installer smoke tests
and macOS runtime verification require their respective hosts; services are not deployed.

Shared transport conventions are described in [docs/api.md](docs/api.md).
Cargo currently reports an upstream future-compatibility warning in
`proc-macro-error2 2.0.1`; it does not block the pinned toolchain.

References: [Leptos CSR](https://book.leptos.dev/getting_started/index.html),
[Tauri + Leptos](https://v2.tauri.app/start/frontend/leptos/),
[Axum](https://docs.rs/axum/latest/axum/),
[Diesel](https://diesel.rs/guides/getting-started).


Guild chat supports reply previews and original-message navigation, emoji
reactions from a Unicode palette, an emoji picker, pasted attachments, per-channel
drafts, grouped messages with profile pictures, a "New messages" divider, moderator message pins, and safe Markdown with code blocks. Search
the current channel or DM inline with Ctrl+F (Cmd+F on macOS), then click a match
to jump to its original in history. See [chat](docs/chat.md) and [search](docs/search.md), including
the private safety branch integration checks still required for this P1 batch.
