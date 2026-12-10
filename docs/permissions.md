# Membership and permissions

## First owner and instance administration

Register and verify your account, then run the local backend command from
`backend/` in PowerShell:

```powershell
.\run-wsl.ps1 -BootstrapOwner YOUR_USERNAME
```

The command uses the backend's private database credentials. It only accepts an
existing verified username and atomically fills an empty instance-owner slot.
There is no HTTP bootstrap, shared bootstrap password, first-signup promotion or
automatic selection of an existing account. Repeating the command fails, including
when two processes race. Protect server shell access and `backend/.env`.

An instance has exactly one owner after bootstrap. The owner can appoint/remove
instance admins and transfer ownership to another verified account after recent
reauthentication. A transfer makes the former owner a regular instance user.
All verified users may create guilds within their current instance role's limits.
Instance administration **does not grant membership or guild permissions**. Future
deployment-wide moderation and configuration need explicit instance checks.

## Extensible instance roles and owner-based limits

**Settings > Instance access** shows each account's assigned role, owned-server
usage and per-server allowances. The instance owner can create named roles such
as Supporter or Partner, edit their names/limits, assign verified accounts, and
delete unused custom roles. The owner can page through a role's assigned accounts
and select an account for reassignment, including after inheriting ownership.
Administrators can inspect role policies; standard-user API responses contain
only their assigned policy. Every policy/assignment mutation requires current
instance ownership and recent reauthentication. Policy edits and deletions submit
the viewed policy revision; stale writes return 409 without automatic retry.

Each account has one instance role. Role definitions have UUID identities, names,
quotas and an immutable **standard user** or **administrator** access level. A
larger allocation does not confer administrative authority. Custom administrator
roles grant the existing instance diagnostics/audio administration access, never
guild access or role-policy administration. To change authority, assign a different
role. Ownership is a protected built-in role and can only be acquired through
bootstrap or the explicit ownership-transfer command. Built-in roles cannot be
deleted or renamed; their limits can be configured. Up to 32 definitions, including
the three built-ins, are supported so management responses remain bounded.

Defaults (all configurable by the instance owner):

| Instance role | Owned servers | Text/server | Voice/server | Members/server | Roles/server |
| --- | ---: | ---: | ---: | ---: | ---: |
| Free | 1 | 2 | 2 | 25 | 10 |
| Administrator | 10 | 25 | 25 | 250 | 50 |
| Instance owner | 100 | 100 | 100 | 500 | 100 |

Limits are positive integers, capped at 100 owned servers, 100 channels of each
kind, 500 members and 100 guild roles. Members include the owner; roles include
Everyone. Joined servers do not consume owned-server allowance. The installation
also retains its aggregate 100-server safety ceiling. Storage, bandwidth, billing,
expiring subscriptions and voice concurrency are not part of these allocations.

Every guild derives its limits from its **current owner's** current instance role,
including when another member creates a channel, invites members or creates guild
roles. Server settings display usage and limits. Join-by-ID, invite codes and
accepting a member invitation enforce capacity (sending an invitation needs room
beside outstanding invitations), while existing members may rejoin/open at capacity.
Exceeding an allocation returns HTTP 409 with `limit_exceeded`, a specific safe
message and the standard request ID.

Downgrades, lower policy limits and instance ownership transfers preserve existing
servers, channels, memberships and roles. Growth in an already-full category is
blocked; reading, editing, removing content, moderation and leaving remain governed
by normal guild permissions. There is no automatic content deletion or eviction.
A guild ownership transfer requires a free owned-server slot and sufficient room
for **all** current channels, members and roles under the recipient's role. The
former instance owner becomes Free when instance ownership is transferred; both
participants' previous explicit assignments are cleared.

Existing instance admins retain the built-in Administrator allocation on upgrade;
other non-owners default to Free. The legacy `set_instance_admin` command still
works and resets the target to the corresponding built-in allocation. Ordinary
assignments use `set_instance_role`. Deleting an assigned role is rejected until
its accounts have been explicitly reassigned. The migration rollback removes role
definitions/assignments while preserving guild content and legacy admin grants.

Allocation transactions lock the instance before the guild. Shared instance locks
stabilize role assignments/policies during guild writes; exclusive instance locks
serialize role configuration, ownership transfers and owned-server creation.
Guild permission/revision checks stay under the same guild lock as the write.
Quota changes do not revoke media/chat access because they only restrict future
allocation; changing administrator authority invalidates instance diagnostics access.

`list_instance_role_members` is owner-only and accepts the shared `PageRequest`
(50 accounts by default, maximum 100). It returns usernames and account IDs using
`Page`, ordered by `(created_at, id)` with an exclusive versioned keyset cursor.
It includes implicit built-in assignments and the
current instance owner. Each page rechecks authority and assignments; it is not a
frozen account snapshot. It exposes no email addresses or account credentials.

Owner deletion is blocked by foreign keys as well as friendly API validation.
Transfer instance ownership before deleting that account. A guild owner must
transfer or delete each owned guild before account deletion or leaving a guild.

## Guild rules

Each guild has exactly one owner who is also a member. Ownership transfer requires
recent reauthentication and an existing verified member. The former owner keeps
their ordinary membership and previously assigned roles, losing the owner bypass.
A member with ManageInvites may invite an existing verified username, who joins
only after accepting (see [Member invitations](#member-invitations)), or create a
shareable invite with optional lifetime and use limits (see below).

The main screen has a left server rail with server icons (initials when no icon is
set or it fails to load) and immediate server names on hover or keyboard focus,
with accessible labels. Select a server to see its ID and visible channels. See
[Server icons](#server-icons) for uploads.
Account settings sit in the bottom ribbon spanning the rail and channel list.
Server settings sit in the channel header beside the name and copy-ID control.
Right-click menus replace the browser menu: servers offer copy ID, settings,
moderation and leave; channels offer personal pins/mutes, mark-as-read for text,
voice join/disconnect, permissions and deletion when authorized. Participant menus
offer local voice volume, role editing for lower-ranked members and the specific
actions returned by `InspectModeration`. Member list entries open the same menu
without voice items (see [chat.md](chat.md#member-list-and-profile-cards)).
Destructive actions require confirmation
(see [Destructive actions](#destructive-actions-and-cascades)).
Menus fetch current capabilities when opened, submit the viewed guild revision,
and never automatically retry a rejected mutation. Backend checks remain authoritative.
Shift+F10 opens menus from focused items; arrows, Home/End, Enter and Escape
support keyboard use. Outside clicks, scrolling and window changes dismiss menus.
Pins/mutes persist per account in local device storage, contain no credentials and
do not sync across devices. Notification mute hides unread/mention badges; it does
not alter read state or audio. Mark-as-read uses the existing read endpoint, whose
server-side cursor clamp prevents future messages from being marked read.
Voice participant rosters require membership and ViewChannel, but not JoinVoice;
they expose no hidden channels and grant no media or signaling access.

Verified accounts see **+** to create a server in a dialog showing their allowance, with its
name and optional password. The app's new servers start with a **general** text channel and a
**General** voice channel (`CreateGuild { starter_channels: true }`), which every instance role's
channel limits allow; API callers that omit the flag get an empty server. The **Join a server** icon opens a dialog for a server UUID and optional
password. Verified accounts can join unprotected servers by ID; protected servers
require the password. Existing members can reopen/join their server without
creating another membership. A removal is not a ban: someone who still knows the
join credentials can rejoin. A ban blocks join-by-ID, invite codes, new member
invitations and accepting earlier ones until a member with BanMembers removes it.
Accepting a member invitation does not require the server password.

Server passwords are salted Argon2id hashes on the backend, never returned in DTOs
or logged. Empty passwords mean no protection; passwords are bounded to 1024 bytes.
Join attempts are limited to six per account per minute, including failures, and
hashing/verification runs on bounded blocking workers. Membership creation, the
owner-based member capacity check and revision increment share the guild transaction lock.
`ViewGuild` returns only channels where the current member has ViewChannel.

ManageGuild changes or removes the password in **Server settings → Overview → Join
password** (`GuildChange::SetPassword`, revision-checked under the guild lock like
other changes). A non-empty password replaces the hash; `null` removes protection,
and an empty string is rejected. Members, invite links and pending invites are not
affected, and the change is not part of the moderation audit log. `GuildState`
(sent only to ManageRoles holders) carries `password_protected` so the panel shows
whether a password is set; the hash and the password itself never leave the backend,
and `GuildPassword` redacts itself from `Debug` output.

Sending files, voice messages and spoiler marks requires SendMessages, like the
text of a message; there is no separate attachment or voice-message permission.
Reading a message's edit history requires ViewChannel and ReadHistory, like
reading the message.

Everyone is implicit on every membership, cannot be assigned/deleted, and has rank
zero. Default permissions are view, history, send, edit/delete own messages,
voice join/speak, use soundboard (see [soundboard](soundboard.md)) and change own nickname. Other roles have ranks 1–10000; equal rank grants no authority
over one another. Base permissions are the union of Everyone and all assigned roles.

Guild owners and members with Administrator receive every permission and bypass
channel overrides. Administrator does not bypass role hierarchy or ownership-only
actions. The owner's hierarchy rank is higher than every role. Other members use
the highest rank of their assigned roles, independently of permissions.

Creating a guild makes its creator the owner immediately, even with no explicit
role assignments. The editor labels that membership Owner with full administrator
access. To delegate access, save a named role with the desired permissions (including
Administrator when appropriate), select another member and assign it. Newly saved
roles are selected automatically. Everyone is implicit, not an assignable admin role.

ManageRoles permits editing/deleting roles below the actor's highest role and
creating/moving roles strictly below it. Actors can only grant permissions they
already have in their guild base permissions; editing/removing roles also checks
the old permissions. Assignment/unassignment requires a lower-ranked target member,
a lower-ranked role, and permission to grant both the role's base permissions and
its channel overrides. Self-assignment is forbidden. Everyone can be edited by an
authorized ranked member but cannot be moved above zero.

KickMembers requires a strictly lower-ranked member. Ownership transfer and guild
deletion are owner-only, even for administrators. All IDs are scoped to the guild;
composite foreign keys also prevent cross-guild assignments and overrides.

## Channel overrides

Apply the following sequence to base permissions:

1. Everyone override: remove denied permissions, then add allowed permissions.
2. All assigned-role overrides combined: remove the union of denials, then add
   the union of allowances. An allowance wins a conflict between different roles;
   role ordering and rank do not change this result.
3. Member override: remove denied permissions, then add allowed permissions.
4. Without ViewChannel, strip history, message and voice permissions. Without
   JoinVoice, strip Speak and UseSoundboard. A missing membership/channel always yields no permissions.

A single override cannot both allow and deny a permission. Administrator cannot
appear in an override. ManageRoles is required to manage overrides; the role/member
target must be below the actor. Both the old and new override permissions must be
within the actor's base grants. Guild management operations always use base
permissions; putting ManageGuild/ManageRoles in a channel override does not grant
guild administration. The evaluator is authoritative in
`backend/src/permissions/evaluator.rs`; the frontend only renders its result.

## Role colors, sections and nicknames

**Server settings > Roles** has a **Display** group for every role except Everyone:
a color (twelve presets, a custom color picker or **No color**), a live preview, and
**Show members separately**. Colors and the toggle are saved with the rest of the
role by `create_role`/`edit_role`, so they follow the existing ManageRoles rules:
only roles strictly below your highest role can be created, recolored or toggled,
in the same guild-locked, revision-checked transaction. Everyone can have neither
(it applies to every member); the database enforces this as well.

- **Name color**: a member's name uses the color of their highest-ranked *colored*
  assigned role. Names in chat, the member list, voice rosters, mention chips and
  suggestions, and profile cards use it. Clients blend the color toward the theme's
  text color just enough to reach 4.5:1 contrast on chat, sidebar, panel and popover
  backgrounds, so preset, light, dark and custom themes stay readable; role-tag dots
  show the color unchanged.
- **Show separately** (hoist): online members are listed under their highest-ranked
  role with the setting on; everyone else is listed under Online, and offline
  members under Offline. The `20261108200000_role_display_nicknames` migration turns
  it on for every existing non-Everyone role, so existing servers look exactly as
  before (every assigned role used to form a section). New roles start with it off.
- The member list exposes, per member, only the highest role (tag), the highest
  role shown separately (section) and the name color, never permissions or the other
  assigned roles.

**Nicknames** are per membership. **Change nickname…** in your member menu, the
server menu, your profile card, or (for moderators) another member's menu and the
moderation panel opens a dialog with the current nickname, a character count,
**Reset nickname**, Escape/Cancel and Enter to save. `GuildChange::SetNickname
{ account_id, nickname }` sets a trimmed name validated like display names
(1–64 characters, no control characters); `null` clears it.

- Your own nickname requires **Change own nickname** (`change_nickname`), which new
  servers and the migration grant to Everyone; a timeout removes it like other
  writes. Removing it from Everyone stops self-service; owners and Administrator keep it.
- Another member's nickname requires **Manage nicknames** (`manage_nicknames`, not
  granted by default) and a strictly lower-ranked target, never the owner. The
  permission makes the moderation panel available and appears in
  `InspectModeration` actions. Moderator changes write a `set_nickname` audit row
  with the new and previous nickname (and an optional reason through `moderate`);
  self-changes are not audited.
- The nickname replaces the display name in that server only: messages, member list,
  voice rosters, mention suggestions (which also match nicknames) and notifications;
  typing/online indicators and an open moderation panel pick it up on their next
  refresh. Friends, private messages and other servers keep the profile name.
  Profile cards show the nickname with the profile name and `@username`. Leaving
  or removal drops it.
- A nickname change is presentation, not access: it bumps the guild revision but
  pauses no media or chat access. After commit, member lists refresh and the
  member's voice connections recheck within a second.

Wire compatibility: `Role.color`/`hoist`, the `appearance` field of role commands,
`GuildMember.hoisted_role`/`color`, `MemberRole.color`, `MemberProfile.nickname`,
`Member.nickname` and `GuildHome.can_change_nickname` are additive. Role edits
without `appearance` (released clients) keep the stored colour and toggle.
Released clients reject unknown permission names, so the backend only sends
`change_nickname`/`manage_nicknames` to clients that declare permission set 2
(`?permission_set=2` on `POST /api/v1/permissions`, `permission_set` on the chat
socket's `connect`); others receive role, override, preview, moderation and
`subscribed` permission sets without them. Their full-replacement role and override
edits preserve the hidden names. Deploy the backend before this client: older
servers reject the new `permission_set`, `appearance` and `set_nickname` fields.
Server-substituted names (messages, rosters, suggestions) already show nicknames
in released clients; they do not show colors, sections or the dialog. Rollback
removes nicknames, colors, the toggle and both permission names.

## Server icons

Members with ManageGuild (owners and Administrator included) can upload, replace or
remove a server icon in **Server settings > Overview**. Uploads use the profile-picture
pipeline: PNG, JPEG or WebP up to 2 MiB and 4096 × 4096 pixels, bounded decoding,
orientation applied, centre-cropped to 256 × 256 and re-encoded as a metadata-free
PNG. Choosing a file saves immediately; removal asks for confirmation. Like renaming,
the Overview page is reachable only with ManageRoles, because it reads the role
editor state.

`POST /api/v1/guild-icons` takes `SetGuildIcon { guild_id, revision, image_base64 }`
(`null` removes) and returns the updated `Guild`. It authenticates and rate-limits
before decoding on one of two dedicated blocking workers, then locks the session,
instance (shared) and guild row, requires current membership and ManageGuild, and
checks the submitted revision in that transaction. A changed icon advances the guild
revision; removing an absent icon is a no-op. Non-members, including instance
admins, get 403. Bodies allow 2,797,228 bytes; other permission commands keep 16 KiB.

`Guild.icon_id` is optional, so older clients and servers interoperate. The opaque
ID appears only where the guild DTO already reaches members (server list, home
view, settings, moderation) and in authorized server alerts. Invite links and the
browser invite landing show no guild details, so non-members see neither name nor
icon. `GET /api/v1/guild-icons/{icon_id}` serves the image without a bearer token,
like profile pictures, so `<img>` and the overlay/banner windows can load it: anyone
holding the URL can view it, including a former member who saved it, until the icon
is replaced or removed (each replacement issues a new ID; old URLs return 404).
There is no lookup by guild ID or listing. Responses use `image/png`, `nosniff`,
`no-referrer` in clients and a private five-minute cache. Migration
`20261103200000_guild_icons` stores one bounded image per guild; guild deletion
cascades it and rollback drops only the icons.

After a rename or icon change commits, sockets that opted in with
`connect { guild_updates: true }` receive an ID-only `guild_updated` hint if the
account is still a member; the app then re-reads its server list over HTTP. See
[chat.md](chat.md#real-time-transport).

## Destructive actions and cascades

Every destructive action opens one shared confirmation dialog with the target's
name and what is lost or kept. Cancel has initial focus; Escape and Cancel dismiss;
Enter activates only the focused button. While the request runs, the dialog shows
progress and cannot be dismissed; failures (translated wire errors) stay in the
dialog for retry, and focus returns to the invoking control (the original menu
target for context menus). Deleting a message with Shift held skips the prompt.
The backend does not archive: these operations are immediate and permanent.

| Action | Current behaviour |
| --- | --- |
| Delete server | Owner, recent reauthentication and typed name. Cascades channels, messages, attachments, roles, invites, overrides, moderation state, audit log, sounds, bots and the icon. |
| Leave server | Removes membership and role assignments; authored messages stay. Rejoining needs an invite or join details. Owners must transfer first. |
| Delete channel | Cascades its messages, attachments, pins, reactions, read markers, presence and overrides. |
| Delete category | Its channels move to No category; channels, messages and permissions are preserved. |
| Delete role | Removes its assignments and its channel overrides. |
| Remove channel override | The role/member falls back to server-wide permissions in that channel. |
| Kick / ban | Removes membership and roles and disconnects voice; bans block rejoining until unbanned. Messages are retained. |
| Timeout / remove timeout, mute, deafen, move, disconnect | Moderation state changes; no data is deleted. |
| Revoke invite | The link stops admitting members; existing members stay. |
| Decline server invitation | Removes the pending invitation; nothing else changes. The server can invite again. |
| Transfer ownership | The new owner gets full control; the former owner remains a member. |
| Remove server icon / profile picture | Deletes the stored image; copies already downloaded cannot be recalled. |
| Delete sound / bot, rotate bot token | Deletes the sound; deletes the bot and revokes its token and connections; rotation invalidates the old token. |
| Delete message | Leaves a content-free tombstone; removes attachments, reactions and pin. |
| Remove friend / block | Ends private messages and calls; blocking also stops requests. Group membership is unaffected. |
| Leave group / remove member | Ends that account's access to the group's history, files and call immediately; their messages stay. The last member leaving deletes the group. |
| Remove saved notification settings | The source returns to event defaults; its mute/snooze ends. |
| Sign out device / all devices, remove login method, delete account | See [accounts.md](accounts.md); deletion keeps typed-username and recent reauthentication. |

Pending composer attachments, failed local messages and form resets are discarded
locally without a prompt because nothing stored on the server is lost.

## API, consistency and scope

`POST /api/v1/permissions` uses the tagged request/response contracts in
`shared/src/permissions.rs`, bearer authentication and the standard request-ID
error envelope. Inputs are limited to 16 KiB, requests are rate-limited per account
and blocking workers are bounded. Responses are `no-store`.

Each operation authenticates the session, rechecks it under shared account/session
locks, locks the guild and loads current permissions in the same transaction as
the action. Routine authorization uses shared guild locks and focused actor/channel
inputs; full member/role lists are loaded only when management needs them. Guild
writes keep exclusive guild locks. The existing in-process access gate and
post-commit invalidation remain in place. Replay revocation commits separately.
Every guild mutation increments its revision. Editors submit the revision they viewed; a concurrent/stale write
returns 409 and must be refreshed. No client-provided role or permission claim is
trusted. Revoked roles/memberships/sessions take effect on the next HTTP operation.

For the initial personal deployment, the service caps the installation at 100
guilds, each with 500 members, 100 roles including Everyone, 200 channels and 1000 overrides. Lists
are therefore bounded rather than silently truncated; larger installations need
paginated management APIs. Only members with ManageRoles can inspect the full
editor state (including hidden-channel configuration). Every member's
highest-ranked role name and rank are visible to fellow members through the member
list (see [chat.md](chat.md#member-list-and-profile-cards)); permissions and other
assigned roles are not. Members may preview their
own effective permissions; role managers may preview other members.

Open the account ribbon’s **Settings > Instance access** for installation-wide administration. Open the server-header gear for server settings. Overview, Roles, Members, Channels & permissions, Moderation, and Ownership & deletion are separate sections in the server modal. Only sections allowed by the current server snapshot are shown; the backend rechecks every action.
Choose **Server settings** on a guild, select a member and role, edit permissions or
assign/unassign roles. Channel overrides have separate allow/deny checkboxes and a
**Load saved override** action. Preview reports saved effective permissions, not
unsaved form changes. Destructive actions require typing the guild name; ownership
transfer also requires recent reauthentication through the account navigation.

Opening settings from a server selects that server automatically. Owners see a
Delete server form at the bottom, with its own server-name confirmation and submit
button. Deletion requires recent authentication and removes channels and messages.
Owners cannot leave without transferring ownership; their Leave server button is
disabled with an explanatory hover tooltip. Other members can confirm Leave server.
The server list refreshes after a successful leave or deletion.

Chat HTTP operations and socket deliveries now use current database permissions.
Membership/role changes invalidate sockets subscribed to the affected guild; session
changes invalidate that account's sockets. Scoped delivery barriers preserve commit
ordering without blocking unrelated accounts/guilds; eligible clients reconnect.
See [chat.md](chat.md). Do not treat client snapshots as reusable authorization tickets.
Voice signaling checks current sessions, membership, ViewChannel and JoinVoice.
SFU routing also enforces Speak and self mute/deafen. Publisher/receiver writes
use separate atomic media permits and check their generation; access-changing
workers drain admitted media writes and commits pause media until sessions revalidate; revoked sessions are evicted. See [audio.md](audio.md). Moderator voice
disconnects, server mute/deafen and moves enforce the target hierarchy.

EditOwnMessages/DeleteOwnMessages additionally require message authorship;
ManageMessages permits moderation. MoveMembers requires the actor and target to have ViewChannel and JoinVoice in
both source and destination channels. Mute/deafen/move/kick/ban enforce target hierarchy.
Moves can also be made by dragging a sidebar voice participant onto another voice
channel; it is the same revision-checked move ([huddles.md](huddles.md#moving-people-by-dragging)).
ManageHuddles (permission set 3, not granted to Everyone) plans a voice channel's
huddles and splits or regroups it; it needs ViewChannel and JoinVoice there and has
no hierarchy check because a split removes nobody's access ([huddles.md](huddles.md)).
Clients that declare an older permission set never receive the name, and their
role/override edits keep it.

## Group conversations

Private group conversations are not guilds and carry no roles, permissions or
overrides. Their whole rule set (who can add whom, owner powers, blocking,
revocation and history visibility) is in [friends.md](friends.md#group-conversations).
They follow the guild write discipline: lock the group, evaluate current membership
and ownership, and check the submitted group revision in the same transaction;
access-changing commands (leave, remove) drain socket, download and media access
before commit and invalidate it afterwards. Instance owners and administrators
have no implicit access to any group.

## Storage and tests

Migration `20260927020000_permissions` adds instance ownership/admins, guilds,
memberships, roles, assignments, channels and overrides. Rollback removes all those
records and privileges while preserving accounts. It is not a reset procedure.
Migration `20260927030000_guild_passwords` adds optional password protection;
existing servers remain unprotected. Its rollback removes that protection.

Run backend/shared tests in WSL with `--include-ignored`; permission integration
tests only create/drop random schemas in `TEST_DATABASE_URL`. Coverage includes
bootstrap races, ownership/deletion protection, multiple roles, overrides,
cross-guild IDs, hierarchy/escalation attempts, stale grants and concurrent writes.
The existing migration test verifies rollback/reapply. WASM checks cover the editor;
native platform runtime acceptance remains a separate check.

Screen and system-audio publishing currently require `Speak` in addition to
`ViewChannel`/`JoinVoice`. Microphone mute does not mute an explicitly active
screen share. Deafen is audio-only: it silences the microphone and all received
audio but never stops screen, system-audio or camera publishing, or received
video. See
[screen-sharing.md](screen-sharing.md) for the media state and revocation rules.

## Server moderation

Select a server and open **Moderation**, or choose **Moderate** beside a voice
participant. This panel is available to members with KickMembers, BanMembers,
ModerateMembers or MoveMembers; ManageRoles is not required. It returns a bounded
member list and per-target allowed actions without exposing hidden channels or
role configuration. Bans are visible only to BanMembers holders (maximum 1000
active bans per guild). Confirmations identify the target and consequences.

- **Kick from server** requires KickMembers. It removes membership and assigned
  roles; the user may rejoin with the server's credentials.
- **Ban / Unban** requires BanMembers. Banning removes membership/roles and blocks
  both join paths. Unbanning permits joining but does not restore membership or
  roles. Previous messages remain. Bans are scoped to one server.
- **Timeout / Remove timeout** requires ModerateMembers. The API accepts 1 second
  through 28 days; the UI offers 1 minute, 10 minutes, 1 hour, 1 day, 1 week and
  28 days. A null duration clears it. Timeouts retain only ViewChannel/ReadHistory
  from the member's channel grants: sending, edits/deletes, typing, moderation,
  voice and screen sharing are blocked. Overrides and Administrator cannot bypass
  an active timeout; the owner is protected. The restriction survives leaving and
  rejoining. It expires by UTC time without requiring a scheduled database write.
- **Disconnect from voice** requires guild-base MoveMembers. It ends all current
  voice/screen connections for that member in this guild, without banning future
  explicit joins. This is a guild-wide disconnect, not a move to another channel.

Kick, ban, timeout (including clearing) and disconnect require a strictly lower
ranked target member, never the actor or owner. Instance administrators receive no
implicit access. Unban operates on a ban record after membership has been removed.
All writes recheck current grants and the submitted guild revision under the guild
transaction lock. Stale requests return 409; the panel reloads for review without
retrying the action automatically. Revoking a moderator's role takes effect on the
next request, including from a previously opened panel.

The moderation migration stores restrictions independently of membership, with
account/guild deletion cascades. Its rollback permanently removes restrictions.
A persistent per-member voice revision makes existing transports fail revalidation
following a disconnect, kick, ban or applied timeout, even if access is restored
before revalidation. Other users revalidate and continue. Media admission
is paused/drained through commit, preventing packets in either direction from
using stale grants. The existing terminal `revoked` event stops native automatic
reconnection. Chat sockets are invalidated after commits; eligible readers reconnect.
On timeout expiry, the ten-second session maintenance check refreshes composer
permissions through reconnection (or selecting the channel reloads them immediately).

Between full database checks, chat delivery, alert fan-out and voice rosters reuse
the last check's result for at most ten seconds and only while the account,
session, guild and member epochs captured before that check are current. Every
access-changing commit closes those epochs before it commits, so reuse never
outlives a grant change. Only time-based changes (session expiry or idle
lifetime, timeout expiry) can be observed up to ten seconds late; during
database trouble, voice may keep its current epoch for up to 30 seconds. Private
calls and ringing calls are always rechecked. See [chat](chat.md) and
[audio](audio.md).

Tests cover DTO compatibility, hierarchy/self/owner/foreign targets, delegated
moderators without ManageRoles, stale requests, timeout bounds/expiry/removal and
rejoin persistence, chat restrictions, both banned join paths, unban, socket expiry,
and live voice/screen removal with unaffected participants and explicit rejoining.
Three-platform interactive moderation acceptance remains a manual check.


## Member invitations

**Server settings > Members > Invite a member** (ManageInvites) takes a username.
It never adds anyone: it creates a pending invitation addressed to that verified
account, and that account alone decides. Until it accepts there is no membership,
role, member-list entry, presence, profile card, mention or channel access in
either direction.

- **Sending** is the released `GuildChange::AddMember { username }` command, so
  0.1.63 clients keep working: it is evaluated under the guild lock with the
  submitted revision and ManageInvites like other guild changes, bumps the revision,
  and returns the same `State`/`Done` response. Unknown or unverified usernames are
  rejected; current members keep the conflict error; banned accounts are refused.
  Repeating it while an invitation is outstanding changes nothing and is never
  refused for capacity: there is at most one per server and account (`guild_invitations`,
  primary key `(guild_id, account_id)`), and the per-account permission rate
  limit covers it.
- **Cap**: a new invitation is refused with the usual `limit_exceeded` error
  unless the server's members plus its outstanding invitations are below its
  owner's member limit. Joins by other paths and lowered limits can still leave
  the total above the limit; they only block new invitations. Declining, expiry and invitee account deletion free a
  slot; accepting turns it into a membership. Invitations hidden by a block or a ban still take
  their slot until they expire or are answered.
- **Expiry**: an invitation is outstanding for 7 days from its creation. After
  that it is no longer listed, cannot be accepted and frees its slot; declining it
  is harmless. Creating an invitation deletes the server's expired ones under the
  guild lock.
- **Blocks**: if either the inviter or the invitee has blocked the other, the
  invitation is still stored and takes a slot exactly like a delivered one, and
  the response is identical, so neither the response nor the cap reveals the
  block. It is never listed to the blocked/blocking invitee, cannot be accepted
  and does not wake their socket while the block lasts; it becomes visible only if
  the block is removed before it expires. Pending invitations are not listed to
  anyone but the invitee, which keeps that indistinguishable. A block placed later
  likewise hides a pending invitation and refuses its acceptance while it lasts.
- **Delivery**: the invitee's friends socket snapshot carries
  `guild_invitations` (newest first, at most 100): server ID, name and icon, the
  inviter's ID, username, display name and avatar, and the time. Commits wake that
  socket, so invitations appear without a reload. Home → Friends → **Requests**
  lists them above friend requests with **Accept** and **Decline**, and they count
  in the Requests, Friends and Home badges.
- **Accepting** (`AcceptGuildInvitation { guild_id }`) works only for the invited
  account's own invitation; the ID of a server is not a capability. Under the guild
  lock it rechecks that the invitation is still pending and not hidden by a block,
  that the server exists, that the account is not banned and that the owner's
  member limit has room, then joins through the same path as join-by-ID and invite
  codes (revision bump, chat access gate, subscription invalidation; retained
  timeouts and server mutes/deafens apply). It responds `Joined`, like other joins.
- **Declining** (`DeclineGuildInvitation { guild_id }`) deletes the caller's own
  invitation, if any. Joining by any other path also consumes it.
- **Inviter changes**: like invite codes, an invitation stays valid if its sender
  later leaves, loses ManageInvites or deletes their account (then it shows no
  sender). Server deletion and invitee account deletion delete it. There is no
  outgoing-invitation list or cancel yet; banning prevents acceptance, and
  unanswered invitations expire.

Released clients show a sent invitation as a silent success (the member list does
not change) and do not display received invitations; they need the next client
release to accept one. The migration's rollback discards pending invitations.

## Invite links and channel organization

**Server settings > Invite links** requires ManageInvites. Invitations can last
1 minute to 28 days (the UI offers 1 hour, 1 day, 7 days, and 28 days), or never
expire, with 1–500 uses or unlimited uses. The existing command's numeric fields
use zero for no expiry/unlimited uses; `GuildInvite.expires_at` is nullable and
`max_uses: 0` means unlimited. Existing finite invite responses remain readable by
new clients. Older clients cannot decode a null expiry; deploy the desktop update
alongside this backend change. The usage counter saturates at PostgreSQL integer
maximum rather than rejecting otherwise valid unlimited joins.

The header/context-menu **Copy invite link** action creates a non-expiring,
unlimited invite. Repeated copies in the same signed-in app session reuse it only
after a fresh ListInvites permission/revocation check. The client keeps the code
in memory, clears it on session changes, and creates a new link after restart or
revocation. No bearer capability is persisted in client storage. At most 100 active
invitations exist per guild; creation removes expired, spent and revoked records.
List/revoke responses never return a code. Random 256-bit codes are returned once
on creation; the database stores only SHA-256 hashes. Creation/revocation use the
current guild revision under the existing guild transaction lock. Revocation
prevents future joins without removing current members.

Links use the configured API origin and `/invite#CODE`. The fragment is not sent
in HTTP requests or access logs. The public welcome WASM bundle serves `/invite`
without login or a database and uses no-referrer/no-store headers. It tries
`thiscord://invite?origin=ENCODED_ORIGIN#CODE` once (not on phones) and keeps an
explicit **Open the Thiscord app** action for browser consent, an **Open in your
browser** action to `/app/#invite=CODE`, installer links and a copy/paste fallback.
The downloads jump preserves the fragment. API-only installs without the welcome
bundle do not serve this page.

The desktop deep-link plugin registers the scheme in Windows/macOS installers;
Linux registers at startup for AppImages. Single-instance integration forwards
subsequent launches and restores the main window. A native in-memory pending slot
plus subscribe-before-read in the UI handles startup and already-open delivery.
Only the main window can consume it. The validated invitation stays pending
through login/email verification, then prefills **Join a server** for confirmation.
Nothing joins automatically. The native launcher checks the exact scheme/route,
code format and configured API origin; a link can never change the backend.
The web client reads `#invite=CODE` into the same in-memory pending slot, keeps it
through sign-in/verification, prefills **Join a server**, and then removes the
fragment with `history.replaceState`. Join dialogs also accept pasted links, web
client links and codes. Treat links as bearer capabilities.

The `20261023170000_unlimited_invites` rollback revokes and bounds unlimited or
non-expiring invites before restoring old constraints; finite invites survive.
Installed-app acceptance checks on each platform must cover a closed app, an open
app, a tray-hidden app, a signed-out user, browser launch consent, wrong-origin
links, repeated copying, revocation, and a fresh installer. macOS registration
requires an installed bundle; Linux AppImages must first be run from their intended
location. Development builds do not replace Windows' installed protocol handler.

Redemption bypasses the guild password, but requires a verified session and no
guild ban. It preserves existing timeouts and moderator voice restrictions, even
across leave/rejoin. The current owner's member quota, code expiry/revocation,
use increment and membership insertion are checked in one guild-locked transaction,
under the shared instance lock. Concurrent claims cannot overspend the last use or
last member slot. An existing member does not spend another use. Join-by-ID and
invite redemption share the existing per-account attempt limiter. Neither endpoint
logs invitation bodies or codes.

**Server settings > Channel organization** requires ManageChannels independently
of ManageRoles. Create, rename, delete and order text/voice channels, create/edit/
delete categories, and select a category or **No category** for each channel.
Order is an integer 0–10000, ascending with UUID ties; the sidebar groups categories
in that order, places uncategorized channels first and keeps personal pins within
their group. There are at most 50 categories per guild. Category deletion confirms
that children are uncategorized; channel deletion separately confirms permanent
message deletion. Every write checks the current permission and guild revision.

Categories are **organizational only**. They do not grant, inherit, synchronize or
override permissions. Moving, renaming or reordering a channel preserves its UUID,
messages and channel overrides. The normal viewer receives only visible channels
and categories containing at least one visible channel. Channel managers can see
all channel/category names in the organization editor, but receive no role/member
override configuration through that endpoint.

## Moderator voice controls and audit history

**Moderation** includes server mute (MuteMembers), server deafen (DeafenMembers)
and move (MoveMembers), each restricted to lower-ranked members. Server mute
blocks all media publication, including screen/system audio/camera to prevent a
publication bypass; reception remains available. Server deafen is audio-only, like
self deafen: it blocks the microphone and all audio reception (voices, shared
audio, soundboard) but leaves screen shares, cameras and received video running.
Persistent server flags are separate from self flags:
a client cannot clear a server restriction, and a moderator release does not clear
self mute/deafen or restart stopped shares. A persistent monotonic publication
revision records each server mute edge, including ownership-transfer releases;
server deafen edges do not advance it. SFU refresh and native capture consume that
revision even when both restriction and release commit before they observe a
roster. Existing screen and camera sessions are retired; release allows only an
explicit new start. Every server mute edge (even when coalesced) and every observed
server deafen edge is still a microphone and receive-audio boundary; a deafen and
release that both commit unobserved restricted nothing, so need no boundary. Native
microphone admission and playback also consume server restrictions independently
of saved self controls. Media generations fence both ingress
and queued egress across the commit. Sidebar and overlay use the combined flags.
Ownership transfer releases any prior server mute/deafen on the new owner and
audits those releases, since no member may moderate the owner.

Move requires a currently connected source, an available destination slot, and
current actor/target access to both channels. It increments the target's voice
revision, fences the old transport, and sends its authenticated client a destination
notification. The desktop closes old media, stops screen/camera capture and releases
PTT, then reconnects with the existing self settings and fresh destination checks.
A listen-only source stays listen-only after an automatic move; leave and join
explicitly to enable newly granted microphone access. It does not start a
disconnected user's devices. Admission is checked again on
reconnect: a concurrent full room, removal, timeout, or permission loss can leave
the user disconnected. Old clients disconnect safely when receiving the new event;
update the desktop to support automatic moves. A lost signaling connection may
also require an explicit rejoin; no move ticket survives independently of the old
connection's exact revision. This shares the existing single-backend-process limit.

The reason-bearing `moderate` request wraps the existing `GuildChange` and adds an
optional reason of at most 500 characters. Existing `change` requests remain valid
and record an empty reason. The panel and kick/ban/disconnect context-menu
confirmations expose a reason field. Timeout, timeout removal, kick, ban, unban,
disconnect, mute/deafen and move write a durable audit row in the same transaction
as the action. Failed/stale actions write no row. Audit logs retain the latest 1000
successful actions per guild. Moderator or ManageGuild permission is required for
every keyset-paginated read (50 by default, 100 maximum). The moderation panel shows
actor/target IDs, timestamp, action, reason and command details, with pagination.
Account deletion nulls identity references; guild deletion removes its audit log.

Migration `20261023130000_guild_organization` adds these records and fields.
Rollback removes invites, audit history, categories, order and server voice flags;
channels, messages and existing timeout/ban records remain. Schema generation and
migration rollback/reapply were exercised against an isolated test schema, never
the live database. Physical three-platform audio/move acceptance remains manual.
