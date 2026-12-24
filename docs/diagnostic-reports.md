# Automatic voice diagnostic reports

An instance owner or admin can put accounts on a **watch list** in `/admin`.
A watched account's desktop app then reports its voice joins by itself: every
attempt of the next join, the first minutes of the call, and a background network
and machine probe. Reports arrive in `/admin` sorted into three tabs. The watched
person is not asked to do anything and sees no prompt.

This exists for the case "one friend keeps dropping and we cannot tell whether it
is the network, the PC or the app" without asking that friend to run tools.

## What a report contains

Technical values only (`shared/src/diagnostics.rs`, `Report`):

- **Timeline**: the desktop's voice connection events for the episode, the
  same records as the local diagnostic log ([audio.md](audio.md#native-voice-connection-diagnostics)),
  with times relative to the first join attempt. Only the names in
  `EVENT_NAMES` are recorded, and the server stores only those: an event added
  to the log later is not reported until it is listed there, and voice
  messages, the soundboard and per-stream quality are not part of a report.
  Of an event's details only technical values are kept: numbers, booleans and,
  in the fields listed in `CODE_FIELDS` (failure reasons, stages, states,
  request ids), short codes of at most 40 letters, digits, `_` and `-`. Any
  other string is removed, on the device and again on the server
  (`technical`), so an address, a host or device name, a URL, a token or free
  text is not part of a stored timeline, and a text field an event gains later
  is not reported until it is listed.
  `voice_quality` is reduced to round trip, loss and the uplink network block.
  Two events exist for reports: `voice_candidate` (`kind`: `host`, `srflx`,
  `prflx` or `relay`, nothing else) and `voice_ice_state`.
- **Network probe**, one summary per 10 seconds, starting up to two minutes
  before the join:
  - `gateway`: echo to the gateway of the adapter that routes to the voice
    server (Windows only), timed by the system;
  - `server`: echo to the instance's STUN host, which is the voice server when
    STUN runs on it (Windows only), timed by the system;
  - `stun`: a STUN binding per second on one long-lived UDP socket, timed by the app;
  - `fresh`: one STUN binding every five seconds on a **new** UDP socket; `lost`
    counts first packets that got no answer within a second.
- **Machine probe**, one summary per 10 seconds: how late a 20 ms sleep woke up
  on a plain thread and on the async runtime that drives the media transport,
  and on Windows the machine's CPU, the app's CPU share and memory load. On
  Windows the runtime's timers normally wake 10–15 ms late outside a call; only
  250 ms or more is a finding. From 0.1.72 that runtime has the audio worker's
  raised priority, so a late plain thread with an on-time runtime means the PC was
  busy but voice kept running; both late suggests the whole app was stopped. Before,
  both were normal-priority threads and were late together.
- **Activity marks**: the matched display label of a detected game or launcher
  (for example `League of Legends`), only when the user allows activity
  detection, and never for a game the user hid. For a game the user added
  themselves this is the name they gave it, the one their friends already see.
  One launcher, `Riot Client`, is named in reports only and is never shown to
  friends. A League match adds `· in match`. Process names stay on the device.
  Switching detection off or editing the game lists forgets the labels marked
  before.
- **Environment**: adapter kind of the route to the voice server (`ethernet`,
  `wifi`, `cellular`, `tunnel` or `other`; Windows only), logical CPU count,
  whether activity detection is on.

Never included: audio, messages, tokens, SDP, ICE or TURN credentials, IP
addresses, hostnames, device names or process names. Probe targets are resolved
on the device and are not written to the report.

## Lifecycle

1. The owner saves usernames in **Voice reports → Watch list** (at most 50).
2. A desktop app asks `GET /api/v1/diagnostics/directive` on each voice join and
   remembers an enabled answer in `voice-report.json` in its configuration
   directory for seven days, so later launches probe from startup. The session
   token stays in memory. While the answer is unknown, the join is recorded in
   memory and discarded if the account turns out not to be watched, or after 15
   seconds without an answer. The directive carries the `host:port` of
   `THISCORD_STUN_URL`; without it the STUN and server probes stay off.
3. The directive names the watched account, and everything the app records,
   remembers and has not yet sent belongs to that account. Signing out, an
   answer that names another account and an answer of "not watched" delete all
   of it, in memory and on disk, and unsent reports are also deleted when the
   remembered answer has expired. A report is uploaded only with a session token
   whose own directive answer named that account, so a failed directive request
   delays uploads until a later join's request succeeds.
4. An **episode** opens at the first join attempt and closes when the call has
   stayed connected for the observation window (180 seconds), when the attempts
   end (the user left or the client gave up), or after 15 minutes of retrying.
   A new join within 45 seconds of the last attempt, by hand or by the app's
   retry, continues the same episode, so someone who keeps rejoining is judged
   as one episode with several attempts. A reconnect after that opens a new one.
5. The report is written to `diagnostics/reports` in the app's local data
   directory (at most five files, each named after the account it belongs to
   and sent only under that account) and sent with `POST /api/v1/diagnostics/reports`.
   A report the server refuses for good is deleted; one that could not be sent
   is retried at the next join. Sending an episode again, as after a lost
   answer, succeeds without a second stored report.
6. Removing an account from the watch list stops its reporting at its next join
   and keeps the reports already stored on the server. Reports still waiting on
   the device are deleted there.

Only the native desktop app reports. The `/app` web client and bots do not.
Clients older than the first release with this feature ignore the watch list.

## Classification

The server classifies at upload and again whenever a report is opened, with the
pure function `classify` in `shared/src/diagnostics.rs`. The overall severity is
the worst finding's.

| Tab | Meaning | Findings |
| --- | --- | --- |
| **Critical** | The user could not get or keep a working call. Check now. | never connected; two or more failed attempts; two or more drops; 20 s or more until voice worked |
| **Bad service** | The call worked, poorly. Check soon. | one failed attempt; one drop; 5 s or more until voice worked; ICE gathering or signaling of 3 s or more; ping median ≥ 150 ms or spike ≥ 400 ms; jitter median ≥ 30 ms; uplink loss median ≥ 2 % or peak ≥ 8 %; an unplanned ICE restart; a signaling recovery; a probe or machine finding below |
| **Clean** | Nothing wrong. Kept as information. | may carry notes: the network changed, or events were dropped |

Leaving, being moved by a moderator, a server restart and being replaced by
another connection are not faults. The hourly relay-credential ICE restart is
not counted.

Probe and machine findings name the nearest bad hop. An echo column counts
only when its hop answered at least once: it is empty where the system offers
no echo and all lost where a router or server ignores them. A hop clears the
ones behind it only when it was measured fine on 20 or more samples.

| Finding | Rule | Points to |
| --- | --- | --- |
| Local network | gateway echo loss ≥ 2 % (of ≥ 20) or worst ≥ 150 ms | Wi-Fi or LAN |
| Internet path | gateway fine; server echo loss ≥ 2 % or worst ≥ 300 ms | the line or route |
| UDP delayed | server echo fine; kept-socket STUN loss ≥ 2 % or worst ≥ 300 ms; timers on time | UDP shaping or filtering |
| Unstable path | the server echo or kept-socket STUN was bad as above, but the hop before it was not measured fine | somewhere between the device and the server |
| App starved | a 20 ms sleep woke 250 ms or more late | the PC was too busy to run the app on time |
| New connections delayed | kept socket fine on ≥ 20 samples; ≥ 20 % of new sockets (of ≥ 5) lost their first packet | firewall, security software or router connection tracking |
| High CPU / memory | CPU ≥ 90 % in three windows; memory load ≥ 95 % | the machine |

Thresholds live in `thiscord_shared::diagnostics::thresholds`. Stored reports
are judged with the current rules when opened; the tab a report is listed under
is the one computed at upload.

## Admin panel

**Voice reports** in `/admin` has the watch-list editor, the three tabs with
counts, a report dialog (findings with hints, attempts with ICE gathering
breakdown, call quality, probe and machine windows, activity, the server's view
and the raw timeline) and **Recent voice connections**.

**Recent voice connections** is the server's own record of the last 200 voice
media connections of people (bots excluded): answer time (offer sent to answer
received), time to connected media, end reason and stage, ICE restarts, and the
range of round trip and microphone jitter. It lives in memory, covers one
backend process and resets on restart. The records overlapping an episode are
stored with the report as its **server view**.

## API

All JSON, bearer-authenticated, `Cache-Control: no-store`.

| Route | Who | Body / result |
| --- | --- | --- |
| `GET /api/v1/diagnostics/directive` | any signed-in person | `Directive` |
| `POST /api/v1/diagnostics/reports` | a watched account | `Report`, at most 256 KiB → `204` |
| `GET /api/v1/admin/voice-reports/watch` | owner/admin | `WatchList` |
| `POST /api/v1/admin/voice-reports/watch` | owner/admin | `WatchUpdate` → `WatchList` with unknown names |
| `GET /api/v1/admin/voice-reports?severity=&after=&limit=` | owner/admin | `ReportPage`, newest first |
| `GET /api/v1/admin/voice-reports/{id}` | owner/admin | `ReportDetail` |
| `GET /api/v1/admin/voice-connections` | owner/admin | `VoiceConnection[]`, newest first |

Uploads from accounts that are not watched get `403`; a larger body or a report
that fails validation gets `400`. An account may upload 20 reports an hour. The
server keeps the newest 100 reports per account and deletes reports older than
30 days at every upload and before every admin read. Admin routes use the same current-session and
instance-role checks as the other `/admin` routes ([admin.md](admin.md)); guild
roles do not qualify. Deleting an account deletes its watch entry and reports.

## Limits and privacy

- A report holds at most 500 events, 120 probe windows of each kind and 32
  activity marks. Events that do not fit are counted in `dropped_events`.
- The probe sends about three small packets a second while an account is watched
  and the app is open, in a call or not. It stops when the account leaves the
  watch list. While the user's own diagnostic log is on, each window is also
  written there as `network_probe` and `machine_probe`.
- Echo probes need Windows. On macOS and Linux the two echo columns are empty
  and the STUN and lateness probes still run. The STUN probes use IPv4 only.
- Watching is a decision of the instance owner or admin. The reports show when a
  person joined voice, how their connection behaved, and which known game or
  launcher was detected if they allow detection. They are visible to instance
  owners and admins only.
- The watch list and the stored reports are in PostgreSQL
  (`diagnostic_watches`, `diagnostic_reports`). The recent-connections list and
  the admission of uploads assume one backend process.
