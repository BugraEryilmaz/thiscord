#!/usr/bin/env python3
"""Client performance benchmark and behaviour checks for the /app web client.
Measurement tooling, not application code: page hooks are injected through the
DevTools protocol. Start scripts/client-bench-backend.sh first (docs/client-performance.md).

  python scripts/client-bench.py http://localhost:3910                  # everything, about seven minutes
  python scripts/client-bench.py http://localhost:3910 --groups live    # one group
  python scripts/client-bench.py http://localhost:3910 --out DIR        # also keep JSON and screenshots
  python scripts/client-bench.py --table DIR [DIR...]                   # compare saved runs

Groups run in parallel, each in its own headless browser and, when it writes, on
its own backend. Exits 1 when a check fails or a metric is over its budget.
Needs Chrome/Chromium (CHROME overrides the path) and `pip install websocket-client`.
"""
import argparse, asyncio, base64, bisect, contextlib, glob, json, math, os, shutil, socket, statistics, struct, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.parse, urllib.request, uuid, wave

PASSWORD = "hill-climb-password-1"
# group -> port offset. Groups that run together have their own backend and database.
GROUPS = {"load": 0, "slow": 2, "switch": 0, "home": 1, "history": 2, "live": 1, "idle": 2, "checks": 3, "voice": 0}
# Run in waves: more browsers at once would measure each other, and voice loads the processor.
WAVES = (("load",), ("live", "idle", "checks"), ("switch", "home", "history"), ("slow",), ("voice",))

# Upper bounds, never looser than what docs/client-performance.md promises. Counts are
# properties of the client and hold on any machine; times are for a processor like the
# reference PC's at full speed, and a frame is 16.7 ms wherever a frame is waited for.
BUDGETS = {
    "load.cold.kilobytes": 2600, "load.warm.kilobytes": 50, "load.warm.asset_requests": 1,
    "load.cold.painted_ms": 250, "load.warm.painted_ms": 150,
    "slow.cold.first_paint_ms": 900, "slow.cold.painted_ms": 2500, "slow.warm.first_paint_ms": 500, "slow.warm.painted_ms": 1500,
    "slow.channel_switch.p95_ms": 130, "slow.channel_return.p95_ms": 34,
    "channel_switch.p50_ms": 35, "channel_switch.p95_ms": 50, "channel_switch.task_ms": 35, "channel_switch.request_ms": 5,
    "quick_switch.p95_ms": 50, "quick_switch.request_p95_ms": 8,
    "channel_return.p50_ms": 20, "channel_return.p95_ms": 34, "conversation_return.p95_ms": 34,
    "server_switch.p50_ms": 45, "server_switch.p95_ms": 60, "conversation_switch.p50_ms": 35, "conversation_switch.p95_ms": 50,
    "older_page.p50_ms": 45, "older_page.p95_ms": 65,
    "rows_500.dom_nodes": 26000, "rows_500.listeners": 1800, "rows_500.wasm_mb": 42, "rows_500.nodes_per_row": 42,
    "rows_50.dom_nodes": 6000, "rows_50.listeners": 1400, "rows_50.closed_dialog_nodes": 800,
    "leak.dom_nodes": 300, "leak.listeners": 50, "leak.wasm_mb": 2,
    "scroll.main_thread_p95_ms": 4, "scroll.script_ms": .5, "hover.task_ms": 4.5,
    "message.script_ms": 2, "message.task_ms": 8.5, "message.received_kilobytes": 3,
    "private_message.script_ms": 2, "private_message.task_ms": 8.5, "private_message.received_kilobytes": 2, "presence.task_ms": 8.5, "typing_notice.task_ms": 7.5,
    "keystroke.p50_ms": 8, "keystroke.added_p95_ms": 10, "keystroke.task_ms": 5, "keystroke.script_ms": 1,
    "idle.timers_per_s": 1.2, "idle.task_ms_per_s": 1, "idle.frames_sent_per_min": 24, "idle.received_kilobytes_per_min": 6, "idle.http_requests": 0,
    "hidden.timers_per_s": 1, "hidden.task_ms_per_s": .5, "hidden.http_requests": 0,
    "voice.quiet.delay_p95_ms": 120, "voice.interrupted.delay_p95_ms": 120, "voice.stalled.delay_p95_ms": 120, "voice.reconnected.delay_p95_ms": 120, "voice.flooded.delay_p95_ms": 120, "voice.busy.delay_p95_ms": 160,
    "voice.quiet.concealed_percent": 2, "voice.interrupted.concealed_percent": 2, "voice.stalled.concealed_percent": 2, "voice.reconnected.concealed_percent": 2, "voice.flooded.concealed_percent": 2, "voice.busy.concealed_percent": 3,
}
# Lower bounds. `sent` is what leaves the page's audio graph; `speech` what the listener hears.
AT_LEAST = {"typing_notice.seen": 3, "voice.quiet.heard_percent": 100, "voice.interrupted.heard_percent": 100, "voice.stalled.heard_percent": 100, "voice.reconnected.heard_percent": 100,
            "voice.flooded.heard_percent": 100, "voice.busy.heard_percent": 95, "voice.quiet.shortest_speech_ms": 220, "voice.interrupted.shortest_speech_ms": 220,
            "voice.stalled.shortest_speech_ms": 220, "voice.reconnected.shortest_speech_ms": 220, "voice.flooded.shortest_speech_ms": 220, "voice.busy.typical_speech_ms": 240, "voice.busy.shortest_sent_ms": 220}

HOOKS = r"""(() => {
  const T = window.__bench = {timers: 0, t: {}, wasm: null, sent: [], received: []};
  performance.setResourceTimingBufferSize(10000);  // Requests are counted by it; the default stops at 250.
  const timeout = window.setTimeout, interval = window.setInterval;
  // A wakeup is one timer callback that ran, whichever way it was scheduled.
  const counted = f => typeof f === 'function' ? (...a) => { T.timers++; return f(...a); } : f;
  window.setTimeout = (f, ms, ...a) => timeout.call(window, counted(f), ms, ...a);
  window.setInterval = (f, ms, ...a) => interval.call(window, counted(f), ms, ...a);
  const send = WebSocket.prototype.send;
  WebSocket.prototype.send = function (data) {
    if (!this.__serial) { const serial = this.__serial = T.sockets = (T.sockets || 0) + 1; this.addEventListener('message', () => T.received.push([performance.now(), serial])); }
    T.sent.push([performance.now(), String(data).match(/"type":"(\w+)"/)?.[1], this.__serial]); return send.call(this, data);
  };
  addEventListener('TrunkApplicationStarted', e => { T.wasm = e.detail.wasm; T.t.started = performance.now(); });
  new MutationObserver(() => {
    if (!T.t.shell && document.querySelector('.app-shell')) T.t.shell = performance.now();
    if (!T.t.rows && document.querySelector('li.message-row')) {
      T.t.rows = performance.now();
      __painted().then(at => T.t.painted = at);
    }
  }).observe(document, {childList: true, subtree: true});
  window.__painted = () => new Promise(r => requestAnimationFrame(() => timeout.call(window, () => r(performance.now()), 0)));
  window.__until = (f, ms = 15000) => new Promise((ok, no) => {
    const start = performance.now();
    const step = () => {
      let v; try { v = f(); } catch (e) {}
      if (v) return ok(v);
      if (performance.now() - start > ms) return no(new Error('timeout: ' + f));
      requestAnimationFrame(step);
    };
    step();
  });
  window.__rows = () => [...document.querySelectorAll('li.message-row')];
  window.__list = () => document.querySelector('[aria-label="Messages"]');
  window.__button = text => [...document.querySelectorAll('button')].find(b => b.textContent.trim() === text);
  window.__channel = name => document.querySelector(`button.channel-item[data-context-channel="${window.__channels[name]}"]`);
  // Scrolls the way a user does: with an event that says so. The client keeps a list that
  // nobody touched at its newest message when the layout changes.
  window.__scroll = top => { const L = __list(); L.dispatchEvent(new WheelEvent('wheel', {bubbles: true})); L.scrollTop = top; };
  // Resolves once the first frame in which `f` holds is painted. It looks at the start of
  // each frame; a timer set there runs after that frame is painted.
  window.__shown = async f => {
    await new Promise(requestAnimationFrame); await __until(f);
    return new Promise(r => timeout.call(window, () => r(performance.now()), 0));
  };
  // Clicks and resolves once other messages are painted.
  window.__open = async button => {
    const old = new Set(__rows().map(r => r.dataset.messageId));
    const start = performance.now(), sockets = T.sockets; let last = start, gap = 0;
    button.click();
    const end = await __shown(() => { const n = performance.now(), r = __rows(); gap = Math.max(gap, n - last); last = n; return r.length >= 20 && !old.has(r[0].dataset.messageId) && !old.has(r.at(-1).dataset.messageId); });
    // Tells a frozen page from a late answer when a run has an outlier.
    if (end - start > 1000) console.warn(`slow open: ${Math.round(end - start)} ms, longest frame ${Math.round(gap)} ms, new sockets ${T.sockets - sockets}, ` +
      `requests ${performance.getEntriesByType('resource').filter(e => e.responseEnd > start).map(e => e.name.split('/').pop() + ' ' + Math.round(e.startTime - start) + '+' + Math.round(e.duration))}, ` +
      `sent ${T.sent.filter(([at]) => at > start - 10000).map(([at, type]) => Math.round(at - start) + ' ' + type)}`);
    const request = T.sent.find(([at, type]) => at >= start && (type === 'subscribe' || type === 'select'));
    const answer = request && T.received.find(([at, serial]) => at > request[0] && serial === request[2]);
    return {ms: end - start, request: request ? request[0] - start : null, answer: answer ? answer[0] - request[0] : 0};
  };
  // The row being read: the first one reaching into the list, and its offset.
  window.__reading = () => {
    const top = __list().getBoundingClientRect().top;
    const row = __rows().find(r => r.getBoundingClientRect().bottom > top + 1);
    return {id: row.dataset.messageId, offset: row.getBoundingClientRect().top - top};
  };
})()"""


def chrome():
    candidates = [os.environ.get("CHROME"), r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                  *map(shutil.which, ("google-chrome", "chromium", "chromium-browser"))]
    return next((c for c in candidates if c and os.path.exists(c)), None) or sys.exit("Chrome not found; set CHROME")


def median(values): return round(statistics.median(values), 1)
def p95(values): return round(sorted(values)[min(len(values) - 1, int(len(values) * .95))], 1)
def timing(values): return {"p50_ms": median(values), "p95_ms": p95(values)}
def switches(found):
    """Times of `__open`. What the server took longer for an answer than it usually does is not
    the client's; `answer_ms` and `slowest_answer_ms` show it."""
    answers = [f["answer"] for f in found]; usual = statistics.median(answers)
    return timing([f["ms"] - max(0, f["answer"] - usual) for f in found]) | {"answer_ms": median(answers), "slowest_answer_ms": round(max(answers), 1)}


class SlowLink:
    """A phone-class network for HTTP and WebSockets alike, which DevTools throttling
    is not: 20 Mbit/s and 20 ms each way, plus a round trip to connect."""
    BYTES_PER_S, ONE_WAY_S = 2.5e6, .02

    def __init__(self, port):
        self.loop, self.ready = asyncio.new_event_loop(), threading.Event()
        threading.Thread(target=self.run, args=(port,), daemon=True).start()
        self.ready.wait(5)

    def run(self, port):
        asyncio.set_event_loop(self.loop)
        self.loop.set_exception_handler(lambda *_: None)  # Browsers reset connections they no longer need.
        async def accept(reader, writer):
            with contextlib.suppress(OSError):
                target_reader, target_writer = await asyncio.open_connection("127.0.0.1", port)
                await asyncio.gather(self.carry(reader, target_writer, 2 * self.ONE_WAY_S), self.carry(target_reader, writer, 0))
        server = self.loop.run_until_complete(asyncio.start_server(accept, "127.0.0.1", 0))
        self.port = server.sockets[0].getsockname()[1]; self.ready.set()
        self.loop.run_forever()

    async def carry(self, reader, writer, connect):
        queue, free = asyncio.Queue(64), self.loop.time() + connect
        async def deliver():
            while (item := await queue.get())[1]:
                await asyncio.sleep(max(0, item[0] - self.loop.time()))
                writer.write(item[1]); await writer.drain()
        task = asyncio.create_task(deliver())
        with contextlib.suppress(OSError):
            while data := await reader.read(16384):
                free = max(free, self.loop.time()) + len(data) / self.BYTES_PER_S
                await queue.put((free + self.ONE_WAY_S, data))
        await queue.put((0, b""))
        with contextlib.suppress(OSError): await task; writer.close()


@contextlib.contextmanager
def busy_processors():
    """Other programs keep every processor this process and its browsers may use busy."""
    load = [subprocess.Popen([sys.executable, "-c", "while True: pass"]) for _ in range(3 * PROCESSORS)]
    full_speed([process.pid for process in load])
    try: yield load
    finally:
        for process in load: process.kill(); process.wait()


# Voice runs on this many processors, so that keeping them busy leaves the rest of the machine alone.
PROCESSORS = 4
def limit_processors():
    if hasattr(os, "sched_setaffinity"): os.sched_setaffinity(0, range(PROCESSORS))
    elif os.name == "nt":
        ctypes, kernel = kernel32()
        kernel.SetProcessAffinityMask(ctypes.c_void_p(kernel.GetCurrentProcess()), ctypes.c_size_t((1 << PROCESSORS) - 1))


def kernel32():
    import ctypes
    kernel = ctypes.WinDLL("kernel32"); kernel.OpenProcess.restype = kernel.GetCurrentProcess.restype = ctypes.c_void_p
    return ctypes, kernel


def full_speed(processes):
    """Windows halves the speed of programs without a window. One in use never runs like
    that, and a page's frames then wait more than they work."""
    if os.name != "nt": return
    ctypes, kernel = kernel32()
    class Throttling(ctypes.Structure): _fields_ = [("version", ctypes.c_ulong), ("control", ctypes.c_ulong), ("state", ctypes.c_ulong)]
    off = Throttling(1, 1, 0)
    for process in processes:
        if handle := ctypes.c_void_p(kernel.OpenProcess(0x200, False, process)):
            kernel.SetProcessInformation(handle, 4, ctypes.byref(off), ctypes.sizeof(off)); kernel.CloseHandle(handle)


def processor_seconds(process=None):
    """Processor time a process has used, or all programs together; 0 where unknown."""
    with contextlib.suppress(OSError, ValueError):
        if os.name == "nt":
            ctypes, kernel = kernel32(); times = [ctypes.c_ulonglong() for _ in range(4)]
            if process is None:
                kernel.GetSystemTimes(*map(ctypes.byref, times[:3])); idle, system, user = (t.value for t in times[:3])
                return (system + user - idle) / 1e7  # The system's time includes the idle time.
            if handle := ctypes.c_void_p(kernel.OpenProcess(0x1000, False, process)):
                kernel.GetProcessTimes(handle, *map(ctypes.byref, times)); kernel.CloseHandle(handle)
            return (times[2].value + times[3].value) / 1e7
        with open("/proc/stat" if process is None else f"/proc/{process}/stat") as f: line = f.readline()
        fields = line.split()[1:] if process is None else line.rpartition(")")[2].split()[11:13]
        return sum(int(v) for i, v in enumerate(fields) if process is not None or i in (0, 1, 2, 5, 6)) / os.sysconf("SC_CLK_TCK")
    return 0


class Browser:
    """One headless Chrome with one emulated-focus page."""

    def __init__(self, base, *arguments):
        import websocket
        self.base, self.serial, self.events = base, 0, []
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0)); port = s.getsockname()[1]
        self.profile = tempfile.mkdtemp(prefix="client-bench-")
        self.process = subprocess.Popen(
            [chrome(), "--headless=new", f"--remote-debugging-port={port}", "--remote-allow-origins=*",
             f"--user-data-dir={self.profile}", "--no-first-run", "--disable-extensions", "--disable-background-networking",
             # Drawn by the processor: pages drawn by the graphics card at times got no
             # frame for seconds. Nor is a covered window slowed.
             "--disable-gpu", "--disable-features=CalculateNativeWinOcclusion", "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding",
             "--window-size=1600,1000", "--enable-precise-memory-info", "--js-flags=--expose-gc", *arguments, "about:blank"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(100):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version", timeout=2) as r:
                    url = json.loads(r.read())["webSocketDebuggerUrl"]
                break
            except OSError:
                time.sleep(.1)
        self.ws = websocket.create_connection(url, suppress_origin=True, timeout=60)
        self.session = None
        target = self.call("Target.createTarget", url="about:blank")["targetId"]
        self.session = self.call("Target.attachToTarget", targetId=target, flatten=True)["sessionId"]
        for domain in ("Page", "Runtime", "Network"): self.call(domain + ".enable")
        # Work is counted in processor time: other programs cannot add to it.
        self.call("Performance.enable", timeDomain="threadTicks")
        self.call("Emulation.setFocusEmulationEnabled", enabled=True)
        self.call("Page.addScriptToEvaluateOnNewDocument", source=HOOKS)

    def processes(self):
        page, self.session = self.session, None  # A question to the browser, not the page.
        try: return [process["id"] for process in self.call("SystemInfo.getProcessInfo")["processInfo"]]
        finally: self.session = page

    def full_speed(self): full_speed(self.processes())
    def processor_seconds(self): return sum(map(processor_seconds, self.processes()))

    def close(self):
        self.session = None
        try: self.call("Browser.close"); self.process.wait(10)
        except Exception: self.process.kill(); self.process.wait()
        for _ in range(20):  # Chrome's helpers hold files for a moment after it exits.
            shutil.rmtree(self.profile, ignore_errors=True)
            if not os.path.exists(self.profile): break
            time.sleep(.25)

    def call(self, method, **params):
        self.serial += 1
        message = {"id": self.serial, "method": method, "params": params}
        if self.session: message["sessionId"] = self.session
        self.ws.send(json.dumps(message))
        while True:
            reply = json.loads(self.ws.recv())
            if reply.get("id") == self.serial:
                if "error" in reply: raise RuntimeError(f"{method}: {reply['error']}")
                return reply["result"]
            self.events.append(reply)

    def js(self, expression):
        reply = self.call("Runtime.evaluate", expression=expression, awaitPromise=True, returnByValue=True, userGesture=True)
        if "exceptionDetails" in reply:
            detail = reply["exceptionDetails"]
            raise RuntimeError(detail.get("exception", {}).get("description", detail["text"])[:500])
        return reply["result"].get("value")

    def key(self, key, code=0, modifiers=0, text=None):
        event = {"key": key, "code": key, "windowsVirtualKeyCode": code, "modifiers": modifiers}
        self.call("Input.dispatchKeyEvent", type="keyDown", **event, **({"text": text} if text else {}))
        self.call("Input.dispatchKeyEvent", type="keyUp", **event)

    def seen(self):
        """The number of events so far, including those that arrived meanwhile."""
        self.js("1"); return len(self.events)

    def received(self, since=0):
        """Kilobytes of WebSocket messages, as transferred, among the events from `since` on."""
        self.seen()
        frames = [e["params"]["response"] for e in self.events[since:] if e.get("method") == "Network.webSocketFrameReceived"]
        return sum(len(base64.b64decode(f["payloadData"]) if f["opcode"] == 2 else f["payloadData"].encode()) for f in frames) / 1000

    def cost(self):
        metrics = {m["name"]: m["value"] for m in self.call("Performance.getMetrics")["metrics"]}
        return {"task_ms": metrics["TaskDuration"] * 1000, "script_ms": metrics["ScriptDuration"] * 1000,
                "style_ms": metrics["RecalcStyleDuration"] * 1000}

    def per(self, before, count):
        after = self.cost()
        return {k: round((after[k] - before[k]) / count, 2) for k in after}

    def main_thread_per_frame(self, act):
        """Runs `act` and returns the main thread's processor time for each frame."""
        first = self.seen(); self.call("Tracing.start", categories="devtools.timeline,disabled-by-default-devtools.timeline", transferMode="ReportEvents")
        act(); self.call("Tracing.end")
        while not any(e.get("method") == "Tracing.tracingComplete" for e in self.events[first:]): self.js("1")
        events = [x for e in self.events[first:] if e.get("method") == "Tracing.dataCollected" for x in e["params"]["value"]]
        del self.events[first:]
        frames = [x for x in events if x["name"] == "FireAnimationFrame"]
        thread = statistics.mode((x["pid"], x["tid"]) for x in frames); starts = sorted(x["ts"] for x in frames if (x["pid"], x["tid"]) == thread)
        work = [0] * len(starts)
        for x in events:
            if x["name"] == "RunTask" and (x["pid"], x["tid"]) == thread and starts[0] <= x["ts"] < starts[-1]: work[bisect.bisect(starts, x["ts"]) - 1] += x.get("tdur", x.get("dur", 0)) / 1000
        return work[:-1]

    def memory(self):
        # Removed rows are freed over several collections: count once that has settled.
        dom = None
        for _ in range(12):
            self.js("gc(), 1"); time.sleep(.25)
            last, dom = dom, self.call("Memory.getDOMCounters")
            if last == dom: break
        heap, wasm = self.js("[performance.memory.usedJSHeapSize, __bench.wasm.memory.buffer.byteLength]")
        return {"dom_nodes": dom["nodes"], "listeners": dom["jsEventListeners"], "js_mb": round(heap / 1e6, 1), "wasm_mb": round(wasm / 1e6, 1)}

    def screenshot(self, path):
        with open(path, "wb") as f:
            f.write(base64.b64decode(self.call("Page.captureScreenshot", format="png")["data"]))


class Api:
    def __init__(self, base, user):
        self.base, self.token = base, None
        # Python would try IPv6 first and wait for it on Windows.
        self.address = base.replace("//localhost", "//127.0.0.1")
        self.token = self.post("/api/v1/account", action="login", login=user, password=PASSWORD, device="bench")["session"]["token"]

    def post(self, path, **body):
        headers = {"content-type": "application/json", "origin": self.base}
        if self.token: headers["authorization"] = "Bearer " + self.token
        request = urllib.request.Request(self.address + path, json.dumps(body).encode(), headers)
        for _ in range(30):
            try:
                with urllib.request.urlopen(request, timeout=20) as reply: return json.loads(reply.read() or b"null")
            except urllib.error.HTTPError as error:
                if error.code != 429: raise
                time.sleep(3)  # Sign-ins are limited per minute; groups share the limit.
        raise RuntimeError(path + " stayed rate limited")

    def permissions(self, **body): return self.post("/api/v1/permissions", **body)

    def guild(self, name):
        found = next(g for g in self.permissions(action="list_guilds")["guilds"] if g["name"] == name)
        return self.permissions(action="view_guild", guild_id=found["id"])["home"]

    def send(self, home, channel, text):
        cid = next(c["id"] for c in home["channels"] if c["name"] == channel)
        self.post("/api/v1/chat", action="send", guild_id=home["guild"]["id"], channel_id=cid, client_id=str(uuid.uuid4()), content=text)

    def socket(self, path, version, *events):
        import websocket
        ws = websocket.create_connection("ws" + self.address[4:] + path, origin=self.base, timeout=10)
        for event in ({"type": "connect", "token": self.token}, *events):
            ws.send(json.dumps({"version": version, "event": event}))
        return ws


class Bench:
    def __init__(self, base, user="perfalice", *arguments):
        self.base, self.out, self.failures = base, {}, []
        self.b = Browser(base, *arguments)
        try: self.start(base, user)
        except BaseException: self.b.close(); raise

    def start(self, base, user):
        self.b.call("Page.navigate", url=base + "/app/manifest.webmanifest"); time.sleep(.3)
        body = json.dumps({"action": "login", "login": user, "password": PASSWORD, "device": "bench"})
        sign_in = ("fetch('/api/v1/account', {method: 'POST', headers: {'content-type': 'application/json', 'x-thiscord-session': 'cookie'}, "
                   f"body: {json.dumps(body)}}}).then(r => r.status)")
        while (status := self.b.js(sign_in)) == 429: time.sleep(3)
        if status != 200: raise RuntimeError(f"sign-in answered {status}")
        # The first visit opens the big server, which the app then remembers.
        self.b.call("Page.navigate", url=base + "/app/"); time.sleep(.4)
        self.b.js("__until(() => document.querySelector('[data-context-server][aria-label^=\"Perf 0\"], [data-context-server]'), 30000)")
        self.home = Api(base, "perfbob").guild("Perf 0")
        self.name_channels()
        self.b.js(self.server(self.home) + ".click()")
        self.b.js("__until(() => __rows().length >= 20)"); self.b.full_speed(); time.sleep(.5)

    def name_channels(self): self.b.js("window.__channels = " + json.dumps({c["name"]: c["id"] for c in self.home["channels"]}))

    @staticmethod
    def server(home): return f"document.querySelector('[data-context-server=\"{home['guild']['id']}\"]')"

    def open(self, channel): return self.b.js(f"__open(__channel({json.dumps(channel)}))")

    def reload(self):
        self.b.js("window.__stale = 1"); self.b.full_speed(); self.b.events.clear()
        self.b.call("Page.navigate", url=self.base + "/app/")
        for _ in range(900):
            try:
                if self.b.js("!window.__stale && !!window.__bench?.t.painted"): break
            except RuntimeError: pass
            time.sleep(.03)
        else: raise RuntimeError("page did not load")
        time.sleep(.4); marks = self.b.js("__bench.t"); self.name_channels()
        requests = [e["params"] for e in self.b.events if e.get("method") == "Network.requestWillBeSent"]
        bytes_of = {e["params"]["requestId"]: e["params"]["encodedDataLength"] for e in self.b.events if e.get("method") == "Network.loadingFinished"}
        size, sockets = sum(bytes_of.values()), self.b.received()
        # Files answered from memory cost nothing and arrive with no bytes.
        assets = [r for r in requests if "/app/" in r["request"]["url"] and bytes_of.get(r["requestId"])]
        first = self.b.js("performance.getEntriesByName('first-contentful-paint')[0]?.startTime ?? 1e6")
        return {"first_paint_ms": first, "started_ms": marks["started"], "shell_ms": marks["shell"], "painted_ms": marks["painted"],
                "http_kilobytes": size / 1000, "socket_kilobytes": sockets, "kilobytes": size / 1000 + sockets, "requests": len(requests), "asset_requests": len(assets)}

    def page_back(self, rows):
        """Loads older pages until `rows` are resident; returns each page's time."""
        times = []
        while self.b.js("__rows().length") < rows:
            # Reaching the top asks for the next page; clients without that need the button.
            times.append(self.b.js("""(async () => { await __until(() => !__button('Load older messages')?.disabled); const n = __rows().length, start = performance.now(); __scroll(0); await __painted();
                const button = __button('Load older messages'); if (__rows().length === n && button && !button.disabled) button.click();
                return await __shown(() => __rows().length > n) - start; })()"""))
            time.sleep(.1)
        return times

    # -- groups ----------------------------------------------------------------
    def loads(self, count, cold):
        found = []
        for _ in range(count):
            if cold: self.b.call("Network.clearBrowserCache")
            found.append(self.reload())
        return {k: median([r[k] for r in found]) for k in found[0]}

    def load(self):
        self.out["load"] = {"cold": self.loads(3, True)}
        self.reload(); self.out["load"]["warm"] = self.loads(3, False)

    def slow(self):
        """A phone-class visit: an eighth of the CPU speed over a SlowLink."""
        self.b.call("Emulation.setCPUThrottlingRate", rate=8)
        self.out["slow"] = {"cold": self.loads(2, True)}; self.reload(); self.out["slow"]["warm"] = self.loads(3, False)
        self.b.call("Emulation.setCPUThrottlingRate", rate=1)
        self.open("text-1-3"); time.sleep(.5); self.open("text-0-0"); time.sleep(.5)
        self.out["slow"] |= {"channel_switch": switches(self.visit([f"text-2-{i}" for i in range(6)])), "channel_return": timing([v["ms"] for v in self.visit(["text-2-4", "text-2-5"] * 4)])}

    def visit(self, names, pause=.45):
        found = []
        for name in names: found.append(self.open(name)); time.sleep(pause)
        return found

    def switch(self):
        before, first = self.b.cost(), []
        for i in range(20): first.append(self.open(f"text-{1 + i % 3}-{i % 8}")); time.sleep(.45)
        cost = self.b.per(before, len(first))
        self.out["channel_switch"] = switches(first) | {"request_ms": median([v["request"] for v in first])} | cost
        # Back and forth between channels that were open a moment ago.
        self.visit(["text-1-1", "text-1-2", "text-1-3"]); before = self.b.cost()
        self.out["channel_return"] = timing([v["ms"] for v in self.visit(["text-1-1", "text-1-2", "text-1-3"] * 4)]) | self.b.per(before, 12)
        other = Api(self.base, "perfbob").guild("Perf 1")
        times = []
        for i in range(10):
            times.append(self.b.js(f"__open({self.server(other if i % 2 == 0 else self.home)})")); time.sleep(.5)
        self.out["server_switch"] = switches(times)
        # Looking through channels, about three a second. The socket accepts 30 frames in ten seconds.
        time.sleep(10.5); quick = []
        for i in range(24): quick.append(self.open(f"text-{1 + i % 4}-{i % 7}")); time.sleep(.29)
        self.out["quick_switch"] = switches(quick) | {"request_p95_ms": p95([v["request"] for v in quick])}

    def home_group(self):
        self.b.js("document.querySelector('.server-rail button').click()")
        self.b.js("__until(() => document.querySelectorAll('[data-context-conversation]').length > 20)"); time.sleep(.5)
        if (extra := self.b.js("document.documentElement.scrollHeight - innerHeight")) > 0: self.failures.append(f"the page itself scrolls, by {extra} pixels")
        times = []
        for i in range(12):
            times.append(self.b.js(f"__open(document.querySelectorAll('button.channel-item[data-context-conversation]')[{i}])")); time.sleep(.45)
        self.out["conversation_switch"] = switches(times)
        times = []
        for i in range(8):
            times.append(self.b.js(f"__open(document.querySelectorAll('button.channel-item[data-context-conversation]')[{i % 2 + 8}])")["ms"]); time.sleep(.45)
        self.out["conversation_return"] = timing(times)
        # From the first frame on, going back shows the newest messages.
        distance = "(() => { const L = document.querySelector('.private-messages'); return L.scrollHeight - L.scrollTop - L.clientHeight; })()"
        self.b.js("__open(document.querySelectorAll('button.channel-item[data-context-conversation]')[8])"); time.sleep(.5)
        reopened = self.b.js("(async () => { document.querySelectorAll('button.channel-item[data-context-conversation]')[9].click(); await __painted(); const first = "
                             + distance + "; await new Promise(r => setTimeout(r, 600)); return [first, " + distance + ", __rows().length]; })()")
        if max(reopened[:2]) > 2 or reopened[2] < 20: self.failures.append(f"a private conversation did not reopen at its newest message: {reopened}")
        button, unread, send = self.private_messages()
        # Steady state after opening channels over and over must not grow.
        self.b.js(self.server(self.home) + ".click()"); self.b.js("__until(() => __rows().length >= 20)")
        def cycle(rounds):
            for i in range(rounds): self.open(f"text-{1 + i % 3}-{i % 8}"); time.sleep(.45)
            self.open("text-0-1"); time.sleep(.5); return self.b.memory()
        first, last = cycle(12), cycle(24)
        self.out["rows_50"] = first | {"closed_dialog_nodes": self.b.js("""[...document.querySelectorAll('dialog:not([open])')].reduce((sum, d) => {
            const w = document.createTreeWalker(d, NodeFilter.SHOW_ALL); while (w.nextNode()) sum++; return sum + 1; }, 0)""")}
        self.out["leak"] = {k: round(last[k] - first[k], 1) for k in first}
        self.b.js("document.querySelector('.server-rail button').click()"); self.b.js(f"__until(() => {button})")
        below = []  # Reopened the moment its new message is announced.
        for i in range(4):
            self.b.js("__open(document.querySelectorAll('button.channel-item[data-context-conversation]')[5])"); send(f"just now {i}\nsecond line\nthird line")
            self.b.js(f"__until(() => {unread}, 8000).then(() => true)"); self.b.js(f"__open({button})"); time.sleep(.4)
            below.append(self.b.js("(() => { const L = document.querySelector('.private-messages'); return L.scrollHeight - L.scrollTop - L.clientHeight; })()"))
            self.b.js(f"__until(() => !{unread}, 8000).then(() => true, () => false)")
        if max(below) > 2: self.failures.append(f"a private conversation opened as a message arrives does not follow it: {below}")

    def private_messages(self):
        """An open private conversation: what each message and a quiet minute cost."""
        bob = Api(self.base, "perfbob"); ws = bob.socket("/api/v1/friends/socket", 1)
        friends = json.loads(ws.recv())["event"]["snapshot"]["friends"]; ws.close()
        conversation = next(f["conversation_id"] for f in friends if f["person"]["username"] == "perfalice")
        button = f"document.querySelector('button.channel-item[data-context-conversation=\"{conversation}\"]')"
        unread = f"{button}.querySelector('.count-bubble')"
        def send(text): bob.post("/api/v1/friends", action="send", conversation_id=conversation, client_id=str(uuid.uuid4()), content=text)
        send("private and unread"); badge = self.b.js(f"__until(() => {unread}, 8000).then(() => true)")
        self.b.js(f"__open({button})")
        if not badge or not self.b.js(f"__until(() => !{unread}, 8000).then(() => true, () => false)"): self.failures.append("opening a private conversation did not read it")
        time.sleep(1); before, events, count = self.b.cost(), self.b.seen(), 20
        for i in range(count): send(f"private message **{i}** from bob"); time.sleep(.25)
        time.sleep(1); self.out["private_message"] = self.b.per(before, count) | {"received_kilobytes": round(self.b.received(events) / count, 2)}
        if not self.b.js("__rows().at(-1).textContent.includes('private message 19 from bob')"): self.failures.append("private messages were not followed")
        # Reading further up, a new message must not move what is being read.
        place = """(() => { const L = document.querySelector('.private-messages'), top = L.getBoundingClientRect().top;
            const row = __rows().find(r => r.getBoundingClientRect().bottom > top + 1); return [row.dataset.messageId, Math.round(row.getBoundingClientRect().top - top)]; })()"""
        self.b.js("(document.querySelector('.private-messages').scrollTop -= 700, __painted())"); reading = self.b.js(place)
        send("while reading"); self.b.js("__until(() => __rows().at(-1).textContent.includes('while reading'), 5000)"); time.sleep(.3)
        if self.b.js(place) != reading: self.failures.append(f"a private message moved what was being read: {reading}, {self.b.js(place)}")
        self.b.js("(document.querySelector('.private-messages').scrollTop = 1e6, __painted())"); time.sleep(1)
        events = self.b.seen(); time.sleep(12)
        self.out["private_idle"] = {"received_kilobytes_per_min": round(self.b.received(events) * 5, 1)}
        return button, unread, send

    def history(self):
        self.open("text-1-3"); self.open("text-0-0"); time.sleep(.4)
        self.out["older_page"] = timing(self.page_back(500)); time.sleep(.5)
        self.out["rows_500"] = self.b.memory() | {"nodes_per_row": self.b.js("""(() => { const n = __rows().map(r => {
            const w = document.createTreeWalker(r, NodeFilter.SHOW_ALL); let n = 1; while (w.nextNode()) n++; return n; }).sort((a, b) => a - b); return n[n.length >> 1]; })()""")}
        before = self.b.cost()
        # A wheel gesture up from the newest message, eight windows a second.
        self.b.js("""(__scroll(__list().scrollHeight), __painted().then(() => { const F = window.__frames = []; let p = 0;
            requestAnimationFrame(function step(n) { if (p) F.push(n - p); p = n; if (window.__frames) requestAnimationFrame(step); }); }))""")
        before, x, y = self.b.cost(), *self.b.js("(() => { const r = __list().getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; })()")
        top = self.b.js("__list().scrollTop")
        self.b.call("Input.synthesizeScrollGesture", x=x, y=y, yDistance=14000, speed=7000, gestureSourceType="mouse")
        cost = self.b.cost(); frames, moved = self.b.js("(() => { const F = window.__frames; window.__frames = null; return F; })()"), top - self.b.js("__list().scrollTop")
        if moved < 10000: self.failures.append(f"the wheel scrolled only {moved} pixels")
        self.out["scroll"] = timing(frames) | {k: round((cost[k] - before[k]) / len(frames), 2) for k in cost}
        # Frames missed while the main thread is idle are the compositor's, which draws in software here.
        self.b.js("(window.__frames = [], requestAnimationFrame(function step() { if (window.__frames) requestAnimationFrame(step); }), 1)"); runs = []
        for _ in range(3):  # Another program's moment on the processor is as long as a frame's work.
            self.b.js("(__scroll(__list().scrollHeight), __painted())"); time.sleep(1)  # Rows get their buttons once the list is still.
            runs.append(self.b.main_thread_per_frame(lambda: self.b.call("Input.synthesizeScrollGesture", x=x, y=y, yDistance=14000, speed=7000, gestureSourceType="mouse")))
        self.b.js("(window.__frames = null, 1)"); self.out["scroll"] |= {"main_thread_p95_ms": median(map(p95, runs)), "main_thread_max_ms": median(map(max, runs))}
        before = self.b.cost()
        for i in range(40): self.b.call("Input.dispatchMouseEvent", type="mouseMoved", x=800, y=180 + i * 15)
        self.out["hover"] = self.b.per(before, 40)

    def live(self):
        self.open("text-1-3"); self.open("text-0-0"); self.page_back(500)
        self.b.js("(async () => { document.querySelector('.jump-latest')?.click(); await __painted(); })()"); time.sleep(1)
        # The jump reloads the newest page: fill the window again, then follow live.
        self.page_back(450); self.b.js("(__scroll(__list().scrollHeight), __painted())"); time.sleep(.5)
        self.out["message"] = {"rows": self.b.js("__rows().length")}
        bob = Api(self.base, "perfbob")
        before, events, count = self.b.cost(), self.b.seen(), 28  # The server accepts 30 a minute.
        for i in range(count): bob.send(self.home, "text-0-0", f"live message **{i}** from bob"); time.sleep(.2)
        time.sleep(1); self.out["message"] |= self.b.per(before, count) | {"received_kilobytes": round(self.b.received(events) / count, 2)}
        if not self.b.js("__rows().at(-1).textContent.includes('live message 27 from bob')"): self.failures.append("live messages were not followed")
        if self.b.js("__list().scrollHeight - __list().scrollTop - __list().clientHeight") > 2: self.failures.append("the list left the live edge")
        # Another member's typing notice, then the same member appearing online.
        channel = next(c["id"] for c in self.home["channels"] if c["name"] == "text-0-0")
        ws = bob.socket("/api/v1/socket", 1, {"type": "subscribe", "subscription": 1, "guild_id": self.home["guild"]["id"], "channel_id": channel})
        time.sleep(1.5); before = self.b.cost(); seen = 0
        for i in range(8):
            ws.send(json.dumps({"version": 1, "event": {"type": "typing", "active": i % 2 == 0}})); time.sleep(.6)
            seen += self.b.js("document.querySelector('.composer-hint').textContent.length > 0")
        self.out["typing_notice"] = self.b.per(before, 8) | {"seen": seen}; ws.close(); time.sleep(1)
        before = self.b.cost()
        for _ in range(3):
            ws = bob.socket("/api/v1/friends/socket", 1); time.sleep(1.3); ws.close(); time.sleep(1.3)
        self.out["presence"] = self.b.per(before, 6)
        # Typing in the composer below a full list, and in an empty field laid over the page,
        # in turns: what that takes to appear is the browser's and the computer's.
        self.b.js("""(window.__field = document.createElement('textarea'), __field.style = 'position:fixed;left:600px;top:300px;z-index:99', document.body.append(__field),
            document.addEventListener('keydown', () => { const start = performance.now(); __painted().then(end => __keys.push(end - start)); }, true), 1)""")
        text, found, cost = "the quick brown fox jumps over the lazy dog again and again", {"composer": [], "field": []}, {}
        for _ in range(2):
            for name, field in (("composer", "document.querySelector('.composer textarea')"), ("field", "__field")):
                self.b.js(f"({field}.focus(), window.__keys = [], 1)"); time.sleep(.1); before = self.b.cost()
                for ch in text: self.b.key(ch, text=ch); time.sleep(.02)
                time.sleep(.2); found[name] += self.b.js("__keys")
                if name == "composer": cost = self.b.per(before, len(text))
        self.out["keystroke"] = timing(found["composer"]) | {"empty_field_p95_ms": p95(found["field"]), "added_p95_ms": round(p95(found["composer"]) - p95(found["field"]), 1)} | cost

    def idle(self):
        time.sleep(10); self.out["idle"] = self.quiet(25)  # The launch reads each server's unread counts first.
        # The app's own work while hidden; a real browser also slows its timers down.
        self.b.js("""(Object.defineProperty(document, 'hidden', {get: () => true}), Object.defineProperty(document, 'visibilityState', {get: () => 'hidden'}),
            Document.prototype.hasFocus = () => false, document.dispatchEvent(new Event('visibilitychange')), dispatchEvent(new Event('blur')), 1)""")
        time.sleep(2); self.out["hidden"] = self.quiet(20)

    def quiet(self, seconds):
        """What the untouched page does by itself for a while."""
        counters = "[__bench.timers, __bench.sent.length, performance.getEntriesByType('resource').length]"
        events, was, before = self.b.seen(), self.b.js(counters), self.b.cost()
        time.sleep(seconds)
        cost, timers, sent, requests = self.b.per(before, seconds), *(now - then for now, then in zip(self.b.js(counters), was))
        return {"timers_per_s": round(timers / seconds, 2), "frames_sent_per_min": round(sent * 60 / seconds, 1), "http_requests": requests,
                "received_kilobytes_per_min": round(self.b.received(events) * 60 / seconds, 1)} | {k + "_per_s": v for k, v in cost.items()}

    def checks(self):
        """Behaviour the optimizations must not change."""
        b, bob = self.b, Api(self.base, "perfbob")
        results = self.out["checks"] = {}
        def check(name, passed, detail=None):
            results[name] = bool(passed)
            if not passed: self.failures.append(f"{name}: {detail}")
        self.open("text-1-3"); self.open("text-0-0"); time.sleep(.3)
        # Older pages, requested by scrolling up and past the resident limit too: the row
        # being read stays where it is. The button does the same.
        moved = b.js("""(async () => { const moved = [];
            for (let i = 0; i < 14; i++) {
              const button = await __until(() => { const b = __button('Load older messages'); return b && !b.disabled && b; });
              const first = __rows()[0].dataset.messageId; if (i % 7 !== 3) __scroll(0); else { __scroll(2 * __list().clientHeight); await __painted(); }
              const was = __reading(); if (i % 7 === 3) button.click();
              await __until(() => __rows()[0].dataset.messageId !== first); await __painted();
              const row = document.querySelector(`li[data-message-id="${was.id}"]`);
              moved.push(row ? Math.abs(row.getBoundingClientRect().top - __list().getBoundingClientRect().top - was.offset) : 1e6);
              await __until(() => !__button('Load older messages')?.disabled);
            } return moved; })()""")
        check("older pages keep the reading position", max(moved) <= 2, moved)
        check("reading back loads at most one page at a time", b.js("__list().scrollTop") > b.js("__list().clientHeight"))
        check("at most 500 rows are resident", b.js("__rows().length") <= 500)
        check("only rows near the view have actions", b.js("document.querySelectorAll('.message-actions').length") < 80)
        distance = b.js("""(async () => { document.querySelector('.jump-latest').click();
            await __until(() => __rows().length && __rows().length <= 60); await __painted(); await __painted();
            const L = __list(); return L.scrollHeight - L.scrollTop - L.clientHeight; })()""")
        check("jump to latest ends at the newest message", distance <= 2, distance)
        # Message actions by keyboard: Tab reaches them, Enter opens, Escape closes.
        b.js("__rows().at(-6).querySelector('article').focus()")
        for _ in range(8):
            b.key("Tab", 9)
            if b.js("document.activeElement.getAttribute('aria-label') === 'Add reaction'"): break
        b.key("Enter", 13, text="\r"); time.sleep(.2)
        check("Enter opens the reaction panel on its first emoji", b.js("!!document.activeElement.closest('.message-reaction-picker')"))
        b.key("Escape", 27); time.sleep(.2)
        check("Escape closes it and restores focus", b.js("document.activeElement.getAttribute('aria-label') === 'Add reaction' && !document.querySelector('.message-popover:not([hidden])')"))
        b.js("(document.activeElement.click(), __painted())"); opened = b.js("!!document.querySelector('.message-popover:not([hidden])')")
        b.js("(async () => { __scroll(__list().scrollTop - 200); await __painted(); await __painted(); })()")
        check("scrolling closes an open panel", opened and b.js("!document.querySelector('.message-popover:not([hidden])')"))
        react = """(async () => { const row = __rows().at(-1); await __until(() => row.querySelector('[aria-label="Add reaction"]'));
            row.querySelector('[aria-label="Add reaction"]').click(); (await __until(() => row.querySelector('.message-reaction-picker button'))).click();
            return !!await __until(() => row.querySelector('.message-reactions button[aria-pressed=true]'), 5000); })()"""
        check("a reaction from the panel appears on the message", b.js(react))
        # The member list mounts rows near its view: End and Home still reach everyone, and it shrinks again.
        members = "document.querySelectorAll('#member-list [data-rove]')"
        b.js(f"{members}[0].focus()"); few = b.js(f"{members}.length"); b.key("End", 35); time.sleep(.4)
        last = b.js(f"[{members}.length, document.activeElement === {members}[{members}.length - 1]]"); b.key("Home", 36); time.sleep(.4)
        first = b.js(f"document.activeElement === {members}[0]"); b.js("(document.activeElement.blur(), document.querySelector('.member-panel-scroll').scrollTop = 40, __painted())"); time.sleep(.3)
        check("End and Home reach the ends of the member list, which shrinks again", few < 100 and last == [252, True] and first and b.js(f"{members}.length") < 100, [few, last, first])
        # A revealed spoiler survives an update of its message.
        b.js("(__scroll(__list().scrollHeight), __painted())")
        bob.send(self.home, "text-0-0", "spoiler ||hidden text|| here")
        b.js("__until(() => __rows().at(-1).textContent.includes('hidden text'))"); time.sleep(.3)  # Following scrolls, which closes panels.
        b.js("__rows().at(-1).querySelector('.spoiler').click()"); b.js(react)
        check("a reaction keeps a spoiler revealed", b.js("!!__rows().at(-1).querySelector('.spoiler-revealed')"))
        # Unread: a badge while elsewhere, the divider on opening, cleared by reading.
        self.open("text-2-2"); time.sleep(1.2); self.open("text-1-5"); bob.send(self.home, "text-2-2", "unread one"); bob.send(self.home, "text-2-2", "unread two")
        badge = b.js("__until(() => __channel('text-2-2').querySelector('.channel-badge')?.textContent.trim(), 8000)")
        self.open("text-2-2"); time.sleep(.3)
        distance = b.js("__list().scrollHeight - __list().scrollTop - __list().clientHeight")
        check("a channel with new messages opens at the newest", distance <= 2, distance)
        divider = b.js("document.querySelector('.unread-divider')?.closest('li').textContent.includes('unread one')")
        cleared = b.js("__until(() => !__channel('text-2-2').querySelector('.channel-badge'), 8000)")
        check("unread badge, divider and acknowledgement", badge == "2" and divider and cleared, [badge, divider, cleared])
        # Up and back down before the older page arrives: the newest message is still followed.
        def latency(ms): b.call("Network.emulateNetworkConditions", offline=False, latency=ms, downloadThroughput=-1, uploadThroughput=-1)
        self.open("text-1-6"); time.sleep(.6); latency(400)
        asked = b.js("""(async () => { __scroll(0); await __painted(); await __painted(); const asked = __button('Load older messages')?.disabled;
            __scroll(__list().scrollHeight); await __painted(); return asked; })()""")
        time.sleep(.8); latency(0); bob.send(self.home, "text-1-6", "after a glance upwards")
        b.js("__until(() => __rows().at(-1).textContent.includes('a glance upwards'))"); time.sleep(.3)
        distance = b.js("__list().scrollHeight - __list().scrollTop - __list().clientHeight")
        check("a glance upwards while older messages load keeps following", asked and distance <= 2, [asked, distance])
        # Opened the moment the badge appears, while its messages are still arriving.
        below = []
        for i in range(8):
            self.open("text-1-5"); bob.send(self.home, "text-2-2", f"just now {i}")
            b.js("__until(() => __channel('text-2-2').querySelector('.channel-badge')?.textContent.trim(), 8000)"); self.open("text-2-2"); time.sleep(.4)
            below.append(b.js("__list().scrollHeight - __list().scrollTop - __list().clientHeight")); b.js("__until(() => !__channel('text-2-2').querySelector('.channel-badge'), 8000)")
        check("a channel opened as messages arrive still follows them", max(below) <= 2, below)
        # Without focus nothing is acknowledged; returning acknowledges at once.
        reads = "performance.getEntriesByType('resource').length"
        b.js("(window.__focused = false, Document.prototype.hasFocus = () => window.__focused, dispatchEvent(new Event('blur')), 1)")
        time.sleep(.3); bob.send(self.home, "text-2-2", "while away")
        b.js("__until(() => __rows().at(-1).textContent.includes('while away'))"); time.sleep(1.5)
        away = b.js(reads); b.js("(window.__focused = true, dispatchEvent(new Event('focus')), 1)"); time.sleep(.7)
        check("reading resumes when focus returns", b.js(reads) > away)
        # Offline and back: reconnects and shows what was missed.
        network = {"latency": 0, "downloadThroughput": -1, "uploadThroughput": -1}
        b.call("Network.emulateNetworkConditions", offline=True, **network); time.sleep(.5)
        bob.send(self.home, "text-2-2", "sent while offline"); b.call("Network.emulateNetworkConditions", offline=False, **network)
        check("messages missed offline arrive after reconnecting", b.js("__until(() => __rows().at(-1)?.textContent.includes('sent while offline'), 12000)"))
        # Very fast switching stays connected and ends on the last channel.
        b.js("(async () => { for (let i = 0; i < 60; i++) { __channel(`text-${1 + i % 3}-${i % 8}`).click(); await new Promise(r => setTimeout(r, 70)); } })()")
        b.js("__channel('text-3-3').click()"); time.sleep(1.5)
        sent = b.js("(() => { const t = __bench.sent; return Math.max(...t.map(([a, , s]) => t.filter(([b, , o]) => o === s && b >= a && b < a + 10000).length)); })()")
        connected = b.js("document.querySelector('.pane-title')?.textContent.includes('text-3-3') && __rows().length >= 20")
        check("60 fast switches stay within the socket limit", connected and sent <= 30, [connected, sent])
        # Language change relabels rows that hold fixed text.
        b.js("(localStorage.setItem('thiscord.language', 'tr'), dispatchEvent(new StorageEvent('storage', {key: 'thiscord.language'})), 1)")
        turkish = b.js("__until(() => document.querySelector('.message-actions [aria-label]')?.closest('.message-actions').getAttribute('aria-label') !== 'Message actions' && document.querySelector('.message-actions'), 4000).then(() => true)")
        b.js("(localStorage.setItem('thiscord.language', 'en'), dispatchEvent(new StorageEvent('storage', {key: 'thiscord.language'})), 1)")
        check("changing the language relabels message rows", turkish)
        # Touch: tapping a message shows its actions.
        b.call("Emulation.setDeviceMetricsOverride", width=390, height=844, deviceScaleFactor=2, mobile=True)
        b.call("Emulation.setTouchEmulationEnabled", enabled=True); time.sleep(.6)
        point = b.js("(() => { const r = __rows().at(-3).querySelector('.message-text').getBoundingClientRect(); return [r.x + 20, r.y + 8]; })()")
        for kind, points in (("touchStart", [{"x": point[0], "y": point[1]}]), ("touchEnd", [])): b.call("Input.dispatchTouchEvent", type=kind, touchPoints=points)
        time.sleep(.5)
        width = b.js("__rows().at(-3).querySelector('.message-actions')?.getBoundingClientRect().width || 0")
        check("tapping a message shows its actions", width > 80, width)
        b.call("Emulation.setTouchEmulationEnabled", enabled=False); b.call("Emulation.clearDeviceMetricsOverride")
        self.revocation(check)
        errors = [e["params"] for e in b.events if e.get("method") == "Runtime.exceptionThrown"
                  or e.get("method") == "Runtime.consoleAPICalled" and e["params"]["type"] == "error"]
        check("no errors in the console", not errors, json.dumps(errors)[:400])

    def revocation(self, check):
        """The owner denies this member the channel that is open in its browser."""
        owner, bob = Api(self.base, "perfalice"), Api(self.base, "perfbob").post("/api/v1/account", action="current")["account"]["id"]
        channel = next(c["id"] for c in self.home["channels"] if c["name"] == "text-1-6")
        def change(**change):
            guild = owner.guild("Perf 0")["guild"]
            owner.permissions(action="change", guild_id=guild["id"], revision=guild["revision"], change=change)
        target = {"channel_id": channel, "target": {"kind": "member", "id": bob}}
        member = Bench(self.base, "perfbob")
        try:
            # Channels left a moment ago are remembered, but not past a change of access.
            def offline(on): member.b.call("Network.emulateNetworkConditions", offline=on, latency=0, downloadThroughput=-1, uploadThroughput=-1); time.sleep(.3)
            shown = "(__channel('text-1-6').click(), __painted().then(__painted).then(() => __rows().length))"
            back = "__until(() => __channel('text-1-6') && !document.querySelector('.pane-status')?.textContent.trim(), 20000)"
            member.open("text-1-6"); time.sleep(.3); member.open("text-1-7"); offline(True); remembered = member.b.js(shown)
            offline(False); member.b.js(back + ".then(() => __until(() => __rows().length >= 20))"); time.sleep(.5); member.open("text-1-7"); time.sleep(.3)
            change(action="set_override", allow=[], deny=["view_channel"], **target); time.sleep(1.5)
            change(action="delete_override", **target); time.sleep(1.5); member.b.js(back); offline(True); forgotten = member.b.js(shown); offline(False)
            check("a remembered channel is shown without the server, and forgotten when access changes", remembered >= 20 and forgotten == 0, [remembered, forgotten])
            member.b.js("__until(() => __rows().length >= 20, 20000)"); time.sleep(1)
            before = member.b.js("__rows().length"); start = time.time()
            change(action="set_override", allow=[], deny=["view_channel"], **target)
            closed = member.b.js("__until(() => __rows().length === 0, 5000).then(() => true, () => false)")
            check("losing access clears the open channel at once", before >= 20 and closed and time.time() - start < 3, [before, closed, time.time() - start])
            change(action="delete_override", **target)
            check("regaining access brings its messages back", member.b.js("__until(() => __rows().length >= 20, 20000).then(() => true, () => false)"))
        finally: member.b.close()


SPEECH_S, PERIOD_S = .25, 1.2
def microphone(path, speaks):
    """A fake microphone: a quarter second of tone every 1.2 s. The gate closes 500 ms
    after each, so every one tests that it opens again in time. The listener's is silent:
    hearing its own signal back, a browser's echo canceller would remove it."""
    with wave.open(path, "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(48000)
        w.writeframes(b"".join(struct.pack("<h", int(12000 * math.sin(2 * math.pi * 440 * i / 48000)) if speaks and i / 48000 % PERIOD_S < SPEECH_S else 0)
                               for i in range(int(48000 * PERIOD_S * 10))))

# Records when sound starts and ends, on the page's audio thread: a busy main thread cannot
# distort it. Wall-clock time compares both pages (an audio clock slips when its thread
# starves), audio time measures how long the sound is.
LISTEN = r"""async (pick, name = '__bursts') => {
  const context = new AudioContext(); await context.resume();
  const code = `registerProcessor('edges', class extends AudioWorkletProcessor {
    process([input]) { let loud = false; for (const v of input[0] || []) if (Math.abs(v) > .01) loud = true;
      if (loud) { if (!this.on) this.start = [Date.now(), currentTime]; this.on = true; this.last = currentTime; }
      else if (this.on && currentTime - this.last > .1) { this.on = false; this.port.postMessage([this.start[0], (this.last - this.start[1]) * 1000]); }
      return true; } })`;
  await context.audioWorklet.addModule(URL.createObjectURL(new Blob([code], {type: 'text/javascript'})));
  const node = new AudioWorkletNode(context, 'edges'), bursts = window[name] = [];
  node.port.onmessage = ({data}) => bursts.push(data);
  for (const track of pick()) context.createMediaStreamSource(new MediaStream([track])).connect(node);
  node.connect(context.destination); (window.__listening ??= []).push(context); return true;
}"""
MEDIA_HOOKS = r"""(() => {
  const get = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
  navigator.mediaDevices.getUserMedia = async c => { const s = await get(c); window.__microphone = s.getAudioTracks()[0].clone(); return s; };
  const PC = window.RTCPeerConnection; window.__peers = [];
  window.RTCPeerConnection = function (...a) { const pc = new PC(...a); __peers.push(pc); return pc; }; window.RTCPeerConnection.prototype = PC.prototype;
  window.__inbound = async () => { const total = {}; for (const report of (await __peers.at(-1).getStats()).values())
    if (report.type === 'inbound-rtp' && report.kind === 'audio') for (const [k, v] of Object.entries(report)) if (typeof v === 'number') total[k] = (total[k] || 0) + v; return total; };
})()"""


def voice_group(base):
    """A call between two browsers: quiet; with the speaker's page stalled just before
    each word; with it stalled most of the time; with the listener's stalled and messages
    pouring in; while other programs keep the processors busy and the speaker keeps
    switching channels; then five seconds after both connections were interrupted, one
    after the other."""
    limit_processors()
    with tempfile.TemporaryDirectory(prefix="client-bench-", ignore_cleanup_errors=True) as folder:
        pages = []
        try:
            for user in ("perfalice", "perfbob"):
                sound = os.path.join(folder, user + ".wav"); microphone(sound, user == "perfalice")
                page = Bench(base, user, "--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream",
                             f"--use-file-for-fake-audio-capture={sound}", "--autoplay-policy=no-user-gesture-required")
                pages.append(page); page.b.call("Page.setBypassCSP", enabled=True)
                page.b.call("Page.addScriptToEvaluateOnNewDocument", source=MEDIA_HOOKS); page.reload()
                page.b.js("""(async () => { const c = await __until(() => document.querySelector('button.channel-item[data-context-channel="' + __channels['Voice 0-0'] + '"]')); c.click();
                    await __until(() => document.querySelector('[aria-label="Disconnect voice"]'), 20000); await __until(() => __peers.at(-1)?.connectionState === 'connected', 20000); })()""")
            speaker, listener = pages
            time.sleep(3)
            speaker.b.js(f"({LISTEN})(() => [window.__microphone])")
            def attach():
                speaker.b.js(f"({LISTEN})(() => [__peers.at(-1).getSenders()[0]?.track].filter(Boolean), '__sent')")
                listener.b.js(f"({LISTEN})(() => __peers.at(-1).getReceivers().map(r => r.track).filter(t => t.kind === 'audio'))"); time.sleep(2)
            attach()
            def phase(seconds, act):
                for page in pages: page.b.js("(__bursts.length = 0, window.__sent && (__sent.length = 0), 1)")
                begun = time.time() * 1000  # A stalled page reports earlier bursts late.
                before, end = listener.b.js("__inbound()"), time.time() + seconds
                while time.time() < end: act()
                after = listener.b.js("__inbound()"); time.sleep(1)
                return heard([b for b in speaker.b.js("__bursts") if b[0] >= begun], speaker.b.js("__sent"), listener.b.js("__bursts"), {k: after.get(k, 0) - before.get(k, 0) for k in after})
            stall = "(window.__stall = setInterval(() => { const end = performance.now() + 400; while (performance.now() < end); }, 730), 1)"  # Out of step with the speech.
            speaker.out["voice"] = {"quiet": phase(12, lambda: time.sleep(.5))}
            speaker.b.js("""(() => { const word = __bursts.at(-1)[0], period = %d; (function next() {
                const before = period - 60 - (Date.now() - word) %% period;
                window.__stall = setTimeout(() => { const end = performance.now() + 400; while (performance.now() < end); next(); }, before > 0 ? before : before + period);
              })(); })()""" % (PERIOD_S * 1000))
            time.sleep(2); speaker.out["voice"]["interrupted"] = phase(12, lambda: time.sleep(.5)); speaker.b.js("(clearTimeout(__stall), 1)")
            speaker.b.js(stall); time.sleep(2); speaker.out["voice"]["stalled"] = phase(12, lambda: time.sleep(.5)); speaker.b.js("(clearInterval(__stall), 1)")
            bob = Api(base, "perfbob")
            for page in pages: page.open("text-0-2")
            listener.b.js(stall); time.sleep(2)
            speaker.out["voice"]["flooded"] = phase(12, lambda: (bob.send(speaker.home, "text-0-2", "one of **many** messages"), time.sleep(.4))); listener.b.js("(clearInterval(__stall), 1)")
            turns = iter(range(1000))
            def switch(): speaker.b.js(f"__channel('text-{1 + next(turns) % 3}-2').click()"); time.sleep(.7)
            with busy_processors() as load: speaker.out["voice"]["busy"] = phase(60, switch); used = sum(processor_seconds(p.pid) for p in load)
            # What waited meanwhile arrives at once. After about 8 s Chrome starts afresh by itself.
            for page, seconds in ((speaker, 3), (listener, 5)):
                for offline in (True, False):
                    page.b.call("Network.emulateNetworkConditions", offline=offline, latency=0, downloadThroughput=-1, uploadThroughput=-1); time.sleep(seconds if offline else 5)
            attach(); speaker.out["voice"]["reconnected"] = phase(12, lambda: time.sleep(.5))  # The page may have joined again.
            return speaker.out, used + sum(page.b.processor_seconds() for page in pages)
        finally:
            for page in pages: page.b.close()


def heard(spoken, sent, received, stats):
    """Compares each spoken burst, as [start, length], with what left the speaker's page and what the listener's speakers got."""
    delays, lengths, left, spoken = [], [], [], spoken[:-1]
    for start, _ in spoken:
        match = next((b for b in received if start - 20 <= b[0] < start + 900), None)
        # On a busy computer either probe may miss a moment; what was heard was also sent.
        left.append(max(next((b[1] for b in sent if start - 20 <= b[0] < start + 600), 0), match[1] if match else 0))
        if match: delays.append(match[0] - start); lengths.append(match[1])
    if not spoken: raise RuntimeError(f"the fake microphone was silent: {stats}")
    if not delays: return {"heard_percent": 0}
    return {"heard_percent": round(100 * len(delays) / len(spoken), 1), "delay_ms": median(delays), "delay_p95_ms": p95(delays),
            "worst_delay_ms": round(max(delays), 1), "typical_speech_ms": median(lengths), "shortest_speech_ms": round(min(lengths), 1),
            "spoken": len(spoken), "cut_short": sum(length < 220 for length in lengths), "shortest_sent_ms": round(min(left), 1),
            "concealed_percent": round(100 * stats.get("concealedSamples", 0) / max(1, stats.get("totalSamplesReceived", 1)), 2),
            "buffer_ms": round(1000 * stats.get("jitterBufferDelay", 0) / max(1, stats.get("jitterBufferEmittedCount", 1)), 1)}


def run_group(base, name, out):
    bench, used, started = None, 0, time.time()
    try:
        if name == "voice": metrics, used = voice_group(base); failures = []
        else:
            arguments = []
            if name == "slow":
                port = urllib.parse.urlparse(base).port
                arguments = [f"--host-resolver-rules=MAP localhost:{port} 127.0.0.1:{SlowLink(port).port}"]
            bench = Bench(base, "perfalice", *arguments); metrics, failures = bench.out, bench.failures
            # A fixed amount of work: runs compare only where this is about the same.
            speed = bench.b.js("(() => { const start = performance.now(); let x = 0; for (let i = 0; i < 4e8; i++) x ^= i; return [performance.now() - start, x]; })()")[0]
            getattr(bench, {"home": "home_group"}.get(name, name))()
            if out: bench.b.screenshot(os.path.join(out, name + ".png"))
            for event in bench.b.events:
                if event.get("method") == "Runtime.consoleAPICalled" and event["params"]["type"] == "warning": print(name, event["params"]["args"][0].get("value"), file=sys.stderr)
            metrics |= {"calibration_ms": {name: round(speed)}}; used = bench.b.processor_seconds()
        metrics |= {"seconds": {name: round(time.time() - started)}}
    except Exception as error:
        metrics, failures = bench.out if bench else {}, [f"{name}: {error}"]
    finally:
        if bench: bench.b.close()
    print(json.dumps({"metrics": metrics, "failures": failures, "processor_seconds": used + time.process_time()}))
    return 0


def flatten(tree, prefix=""):
    for key, value in tree.items():
        if isinstance(value, dict): yield from flatten(value, prefix + key + ".")
        else: yield prefix + key, value


def table(directories):
    runs = []
    for directory in directories:
        values, first = {}, {}
        for path in glob.glob(os.path.join(directory, "**", "*.json"), recursive=True):
            with open(path, encoding="utf-8") as f: result = json.load(f)
            for key, value in flatten(result["metrics"]): values.setdefault(key, []).append(value)
            first |= result.get("first", {})
        medians = {k: round(statistics.median(v), 2) if not isinstance(v[0], bool) else all(v) for k, v in values.items()}
        runs.append({k: f"{v} (first {first[k]})" if k in first else v for k, v in medians.items()})
    print("| Metric | " + " | ".join(os.path.basename(os.path.normpath(d)) for d in directories) + " | Budget |\n| --- |" + " ---: |" * (len(runs) + 1))
    for key in dict.fromkeys(k for run in runs for k in run):
        print(f"| {key} | " + " | ".join(str(run.get(key, "—")) for run in runs) + f" | {BUDGETS.get(key, '')}{'≥ ' + str(AT_LEAST[key]) if key in AT_LEAST else ''} |")
    return runs


def outside(result):
    """The limits a group's result misses, and how."""
    values = dict(flatten(result["metrics"]))
    return ({key: (key, f"{values[key]} is over its budget {limit}") for key, limit in BUDGETS.items() if key in values and values[key] > limit}
            | {key: (key, f"{values[key]} is under its minimum {limit}") for key, limit in AT_LEAST.items() if key in values and values[key] < limit})


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("base", nargs="?"); parser.add_argument("--groups", default=",".join(GROUPS))
    parser.add_argument("--out"); parser.add_argument("--table", nargs="+"); parser.add_argument("--one", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.table: table(args.table); return 0
    if not args.base: parser.error("BASE_URL is required")
    if args.one: return run_group(args.base, args.one, args.out)
    out = args.out or tempfile.mkdtemp(prefix="client-bench-out-"); os.makedirs(out, exist_ok=True)
    url = urllib.parse.urlparse(args.base); found = {}; wanted = args.groups.split(",")
    def run(names):
        running, started, before = {}, time.time(), processor_seconds()
        for name in names:
            base = f"{url.scheme}://{url.hostname}:{url.port + GROUPS[name]}"
            running[name] = subprocess.Popen([sys.executable, os.path.abspath(__file__), base, "--one", name, "--out", out], stdout=subprocess.PIPE)
        results = {name: json.loads(process.communicate(timeout=400)[0] or '{"metrics": {}, "failures": ["%s ended without a result"]}' % name) for name, process in running.items()}
        # How much of the computer other programs used meanwhile, the server included.
        others = processor_seconds() - before - sum(result.get("processor_seconds", 0) for result in results.values())
        for name, result in results.items(): result["metrics"]["others_percent"] = {name: round(100 * max(0, others) / (time.time() - started) / os.cpu_count())}
        return results
    for wave in WAVES: found |= run([name for name in wave if name in wanted])
    # Other programs can worsen a measurement, never improve it. What misses a limit is
    # measured up to twice more, alone; a regression misses it every time.
    for name, result in found.items():
        for _ in range(2):
            if result["failures"] or not (over := outside(result)): break
            print(f"Measuring {name} again ({result['metrics']['others_percent'][name]} % used by others): {'; '.join(map(' '.join, over.values()))}", file=sys.stderr); again = run([name])[name]
            if again["failures"]: result["failures"] = again["failures"]; break
            values, missed = dict(flatten(again["metrics"])), outside(again)
            for key in over:
                if key in values and key not in missed:
                    *path, last = key.split("."); place = result["metrics"]
                    for part in path: place = place[part]
                    result.setdefault("first", {}).setdefault(key, place[last]); place[last] = values[key]
            result["metrics"]["others_percent"][name] = max(result["metrics"]["others_percent"][name], again["metrics"]["others_percent"][name])
    for name, result in found.items():
        with open(os.path.join(out, name + ".json"), "w", encoding="utf-8") as f: json.dump(result, f)
    failures = [failure for result in found.values() for failure in result["failures"] + [" ".join(miss) for miss in outside(result).values()]]
    table([out])
    for failure in failures: print("FAILED", failure)
    print(f"{'Failed' if failures else 'Passed'}; results in {out}")
    return 1 if failures else 0


if __name__ == "__main__": sys.exit(main())
