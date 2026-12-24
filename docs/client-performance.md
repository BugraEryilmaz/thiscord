# Client performance

What the Leptos UI (the `/app` web client and the desktop WebView) costs to load,
switch, scroll and leave open, how to measure it, and the limits that keep it that
way. Audio and video pipelines and backend load are covered by the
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

It takes about two minutes, prints every metric with its budget and exits 1 when a
budget is exceeded or a behaviour check fails. `--groups live,idle` limits it and
`--table DIR DIR` compares saved runs. Backends listen on four ports, each with its
own copy of the fixture, so groups that write do not disturb the others; restarting
the script restores the fixture. Close other heavy programs: times are wall-clock.

It is a local tool, not a CI job: shared runners cannot time a browser reliably.
What CI does enforce:

- the bundle's size (`frontend/examples/compress_assets.rs`), plain and brotli;
- stylesheet selectors that make small changes restyle the whole list
  (`frontend/src/style_tests.rs`);
- the socket writer's schedule and frame budget (`frontend/src/outbox.rs`) and the
  message cache's bounds and eviction (`frontend/src/chat_history.rs`);
- the web client's cache and compression headers (`backend/tests/web_app.rs`).

## Results

Chrome, i7-13700K, no throttling unless noted; Before is client 0.1.71.

| | Before | Now |
| --- | ---: | ---: |
| First visit: transferred | 20,376 KB | 2,350 KB |
| First visit: messages painted | 373 ms | 212 ms |
| First visit, slow | 10,073 ms | 1,995 ms |
| Repeat visit: transferred | 219 KB | 19 KB |
| Repeat visit: messages painted | 319 ms | 160 ms |
| Repeat visit, slow | 1,665 ms | 1,277 ms |
| Channel switch, median | 180 ms | 62 ms |
| Server switch, median | 155 ms | 85 ms |
| Conversation switch, median | 85 ms | 50 ms |
| Older page, median | 170 ms | 73 ms |
| Incoming message in a full list: task | 105 ms | 18 ms |
| Incoming message in a full list: script | 19.3 ms | 2.9 ms |
| Presence change: task | 38 ms | 22 ms |
| Keystroke to paint, p95 | 14 ms | 13 ms |
| Scroll frame, p95 (full list) | 22.6 ms | 9.4 ms |
| Scroll script per frame | 7.1 ms | 0.8 ms |
| DOM nodes, 500 rows | 69,378 | 39,454 |
| Event listeners, 500 rows | 14,586 | 2,249 |
| WASM memory, 500 rows | 82 MB | 37 MB |
| WASM memory growth over 24 more switches | 5.8 MB | 0.6 MB |
| Idle: timer callbacks per second | 24.6 | 1.6 |
| Idle: main thread per second | 2.4 ms | 1.0 ms |

"Slow" is a quarter of the CPU speed, 20 Mbit/s and 40 ms latency. Task, script and
style times are Chrome's main-thread totals divided by the number of actions. About
half of the DOM nodes are the empty comments Leptos uses as anchors. The WASM
figure is the module's memory, which never shrinks, so it shows the peak. Transfer
sizes are what this server sends; a CDN in front may also have compressed the old
bundle.

## What keeps it fast

- **Delivery.** The `web` Cargo profile and `wasm-opt -Oz` optimize for size, and
  `--cfg=erase_components` (`.cargo/config.toml`) stops every view from being
  compiled once per type it is nested in. Hashed files are immutable for a year and
  precompressed ([web.md](web.md)).
- **Launch.** The server that will be reopened is requested together with the server
  list, not after it ([navigation](navigation.md)).
- **Rows.** A message row creates its toolbar only near the visible part of the list
  and a menu's panel only while it is open ([chat](chat.md)). Text that cannot
  change, such as times and labels, is rendered once; the list is keyed by language
  so a language change rebuilds it.
- **Live updates.** Each row's grouping and message are separate signals that notify
  only when they change. Eviction from a full window happens 50 rows at a time.
- **Sockets and timers.** Writers sleep until something must be sent. Read
  acknowledgements follow focus, scrolling and new messages. What still runs in an
  idle window: heartbeats, the audio status check and the desktop UI counters.
- **Styles.** No `* + *` rules, and no `:has()` on `html`, `body` or the app shell:
  Chrome rechecks those for the whole subtree on every insertion. Set a class from
  Rust instead.

## Limits

Measured in Chrome on one Windows PC. WebView2 uses the same engine; Safari,
Firefox, WebKitGTK and macOS WKWebView are not measured. The list still holds up to
500 real rows (it is deliberately not virtualized), so its cost grows until then.
