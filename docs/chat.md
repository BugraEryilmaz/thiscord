# Text chat and sockets

Select a text channel from a server's channel list. Guild and private messages
automatically turn HTTP/HTTPS URLs and bare domains (using HTTPS) into clickable
links. Desktop links open in the default system browser; browser-preview links
open in a new tab. Surrounding punctuation stays outside the link. Markdown supports emphasis, lists, quotes, inline code and fenced code blocks.
Raw HTML is displayed as text; image Markdown displays its alt text without remote
image requests. Parsing is limited to 4000 characters, 16 levels and 16000 events. Non-web schemes and
URLs containing credentials are not linked or accepted by the desktop opener.
Type `@` in the guild chat composer to search members by server nickname, public
profile name or username, including offline members. Suggestions show the server
name (nickname or profile name) in the member's role color and the unique
`@username`; selecting one inserts the username used by existing mentions.
Mention chips of listed members show `@` and their server name in a tint of their
role color, with the `@username` as tooltip; other mentions show the text as written.
Use Up/Down and Enter/Tab, or click a suggestion; Escape dismisses the picker.
Shift+Enter still inserts a newline. Completion also works when editing messages
and at the caret in the middle of a draft. Server views show server names (the
nickname when set, otherwise the profile display name); older server responses fall
back to usernames. Message authors are shown with their current server name and
role color from the member list, so nickname and role edits apply to loaded history
without a reload; each message also carries the name at delivery time.

The `mention_suggestions` chat action takes `guild_id`, `channel_id` and `query`
(at most 64 characters). It requires current guild membership and channel view/send
permissions. It returns at most eight public identities, matching literal,
case-insensitive substrings of nicknames, profile names or usernames, with prefix
matches of the shown name or username first. Queries are debounced and stale responses are discarded on draft, channel,
session or access changes. Deploy the backend before the new client.
Mentioned messages are highlighted; channel badges show unread counts and
an `@` for unread mentions. Online/typing indicators describe people viewing the
same channel, not deployment-wide availability. Voice uses its separate media transport.

Server channels and private (1:1 and group) conversations share one frontend
implementation of the composer, pending sends, attachment queue and message rows,
over their separate wire APIs. Replies, reactions, pins and mentions exist only in
channels; private conversations do not offer them.
The composer shows sending/failed states. The conversation header shows the
connection state while it is not connected, and transient errors (a failed send,
reaction or download) for about five seconds or until the next success;
successes are announced to screen readers only. Messages hold up to 4000 characters,
counted as the server counts them (Unicode scalar values, not UTF-16 units).
Nothing is cut off: within 200 characters of the limit the composer shows how many
are left; over it, a red notice says how much too long the text is and Send (or
Save, when editing) waits until it is shortened. Retry reuses the original client UUID,
so a response lost after commit cannot create a duplicate. Unsent drafts are kept
in memory per channel and private conversation while you switch between them; they
are cleared on sign-out and never persisted to disk. Pending sends stay with the
open channel. Paste (Ctrl+V) files or screenshots into the composer to queue them
as attachments; text pastes normally. The emoji button inserts at the caret.
In an empty composer, Up Arrow edits your newest message. In the composer,
Escape first cancels a pending reply, then an edit (restoring the unsent draft),
and otherwise marks the channel read. Reply moves focus to the composer. Opening
a channel or conversation with a mouse click focuses its composer (touch and pen
do not, so no on-screen keyboard pops up). Typing a character while focus is not
in a field, dialog, menu or other key-handling widget, and the key is not a
shortcut, starts a message with it in the composer. Consecutive messages from one author within seven
minutes share a header (avatar, name, time); their local time shows on hover.
Messages carry the author's current `author_avatar_id`. Opening a channel or
conversation with unread messages shows a "New messages" divider above the oldest
unread message, using the same count rules as the badge. Times use the device's
local time zone ("Today at 14:05", "Yesterday at 14:05", or a full date).
Edit/delete controls reflect current permissions; the backend checks them again.
Deletion requires confirmation (hold Shift while clicking Delete to skip it) and
leaves a content-free tombstone. Loading older
history preserves scroll position; incoming messages follow while at the bottom
(with two pixels of rounding tolerance). Scrolling upward pauses following until
you return to the bottom or choose Jump to latest.
The open channel retains at most 500 server messages in an ID-indexed, ordered
cache, and the list renders all of them as keyed reactive rows. It is not
virtualized. A virtual window (spacers, height estimates, measured rows and
custom anchors) was removed after repeated scroll bugs. In the desktop WebView
with 500 resident messages, a full list scrolled as smoothly as the window
(p95 frame 10 ms either way), at a memory cost that only paging back nine times
reaches ([client performance](client-performance.md) has current numbers). Each
row holds only what it shows: a menu's panel exists only while it is open, and only
rows within half a list height of the view have an action toolbar. The list looks for
those (a binary search over the rows' positions), mounts their toolbars and unmounts
others once nothing has moved for 0.6 s, so opening, scrolling and arriving messages never
wait for them; an IntersectionObserver would check all 500 rows in every frame.
A row that is pointed at, tapped or focused gets its toolbar at once, and every
near row does before Tab or another navigation key acts. A toolbar whose button has the
focus stays until the focus moves on. A conversation that opens at its newest message
renders the rows that fit the window in the first frame and the ones above in the next. Message text is written as
plain elements and text nodes (`message_content.rs`), never parsed as HTML; one
listener on the document reveals spoilers and opens links for all of them. Scroll anchoring is the browser's (`overflow-anchor`): the message being
read stays in place when content above it changes. The app adds three rules,
applied synchronously from ResizeObservers on the list and its rows, so they
land in the same frame as the layout change: follow the live edge while at the
bottom, keep the row being read in place when older pages arrive (browsers do
not anchor at scroll offset 0, exactly where the history button sits), and
center a jump target. They write the scroll offset only when it must move, so
they do not interrupt wheel scrolling. The browser's anchoring causes scroll events too.
If the layout changed and the user has not just used the wheel, a finger, the scroll bar or
a key on the list, the browser moved it (`frontend/src/live_edge.rs`), so a channel or
private conversation opened while messages arrive keeps following them.
Scrolling to within one view height of the oldest loaded message requests the next page,
so reading back does not stop at each one; the button remains for a page that failed.
Image and video previews fetch when they come within 800 pixels of the visible list.
Image and video previews reserve their box while they load, so rows keep their
height when they first render. The server reads each PNG, JPEG, GIF and WebP
upload's displayed size from its header (EXIF orientation applied, pixels never
decoded) and sends it with the attachment, so even an image's first preview gets
its exact box. Files stored before sizes were recorded are measured once by a
background backfill after startup, which also adds the size to their messages.
Without a size, the client uses the ratio it measured when the image last loaded,
or a 16:9 placeholder. A row that changes height while on screen moves the
content below it, so anything wrapping row content, such as the spoiler cover,
must keep the reserved box: chat cards give their cover the card's width.
Jump to latest overlays the list instead of resizing it.
Edits update existing row state.
Following live chat evicts the oldest rows, 50 at a time once 500 are resident (a
removal at the top makes the browser lay out the list again, so not once per
message), and preserves a cursor to reload them.
Paging back evicts the newest rows; when a full window is being read, newer live
messages also wait outside that window. Jump to latest obtains a fresh socket
snapshot before acknowledging reads. Reconnect snapshots cancel stale history
requests. Only the selected channel has a resident cache.
The newest 50 messages of the eight channels left last are remembered in memory
(`frontend/src/recent.rs`). Reopening one shows them in its first frame; the
subscription's snapshot then replaces them, keeping the rows found in both, so
nothing moves unless something changed. Until then the composer, reads and older
pages stay disabled. Everything remembered is dropped on sign-out, on every new
socket connection, on `revoked` and on any subscription error, and a channel whose
own access was lost is never remembered. Private conversations do the same, limited
to those the latest friends snapshot still lists.
Read acknowledgements require focus and the bottom of the view. Jump to latest
marks the channel read.

## Attachments

Drop images, videos or other files onto an open text channel, or choose them with
the composer's attachment button. Review/remove queued files before sending;
message text is optional when files are attached. A message accepts up to four
files, each at most 25 MiB. Sending still requires the channel's SendMessages
permission. Private conversations share this composer, queue and card code over
their own attachment API and access rules ([friends.md](friends.md#private-attachments)).

Supported pictures render as previews. Videos have a thumbnail with a play button;
opening one starts playback in a full-window viewer with native playback controls.
Pictures use the same viewer. Close it with Escape or its close button. Generic
files download when clicked, and media has a separate download control. Playback
depends on the browser/native WebView's installed codecs; unsupported media can
still be downloaded.

Desktop downloads go to the OS Downloads folder with a unique `thiscord-` prefix
to avoid overwriting existing files; the UI reports the native completion result.
Browser downloads use the browser's configured destination. Native download support
requires macOS 11.3 or newer. Desktop WebView drag interception is disabled for the
main window so external file drops reach the Rust/WASM composer.

`POST /api/v1/attachments` accepts a raw binary body and an `AttachmentUpload`
query containing `guild_id`, `channel_id`, `filename` and `content_type`. It returns
`ChatAttachment` metadata. The backend determines the stored media type; the client
hint does not permit HTML or SVG rendering. Uploads require bearer authentication
and bind the returned attachment ID to its uploader and channel. Send commands
carry `attachment_ids`; message/history/socket payloads carry `attachments`
metadata. Existing text-only sends omit the empty ID list. Deploy the backend
before the new client.

`GET /api/v1/attachments/{id}` requires bearer authentication and current channel
access to an undeleted message. There are no public attachment URLs or tokens in
URLs. The frontend fetches authorized bytes into temporary Blob URLs for viewing
and downloads; these are released when their UI owner closes or loses access.
Responses disable caching and content sniffing and use an attachment disposition.
Revocation prevents future downloads; bytes a recipient already downloaded cannot
be recalled.

Files and metadata live in PostgreSQL so ordinary database backups include them.
Removing a message removes its attachment data; channel/guild deletion also
cascades. Editing text preserves the attached files. Send deduplication includes
attachment IDs, so retrying a message does not attach the same files to a second
message. Abandoned staged uploads expire after one hour, with at most 16 staged
files / 100 MiB per account.

Sent attachments count toward a total of 2 GiB per account per guild
(`MAX_PUBLISHED_ATTACHMENT_BYTES`) until their message is deleted; deleting older
messages with attachments frees space. A send that would exceed it fails with
`limit_exceeded` (HTTP 409) and a message naming this limit, and publishes nothing;
its files stay staged. Uploads are refused the same way once the uploader has no
room left for the file in that guild, but the send-time check is authoritative.
It runs in the send transaction, after the channel lock, under the per-account
attachment lock that also serializes upload quota checks; uploads take the channel's
key-share lock before that account lock to keep one lock order. The total is an
index-only sum (`attachments_published_owner`) that never reads file bytes. Bytes
of deleted accounts stop counting while their messages remain, and there is no
instance-wide or per-guild ceiling. This bounded, buffered implementation is intended for
the personal deployment; it does not transcode videos or provide resumable uploads.

## Voice messages

The composer's microphone button records a voice message in text channels and
private conversations. Click it (or press Enter/Space on it) for a hands-free
recording; press and hold to record and release to send. While holding, slide
left to cancel or up to lock the recording hands-free. The bar that covers the
composer shows a pulsing recording dot, the elapsed time (amber in the last 30
seconds) and a live waveform. **Stop and review** opens a preview with play/pause,
a scrubbable waveform and a spoiler toggle; **Send** uploads and sends it, the
trash button or Escape discards it. Recordings shorter than 0.5 s are discarded
with a hint; recording stops on its own at five minutes (`MAX_VOICE_MESSAGE_MS`).
Voice messages are sent as their own message (with the current reply target);
the draft and queued files stay in the composer.

Received voice messages show an inline player: play/pause, a waveform that
shows progress and can be clicked or dragged to seek (a keyboard slider:
arrows ±5 s, Page Up/Down ±15 s, Home/End), elapsed/total time and a 1×/1.5×/2×
speed button shared by all players. Starting one voice message stops any other.
Playback stops when the channel or conversation closes, access changes or the
session ends.

Storage reuses the attachment pipelines and their ownership, consent, quota and
expiry rules (guild: below; private: [friends.md](friends.md#private-attachments)).
Uploads add `voice=true` and an optional `waveform` to the existing query. The
backend accepts only a single-stream mono/stereo Ogg Opus file of at most 5 MiB
(`MAX_VOICE_MESSAGE_BYTES`) and 0.5 s–5 min, verifying CRCs, page order, the Opus
headers and every packet's TOC; the duration comes from the container, never the
client. The waveform is 64 bytes of URL-safe base64 (`WAVEFORM_BARS`), computed by
the recorder; an invalid one is rejected and a missing one is stored flat. Voice
uploads are named `voice-message.ogg` with type `audio/ogg`, and
`ChatAttachment.voice` carries `{duration_ms, waveform}`. Released clients ignore the
new field and show an ordinary downloadable `.ogg` file. Container rules live in
`shared/src/voice_message.rs`. Sending requires the same permission as attaching
files (SendMessages; see [permissions.md](permissions.md)).

Desktop recording and playback are native ([audio.md](audio.md#voice-messages));
the WebView only receives levels, positions and metadata. The browser client
records with MediaRecorder (Ogg or WebM Opus at 32 kbps, normalized to Ogg in Rust)
and plays through one media element on the selected output device. Browsers whose
media element cannot play Ogg get a remuxed WebM copy; browsers without Opus
recording (older Safari) explain that recording is unavailable.

## Spoilers

Wrap text in `||double bars||` to hide it. Each spoiler shows as a solid bar
until clicked (or focused and Enter/Space), then stays revealed; hidden content is
inert, so links inside cannot be activated, and is not exposed to screen readers
until revealed. Delimiters pair left to right inside one paragraph or inline
container; code spans/blocks and link text never contain spoilers; an unpaired
`||` stays literal. Escaped (`\|\|`) or entity-encoded pipes never form a spoiler.

Plain-text previews never reveal spoilers: reply previews (server and client),
the composer's reply banner and screen-reader announcements replace everything
from the first to the last literal `||` with `▒▒▒▒▒` (`mask_spoilers`) before
truncating. That range always covers every rendered spoiler. Search result
snippets and the delete confirmation use the same placeholder. Notifications
carry no message text. Pinned messages and edit history render spoilers hidden
like messages.

Attachments (images, videos, files and voice messages) can be marked as spoilers
before sending: the eye button on a queued or staged file, or the spoiler toggle
in the voice-message preview. `Send` gains `spoilers` (a subset of the message's
attachment IDs, part of the send fingerprint so a retry with different marks
conflicts). Marked attachments render blurred behind a **Spoiler** button until
revealed per occurrence. `ChatAttachment.spoiler` is omitted when false; older
clients show such attachments uncovered.

## Edit history

Editing a guild or private message keeps the replaced text: the last 20 versions
(`MAX_EDIT_HISTORY`) per message, oldest pruned on the next edit. Unchanged edits
add no version; reactions and pins change the revision but not the history. The
"(edited)" marker shows the edit time on hover/focus and opens an **Edit history**
dialog: the current text, then earlier versions newest first, each with the time
it was sent or edited and when it was replaced, rendered with the safe Markdown
renderer. Edits made before this feature have no stored versions.

`ChatRequest::EditHistory { guild_id, channel_id, message_id }` and the private
`Request::EditHistory { conversation_id, message_id }` return
`EditHistory { message_id, versions }` (at most 20, newest first), a complete
bounded snapshot like the permission editor's ([api.md](api.md)). Authorization is
identical to reading the message: guild membership, ViewChannel and ReadHistory
in a locked transaction (under a shared channel lock, so it serializes with
edits), or current private access: an accepted friendship with no block in either
direction, or current membership of a group conversation (under the group's
shared lock, so it serializes with edits and membership changes). Deleted
messages return 403, and nothing is cached on the client.

Deleting a message deletes its history in the same transaction as the tombstone.
Channel/guild deletion cascades, and account deletion cascades private
conversations (and so their history). Guild messages of deleted accounts keep
their content anonymized, and so does their history. Blocking or unfriending
denies private history like private messages; a newly accepted request restores
it. In group conversations, leaving or removal denies a member the history at
once (with the messages and files), being added again restores it, and deleting
an account deletes the messages it authored in groups together with their history. History is not searchable and report evidence still copies only the current
version. Migration `20261108400000_voice_spoilers_edit_history` adds the history
tables and the attachment voice/spoiler columns; rollback discards history and
the flags (voice messages remain ordinary Ogg files).

## Contracts and persistence

`POST /api/v1/chat` takes `ChatRequest` and returns `ChatResponse` from
`shared/src/chat.rs`. Commands cover send, edit, delete, history, read and unread.
They require bearer authentication and use the standard error envelope/request ID.
Message content, tokens and socket frames are never logged or derived as Debug.

The migration adds messages, a durable event log, read markers and short-lived
presence. Server UUIDs identify messages; server sequences order them. Channel
timestamps are monotonic under the channel write lock, with UUID as a stable tie-breaker.
Client UUIDs are unique per author across channels. An original-content hash detects
reuse with a different payload; an exact retry returns the current message,
including edits/deletion. Edits/deletes require the current revision; stale writes
return 409. Authors need EditOwnMessages/DeleteOwnMessages; ManageMessages permits
deleting others' messages, not impersonating them through edits.

History returns the latest 50 messages by default (maximum 100), ascending within
each page. Pass the shared `older` PageCursor as `before` for the preceding page.
The query uses a strict `(created_at,id) < cursor` boundary, fetches one extra row,
and reverses the descending query result. It never uses offsets.

Routine operations hold shared account/session and guild locks; guild permission
mutations retain exclusive guild locking and revision checks. Sends/edits/deletes
serialize on the requested channel, while the author/client unique key also guards
cross-channel retries. History snapshots take a shared channel lock; other channels
remain available. The existing in-process access gate still excludes delivery
while HTTP handlers can change access or revoke a replayed session.

Every operation checks membership, text-channel type, ViewChannel and its action
permission in the same locked transaction. History, unread counts and subscriptions
also require ReadHistory. Cross-channel/guild IDs are rejected. Read positions are
monotonic and clamped to the channel's latest sequence. Mentions resolve only
against current guild usernames, at most 20 per message. Unread counts/mentions
are filtered by the requesting account's current channel permissions.

Unread queries select authorized text channels before reading messages, then use
each channel's exclusive sequence range above its read marker (zero if absent).
The partial `channel_unread_range` index excludes tombstones and covers author and
mention checks. Own messages are excluded with `IS DISTINCT FROM`, so retained
messages from deleted accounts still count. Edits use current mentions; empty
counts are omitted. Counts and mentions are exact below `UNREAD_COUNT_LIMIT`
(1,000) and equal to it for larger backlogs; badges show "999+". Mentions use the
partial `channel_unread_mentions` index of mention-bearing live messages. Results are ordered by channel ID to keep socket comparisons
stable. Both HTTP and socket updates share this query and the existing guild lock.

See [unread query measurements](unread-performance.md) for the reproducible
PostgreSQL benchmark and the remaining large-backlog tradeoff.

Account deletion anonymizes authors (Deleted account) but retains message content.
Guild/channel deletion cascades messages, events, read markers and presence.
Migration rollback permanently deletes chat data.

## Real-time transport

`/api/v1/socket` upgrades only an explicitly allowed Origin. The app opens one
socket after login/session restoration, even before a guild/channel is selected,
and closes it on logout/token replacement. Its first version-1 `connect` frame
contains the bearer token; tokens never appear in URLs. `authenticated` confirms
session validation. Until then the socket holds only a pending admission slot,
capped per client address; it takes one of the process's chat socket slots, at
most 16 per account, only after authenticating. A socket refused at that point
receives a `rate_limited` error and the app retries on its reconnect schedule
([admission limits](load-benchmarks.md#admission-limits)). Friends and
notification sockets are admitted the same way and simply close when refused. `subscribe` replaces the selected guild and optional text
channel without replacing the socket. Null guild/channel unsubscribes everything.
An incrementing subscription ID labels snapshots and updates; the UI ignores
late events from an old view. Every subscription is authorized server-side.

`subscribed` returns the channel history snapshot and effective permissions.
`update` wraps unread counts, message events and presence for that subscription.
Guild-only subscriptions receive permission-filtered unread/mention counts even
when no text channel is open. Read acknowledgements update other devices' badges.
There is no five-second HTTP unread poll or per-channel permissions-preview fetch.
User commands (send/edit/delete/read and loading older history) still use HTTP.

Clients may opt into guild presentation hints with `guild_updates: true` on
`connect`. After a rename or icon change commits, the backend publishes the guild ID
on an in-process broadcast; each opted-in socket checks current membership off the
async worker and, through the existing account delivery barrier, sends
`guild_updated { guild_id }`. The hint carries no data, so clients re-read guilds
over authorized HTTP. Missed hints (lagging receivers) are dropped and recovered by
the next refresh. Omitting the field keeps older clients free of the new variant;
older backends reject the field, so deploy the backend first.

Clients may opt into sidebar voice rosters with `voice_roster: true` on `subscribe`.
Omitting it defaults to false, so existing clients receive no new event variants.
Opted-in guild subscriptions receive `update` / `voice_roster` with visible channel
IDs and live participant metadata, including empty visible rooms. Membership and
ViewChannel are checked in a locked transaction off the async worker on subscribe
and at least every ten seconds; JoinVoice is not required to view a roster. Between
checks, one-second refreshes reuse the visible channel IDs together with the access
epochs captured before that transaction. Every committed guild, member, account or
session change advances one of those epochs and closes the socket, so a reused
result cannot outlive the grants it was computed from. The periodic check covers
time-only changes (session expiry, timeout end), matching socket maintenance. The
SFU registry is read only for authorized channels, excluding inactive or revoked
peers. No media connection is created for observers. Delivery uses the existing
barrier, including the async registry read, so a permission change cannot admit a
stale snapshot. Unchanged snapshots are suppressed. Steady state adds one
authorization transaction per ten seconds per opted-in guild socket; refreshes skip
missed ticks. It remains a single-process, personal-deployment path.
The UI clears rosters on subscription changes, disconnects, revocation and logout.
Deploy the backend before this frontend: older backends reject the new subscribe
field. The account ribbon reports connecting, authenticated, reconnecting and
browser-reported offline states independently of the native voice connection.

Committed chat changes use bounded in-process watches registered per subscription.
The blocking database worker publishes after commit, even if the HTTP handler was
cancelled while the transaction was running. Failed transactions publish nothing.
Message changes wake message delivery only in that channel and unread delivery in
that guild. Presence/typing changes wake only that channel's presence readers.
Read acknowledgements wake only that account's subscriptions in the affected guild.
Unread work is coalesced: the first change after a quiet second recounts after
75 ms, later changes at most once per second per subscription. Message/presence
delivery does not wait for that window and never waits behind an unread query.
Presence lists are sent whole, so presence/typing deliveries are coalesced the
same way (50 ms, then at most once per second per subscription). Unchanged read markers,
exact send retries and unchanged edits do not publish notifications. Presence writers
compare combined account state, suppressing unchanged heartbeats/typing refreshes;
snapshot readers never publish notifications. Subscriptions unregister on switch or
close. Subscribers capture account/session/guild/member access epochs before
querying authorized state and validate those epochs when admitting delivery. No
delivery permit is held during database work. Event batches are capped at 100 and
drained without waiting for a polling interval.

A full delivery check authenticates the session, takes the shared session and
guild locks and evaluates the subscriber's grants. Its result (the account and
every text channel it may view and read) is reused for later message, presence
and unread deliveries for at most ten seconds, and only while the epochs captured
before that check are current; such deliveries read one read-only snapshot without
row locks. Every committed account, session, guild or membership change closes
those epochs (and the socket) before commit, so reuse never outlives an access
change; time-only changes such as session expiry wait at most ten seconds, like
the maintenance check. New events of a channel are read once and shared by that
channel's subscribers: publication increments a per-channel counter after commit
and before waking anyone, and a read covers every publication counted before its
snapshot. Pages of 100 events and events with reactions (whose `mine` flag is per
account) fall back to a private read. The presence list is shared the same way:
its filter depends only on each listed member's own ViewChannel grant. Subscribe,
lease renewal and typing expiry count changed rows instead of comparing the whole
list and take no channel lock; typing changes still compare under it.

Database trouble is not an authorization result. Only genuinely transient
errors count (pool checkout timeout, lost connection, statement or lock timeout,
deadlock, serialization failure); any other database error fails as before.
Chat, friends and notification sockets deliver nothing that needs the failed
read and retry with jittered exponential backoff (about 250 ms doubling to 4 s,
±50%), closing with `service_unavailable` (never `revoked`) after 30 seconds
without a successful check; a skipped alert is not replayed. Voice connections
keep their current, epoch-fenced media and roster through failed rechecks, also
backed off, for up to 30 seconds since the last successful one; an access commit
during that time still pauses media until a check succeeds. Subscribers waiting
for a channel's shared read wait asynchronously: only the one performing the
read uses a blocking thread and a pool connection. Notification sockets likewise reuse a
recipient's full alert check per guild channel and kind for ten seconds under the
same epochs; private and ringing calls always recheck the database. Measurements:
[load benchmarks](load-benchmarks.md). Join/leave/typing transitions
also wake presence delivery; unchanged snapshots are not resent. Initial history
and its event cursor are read under a shared channel lock that excludes channel writes. Reconnect subscribes again
and reloads a fresh snapshot, recovering missed sends, edits and deletions.

The client sends its first `subscribe` right after `connect`, without waiting for
`authenticated`: the server reads it once it has checked the session, so a launch or
reconnect costs one round trip less. A socket starts with nothing subscribed, so
nothing is sent while no server is open.
The client's writer sleeps until the selection, typing state or a deadline needs a
frame (`frontend/src/outbox.rs`); it does not poll. Browsing about three channels a second
never waits; a held key requests one every 300 ms, more slowly the closer it comes to the
server's limit of 30 frames in ten seconds, and the selection it ends on within 0.4 s.

A client that opens the chat or friends socket with `compressed=1`
(`thiscord_shared::frames`) receives frames of 1,200 bytes or more as binary messages:
the same JSON, compressed on its own with raw DEFLATE. Other clients receive text.

Heartbeats use the socket every ten seconds; clients abandon silent connections
after 25 seconds and reconnect with exponential backoff plus jitter (1-30 seconds).
A planned server restart closes every chat socket with code 1012; sockets opened
with `?restart_notice=1` first receive `Restarting { retry_after_ms }`, and the app
then reconnects after that hint on a steady 1.5–2.5 s schedule for up to three
minutes, saying calmly that Thiscord is restarting ([restarts.md](restarts.md)).
An Unauthorized socket error triggers a bounded HTTP account check. Only a
confirmed HTTP 401 clears that session and returns to sign-in; transient failures
keep retrying. The check is tied to the socket's token so an old response cannot
clear a replacement login. Native credential/voice cleanup runs independently of
the socket task, which is cancelled when the token is cleared.
The server closes clients silent for 35 seconds. Ten-second maintenance checks
session/access expiry and refreshes/reaps presence leases, not message history or
unread counts. Maintenance also detects grants restored by timeout expiry and
reconnects that socket so the composer receives current permissions. Typing expires after four seconds. Disconnect removes presence and
notifies remaining clients; process-crash leftovers expire after 35 seconds.
Multiple devices are combined per user.

Compatibility: existing installed clients can still begin with `authenticate`
(token/guild/channel). That legacy path retains its per-channel socket and 750 ms
backend polling until those clients are upgraded. Deploy the updated backend before
the new frontend. Legacy text-only HTTP commands remain accepted; attachment
fields and upload/download routes are described above.

Guild-wide permission changes and channel deletion invalidate sockets subscribed to
that guild. Member changes invalidate only that account's subscriptions in that
guild. Rotation, replay, logout and session eviction invalidate only the affected
session; account-wide revocation and deletion invalidate all of its sessions,
including connections without a guild subscription. Instance roles grant no guild
access and invalidate only that account's diagnostics authorization.
Account/session/guild/member barriers drain already admitted socket sends before
an access mutation can commit, and reject snapshots read across that mutation.
Unrelated scopes keep serving HTTP and delivering chat. Socket sends remain bounded
by deadlines. Diagnostics captures account, session and instance-role epochs before
its authoritative database check and validates them again after async collection.

HTTP reads and chat writes do not acquire a process-wide access lock. Database
transactions retain their account/guild locks and authoritative permission/revision
checks. Access mutation guards and commit notifications live in blocking workers,
so cancelling an HTTP request cannot release protection or skip invalidation.
Rejected requests do not publish revocations, except real token replay revoking
an existing session. Barriers pause only after successful authorization/writes,
immediately before commit. A socket overlapping that commit may reconnect
conservatively even if the database ultimately fails to commit. Eligible clients
reconnect automatically. This remains a **single-backend-process** design; multiple replicas
need shared invalidation and are not supported.

## Bounds

- 4000 Unicode characters, excluding control codes other than newline/tab. Leptos
  inserts text nodes, never inner HTML.
- Chat JSON bodies: 32 KiB; binary attachment uploads: 25 MiB each. Socket
  input frames/messages: 16 KiB. Attachment bytes never pass through the socket.
- Admission precedes database work and lock waits: 8 chat, 8 permission and 4
  local account operations per process. Google discovery has a separate 4-request
  budget and holds no access barrier during provider I/O. Excess requests return 429.
- Per-account chat HTTP budget: 180 requests/minute, at most 30 writes.
- 30 socket events per ten seconds; `THISCORD_MAX_SOCKETS` (default 512)
  authenticated chat sockets per process, at most 16 per account; unauthenticated
  upgrades share a separate budget of 256, at most 32 per client address (see
  [admission limits](load-benchmarks.md#admission-limits)).
- Database checkout/queries and socket writes have deadlines. Blocking Diesel
  runs off async workers. Slow sockets close rather than buffer without a bound.
- Frontend HTTP requests time out after 15 seconds; failed sends retain retry IDs.
- Frontend history: 500 resident messages; pending sends: 20. Failed sends can be
  retried or discarded; hitting the pending limit leaves the draft intact.

This targets a personal deployment, not measured large-installation capacity.
Authorization loads only the actor, Everyone/assigned roles and applicable channel
overrides, reusing the authoritative evaluator. Unread counts load the actor's
channel grants across the guild; presence checks batch only members with active
leases in the requested channel. Mentions query matching guild usernames directly.
Each socket refresh shares one session/guild authorization transaction between
unread counts and channel events. Commit notifications are scoped to the subscribed
guild, channel and account.
Event-log compaction, cross-process fanout, full-guild presence and load tests are
future work. Message search is described in [search.md](search.md). Voice messages, spoilers
and edit history are described above. Customizable alert subscriptions
and desktop banners are described in [notifications.md](notifications.md).
Native voice uses a separate signaling socket and media admission/drain mechanism;
see [audio.md](audio.md).

## Checks

Backend tests use random schemas in TEST_DATABASE_URL and cover concurrent send
deduplication, revisions, pagination, mentions/read markers, isolation, content
transport, socket authentication, origins, rate limits, heartbeats, live updates,
reconnect snapshots, membership/channel revocation and logout. Regression checks
also cover scoped notification routing, unchanged read-marker rows, duplicate send/
edit suppression, multiple-device read delivery, and presence/typing start, stop,
expiry and disconnect without notification echoes. A cancellation regression pauses
a transaction at commit, cancels its HTTP handler and verifies durable message and
unread delivery after the detached worker commits. Concurrency tests hold account/
guild rows to verify unrelated HTTP/socket progress, early overload rejection and
revocation after HTTP cancellation, same-account session isolation, member isolation
and subscription scope changes. Run with
`--include-ignored`. Shared tests cover wire versions and bounds. Browser smoke
tests use isolated fixtures; native compilation does not establish cross-platform
WebView runtime acceptance.
Member list tests (`backend/tests/chat/members.rs`) cover opt-in delivery, sorting,
pushed presence, status/profile/removal wake-ups without revoking other viewers,
block filtering, profile authorization, custom status validation/expiry/clearing
and cross-device status synchronization.
`cargo test -p thiscord-frontend --lib --locked` also checks bounded history over
long sessions, revision/deduplication rules, eviction cleanup, old-history/live
isolation and variable-height viewport/anchor calculations without a browser.


## Member list and profile cards

The person button in the server view's header shows or hides the server's member
list: in text channels, voice channels and before a channel is chosen. The list
arrives on the guild subscription, which does not need an open text channel. Wide windows show it as a right-side panel; the choice is stored per device
(`thiscord.member_panel.v1` in local storage, no account data). Below 1024 px
(phones, tablets, narrow windows) it opens as an overlay drawer with a backdrop
and close button; Escape or the backdrop closes it and returns focus to the
toggle, and it is closed again on navigation. Each member is listed once, in
labelled groups: online members under their highest-ranked role that is set to
**show separately** (one group per role, highest rank first; equal ranks by name,
then ID), then **Online** for every other online member, then **Offline** for every
offline member regardless of roles. Groups are sorted by server name (nickname or
profile name) then username; empty groups are hidden. Rows show avatar, presence
dot, the name in the member's role color, a tag with the highest-ranked role (its
color as a dot), owner/bot badges and custom status or activity. Every entry is a
keyboard-focusable button with a descriptive label. Click/Enter opens a profile
card (server name in the role color, then the profile name when a nickname is set
and `@username`, role tag, owner/bot badge, custom status and bio) with
**Send message** for accepted friends, **Change nickname** and **Edit profile** for
yourself and **More actions…**. Right-click, long press, Shift+F10 or **More
actions…** open the existing member menu: friend requests, block/report, role
editing, **Change nickname…** and the moderation actions returned by
`InspectModeration`, without voice-only items. Voice roster tooltips append a
member's status when the list is loaded. Role colors and nicknames are described in
[permissions.md](permissions.md#role-colors-sections-and-nicknames).

Clients opt in with `members: true` on `subscribe` (omitted means false, so older
clients receive no new event variants; deploy the backend before this frontend).
For a guild subscription the server sends `update`/`members` with the complete
list (at most `MAX_MEMBER_LIST` = 500, the per-guild member ceiling) and then
`update`/`member_presence` with the complete set of members shown online. Lists
require current guild membership only; channel permissions are not needed. They
contain public profile fields (no email, bio or credentials) and `role`: the
member's highest-ranked assigned role as `{id,name,position,color?}` (never
Everyone, permissions or other roles). Additive fields carry `hoisted_role` (the
highest-ranked assigned role shown separately: the row's section) and `color`
(the colour of the highest-ranked coloured assigned role); `display_name` is the
server name, the nickname when one is set. Older clients ignore these fields and
keep grouping by `role`. Role edits and assignments are guild mutations, so
lists refresh after commit (existing subscriptions may be revoked and resubscribe).
Nickname changes refresh lists after commit without revoking any subscription. `online` is
account-wide presence: at least one authenticated friends socket in this process.
Do Not Disturb is never disclosed (the viewer's own row shows it locally). Across
a block in either direction the member stays listed, but always offline and
without custom status. `member_presence` also carries `activities`, the live
game activity of members in `online` ([activity.md](activity.md)); `members`
rows include `activity`.

The database list is read under the existing guild-locked authorization check
and cached with the access epochs captured before the read. Presence is
recomputed from memory once a second and sent only when the online set changes;
it never queries the database. Committed membership/role changes (every guild or
member access mutation, including join, invite redemption, leave, kick, ban and
role assignment), profile edits, avatar changes, custom status changes and
account deletion publish a `Change::Members` wake-up for the affected guilds; the
socket rereads its list and suppresses unchanged results. Reloads also happen at
the earliest custom-status expiry and at least every 60 seconds for writes
outside these paths. Bursts coalesce through the subscription watch. Membership
or access loss for the viewer closes the socket as before; the client clears the
list on guild changes, disconnects and revocation. This shares the
single-backend-process limit.

`member_profile { guild_id, account_id }` on `POST /api/v1/chat` returns
`MemberProfile` (public profile plus bio) for a current member; the requester
must be a current member (403 otherwise) and a non-member target returns 404.
Custom status is withheld across a block; bio remains visible like other public
profile fields in shared guilds ([safety.md](safety.md)).

## Replies, reactions and pinned messages

Guild message rows provide Reply, emoji reactions, and Pin/Unpin for moderators.
Replies reference an existing undeleted message in the same channel. They require
ReadHistory as well as SendMessages. The 160-character preview is read from the
current target; deleted targets expose no content. Clicking a preview loads a
bounded context window and highlights the original, centered in the list.
Each preview carries the target's `target_revision`, independently of the reply's
own revision. Clients compare these revisions across HTTP and socket snapshots,
including when the target is outside retained history. Missing legacy revisions
deserialize as unknown and cannot replace a known revision; two unknown revisions
retain the existing preview because their freshness cannot be established.
Unavailable previews remain hidden until the chat state resets. Responses to
recipients without ReadHistory omit the target revision as well as its content.
Reply IDs are frozen into pending sends and included in deduplication hashes.
Existing sends without replies retain their original hash scheme.

Reactions use `react { message_id, emoji, present }`, an explicit desired state.
The unique message/account/emoji key and channel lock make concurrent retries
idempotent. ReadHistory and SendMessages are required. Counts and the requesting
account's `mine` flag are hydrated for history, replies and each socket recipient.
Ten quick reactions are shown first; **More reactions** opens the shared Unicode
palette (`EMOJI_GROUPS`). The backend accepts only palette emoji and at most 20
distinct emoji per message (`MAX_REACTION_KINDS`); existing kinds can always gain
reactions. The message row lock serializes that check. The database bounds stored
values to 16 characters; rolling back the palette migration deletes reactions
outside the original ten.

Message pins are shared channel data, distinct from personal sidebar channel pins.
Pin changes require ReadHistory, ManageMessages and the current message revision.
A channel holds at most 50 pins. Pins load automatically with the channel and stay
fixed above the scrolling history behind a one-line "N pinned messages" bar.
The bar is a disclosure button with `aria-expanded`; it starts collapsed so pins
never push history down, and the expanded/collapsed choice is remembered on the
device for every channel. Expanded, it shows authors, timestamps, Markdown bodies
and attachment filenames in a height-limited area so history remains usable.
Jump controls navigate to the original without dismissing pins; moderators can
unpin directly there. Empty channels show no pinned area. Search temporarily
hides the area so its history space contains only matching messages.
Edits, unpins and deletions update the fixed area through normal socket events;
reconnects reload it and access resets discard it. Pin/reaction changes increment
message revision and publish existing message events after commit; they do not
change message timestamps or unread positions.
Deleting a message clears its pin, reply and visible reactions. Migration rollback
removes all reply references, reactions and message pins, retaining message text.

`ChatMessage.reply`, `.reactions`, `.pinned` and `.author_avatar_id` (and
`OnlineMember.avatar_id`) are additive fields with defaults.
Old text-only sends still work. Deploy the backend before clients using new commands.
The new context command returns up to 51 messages; its event cursor is not a socket
subscription checkpoint. Jumping back keeps the current socket and marks the cache
as having newer history until Jump to latest refreshes its snapshot.
