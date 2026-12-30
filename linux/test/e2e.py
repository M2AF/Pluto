#!/usr/bin/env python3
"""Drives the real Linux app with a virtual display, mouse and keyboard.

    linux/dev.sh python3 linux/test/e2e.py [group ...]

Runs inside the build container. What the browser did is judged from outside
it: which requests reached the test server, window geometry, and saved files.
"""
import http.server, json, os, shutil, signal, subprocess, sys, tempfile, threading, time

EXE = os.environ.get("PLUTO", "/target/debug/pluto")
SHOTS = os.environ.get("SHOTS")
AD = "/bundle/trafee/prelands/"  # an unconditional rule in EasyList
W, H = 1280, 800

PAGES = {
    "/": f"""<title>Home</title><body style="margin:0;background:linear-gradient(90deg,#ff5f6d,#ffc371,#47cf73,#0ebeff)">
      <div style="height:300px" onclick="fetch('/log/top-click?y='+event.clientY)">Top</div>
      <a id=pop href="/popup" target="_blank" rel="opener" style="position:fixed;left:100px;top:400px;width:200px;height:60px;background:#fff">popup</a>
      <a href="/file" style="position:fixed;left:400px;top:400px;width:200px;height:60px;background:#fff">download</a>
      <button style="position:fixed;left:700px;top:400px;width:200px;height:60px" onclick="document.documentElement.requestFullscreen()">full</button>
      <img src="{AD}i.png"><script src="{AD}s.js"></script><script src="/ok.js"></script>
      <iframe src="{AD}frame"></iframe><iframe src="/ok-frame" hidden></iframe>
      <script>fetch('{AD}f').catch(()=>0); fetch('/ok-fetch');
      new Worker('/worker.js');
      fetch('/log/popup-unasked?opened='+!!window.open('/unasked'));
      const size=()=>fetch('/log/size?h='+innerHeight); size(); onresize=size;
      document.onfullscreenchange=()=>fetch('/log/fullscreen?on='+!!document.fullscreenElement)</script>""",
    "/two": "<title>Two</title>second page",
    "/popup": "<title>Popup</title><script>fetch('/log/opener?has='+!!window.opener)</script>",
    "/unasked": "<title>Unasked</title>",
    "/ok-frame": "frame",
    "/ok.js": "", "/ok-fetch": "",
    "/worker.js": f"fetch('{AD}worker').catch(()=>0); fetch('/ok-worker')",
    "/ok-worker": "",
}
seen = []


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        seen.append(self.path)
        path = self.path.split("?")[0]
        body = PAGES.get(path, "").encode()
        self.send_response(200 if path in PAGES or path.startswith("/log") or path == "/file" else 404)
        kind = "text/javascript" if path.endswith(".js") else "text/html; charset=utf-8"
        if path == "/file":
            kind, body = "text/plain", b"hello"
            self.send_header("Content-Disposition", 'attachment; filename="../notes.txt"')
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def sh(*args):
    return subprocess.run(args, capture_output=True, text=True).stdout.strip()


def until(what, check, seconds=12):
    end = time.time() + seconds
    while time.time() < end:
        value = check()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(f"timed out: {what}")


def mouse(x, y, wait=0.35):
    # From inside the page, so there is always real motion.
    sh("xdotool", "mousemove", str(x), str(y))
    time.sleep(wait)


def click(x, y, button=1):
    mouse(x, y)
    sh("xdotool", "click", str(button))


def keys(*names):
    sh("xdotool", "key", *names)
    time.sleep(0.25)


def shot(name):
    if SHOTS:
        sh("import", "-window", "root", f"{SHOTS}/{name}.png")


def pixel_row(y):
    """The colours of one screen row, to tell whether the islands show."""
    return sh("import", "-window", "root", "-crop", f"{W}x1+0+{y}", "-depth", "8", "txt:-")


class Pluto:
    def __init__(self, *args):
        self.data = tempfile.mkdtemp(prefix="pluto-e2e-")
        env = dict(os.environ, PLUTO_DATA=self.data, HOME=self.data, NO_AT_BRIDGE="1", GTK_A11Y="none",
                   XDG_RUNTIME_DIR=RUNTIME, LIBGL_ALWAYS_SOFTWARE="1")
        self.log = open(f"{self.data}/log", "w+")
        self.proc = subprocess.Popen(["dbus-run-session", EXE, *args], env=env, stdout=self.log, stderr=self.log)
        self.window = until("window", lambda: sh("xdotool", "search", "--onlyvisible", "--class", "pluto").split("\n")[0])
        mouse(640, 500)

    def title(self):
        return sh("xdotool", "getwindowname", self.window)

    def geometry(self):
        out = sh("xdotool", "getwindowgeometry", "--shell", self.window)
        return dict(l.split("=") for l in out.splitlines())

    def saved(self, name="settings.json"):
        try:
            return json.load(open(f"{self.data}/{name}"))
        except (OSError, ValueError):
            return {}

    def reveal(self):
        mouse(560, 300, 0.1)
        mouse(560, 2, 0.6)

    def close(self):
        self.reveal()
        click(1246, 30)
        code = self.proc.wait(8)
        self.log.seek(0)
        noise = [l for l in self.log if "panicked" in l or "CRITICAL" in l or "Gtk-WARNING" in l]
        assert code == 0, f"exit code {code}"
        assert not noise, "".join(noise)
        shutil.rmtree(self.data, ignore_errors=True)


def ok(text):
    print("ok ", text, flush=True)


def count(path):
    return sum(p.split("?")[0] == path for p in seen)


def group_guard():
    app = Pluto(BASE + "/")
    until("page", lambda: count("/ok-worker") and count("/ok-fetch") and count("/ok-frame") and count("/ok.js"))
    time.sleep(0.5)
    assert not [p for p in seen if p.startswith(AD)], seen
    ok("ad image, script, frame, fetch and worker fetch blocked; ordinary ones loaded")
    assert "/log/popup-unasked?opened=false" in seen and not count("/unasked"), seen
    ok("a popup nobody clicked for is blocked")

    app.reveal()
    mouse(884, 30, 1.3)
    shot("guard")
    click(870, 140)  # Protection for this site
    until("exception saved", lambda: app.saved().get("siteExceptions") == ["127.0.0.1"])
    keys("ctrl+r")  # xdotool on 26.04 turns F5 into Alt+F5
    try:
        until("ads load again", lambda: len({p for p in seen if p.startswith(AD)}) == 5)
    except AssertionError:
        raise AssertionError(f"ads still held back: {seen}")
    ok("the site switch lets everything through and is saved")
    app.reveal()
    mouse(884, 30, 1.3)
    click(870, 140)
    until("exception removed", lambda: app.saved().get("siteExceptions") == [])
    seen.clear()
    keys("ctrl+r")  # xdotool on 26.04 turns F5 into Alt+F5
    until("reload", lambda: count("/ok-worker"))
    time.sleep(0.5)
    assert not [p for p in seen if p.startswith(AD)], seen
    ok("protection resumes")

    seen.clear()
    keys("ctrl+l")
    sh("xdotool", "type", "metarnask.io")
    keys("Return")
    time.sleep(1.5)
    shot("phishing")
    keys("Escape")
    time.sleep(0.5)
    assert app.title() == "Home - Pluto", app.title()
    ok("a known phishing site is held back")

    seen.clear()
    sh("pkill", "-9", "-f", "WebKitWebProcess")
    until("reload after crash", lambda: count("/ok-worker"))
    assert not [p for p in seen if p.startswith(AD)], seen
    ok("a crashed page reloads, still protected")
    app.close()


def group_tabs():
    app = Pluto(BASE + "/")
    until("title", lambda: app.title() == "Home - Pluto")
    time.sleep(1)
    before = pixel_row(30)
    app.reveal()
    assert pixel_row(30) != before
    shot("bar")
    mouse(640, 600, 1.4)
    assert pixel_row(30) == before
    ok("islands drop in at the top edge and leave again")
    seen.clear()
    click(300, 25)
    until("click near the top", lambda: count("/log/top-click"))
    ok("with the islands away, the top of the page gets its clicks")

    keys("ctrl+l")
    time.sleep(0.4)
    shot("address")
    sh("xdotool", "type", BASE[7:] + "/two")
    keys("Return")
    until("typed address", lambda: app.title() == "Two - Pluto")
    keys("alt+Left")
    until("back", lambda: app.title() == "Home - Pluto")
    keys("alt+Right")
    until("forward", lambda: app.title() == "Two - Pluto")
    keys("alt+Left")
    until("back", lambda: app.title() == "Home - Pluto")
    ok("address, back and forward")

    click(200, 430)
    until("popup", lambda: app.title() == "Popup - Pluto")
    until("opener", lambda: "/log/opener?has=true" in seen)
    keys("ctrl+w")
    until("first tab", lambda: app.title() == "Home - Pluto")
    keys("ctrl+shift+t")
    until("reopened", lambda: app.title() == "Popup - Pluto")
    ok("links open tabs with their opener; close and reopen")

    keys("ctrl+t")
    time.sleep(0.6)
    shot("new-tab")
    assert app.title() == "Pluto"
    sh("xdotool", "type", "Two")
    time.sleep(0.4)
    keys("Down", "Return")
    until("recent site", lambda: app.title() == "Two - Pluto")
    ok("a new tab is ready to type in and suggests recent sites")
    app.reveal()
    mouse(373, 30, 1.3)
    shot("tabs")
    click(468, 85)  # first row
    until("picked tab", lambda: app.title() == "Home - Pluto")
    ok("tabs can be picked from the dropdown")
    recents = [r["title"] for r in app.saved("recents.json")]
    assert set(recents) == {"Home", "Two", "Popup"}, recents
    app.close()


def group_window():
    app = Pluto(BASE + "/")
    until("title", lambda: app.title() == "Home - Pluto")
    until("size", lambda: count("/log/size"))
    # This screen is no larger than Pluto's window, so it starts maximized.
    until("starts maximized", lambda: int(app.geometry()["WIDTH"]) >= W - 2)
    mouse(560, 300, 0.2)
    mouse(560, 2, 0.6)
    click(1213, 30)
    time.sleep(0.6)
    sh("xdotool", "windowsize", app.window, "900", "600")
    until("restored", lambda: int(app.geometry()["WIDTH"]) < W - 2)
    time.sleep(0.6)
    g = app.geometry()
    x, y = int(g["X"]), int(g["Y"])

    def drag(dx_from):
        start = app.geometry()
        sx, sy = int(start["X"]), int(start["Y"])
        mouse(sx + 450, sy + 300, 0.2)
        mouse(sx + 450, sy + 2, 0.6)
        mouse(sx + dx_from, sy + 30, 0.2)
        sh("xdotool", "mousedown", "1")
        for step in range(1, 11):
            sh("xdotool", "mousemove", str(sx + dx_from + 6 * step), str(sy + 30 + 5 * step))
            time.sleep(0.03)
        sh("xdotool", "mouseup", "1")
        time.sleep(0.4)
        end = app.geometry()
        return int(end["X"]) - sx, int(end["Y"]) - sy

    moved = drag(755)
    assert moved[0] > 30 and moved[1] > 25, moved
    ok("dragging a gap in the strip moves the window")
    for x in (220, 30):  # the Tabs button, then Back, which is disabled
        moved = drag(x)
        assert moved[0] > 30 and moved[1] > 25, (x, moved)
    ok("so does dragging an island, even by a disabled button")

    g = app.geometry()
    gx, gy = int(g["X"]), int(g["Y"])
    mouse(gx + 450, gy + 300, 0.2)
    mouse(gx + 450, gy + 2, 0.6)
    mouse(gx + 755, gy + 30, 0.2)
    sh("xdotool", "click", "--repeat", "2", "--delay", "80", "1")
    until("maximized", lambda: int(app.geometry()["WIDTH"]) >= W - 2)
    ok("double-clicking a gap maximizes")

    seen.clear()
    app.reveal()
    mouse(373, 30, 1.3)
    click(630, 135)  # Always show the bar
    until("saved", lambda: app.saved().get("alwaysShowBar") is True)
    until("page moves below", lambda: any(p.startswith("/log/size?h=") and int(p.split("=")[1]) <= H - 58 for p in seen))
    mouse(640, 600, 1.4)
    shot("docked")
    before = pixel_row(30)
    app.reveal()
    mouse(640, 600, 1.4)
    assert pixel_row(30) == before
    ok("'Always show the bar' keeps it up, above the page")

    click(800, 490)
    until("fullscreen", lambda: "/log/fullscreen?on=true" in seen)
    time.sleep(0.5)
    shot("fullscreen")
    keys("Escape")
    until("left fullscreen", lambda: "/log/fullscreen?on=false" in seen)
    ok("a page can go fullscreen without the islands")

    time.sleep(0.4)
    click(500, 490)
    until("download", lambda: os.path.exists(f"{app.data}/Downloads/notes.txt"))
    time.sleep(0.6)
    shot("download")
    assert not os.path.exists(f"{app.data}/notes.txt")
    ok("downloads are saved, and stay in the Downloads folder")
    app.close()
    ok("closes cleanly")


if __name__ == "__main__":
    RUNTIME = tempfile.mkdtemp(prefix="rt-")
    os.environ["DISPLAY"] = ":9"
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    BASE = f"http://127.0.0.1:{server.server_port}"
    threading.Thread(target=server.serve_forever, daemon=True).start()
    background = [subprocess.Popen(["Xvfb", ":9", "-screen", "0", f"{W}x{H}x24"], stderr=subprocess.DEVNULL)]
    time.sleep(1)
    background.append(subprocess.Popen(["openbox"], stderr=subprocess.DEVNULL))
    time.sleep(0.5)
    failed = 0
    for name in sys.argv[1:] or ["guard", "tabs", "window"]:
        seen.clear()
        try:
            globals()[f"group_{name}"]()
        except Exception as e:
            failed = 1
            print(f"FAILED in {name}: {type(e).__name__}: {e}", flush=True)
            shot(f"failed-{name}")
            sh("pkill", "-x", "pluto")
            time.sleep(1)
    for p in background:
        p.send_signal(signal.SIGTERM)
    sys.exit(failed)
