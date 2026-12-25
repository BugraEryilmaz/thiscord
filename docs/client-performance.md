# Client performance

What the Leptos UI (the `/app` web client and the desktop WebView) costs to load,
switch, scroll and leave open, how to measure it, and the limits that keep it that
way, and whether voice stays on time while the computer is busy. Codec work, video
pipelines and backend load are covered by the
[performance audit](performance-audit.md) and [load benchmarks](load-benchmarks.md).

## Measuring

`scripts/client-bench.py` drives headless Chrome through the DevTools protocol
against isolated local backends with a synthetic fixture: 12 servers, 252 members
and 48 text channels in the open one, a 3,000-message channel with markdown,
replies, mentions and reactions, and 121 friends.

```sh
# WSL or Linux, from the repository root; builds nothing, uses its own databases
cargo build --release -p thiscord-backend
scripts/client-bench-backend.sh frontend/dist-app
# Any host with Chrome and Python (pip install websocket-client)
python scripts/client-bench.py http://localhost:3910 --out results
```

It takes about seven minutes, prints every metric with its budget and exits 1 when a
budget is exceeded or a behaviour check fails. `--groups live,idle` limits it and
`--table DIR DIR` compares saved runs. Backends listen on four ports, each with its
own copy of the fixture, so groups that write do not disturb the others; restarting
the script restores the fixture. Close other heavy programs: times are wall-clock. A
group over a budget is measured once more, alone, since another program can only slow it
down; a regression is over it both times.
`calibration_ms` times a fixed loop in each browser; compare runs only where it is about
the same, since a computer left alone can halve its clock.

`slow` puts every connection, WebSockets included, through a local 20 Mbit/s, 40 ms
link and runs the page at a quarter of the CPU speed. `voice` holds a call between
two browsers on four processors; one speaks a quarter second every 1.2 s, so voice
activation closes before each word. It compares when and how long each word sounds at
both ends, measured on the browsers' audio threads:

- `quiet`: undisturbed;
- `interrupted`: the speaker's page stalls for 400 ms from 60 ms before every word;
- `stalled`: it stalls for 400 of every 730 ms;
- `flooded`: the listener's page does, while messages pour into the open channel;
- `busy`: twelve endless loops compete for the processors and the speaker keeps
  switching channels.

Each phase is short; repeat it before reading much into a few milliseconds.

It is a local tool, not a CI job: shared runners cannot time a browser reliably.
What CI does enforce:

- the bundle's size (`frontend/examples/compress_assets.rs`), plain and brotli;
- stylesheet selectors that make small changes restyle the whole list
  (`frontend/src/style_tests.rs`);
- the socket writer's schedule and frame budget (`frontend/src/outbox.rs`) and the
  message cache's bounds and eviction (`frontend/src/chat_history.rs`);
- how small a friends-socket change is, and that it reproduces the whole snapshot
  (`shared/src/friends.rs`, `backend/tests/chat/friends.rs`);
- that native call packets stay on time on busy processors, and that a whole call
  loses nothing there (`frontend/src/audio/cpu_load_tests.rs`,
  `frontend/tests/voice_under_load.rs`, Windows);
- the browser gate's arithmetic (`frontend/src/browser_call.rs`);
- the web client's cache and compression headers (`backend/tests/web_app.rs`).

## Results

Chrome, i7-13700K, no throttling unless noted; Before is client 0.1.71,
Now the median of three complete runs. Both columns were measured with the processor at
its base clock (`calibration_ms` about 440); boosted, times are roughly half.

| | Before | Now |
| --- | ---: | ---: |
| First visit: transferred, sockets included | 20,523 KB | 2,123 KB |
| First visit: messages painted | 396 ms | 178 ms |
| First visit, slow: first paint | 8,128 ms | 226 ms |
| First visit, slow: messages painted | 9,509 ms | 1,647 ms |
| Repeat visit: transferred, sockets included | 367 KB | 40 KB |
| Repeat visit: messages painted | 334 ms | 148 ms |
| Repeat visit, slow: messages painted | 4,139 ms | 920 ms |
| Channel switch, median | 189 ms | 46 ms |
| Channel switch, p95 | 240 ms | 56 ms |
| Back to a recent channel, median | 193 ms | 30 ms |
| Back to a recent channel, slow link | 173 ms | 30 ms |
| Server switch, median | 179 ms | 48 ms |
| Conversation switch, median | 88 ms | 43 ms |
| Older page, median | 185 ms | 63 ms |
| Incoming message in a full list: task | 132 ms | 11 ms |
| Incoming message in a full list: script | 22.9 ms | 2.7 ms |
| Private message: task | 43 ms | 11 ms |
| Private message: received | 58.0 KB | 1.7 KB |
| Presence change: task | 47 ms | 13 ms |
| Keystroke to paint, p95 | 12 ms | 12 ms |
| Scroll frame, p95 (full list) | 25.1 ms | 16.7 ms |
| Scroll script per frame | 8.5 ms | 0.2 ms |
| DOM nodes, newly opened channel | 13,758 | 8,579 |
| DOM nodes, 500 rows | 69,378 | 25,504 |
| Event listeners, 500 rows | 14,586 | 1,470 |
| WASM memory, 500 rows | 82 MB | 34 MB |
| DOM nodes left by 24 more switches | 0 | 0 |
| WASM memory growth over 24 more switches | 4.1 MB | 0.2 MB |
| Idle: timer callbacks per second | 24.6 | 0.2 |
| Idle: main thread per second | 4.4 ms | 0.8 ms |
| Hidden: main thread per second | 1.8 ms | 0.1 ms |
| Idle private conversation: received per minute | 147.4 KB | 0.6 KB |
| Voice, quiet: delay, median / worst | 81 / 91 ms | 81 / 81 ms |
| Voice, page stalled before each word: speech heard | 0 % | 100 % |
| Voice, page stalled before each word: delay, median / worst | — | 81 / 81 ms |
| Voice, page stalled most of the time: speech heard | 67 % | 100 % |
| Voice, page stalled most of the time: delay, median / worst | 94 / 178 ms | 70 / 71 ms |
| Voice, listener stalled, messages pouring in: delay, median / worst | 80 / 89 ms | 80 / 81 ms |
| Voice, busy processors: speech heard | 100 % | 100 % |
| Voice, busy processors: delay, median / worst | 68 / 98 ms | 72 / 81 ms |

Task, script and
style times are Chrome's main-thread totals divided by the number of actions. The WASM
figure is the module's memory, which never shrinks, so it shows the peak. Transfer
sizes are what this server sends; a CDN in front may also have compressed the old
bundle.

## What keeps it fast

- **Delivery.** The `web` Cargo profile and `wasm-opt -Oz` optimize for size, and
  `--cfg=erase_components` (`.cargo/config.toml`) stops every view from being
  compiled once per type it is nested in. Hashed files are immutable for a year and
  precompressed ([web.md](web.md)).
- **Launch.** `index.html` contains the start screen, so it shows as soon as the
  stylesheet is there. The server that will be reopened is requested together with the
  server list, not after it ([navigation](navigation.md)), and each socket sends its
  first request with its token. A web client that was signed in last time asks for
  both, and connects the chat socket, together with the check of its session; the
  desktop connects it while its session is renewed.
- **Going back.** Channels and private conversations left recently show their last
  messages in the first frame, then the server's ([chat](chat.md)).
- **Rows.** A conversation paints the rows that fit the window first. A message row has
  its toolbar only near the visible part of the list, created when it is reached or when
  the list has come to rest, and a menu's panel only while it is open
  ([chat](chat.md)). The member list holds rows down to one window height below its
  view, and blank space for the rest. Text that cannot
  change, such as times and labels, is rendered once; the list is keyed by language
  so a language change rebuilds it. Message text is written without the comment nodes
  Leptos uses as anchors; with `erase_components` every element in a `view!` has one,
  so avoid wrappers inside rows.
- **Live updates.** Each row's grouping and message are separate signals that notify
  only when they change. Eviction from a full window happens 50 rows at a time. The
  friends socket sends what changed, not the list ([friends](friends.md)). Both event
  sockets compress frames above 1.2 KB (`shared/src/frames.rs`).
- **Sockets and timers.** Writers sleep until something must be sent. Read
  acknowledgements follow focus, scrolling and new messages; hints about other servers'
  unread messages are pushed ([navigation](navigation.md)). What still runs in an idle
  window: a heartbeat every ten seconds on each of the three event sockets. The desktop
  adds a status check every minute and, while visible, a measurement of the main
  thread's delay every two seconds for the admin diagnostics; its hidden voice overlay
  waits for an event.
- **Voice.** Native call audio never waits for an ordinary thread, and browser voice
  activation runs on the browser's audio thread ([audio](audio.md)).
- **Styles.** No `* + *` rules, and no `:has()` on `html`, `body` or the app shell:
  Chrome rechecks those for the whole subtree on every insertion. Set a class from
  Rust instead.

## Limits

In the browser, encoding, encryption and network threads belong to the browser: their
priority cannot be raised from a page, so only the desktop app can promise that a fully
loaded computer adds no delay. With three times as many endless loops as processors, one
of about eighty words was lost and one cut short, both within the browser. Voice is
measured between microphone and speakers in Chrome, and between virtual ones for the
desktop app; real devices and networks add their own delay.

Measured in Chrome on one Windows PC. WebView2 uses the same engine; Safari,
Firefox, WebKitGTK and macOS WKWebView are not measured. The list still holds up to
500 real rows (it is deliberately not virtualized), so its cost grows until then.
