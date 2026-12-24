#!/usr/bin/env python3
"""Client performance benchmark and behaviour checks for the /app web client.
Measurement tooling, not application code: page hooks are injected through the
DevTools protocol. Start scripts/client-bench-backend.sh first (docs/client-performance.md).

  python scripts/client-bench.py http://localhost:3910                  # everything, about a minute
  python scripts/client-bench.py http://localhost:3910 --groups live    # one group
  python scripts/client-bench.py http://localhost:3910 --out DIR        # also keep JSON and screenshots
  python scripts/client-bench.py --table DIR [DIR...]                   # compare saved runs

Groups run in parallel, each in its own headless browser and, when it writes, on
its own backend. Exits 1 when a check fails or a metric is over its budget.
Needs Chrome/Chromium (CHROME overrides the path) and `pip install websocket-client`.
"""
import argparse, base64, glob, json, os, shutil, socket, statistics, subprocess, sys, tempfile, time, urllib.error, urllib.parse, urllib.request, uuid

PASSWORD = "hill-climb-password-1"
# group -> port offset. Groups that run together have their own backend and database.
GROUPS = {"load": 0, "switch": 0, "home": 1, "history": 2, "live": 1, "idle": 2, "checks": 3}
# Run in two waves: more browsers at once would measure each other.
WAVES = (("load", "live", "idle", "checks"), ("switch", "home", "history"))

# Upper bounds. Counts are properties of the client and hold on any machine. Times
# are two to three times what the reference PC measures (docs/client-performance.md).
BUDGETS = {
    "load.cold.kilobytes": 2700, "load.warm.kilobytes": 40, "load.warm.asset_requests": 5,
    "load.cold.painted_ms": 700, "load.warm.painted_ms": 350,
    "load.slow_cold.painted_ms": 4500, "load.slow_warm.painted_ms": 2500,
    "channel_switch.p50_ms": 100, "channel_switch.task_ms": 100, "channel_switch.request_ms": 8,
    "server_switch.p50_ms": 130, "conversation_switch.p50_ms": 100, "older_page.p50_ms": 150,
    "rows_500.dom_nodes": 45000, "rows_500.listeners": 2800, "rows_500.wasm_mb": 42,
    "leak.dom_nodes": 1500, "leak.listeners": 300, "leak.wasm_mb": 2,
    "scroll.p95_ms": 25, "scroll.script_ms": 2, "hover.task_ms": 9,
    "message.script_ms": 9, "message.task_ms": 45, "presence.task_ms": 40, "typing_notice.task_ms": 15,
    "keystroke.p95_ms": 25, "keystroke.script_ms": 2,
    "idle.timers_per_s": 2.5, "idle.task_ms_per_s": 5, "idle.frames_sent_per_min": 24,
}

HOOKS = r"""(() => {
  const T = window.__bench = {timers: 0, t: {}, wasm: null, sent: []};
  const timeout = window.setTimeout, interval = window.setInterval;
  // A wakeup is one timer callback that ran, whichever way it was scheduled.
  const counted = f => typeof f === 'function' ? (...a) => { T.timers++; return f(...a); } : f;
  window.setTimeout = (f, ms, ...a) => timeout.call(window, counted(f), ms, ...a);
  window.setInterval = (f, ms, ...a) => interval.call(window, counted(f), ms, ...a);
  const send = WebSocket.prototype.send;
  WebSocket.prototype.send = function (data) { T.sent.push([performance.now(), String(data).match(/"type":"(\w+)"/)?.[1]]); return send.call(this, data); };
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
  // Clicks and resolves once other messages are painted.
  window.__open = async button => {
    const old = new Set(__rows().map(r => r.dataset.messageId));
    const start = performance.now();
    button.click();
    await __until(() => { const r = __rows(); return r.length >= 20 && !old.has(r[0].dataset.messageId) && !old.has(r.at(-1).dataset.messageId); });
    const end = await __painted();
    const request = T.sent.find(([at, type]) => at >= start && (type === 'subscribe' || type === 'select'));
    return {ms: end - start, request: request ? request[0] - start : null};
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


class Browser:
    """One headless Chrome with one emulated-focus page."""

    def __init__(self, base):
        import websocket
        self.base, self.serial, self.events = base, 0, []
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0)); port = s.getsockname()[1]
        self.profile = tempfile.mkdtemp(prefix="client-bench-")
        self.process = subprocess.Popen(
            [chrome(), "--headless=new", f"--remote-debugging-port={port}", "--remote-allow-origins=*",
             f"--user-data-dir={self.profile}", "--no-first-run", "--disable-extensions", "--disable-background-networking",
             "--window-size=1600,1000", "--enable-precise-memory-info", "--js-flags=--expose-gc", "about:blank"],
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
        for domain in ("Page", "Runtime", "Network", "Performance"):
            self.call(domain + ".enable")
        self.call("Emulation.setFocusEmulationEnabled", enabled=True)
        self.call("Page.addScriptToEvaluateOnNewDocument", source=HOOKS)

    def close(self):
        self.session = None
        try: self.call("Browser.close"); self.process.wait(10)
        except Exception: self.process.kill(); self.process.wait()
        shutil.rmtree(self.profile, ignore_errors=True)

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

    def cost(self):
        metrics = {m["name"]: m["value"] for m in self.call("Performance.getMetrics")["metrics"]}
        return {"task_ms": metrics["TaskDuration"] * 1000, "script_ms": metrics["ScriptDuration"] * 1000,
                "style_ms": metrics["RecalcStyleDuration"] * 1000}

    def per(self, before, count):
        after = self.cost()
        return {k: round((after[k] - before[k]) / count, 2) for k in after}

    def memory(self):
        self.js("gc(), 1")
        dom = self.call("Memory.getDOMCounters")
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
    def __init__(self, base, user="perfalice"):
        self.base, self.out, self.failures = base, {}, []
        self.b = Browser(base)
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
        self.b.js("window.__channels = " + json.dumps({c["name"]: c["id"] for c in self.home["channels"]}))
        self.b.js(self.server(self.home) + ".click()")
        self.b.js("__until(() => __rows().length >= 20)"); time.sleep(.5)

    @staticmethod
    def server(home): return f"document.querySelector('[data-context-server=\"{home['guild']['id']}\"]')"

    def open(self, channel): return self.b.js(f"__open(__channel({json.dumps(channel)}))")

    def reload(self):
        self.b.js("window.__stale = 1"); self.b.events.clear()
        self.b.call("Page.navigate", url=self.base + "/app/")
        for _ in range(900):
            try:
                if self.b.js("!window.__stale && !!window.__bench?.t.painted"): break
            except RuntimeError: pass
            time.sleep(.03)
        else: raise RuntimeError("page did not load")
        time.sleep(.4); marks = self.b.js("__bench.t")
        requests = [e["params"] for e in self.b.events if e.get("method") == "Network.requestWillBeSent"]
        bytes_of = {e["params"]["requestId"]: e["params"]["encodedDataLength"] for e in self.b.events if e.get("method") == "Network.loadingFinished"}
        size = sum(bytes_of.values())
        # Files answered from memory cost nothing and arrive with no bytes.
        assets = [r for r in requests if "/app/" in r["request"]["url"] and bytes_of.get(r["requestId"])]
        return {"started_ms": marks["started"], "shell_ms": marks["shell"], "painted_ms": marks["painted"],
                "kilobytes": size / 1000, "requests": len(requests), "asset_requests": len(assets)}

    def page_back(self, rows):
        """Loads older pages until `rows` are resident; returns each page's time."""
        times = []
        while self.b.js("__rows().length") < rows:
            times.append(self.b.js("""(async () => { const n = __rows().length; __list().scrollTop = 0; await __painted();
                const start = performance.now(); __button('Load older messages').click();
                await __until(() => __rows().length > n); return await __painted() - start; })()"""))
            time.sleep(.1)
        return times

    # -- groups ----------------------------------------------------------------
    def load(self):
        def runs(count, cold):
            loads = []
            for _ in range(count):
                if cold: self.b.call("Network.clearBrowserCache")
                loads.append(self.reload())
            return {k: median([r[k] for r in loads]) for k in loads[0]}
        self.out["load"] = {"cold": runs(3, True)}
        self.reload(); self.out["load"]["warm"] = runs(3, False)
        # A phone-class visit: a quarter of the CPU speed, 20 Mbit/s and 40 ms.
        self.b.call("Emulation.setCPUThrottlingRate", rate=4)
        self.b.call("Network.emulateNetworkConditions", offline=False, latency=40, downloadThroughput=2.5e6, uploadThroughput=1.25e6)
        self.out["load"]["slow_cold"] = runs(1, True); self.reload(); self.out["load"]["slow_warm"] = runs(2, False)

    def switch(self):
        def visit(names, pause=.45):
            found = []
            for name in names: found.append(self.open(name)); time.sleep(pause)
            return found
        before = self.b.cost()
        first = visit([f"text-{1 + i % 3}-{i % 8}" for i in range(20)])
        cost = self.b.per(before, len(first))
        self.out["channel_switch"] = timing([v["ms"] for v in first]) | {"request_ms": median([v["request"] for v in first])} | cost
        other = Api(self.base, "perfbob").guild("Perf 1")
        times = []
        for i in range(10):
            times.append(self.b.js(f"__open({self.server(other if i % 2 == 0 else self.home)})")["ms"]); time.sleep(.5)
        self.out["server_switch"] = timing(times)

    def home_group(self):
        self.b.js("document.querySelector('.server-rail button').click()")
        self.b.js("__until(() => document.querySelectorAll('[data-context-conversation]').length > 20)"); time.sleep(.5)
        times = []
        for i in range(12):
            times.append(self.b.js(f"__open(document.querySelectorAll('button.channel-item[data-context-conversation]')[{i}])")["ms"]); time.sleep(.45)
        self.out["conversation_switch"] = timing(times)
        # Steady state after opening channels over and over must not grow.
        self.b.js(self.server(self.home) + ".click()"); self.b.js("__until(() => __rows().length >= 20)")
        def cycle(rounds):
            for i in range(rounds): self.open(f"text-{1 + i % 3}-{i % 8}"); time.sleep(.45)
            self.open("text-0-1"); time.sleep(.5); return self.b.memory()
        first, last = cycle(12), cycle(24)
        self.out["rows_50"] = first
        self.out["leak"] = {k: round(last[k] - first[k], 1) for k in first}

    def history(self):
        self.open("text-1-3"); self.open("text-0-0"); time.sleep(.4)
        self.out["older_page"] = timing(self.page_back(500)); time.sleep(.5)
        self.out["rows_500"] = self.b.memory()
        before = self.b.cost()
        frames = self.b.js("""(async () => { const L = __list(), F = []; L.scrollTop = L.scrollHeight; await __painted(); let p = performance.now();
            for (let i = 0; i < 120; i++) { L.scrollTop -= 160; await new Promise(requestAnimationFrame); const n = performance.now(); F.push(n - p); p = n; } return F; })()""")
        self.out["scroll"] = timing(frames) | self.b.per(before, 120)
        before = self.b.cost()
        for i in range(40): self.b.call("Input.dispatchMouseEvent", type="mouseMoved", x=800, y=180 + i * 15)
        self.out["hover"] = self.b.per(before, 40)

    def live(self):
        self.open("text-1-3"); self.open("text-0-0"); self.page_back(500)
        self.b.js("(async () => { document.querySelector('.jump-latest')?.click(); await __painted(); })()"); time.sleep(1)
        # The jump reloads the newest page: fill the window again, then follow live.
        self.page_back(450); self.b.js("(__list().scrollTop = __list().scrollHeight, __painted())"); time.sleep(.5)
        self.out["message"] = {"rows": self.b.js("__rows().length")}
        bob = Api(self.base, "perfbob")
        before = self.b.cost(); count = 28  # The server accepts 30 a minute.
        for i in range(count): bob.send(self.home, "text-0-0", f"live message **{i}** from bob"); time.sleep(.2)
        time.sleep(1); self.out["message"] |= self.b.per(before, count)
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
        # Typing in the composer below a full list.
        self.b.js("""(document.querySelector('.composer textarea').focus(), window.__keys = [], document.addEventListener('keydown', () => {
            const start = performance.now(); __painted().then(end => __keys.push(end - start)); }, true))""")
        before = self.b.cost(); text = "the quick brown fox jumps over the lazy dog again and again"
        for ch in text: self.b.key(ch, text=ch); time.sleep(.02)
        time.sleep(.2); self.out["keystroke"] = timing(self.b.js("__keys")) | self.b.per(before, len(text))

    def idle(self):
        time.sleep(4); seconds = 25
        timers, sent = self.b.js("[__bench.timers, __bench.sent.length]"); before = self.b.cost()
        time.sleep(seconds)
        after, frames = self.b.js("[__bench.timers, __bench.sent.length]")
        self.out["idle"] = {"timers_per_s": round((after - timers) / seconds, 2), "frames_sent_per_min": round((frames - sent) * 60 / seconds, 1)}
        self.out["idle"] |= {k + "_per_s": v for k, v in self.b.per(before, seconds).items()}

    def checks(self):
        """Behaviour the optimizations must not change."""
        b, bob = self.b, Api(self.base, "perfbob")
        results = self.out["checks"] = {}
        def check(name, passed, detail=None):
            results[name] = bool(passed)
            if not passed: self.failures.append(f"{name}: {detail}")
        self.open("text-1-3"); self.open("text-0-0"); time.sleep(.3)
        # Older pages, requested the moment the button allows it, including past the
        # resident limit: the row being read stays where it is.
        moved = b.js("""(async () => { const moved = []; __list().scrollTop = 0; await __painted();
            for (let i = 0; i < 14; i++) {
              const button = await __until(() => { const b = __button('Load older messages'); return b && !b.disabled && b; });
              const first = __rows()[0].dataset.messageId, was = __reading(); button.click();
              await __until(() => __rows()[0].dataset.messageId !== first); await __painted();
              const row = document.querySelector(`li[data-message-id="${was.id}"]`);
              moved.push(row ? Math.abs(row.getBoundingClientRect().top - __list().getBoundingClientRect().top - was.offset) : 1e6);
              __list().scrollTop = 0; await __painted();
            } return moved; })()""")
        check("older pages keep the reading position", max(moved) <= 2, moved)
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
        b.js("(async () => { __list().scrollTop -= 200; await __painted(); await __painted(); })()")
        check("scrolling closes an open panel", opened and b.js("!document.querySelector('.message-popover:not([hidden])')"))
        react = """(async () => { const row = __rows().at(-1); await __until(() => row.querySelector('[aria-label="Add reaction"]'));
            row.querySelector('[aria-label="Add reaction"]').click(); (await __until(() => row.querySelector('.message-reaction-picker button'))).click();
            return !!await __until(() => row.querySelector('.message-reactions button[aria-pressed=true]'), 5000); })()"""
        check("a reaction from the panel appears on the message", b.js(react))
        # A revealed spoiler survives an update of its message.
        b.js("(__list().scrollTop = __list().scrollHeight, __painted())")
        bob.send(self.home, "text-0-0", "spoiler ||hidden text|| here")
        b.js("__until(() => __rows().at(-1).textContent.includes('hidden text'))"); time.sleep(.3)  # Following scrolls, which closes panels.
        b.js("__rows().at(-1).querySelector('.spoiler').click()"); b.js(react)
        check("a reaction keeps a spoiler revealed", b.js("!!__rows().at(-1).querySelector('.spoiler-revealed')"))
        # Unread: a badge while elsewhere, the divider on opening, cleared by reading.
        self.open("text-2-2"); time.sleep(1.2); self.open("text-1-5"); bob.send(self.home, "text-2-2", "unread one"); bob.send(self.home, "text-2-2", "unread two")
        badge = b.js("__until(() => __channel('text-2-2').querySelector('.channel-badge')?.textContent.trim(), 8000)")
        self.open("text-2-2"); time.sleep(.3)
        divider = b.js("document.querySelector('.unread-divider')?.closest('li').textContent.includes('unread one')")
        cleared = b.js("__until(() => !__channel('text-2-2').querySelector('.channel-badge'), 8000)")
        check("unread badge, divider and acknowledgement", badge == "2" and divider and cleared, [badge, divider, cleared])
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
        sent = b.js("(() => { const t = __bench.sent.map(s => s[0]); return Math.max(...t.map(a => t.filter(b => b >= a && b < a + 10000).length)); })()")
        connected = b.js("document.querySelector('.pane-title')?.textContent.includes('text-3-3') && __rows().length >= 20")
        check("60 fast switches stay within the socket limit", connected and sent <= 60, [connected, sent])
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
            member.open("text-1-6"); before = member.b.js("__rows().length"); start = time.time()
            change(action="set_override", allow=[], deny=["view_channel"], **target)
            closed = member.b.js("__until(() => __rows().length === 0, 5000).then(() => true, () => false)")
            check("losing access clears the open channel at once", before >= 20 and closed and time.time() - start < 3, [before, closed, time.time() - start])
            change(action="delete_override", **target)
            check("regaining access brings its messages back", member.b.js("__until(() => __rows().length >= 20, 20000).then(() => true, () => false)"))
        finally: member.b.close()


def run_group(base, name, out):
    bench, status = None, 0
    try:
        started = time.time(); bench = Bench(base)
        getattr(bench, {"home": "home_group"}.get(name, name))()
        if out: bench.b.screenshot(os.path.join(out, name + ".png"))
        bench.out["seconds"] = {name: round(time.time() - started)}
        result = {"metrics": bench.out, "failures": bench.failures}
    except Exception as error:
        result = {"metrics": bench.out if bench else {}, "failures": [f"{name}: {error}"]}
    finally:
        if bench: bench.b.close()
    print(json.dumps(result))
    return status


def flatten(tree, prefix=""):
    for key, value in tree.items():
        if isinstance(value, dict): yield from flatten(value, prefix + key + ".")
        else: yield prefix + key, value


def table(directories):
    runs = []
    for directory in directories:
        values = {}
        for path in glob.glob(os.path.join(directory, "**", "*.json"), recursive=True):
            with open(path, encoding="utf-8") as f:
                for key, value in flatten(json.load(f)["metrics"]): values.setdefault(key, []).append(value)
        runs.append({k: round(statistics.median(v), 2) if not isinstance(v[0], bool) else all(v) for k, v in values.items()})
    print("| Metric | " + " | ".join(os.path.basename(os.path.normpath(d)) for d in directories) + " | Budget |\n| --- |" + " ---: |" * (len(runs) + 1))
    for key in dict.fromkeys(k for run in runs for k in run):
        print(f"| {key} | " + " | ".join(str(run.get(key, "—")) for run in runs) + f" | {BUDGETS.get(key, '')} |")
    return runs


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
    url = urllib.parse.urlparse(args.base); failures = []; wanted = args.groups.split(",")
    for wave in WAVES:
        running = {}
        for name in wave:
            if name not in wanted: continue
            base = f"{url.scheme}://{url.hostname}:{url.port + GROUPS[name]}"
            running[name] = subprocess.Popen([sys.executable, os.path.abspath(__file__), base, "--one", name, "--out", out], stdout=subprocess.PIPE)
        for name, process in running.items():
            text = process.communicate(timeout=300)[0]
            with open(os.path.join(out, name + ".json"), "wb") as f: f.write(text)
            failures += json.loads(text)["failures"]
    values = table([out])[0]
    failures += [f"{key} {values[key]} is over its budget {limit}" for key, limit in BUDGETS.items() if key in values and values[key] > limit]
    for failure in failures: print("FAILED", failure)
    print(f"{'Failed' if failures else 'Passed'}; results in {out}")
    return 1 if failures else 0


if __name__ == "__main__": sys.exit(main())
