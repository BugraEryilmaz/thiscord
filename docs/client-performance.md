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

It takes about five minutes, prints every metric with its budget and exits 1 when a
budget is exceeded or a behaviour check fails. `--groups live,idle` limits it and
`--table DIR DIR` compares saved runs. Backends listen on four ports, each with its
own copy of the fixture, so groups that write do not disturb the others; restarting
the script restores the fixture. Close other heavy programs: times are wall-clock.
`calibration_ms` times a fixed loop in each browser; compare runs only where it is about
the same, since a computer left alone can halve its clock.

`slow` puts every connection, WebSockets included, through a local 20 Mbit/s, 40 ms
link and runs the page at a quarter of the CPU speed. `voice` holds a call between
two browsers on four processors; one speaks a quarter second every 1.2 s. It compares
when and how long each burst sounds at both ends, measured on the browsers' audio
threads: first undisturbed, then with a speaker's page that is stalled for 400 of every
730 ms, then while twelve endless loops compete for the processors and the speaker keeps
switching channels. Each phase is short; repeat it before reading much into a few
milliseconds.

It is a local tool, not a CI job: shared runners cannot time a browser reliably.
What CI does enforce:

- the bundle's size (`frontend/examples/compress_assets.rs`), plain and brotli;
- stylesheet selectors that make small changes restyle the whole list
  (`frontend/src/style_tests.rs`);
- the socket writer's schedule and frame budget (`frontend/src/outbox.rs`) and the
  message cache's bounds and eviction (`frontend/src/chat_history.rs`);
- how small a friends-socket change is, and that it reproduces the whole snapshot
  (`shared/src/friends.rs`, `backend/tests/chat/friends.rs`);
- that native call packets stay on time on busy processors
  (`frontend/src/audio/cpu_load_tests.rs`, Windows);
- the web client's cache and compression headers (`backend/tests/web_app.rs`).

## Results

Chrome, i7-13700K, no throttling unless noted; Before is client 0.1.71.
Both columns were measured back to back with the processor at its base clock
(`calibration_ms` about 440); boosted, times are roughly half.

| | Before | Now |
| --- | ---: | ---: |
| First visit: transferred | 20,376 KB | 2,092 KB |
| First visit: messages painted | 414 ms | 184 ms |
| First visit, slow: first paint | 8,070 ms | 234 ms |
| First visit, slow: messages painted | 10,020 ms | 1,672 ms |
| Repeat visit: transferred | 219 KB | 20 KB |
| Repeat visit: messages painted | 339 ms | 175 ms |
| Repeat visit, slow: messages painted | 2,888 ms | 1,021 ms |
| Channel switch, median | 184 ms | 54 ms |
| Channel switch, p95 | 217 ms | 64 ms |
| Back to a recent channel, median | 197 ms | 39 ms |
| Back to a recent channel, slow link | 224 ms | 34 ms |
| Server switch, median | 185 ms | 52 ms |
| Conversation switch, median | 83 ms | 42 ms |
| Older page, median | 169 ms | 74 ms |
| Incoming message in a full list: task | 138 ms | 20 ms |
| Incoming message in a full list: script | 23.7 ms | 2.7 ms |
| Private message: task | 40 ms | 13 ms |
| Private message: received | 58.0 KB | 1.7 KB |
| Presence change: task | 50 ms | 24 ms |
| Keystroke to paint, p95 | 14 ms | 13 ms |
| Scroll frame, p95 (full list) | 20.2 ms | 13.8 ms |
| Scroll script per frame | 8.4 ms | 0.9 ms |
| DOM nodes, 500 rows | 69,378 | 32,240 |
| Event listeners, 500 rows | 14,586 | 2,102 |
| WASM memory, 500 rows | 82 MB | 36 MB |
| WASM memory growth over 24 more switches | 4.3 MB | 0.3 MB |
| Idle: timer callbacks per second | 24.6 | 0.5 |
| Idle: main thread per second | 6.1 ms | 2.2 ms |
| Idle private conversation: received per minute | 147.8 KB | 1.1 KB |
| Voice, quiet: delay, median / worst | 70 / 90 ms | 70 / 80 ms |
| Voice, stalled page: speech heard | 83 % | 100 % |
| Voice, stalled page: delay, median / worst | 90 / 290 ms | 50 / 51 ms |
| Voice, busy processors: speech heard | 100 % | 100 % |
| Voice, busy processors: delay, median / worst | 64 / 106 ms | 74 / 90 ms |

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
  desktop connects it while its session is renewed. The member list appears 40 rows
  per frame, after the messages.
- **Going back.** Channels and private conversations left recently show their last
  messages in the first frame, then the server's ([chat](chat.md)).
- **Rows.** A message row creates its toolbar only near the visible part of the list
  and a menu's panel only while it is open ([chat](chat.md)). Text that cannot
  change, such as times and labels, is rendered once; the list is keyed by language
  so a language change rebuilds it. Message text is written without the comment nodes
  Leptos uses as anchors; with `erase_components` every element in a `view!` has one,
  so avoid wrappers inside rows.
- **Live updates.** Each row's grouping and message are separate signals that notify
  only when they change. Eviction from a full window happens 50 rows at a time. The
  friends socket sends what changed, not the list ([friends](friends.md)).
- **Sockets and timers.** Writers sleep until something must be sent. Read
  acknowledgements follow focus, scrolling and new messages. What still runs in an
  idle window: heartbeats and, on the desktop, the audio status check and UI counters.
- **Voice.** Native call audio never waits for an ordinary thread, and browser voice
  activation opens when the page is too busy to measure ([audio](audio.md)).
- **Styles.** No `* + *` rules, and no `:has()` on `html`, `body` or the app shell:
  Chrome rechecks those for the whole subtree on every insertion. Set a class from
  Rust instead.

## Limits

In the browser, encoding, encryption and network threads belong to the browser: their
priority cannot be raised from a page, so only the desktop app can promise that a fully
loaded computer adds no delay. Voice is measured end to end in Chrome, and for the
desktop app between the audio worker and the receiving track.

Measured in Chrome on one Windows PC. WebView2 uses the same engine; Safari,
Firefox, WebKitGTK and macOS WKWebView are not measured. The list still holds up to
500 real rows (it is deliberately not virtualized), so its cost grows until then.
