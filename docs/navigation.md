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
