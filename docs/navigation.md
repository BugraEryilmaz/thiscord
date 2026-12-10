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
list has loaded and only if it is still listed; a conversation waits for the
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
