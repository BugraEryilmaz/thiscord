# Navigation memory

The client remembers a few navigation choices per account on each device. They
live in `localStorage` under `thiscord.navigation.v1.<account id>` (browser site
storage, or the desktop WebView's), are never sent to the backend and are only
hints: every server and channel is still authorized by `ViewGuild` and the chat
socket when it opens. Clearing site data resets them. The pure logic and its
tests are in `frontend/src/recall.rs`.

## Last channel per server

Opening a server from the rail, the quick switcher's server entry, Ctrl+Alt+↑/↓,
the server context menu's **Open server**, or right after creating or joining
one opens the text channel you last had open there. If that channel was deleted
or you can no longer see it (`ViewGuild` lists only channels with
`ViewChannel`), the first text channel in sidebar order opens instead (pinned
channels first). The empty "Choose a channel" view appears only when the server
has no text channel you can see. Voice channels are never opened this way.

Phones keep showing the channel list first, with the remembered channel
highlighted; tapping it opens it. Navigation that names a channel (quick
switcher channel entries, message links, notification banners) opens that
channel as before. Memory for at most 256 servers is kept, and servers you left
are dropped the next time the server list loads.

## Restoring the last place at launch

After sign-in or a restored session, the app reopens where the account last was
on this device: the last server (at its remembered channel), the last direct or
group conversation, or Home. The server is reopened once the session's server
list has loaded and only if it is still listed (its `ViewGuild` request leaves
together with the list's, to save a round trip, and by the web client already with the
check of its session: `thiscord.last-account.v1` holds the account ID that was signed
in last until it signs out); a conversation waits for the
friends snapshot and reopens only while that friend or group is still listed.
Anything else, or a `ViewGuild` refusal, falls back to Home without an error.
A pending invite link and anything that navigates before the lists load (your
own clicks, a notification, a message link, a settings page) win over the
restore. Phones reopen a server at its channel list, like a rail tap; a
conversation opens as it does from the list.

## Server rail order

The rail lists the servers you open most on this device first. Each time a
server opens (rail, keyboard, links, notifications, the launch restore, or
again after Home) its count goes up by one. When a count
reaches 200, every count halves, so old habits fade; at most 512 servers are
counted and servers you left are forgotten. Equal counts keep the order this
device first saw the servers (several new at once: by name).

The order is computed once per app session, from the first server list after
sign-in or launch, and then stays fixed so the rail does not move while you use
it. Servers created or joined during the session go to the end until the next
launch. Ctrl+Alt+↑/↓ and the keyboard roving order follow the rail.

## Unread servers on the rail

A server with unread messages shows a short pill at the rail's left edge, and
a red count when messages mention you; the button's accessible name says so.
Muted channels never count, the same as their sidebar badges. The open server's
counts come live from its chat subscription. Other servers are read with
`ChatRequest::Unread` (only channels you may read, see `docs/chat.md`) when they
first appear in the session's server list, after a server message alert, after an
unread hint and when the notification socket reconnects. Hints cover what raises no
alert: messages in muted channels, deletions and reads on another device
(`notifications::UNREAD_QUERY`, see `docs/notifications.md`); nothing polls.
Requests go one at a time, each
server at most once every 15 seconds, and alert bursts within two seconds share
one request, so a busy server cannot cause a request storm. Counts reset with
the session.

**Mark server as read** in a server's context menu (shown while it has unread
channels) marks each unread channel read through its latest message, one
channel at a time, like the channel menu's **Mark as read**.

## Conversation order

The direct-message sidebar, the Messages list and its groups use the same
order. Conversations with unread messages come first, live as messages arrive
(muted conversations do not float). The rest, and the unread ones among
themselves, follow how often you used each conversation on this device:
opening one counts once, and so does each message you send in it. Counting,
halving and bounds work like the server rail; equal counts keep the order in
which they were first used, then title order.
The popularity order is fixed from the session's first conversation list
(when the friends socket first delivers it after launch) until the next
launch; conversations new to the session go after the others.
