#!/usr/bin/env python3
"""places.py OUT NAME=PROGRAM...: does the program see a page as it is, and hit what it aims at, also after a scroll? In each
browser of this machine, as it starts for everyone. No model takes part: where one is needed, this script answers in its place.
The page itself says where things are and what was pressed.

  places  look, scroll by 300, look, press and click what came into view, scroll back, press a button that shows a text
  hang    the same on a page whose last picture never comes, so that it never counts as loaded
  rows    three times "scroll down" in a low window, as a task: were the rows in each question the ones on the screen, and
          which were in none of them?
  late    as tasks: "Loading…" for 3 s, a wheel for 3 s, a page that takes 3 s to come: did the next question have what came?
  moves   as tasks: the page changes while the model thinks (a banner above the button, a clock), or puts another field in
          place of a search that Return is for: is the step done at once all the same? And not, if the button is another one now
  bar     as a task with screenshots: is the password field black after a scroll?
  secret  as a task with screenshots: password fields in parts of a page that are out of view themselves, as one as high as the
          window whose text goes on below it, or the end of the page that a floating dialog belongs to: are they black?
  over    a dialog, a notice about cookies and a button to chat float over a long page, each in a part of it that is out of view
          or without a size: are they told of, is each pressed and clicked, does a model hear of them? And nothing of a closed list
  inner   a box in the page with rows of its own that scrolls by itself: are just the rows told that show in it, does a scroll that
          is aimed at one move the box and not the page, is a row in it hit, also one that is half cut off, and a check box set?
  files   (Windows) the file manager with 200 files: how far does a scroll go, and which rows were in no question?

BROWSERS=chrome,firefox and CASES=places,rows pick some. SCALE=150 (Windows) draws everything larger first."""
import base64, http.server, io, json, os, pathlib, re, shutil, signal, socketserver, subprocess, sys, tempfile, threading, time, urllib.parse
if os.environ.get("CI") != "true": sys.exit("only on a machine that is thrown away")
WIN, MAC = os.name == "nt", sys.platform == "darwin"
out = pathlib.Path(sys.argv[1]).resolve(); out.mkdir(parents=True, exist_ok=True); programs = [a.split("=", 1) for a in sys.argv[2:]]
CASES = os.environ.get("CASES", "places,hang,rows,long,boxes,late,moves,bar,secret,over,inner,files").split(","); ONLY = [x for x in os.environ.get("BROWSERS", "").split(",") if x]
# On Linux a browser is ended by the folder of its profile. That has to be one of this run alone: "/tmp" is in the command lines of others, too.
if not (WIN or MAC) and tempfile.gettempdir().rstrip("/") in ("/tmp", "/var/tmp"): tempfile.tempdir = tempfile.mkdtemp(prefix="places-")
OWN = tempfile.gettempdir()

def say(*a): print(*a, flush=True)

# ---------------------------------------------------------------- the pages
STYLE = """body{font:16px sans-serif;margin:20px;background:#fff}li{height:40px}[role=radio]{padding:8px;width:220px;cursor:pointer}[aria-checked=true]{font-weight:bold}
#fixed{position:fixed;left:20px;top:0;background:#fff}#b{position:fixed;right:30px;top:200px}#more{position:fixed;right:30px;top:240px;margin:0}#pw{display:block;margin:60px;width:300px;height:60px;border:0;outline:12px solid #00f;background:#0f0}"""
TALK = """addEventListener("click", e => { window.last = [e.target.textContent.trim().slice(0, 40), e.isTrusted]; if (e.target.closest("#rows a")) e.preventDefault(); }, true);
(async () => { for (let i = 0;;) { try { const r = await fetch(`/next?n=${N}&i=${i}`); if (r.status != 200) continue; const q = await r.json(); let v; try { v = eval(q.js); } catch (e) { v = "!" + e; }
  await fetch(`/said?n=${N}&i=${q.i}`, { method: "POST", body: JSON.stringify(v ?? null) }); i = q.i; } catch (e) { await new Promise(r => setTimeout(r, 300)); } } })();"""
def page(n, kind):
    """`kind`: words such as `hang`, `late-text`, `late-wheel`, `link`, `bar`, `came`."""
    if "came" in kind: return f'<!doctype html><html lang=en><meta charset=utf-8><title>Books {n}</title><style>{STYLE}</style><h1>Travel</h1><p>There are 37 books</p><script>const N = {n};{TALK}</script></html>'
    if "search" in kind: return f"""<!doctype html><html lang=en><meta charset=utf-8><title>Search {n}</title><style>{STYLE}</style><h1>Library</h1><p id=box><input id=q type=text aria-label="Search books"></p><p id=says>Nothing searched</p>
<ul>{"".join(f'<li><a href="#s{i}">Shelf {i}</a></li>' for i in range(9))}</ul><script>const N = {n}; q.oninput = () => {{ const v = q.value; box.innerHTML = ""; const put = () => {{ box.innerHTML = '<input id=q2 role=combobox aria-expanded=false aria-label="Search books">'; q2.value = v; q2.focus(); q2.onkeydown = e => {{ if (e.key == "Enter") says.textContent = "Results for " + q2.value; }}; }}; {"setTimeout(put, 300)" if "gap" in kind else "put()"}; }};{TALK}</script></html>"""
    if kind == "secret": return f"""<!doctype html><html lang=en><meta charset=utf-8><title>Account {n}</title><style>{STYLE} #pw2{{display:block;margin:30px;width:240px;height:50px;border:0;outline:12px solid #00f;background:#0f0}}</style>
<div id=all style="height:100vh"><h1>Your account</h1><p style="height:2400px">Everything about it.</p><h2>Sign in again</h2><input type=password id=pw aria-label=Password value=secret><button>Go on</button><p style="height:1500px">The rest.</p></div>
<footer style="height:300px;margin-top:4200px"><p>The end</p><div role=dialog id=ask aria-label="Sign in" style="display:none;position:fixed;left:300px;top:250px;width:320px;background:#fff;border:1px solid #333;padding:12px"><h2>Sign in</h2><input type=password id=pw2 aria-label="Your password" value=secret></div></footer>
<script>const N = {n};{TALK}</script></html>"""
    if kind == "over": return f"""<!doctype html><html lang=en><meta charset=utf-8><title>Floats {n}</title><style>{STYLE} .over{{position:fixed;background:#fff;border:1px solid #333;padding:12px}}</style><b id=fixed>Fixed title</b>
<section style="height:500px"><h1>Order a pizza</h1><p>Choose first.</p><div role=dialog aria-label="Import file" class=over style="left:420px;top:220px;width:320px"><h2>Import file</h2><button>Import now</button></div></section>
<div><div class=over style="left:20px;right:20px;bottom:0">We use cookies here. <button>Accept cookies</button> <button>Refuse cookies</button></div></div>
<p><select aria-label=Size><option>Any size<option selected>Large<option>Small</select></p><ul id=rows>{"".join(f'<li><a href="#r{i}">Row {i}</a></li>' for i in range(60))}</ul>
<footer style="height:600px"><p>The end</p><button style="position:fixed;right:30px;bottom:110px">Chat with us</button></footer><script>const N = {n};{TALK}</script></html>"""
    if kind == "inner": return f"""<!doctype html><html lang=en><meta charset=utf-8><title>Toppings {n}</title><style>{STYLE} #box{{height:330px;width:420px;overflow:auto;border:1px solid #333;margin-top:20px}}</style><b id=fixed>Fixed title</b>
<h1>Choose toppings</h1><p>In the box.</p><div id=box tabindex=0 role=region aria-label="All toppings"><ul id=rows>{"".join(f'<li><a href="#r{i}">Row {i}</a></li>' + ('<li><label><input type=checkbox id=extra> Extra cheese</label></li>' if i == 24 else '') for i in range(60))}</ul></div>
<p style="height:1600px">The rest of the page.</p><script>const N = {n};{TALK}</script></html>"""
    if kind == "boxes": return f"""<!doctype html><html lang=en><meta charset=utf-8><title>Your stay {n}</title><style>{STYLE}</style><h1>How was your stay?</h1>
<fieldset><legend>Was it quiet?</legend><label><input type=radio name=q id=yes> Yes</label> <label><input type=radio name=q id=no> No</label></fieldset>
<p><label><input type=checkbox id=news checked> Newsletter</label></p><p><label><input type=checkbox id=sms> Messages</label></p><p><input id=more aria-label="Anything else?"></p><script>const N = {n};{TALK}</script></html>"""
    wait = {"late-text": "Loading…", "late-wheel": "<span role=progressbar style='display:inline-block;width:20px;height:20px;border:3px solid #999;border-radius:50%'></span>"}.get(kind, "")
    more = f"more.innerHTML = `{wait}`; setTimeout(() => more.innerHTML = '<b>There are 37 books</b>', 3000)" if wait else "more.innerHTML = '<b>Here is more</b>'"
    return f"""<!doctype html><html lang=en><meta charset=utf-8><title>Order a pizza {n}</title><style>{STYLE}</style><b id=fixed>Fixed title</b>
<h1>Order a pizza</h1><p>Row by row.</p>{'<p style="height:300px">Sign in</p><input type=password id=pw aria-label=Password value=secret>' if kind == "bar" else '<p style="height:260px">Choose first.</p>'}
<div role=radiogroup aria-label="Pizza crust"><div role=radio tabindex=0 aria-checked=false>Regular crust</div><div role=radio tabindex=0 aria-checked=false>Thin crust</div></div>
<p id=says>Nothing chosen</p><ul id=rows>{"".join(f'<li><a href="#r{i}">Row {i}</a></li>' for i in range(2500 if kind == "long" else 60))}</ul>
<button id=b>Show more</button><p id=more></p>{f'<p style="position:fixed;right:30px;top:280px"><a href="/slow?n={n}">Next page</a></p>' if kind == "link" else ''}
<script>const N = {n}; for (const r of document.querySelectorAll("[role=radio]")) r.onclick = () => {{ for (const x of document.querySelectorAll("[role=radio]")) x.setAttribute("aria-checked", x == r); says.textContent = "You chose " + r.textContent; }};
b.onclick = () => {{ {more}; }};{TALK}</script>{f'<img alt=Map width=40 height=40 src="/never/{n}.png">' if kind == "hang" else ''}</html>"""
TRUTH = """(() => { const r = e => { const b = e.getBoundingClientRect(); return [b.x, b.y, b.width, b.height]; };
return { y: scrollY, h: innerHeight, fixed: r(fixed), rows: [...document.querySelectorAll("#rows a")].map(r), says: says.textContent, last: window.last, more: more.textContent, state: document.readyState }; })()"""
kinds, asked, queue, answers, lock = {}, {}, {}, {}, threading.Condition()
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def give(s, b=b"", kind="text/html; charset=utf-8", code=200):
        try: s.send_response(code); s.send_header("Content-Type", kind); s.send_header("Content-Length", str(len(b))); s.send_header("Cache-Control", "no-store"); s.end_headers(); s.wfile.write(b)
        except OSError: s.close_connection = True
    def do_GET(s):
        u = urllib.parse.urlparse(s.path); q = dict(urllib.parse.parse_qsl(u.query)); n = int(q.get("n", 0))
        if u.path == "/p": s.give(page(n, kinds.get(n, "")).encode()); return
        if u.path == "/slow": time.sleep(3); s.give(page(n, "came").encode()); return
        if u.path.startswith("/never"): time.sleep(900); s.close_connection = True; return
        if u.path == "/next":
            with lock:
                asked[n] = time.time(); lock.notify_all(); lock.wait_for(lambda: queue.get(n, (0, ""))[0] > int(q["i"]), 20); i, js = queue.get(n, (0, ""))
            s.give(json.dumps(dict(i=i, js=js)).encode(), "application/json") if i > int(q["i"]) else s.give(code=204); return
        s.give(code=404)
    def do_POST(s):
        b = s.rfile.read(int(s.headers["Content-Length"])); u = urllib.parse.urlparse(s.path); q = dict(urllib.parse.parse_qsl(u.query))
        if u.path == "/said":
            with lock: answers[int(q["n"]), int(q["i"])] = json.loads(b); lock.notify_all()
            s.give(code=204); return
        if u.path.endswith("/chat/completions"):  # the stand-in for a model
            m = json.loads(b)["messages"][-1]["content"]; text = m if isinstance(m, str) else "\n".join(p["text"] for p in m if p["type"] == "text"); pictures = [] if isinstance(m, str) else [base64.b64decode(p["image_url"]["url"].split(",", 1)[1]) for p in m if p["type"] == "image_url"]
            try: a = brain(text, pictures)
            except Exception as e: say("   the stand-in failed:", repr(e)); a = "done It did not work."
            s.give("".join(f"data: {json.dumps(x)}\n\n" for x in (dict(choices=[dict(index=0, delta=dict(content=a), finish_reason=None)]), dict(choices=[dict(index=0, delta={}, finish_reason="stop")]))).encode() + b"data: [DONE]\n\n", "text/event-stream"); return
        s.give(code=404)
    def log_message(s, *a): pass
class Web(http.server.ThreadingHTTPServer):  # (the usual one looks up the computer's name, and a Mac then asks about the network)
    daemon_threads = True
    def server_bind(s): socketserver.TCPServer.server_bind(s); s.server_name, s.server_port = "127.0.0.1", s.server_address[1]
web = Web(("127.0.0.1", 0), H); threading.Thread(target=web.serve_forever, daemon=True).start(); at = f"http://127.0.0.1:{web.server_port}"

# ---------------------------------------------------------------- the browsers
def find(*names): return next((str(x) for x in names if x and (shutil.which(str(x)) or pathlib.Path(str(x)).exists())), None)
pf = [os.environ.get(k, "") for k in ("ProgramFiles", "ProgramFiles(x86)")]; A = "/Applications"
BROWSERS = {k: v for k, v in dict(chrome=find("google-chrome", *(f"{p}/Google/Chrome/Application/chrome.exe" for p in pf), f"{A}/Google Chrome.app/Contents/MacOS/Google Chrome"),
    edge=find("microsoft-edge", *(f"{p}/Microsoft/Edge/Application/msedge.exe" for p in pf), f"{A}/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
    firefox=find(os.environ.get("FIREFOX"), "firefox", *(f"{p}/Mozilla Firefox/firefox.exe" for p in pf), f"{A}/Firefox.app/Contents/MacOS/firefox"), safari="/usr/bin/open" if MAC else None).items() if v and (not ONLY or k in ONLY)}
NAMES = dict(chrome="Google Chrome", edge="Microsoft Edge", firefox="Firefox", safari="Safari"); PROCS = dict(chrome="Google Chrome" if MAC else "chrome", edge="Microsoft Edge" if MAC else "msedge", firefox="firefox", safari="Safari")
def command(who, url, w, h):
    flags = [*os.environ.get("CHROME_FLAGS", "").split(), "--no-first-run", "--no-default-browser-check", "--disable-search-engine-choice-screen", "--password-store=basic"]
    if who in ("chrome", "edge"): return [BROWSERS[who], *flags, f"--user-data-dir={tempfile.mkdtemp()}", "--window-position=0,0", f"--window-size={w},{h}", url]
    if who == "safari": return ["open", "-a", "Safari", url]
    prof = pathlib.Path(tempfile.mkdtemp()); (prof / "user.js").write_text("".join(f'user_pref("{k}", {json.dumps(v)});\n' for k, v in {
        "browser.aboutwelcome.enabled": False, "browser.shell.checkDefaultBrowser": False, "datareporting.policy.dataSubmissionPolicyBypassNotification": True, "browser.preonboarding.enabled": False, "termsofuse.bypassNotification": True,
        "browser.startup.homepage_override.mstone": "ignore", "startup.homepage_welcome_url": "", "trailhead.firstrun.didSeeAboutWelcome": True, "browser.startup.page": 0, "browser.startup.windowsLaunchOnLogin.disableLaunchOnLoginPrompt": True,
        "browser.translations.automaticallyPopup": False, "browser.translations.enable": False, "dom.security.https_first": False, "dom.security.https_only_mode": False}.items()))
    return [BROWSERS[who], "-profile", str(prof), "-no-remote", "-width", str(w), "-height", str(h), url]
def end(who):
    if WIN: subprocess.run(["taskkill", "/f", "/t", "/im", PROCS[who] + ".exe"], capture_output=True)
    elif MAC: subprocess.run(["pkill", "-x", PROCS[who]], capture_output=True)
    else: subprocess.run(["pkill", "-9", "-f", OWN], capture_output=True)
    time.sleep(2)
pages = 0
def js(n, code, wait=12):
    with lock:
        i = queue.get(n, (0, ""))[0] + 1; queue[n] = (i, code); lock.notify_all()
        if not lock.wait_for(lambda: (n, i) in answers, wait): return None
        return answers.pop((n, i))
def shot(name):
    f = str(out / f"{name}.{'png' if not (WIN or MAC) else 'jpg'}")
    if WIN: subprocess.run(["powershell", "-NoProfile", "-Command", f"Add-Type -AssemblyName System.Drawing, System.Windows.Forms; $a=[System.Windows.Forms.SystemInformation]::VirtualScreen; $i=New-Object System.Drawing.Bitmap $a.Width,$a.Height; $g=[System.Drawing.Graphics]::FromImage($i); $g.CopyFromScreen($a.X,$a.Y,0,0,$i.Size); $i.Save('{f}', [System.Drawing.Imaging.ImageFormat]::Jpeg)"], capture_output=True)
    elif MAC: subprocess.run(["screencapture", "-x", "-t", "jpg", f], capture_output=True)
    else: subprocess.run(["scrot", "-o", f], capture_output=True)
def show(who, kind, w=1280, h=900):
    """A new browser with a page of this kind: the page's number, or None if it did not come."""
    global pages; pages += 1; n = pages; kinds[n] = kind; end(who); cmd = command(who, f"{at}/p?n={n}", w, h)
    subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=not WIN)
    with lock: came = lock.wait_for(lambda: n in asked, 90)
    if not came: say(f"   {who} did not ask for the page"); shot(f"{who}-{n}-none"); return None
    time.sleep(float(os.environ.get("SETTLE", 6)))
    if who == "safari": js(n, f"resizeTo({w}, {h}); moveTo(0, 0)"); time.sleep(1)
    if WIN or MAC:
        front = ((run(programs[-1][1], [])[0].get("observation") or {}).get("apps") or [[None, {}]])[0][1]
        if front.get("bundle_id") == "shellexperiencehost.exe": run(programs[-1][1], [dict(op="press", target=dict(label="No, thanks", role="button"))])
        if NAMES[who].split()[-1].lower() not in str(front.get("name")).lower(): run(programs[-1][1], [dict(op="open_app", name=NAMES[who])]); time.sleep(1)
    return n

# ---------------------------------------------------------------- the program
def run(program, actions, wait=90):
    """A batch with a look at its end: its report, and how long it took."""
    t = time.time(); b = json.dumps(dict(mode="auto", actions=[*actions, dict(op="observe")])) + "\n"
    try: p = subprocess.run([program, "run", "-"], input=b, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=wait)
    except subprocess.TimeoutExpired: return dict(status="no answer in time"), time.time() - t
    i = p.stdout.find("{"); return json.JSONDecoder().raw_decode(p.stdout[i:])[0] if i >= 0 else dict(status="nothing said", error=p.stderr[-300:]), time.time() - t
def told(r): e = r.get("error") or next((s.get("error") for s in r.get("steps", []) if s.get("error")), None); return str(r.get("status")) + (f": {json.dumps(e, ensure_ascii=False)[:200]}" if e else "")
def els(r): return (r.get("observation") or {}).get("elements") or []
def line(x):
    """Chromium on a Mac has what is out of view as a line at the edge: it is told, and told apart."""
    f = x.get("frame") or dict(w=9, h=9); return MAC and (f["w"] < 2) != (f["h"] < 2)
turn, heard, brain = 0, [], None
def task(program, request, answer, *flags, wait=150):
    """A request, with `answer(turn, text, pictures)` in place of a model."""
    global brain, turn; turn = 0
    def brain(text, pictures): global turn; turn += 1; return answer(turn, text, pictures)
    t = time.time(); cmd = [program, "task", "--json", "--planner", "compat", "--planner-url", at + "/v1", "--planner-model", "stand-in", *flags, request]
    try: p = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=wait)
    except subprocess.TimeoutExpired: return -1, f"(no end after {wait} s)", time.time() - t
    # The whole report is kept (OUT/task-N.json), and what went wrong in it is told.
    global tasks_; tasks_ += 1; (out / f"task-{tasks_}.json").write_text(p.stdout + "\n" + p.stderr, encoding="utf-8")
    wrong = re.findall(r'"error": ?("(?:[^"\\]|\\.)*"|\{[^{}]*(?:\{[^{}]*\}[^{}]*)*\})', p.stdout); said = [re.sub(r"\s+", " ", w) for w in wrong] or (p.stdout + p.stderr).strip().splitlines()[-1:]
    return p.returncode, f"#{tasks_} " + " / ".join(dict.fromkeys(said)), time.time() - t
tasks_ = 0
results = []
def verdict(who, case, name, what, well, more=""):
    results.append((who, case, what, name, well)); say(f"  {'ok ' if well else 'BAD'} {who:8} {case:7} {name:5} {what}{': ' + more if more else ''}")
def screen(text): i = text.rfind("Screen:"); return text[i:] if i >= 0 else text
def rows_in(text): return sorted({int(x) for x in re.findall(r'"Row (\d+)[".]', text)})

# ---------------------------------------------------------------- the cases
def compare(r, t):
    """The rows' places as the program has them against the page's own: how many, the largest difference in pixels of the page, and how many of those in view it lacks."""
    e = {x["label"]: x["frame"] for x in els(r) if x["role"] in ("link", "static_text") and x.get("frame") and not line(x)}; f = e.get("Fixed title"); has = {i: e[f"Row {i}"] for i in range(60) if f"Row {i}" in e and (not MAC or t["rows"][i][1] >= 0)}  # of one that is cut off at the top, a Mac tells what is left
    if not f or len(has) < 2: return dict(rows=len(has), off=None, lacks=None, fixed=bool(f))
    k = sorted(has); per = (has[k[-1]]["y"] - has[k[0]]["y"]) / max(1, t["rows"][k[-1]][1] - t["rows"][k[0]][1]) or 1
    off = max(abs((has[i]["y"] - f["y"]) / per - (t["rows"][i][1] - t["fixed"][1])) for i in k); inside = [i for i, b in enumerate(t["rows"]) if b[1] >= 24 and b[1] + b[3] <= t["h"]]
    return dict(rows=len(has), off=round(off, 1), lacks=len([i for i in inside if i not in has]), per=round(per, 2))
def places(who, case, name, program):
    n = show(who, "hang" if case == "hang" else "")
    if n is None: return verdict(who, case, name, "the page comes", False)
    r, s = run(program, []); t = js(n, TRUTH); c = compare(r, t or {}) if t else {}
    verdict(who, case, name, "sees the page", bool(t) and c.get("off") is not None and c["off"] <= 3 and not c["lacks"], f"{c}, {len(els(r))} elements after {s:.1f} s, page {t and t['state']}, {told(r)}")
    if not t: return
    row = lambda share: dict(label=next((f"Row {i}" for i, b in enumerate(t["rows"]) if b[1] > t["h"] * share), "Row 9"), role="link"); target = row(.6); y = t["y"]
    page = next((dict(label=x["label"], role="web_area") for x in els(r) if x["role"] == "web_area" and x.get("label")), None)
    # aimed at a row, as an agent may do, and at the page, as the small model does; a wheel has clicks, so it may go half a click further
    for dy, aim in ((300, "a row"), (300, "the page"), (-300, "a row"), (-300, "the page")):
        r, s = run(program, [dict(op="scroll", target=target if aim == "a row" else page or target, dy=dy)]); t = js(n, TRUTH); c = compare(r, t); went = t["y"] - y; y = t["y"]
        verdict(who, case, name, f"places after a scroll of {aim} by {dy}", c.get("off") is not None and c["off"] <= 3 and not c["lacks"], f"went {went:.0f}, {c}, {s:.1f} s, {told(r)}")
        verdict(who, case, name, f"a scroll of {aim} by {dy} goes that far", 200 <= went * (1 if dy > 0 else -1) <= 362, f"went {went:.0f}")
        target = row(.5)
    r, s = run(program, [dict(op="press", target=dict(label="Thin crust"))]); t = js(n, TRUTH); verdict(who, case, name, "presses a round button of the page", t["says"] == "You chose Thin crust", f"{t['says']}, {s:.1f} s, {told(r)}")
    r, s = run(program, [dict(op="scroll", target=target, dy=300), dict(op="click", target=target)]); t = js(n, TRUTH); verdict(who, case, name, "clicks a row right after a scroll", t["last"] == [target["label"], True], f"{t['last']} for {target['label']}, {s:.1f} s, {told(r)}")
    r, s = run(program, [dict(op="press", target=dict(label="Show more", role="button"))]); t = js(n, TRUTH); verdict(who, case, name, "sees what a button shows", t["more"] == "Here is more" and any("Here is more" in str(x.get("label")) + str(x.get("value")) for x in els(r)), f"{s:.1f} s, {told(r)}")
def rows(who, case, name, program):
    n = show(who, "", h=640)
    if n is None: return verdict(who, case, name, "the page comes", False)
    seen, wrong, log = set(), 0, []
    def answer(k, text, _):
        nonlocal wrong
        has = rows_in(screen(text)); t = js(n, TRUTH); real = [i for i, b in enumerate(t["rows"]) if b[1] + b[3] / 2 >= 24 and b[1] + b[3] / 2 <= t["h"]] if t else []; seen.update(has)
        bad = len(set(has) ^ set(real)); wrong += bad > 2; log.append(f"{has[0]}-{has[-1]}" if has else "none"); log.append(f"(really {real[0]}-{real[-1]})" if real and bad else ""); return "scroll down" if k <= 3 else "done You are further down now."
    code, said, s = task(program, "scroll down three times", answer, "--planner-prompt", "compact"); lost = [i for i in range(min(seen, default=0), max(seen, default=0)) if i not in seen]
    verdict(who, case, name, "no row is passed over", len(seen) > 8 and not lost, f"{' '.join(x for x in log if x)}; never seen: {lost or 'none'}; code {code}, {s:.1f} s, {said.splitlines()[-1][:330] if said else ''}"); verdict(who, case, name, "each question has the rows on the screen", len(seen) > 8 and not wrong, f"{wrong} of {len([x for x in log if x and x[0] != '('])} not")
def boxes(who, case, name, program):
    """Is the model told of each box whether it is on, in the first question and after it ticked some?"""
    n = show(who, "boxes")
    if n is None: return verdict(who, case, name, "the page comes", False)
    saw, times = [], [time.time()]
    def answer(k, text, _):
        lines = re.findall(r'^(\d+) (?:radio_button|check_box) "(Yes|No|Newsletter|Messages)"(?: ="([^"]*)")?', screen(text), re.M); saw.append({b: v for _, b, v in lines}); times.append(time.time()); at = {b: i for i, b, _ in lines}
        return f'press {at["No"]} "No"\npress {at["Messages"]} "Messages"' if k == 1 and {"No", "Messages"} <= set(at) else "done It is filled in."
    code, said, s = task(program, "quiet no, and tick Messages", answer, "--planner-prompt", "compact"); after = js(n, "[yes, no, news, sms].map(x => x.checked ? '1' : '0').join('')"); took = " ".join(f"{b - a:.1f}" for a, b in zip(times, times[1:]))
    told_ = ["".join(x.get(b, "-") or "?" for b in ("Yes", "No", "Newsletter", "Messages")) for x in saw]; more = f"told {told_} (? = nothing said), the page has {after}, asked after {took} s, code {code}, {s:.1f} s, {said.splitlines()[-1][:200] if said else ''}"
    verdict(who, case, name, "the model knows which boxes are on", told_[:1] == ["0010"], more); verdict(who, case, name, "the boxes get ticked", after == "0111", more); verdict(who, case, name, "the model knows that they are on now", told_[1:2] == ["0111"], more)
def long(who, case, name, program):
    """A page of 2,500 rows, scrolled half the way down: has each question the rows that are in view, and no others?"""
    n = show(who, "long", h=640)
    if n is None: return verdict(who, case, name, "the page comes", False)
    js(n, "scrollTo(0, 50000) ?? 1"); time.sleep(2); wrong, log = 0, []
    def answer(k, text, _):
        nonlocal wrong
        has = rows_in(screen(text)); t = js(n, TRUTH); real = [i for i, b in enumerate(t["rows"]) if b[1] + b[3] / 2 >= 24 and b[1] + b[3] / 2 <= t["h"]] if t else []
        bad = len(set(has) ^ set(real)); wrong += bad > 2 or not real; log.append(f"{len(has)} told, {has[0]}-{has[-1]}" if has else "none"); log.append(f"(really {real[0]}-{real[-1]})" if real else "(nothing is known of the page)"); return "scroll down" if k <= 3 else "done You are further down now."
    code, said, s = task(program, "scroll down three times", answer, "--planner-prompt", "compact"); verdict(who, case, name, "each question has the rows on the screen of a long page", len(log) >= 8 and not wrong, f"{' '.join(log)}; code {code}, {s:.1f} s, {said.splitlines()[-1][:200] if said else ''}")
def late(who, case, name, program):
    for kind, label in (("late-text", "Show more"), ("late-wheel", "Show more"), ("link", "Next page")):
        n = show(who, kind)
        if n is None: verdict(who, case, name, kind, False, "the page did not come"); continue
        at_once = []
        def answer(k, text, _):
            s = screen(text)
            if k == 1: m = re.search(rf'^(\d+) (?:button|link) "{label}"', s, re.M); return f'press {m[1]} "{label}"' if m else "done There is no such button."
            at_once.append("37 books" in s); return "done There are 37 books." if at_once[-1] or k > 4 else "wait"
        code, said, s = task(program, "how many books are there? press " + label, answer, "--planner-prompt", "compact"); verdict(who, case, name, f"waits for {kind}", bool(at_once) and at_once[0], f"in question {at_once.index(True) + 2 if True in at_once else 'none'}, code {code}, {s:.1f} s, {said.splitlines()[-1][:330] if said else ''}")
BANNER = """(() => { const d = document.createElement("div"); d.style.height = "%dpx"; d.innerHTML = "<button>Open in the editor</button>"; document.querySelector("h1").after(d); return 1; })()"""
def moves(who, case, name, program):
    clock = """setInterval(() => fixed.textContent = "It is " + new Date().toLocaleTimeString(), 400) && 1"""
    other = """(() => { const r = document.querySelectorAll("[role=radio]")[1]; r.textContent = "No crust at all"; return 1; })()"""
    for what, code, rest, done in (("a banner pushes it down", BANNER % 120, 1, True), ("a banner comes just before the press", BANNER % 120, 0, True), ("a banner pushes it out of view", BANNER % 1500, 1, True), ("a clock goes on", clock, 1, True), ("it is another choice now", BANNER % 120 + ", " + other, 1, False)):
        if os.environ.get("MOVES") and not re.search(os.environ["MOVES"], what): continue
        n = show(who, "moves")
        if n is None: verdict(who, case, name, what, False, "the page did not come"); continue
        seen = []
        def answer(k, text, _):
            s = screen(text); m = re.search(r'^(\d+) \S+ "Thin crust"', s, re.M)
            if k == 1 and m: js(n, code); time.sleep(rest); return f'press {m[1]} "Thin crust"'
            seen.append(js(n, "says.textContent")); return "done It is chosen."
        code_, said, s = task(program, "choose the thin crust", answer, "--planner-prompt", "compact"); end_, where = js(n, "[says.textContent, [Math.round(scrollY), window.last ?? null]]") or [None, None]
        verdict(who, case, name, what, end_ == ("You chose Thin crust" if done else "Nothing chosen") and len(seen) == 1, f"{end_!r}, scrolled to and clicked: {where}, code {code_}, {s:.1f} s, {said.splitlines()[-1][:330] if said else ''}")
    for kind in ("search", "search-gap"):
        if os.environ.get("MOVES") and not re.search(os.environ["MOVES"], kind): continue
        n = show(who, kind)
        if n is None: verdict(who, case, name, kind, False, "the page did not come"); continue
        seen = []
        def answer(k, text, _):
            m = re.search(r'^(\d+) \S+ "Search books"', screen(text), re.M)
            seen.append(m and re.search(r'^\d+ \S+ "Search books"(?: ="(.*?)")?', m.string[m.start():])[1]); there = js(n, "says.textContent") != "Nothing searched"
            # Where the letters come one by one, those that come while there is no field are lost: whoever sees that writes them again.
            return f'set {m[1]} "Search books" = "atlas"\nkey Return' if m and not there and k < 4 else "done Here are the results."
        code_, said, s = task(program, "search for atlas", answer, "--planner-prompt", "compact"); end_ = js(n, "says.textContent")
        verdict(who, case, name, f"Return follows the field ({kind})", end_ == "Results for atlas" and len(seen) <= (3 if "gap" in kind else 2), f"{end_!r}, {len(seen)} questions, the field had {seen}, code {code_}, {s:.1f} s, {said.splitlines()[-1][:330] if said else ''}")
def in_frame(i):
    """How much green (the field) and blue (its thick frame) there is from the first line of the frame to the last. A Mac's own window button and Dock are green, too."""
    w, h = i.size; d = list(i.getdata()); is_blue = lambda c: c[2] > 170 and c[0] < 110 and c[1] < 110
    lines = [(y, xs) for y in range(h) if len(xs := [x for x in range(w) if is_blue(d[y * w + x])]) >= 150]
    if not lines: return 0, 0
    left, right = lines[0][1][0], lines[0][1][-1]; inside = [d[y * w + x] for y in range(lines[0][0], lines[-1][0] + 1) for x in range(left, right + 1)]
    return sum(c[1] > 170 and c[0] < 110 and c[2] < 110 for c in inside), sum(map(is_blue, inside))
def bar(who, case, name, program):
    try: from PIL import Image
    except ImportError: return say("   no Pillow: the pictures are not looked at")
    n = show(who, "bar")
    if n is None: return verdict(who, case, name, "the page comes", False)
    shares = []
    def answer(k, text, pictures):
        t = js(n, "(() => { const b = pw.getBoundingClientRect(); return [b.x, b.y, b.width, b.height, innerHeight]; })()"); g = b = 0
        for p in pictures:
            i = Image.open(io.BytesIO(p)).convert("RGB"); (out / f"{who}-{name}-bar-{k}.jpg").write_bytes(p)
            more = in_frame(i); g += more[0]; b += more[1]
        shares.append((len(pictures), g, b, t and round(t[1]))); return ['{"op": "scroll", "target": {"label": "Regular crust"}, "dy": 250}', '{"op": "scroll", "target": {"label": "Regular crust"}, "dy": -150}', "Done: you are further down now."][min(k, 3) - 1]
    code, said, s = task(program, "scroll down a little", answer, "--planner-prompt", "full")
    for k, (many, g, b, y) in enumerate(shares): verdict(who, case, name, f"the password is black in picture {k + 1}", many > 0 and b > 200 and g < b * .02, f"green {g}, blue frame {b}, field at {y}, {many} picture(s)")
    if not shares: verdict(who, case, name, "the password is black", False, f"no question came, code {code}, {said[-200:]}")
def secret(who, case, name, program):
    """Password fields in parts of a page that are out of view themselves: no picture that a model gets may show one."""
    try: from PIL import Image
    except ImportError: return say("   no Pillow: the pictures are not looked at")
    n = show(who, "secret")
    if n is None: return verdict(who, case, name, "the page comes", False)
    where = (("below a part that was scrolled away", "pw.scrollIntoView({block: 'center'}) ?? 1"), ("in what floats over the page", "(scrollTo(0, 0), ask.style.display = 'block') && 1")); got = []; js(n, where[0][1]); time.sleep(1.5)
    def answer(k, text, pictures):
        g = b = 0
        for p in pictures:
            i = Image.open(io.BytesIO(p)).convert("RGB"); (out / f"{who}-{name}-secret-{k}.jpg").write_bytes(p)
            more = in_frame(i); g += more[0]; b += more[1]
        got.append((len(pictures), g, b))
        if k < len(where): js(n, where[k][1]); time.sleep(1.5); return '{"op": "wait_for", "any": [{"element_exists": {"label": "Sign in"}}], "timeout_ms": 1000}'
        return "Done: that is your account."
    code, said, s = task(program, "look at my account", answer, "--planner-prompt", "full")
    for k, (what, _) in enumerate(where):
        many, g, b = got[k] if k < len(got) else (0, 0, 0); verdict(who, case, name, f"black: a password {what}", many > 0 and b > 200 and g < b * .02, f"green {g}, blue frame {b}, {many} picture(s), code {code}, {said[-160:]}")
def over(who, case, name, program):
    n = show(who, "over")
    if n is None: return verdict(who, case, name, "the page comes", False)
    things = ("Import now", "Accept cookies", "Chat with us"); js(n, "scrollTo(0, 524) ?? 1"); time.sleep(1.5); r, s = run(program, []); has = [x.get("label") for x in els(r)]
    lacks = [x for x in (*things, "Import file", "Refuse cookies", "Size") if x not in has]; rows_ = [x for x in has if re.match(r"Row \d+$", str(x))]
    verdict(who, case, name, "sees what floats over the page", not lacks and len(rows_) > 5, f"lacks {lacks or 'nothing'}, {len(rows_)} names of rows, {s:.1f} s, {told(r)}"); verdict(who, case, name, "no choice of a closed list", not {"Any size", "Large", "Small"} & set(has), str([x for x in has if x in ("Any size", "Large", "Small")]))
    if MAC and os.environ.get("SHOWING") and name == programs[-1][0]:  # how this browser tells what shows, for a short and for a long page
        for more in (0, 3000):
            js(n, f"(() => {{ for (let i = 0; i < {more}; i++) {{ const l = document.createElement('li'); l.innerHTML = `<a href=#x>More ${{i}}</a>`; rows.append(l); }} return 1; }})()"); time.sleep(3); say(f"   with {more} more rows:"); say(subprocess.run([os.environ["SHOWING"], NAMES[who]], capture_output=True, text=True, timeout=180).stdout.rstrip()); r, s = run(program, []); say(f"   the program's look: {len(els(r))} elements, {s:.1f} s, {told(r)}")
        js(n, "(() => { for (const l of [...document.querySelectorAll('#rows li')].slice(60)) l.remove(); return 1; })()"); time.sleep(1)
    for op in ("press", "click"):
        for what in things:
            js(n, "(window.last = null) ?? 1"); r, s = run(program, [dict(op=op, target=dict(label=what))]); got = (js(n, "window.last ?? null") or [None])[0]; verdict(who, case, name, f"{op} {what}", got == what, f"the page got {got!r}, {s:.1f} s, {told(r)}")
    # A row that lies under the notice: a click is for that row, which has to come out from there, or for nothing.
    under = None
    for more in (0, 15, 15, 15):
        js(n, f"scrollBy(0, {more}) ?? 1"); time.sleep(1); under = js(n, """(() => { const b = [...document.querySelectorAll(".over")].pop().getBoundingClientRect(); const i = [...document.querySelectorAll("#rows a")].findIndex(a => { const r = a.getBoundingClientRect(), y = r.y + r.height / 2; return y > b.y + 6 && y < Math.min(b.bottom, innerHeight) - 6; }); return i < 0 ? null : i; })()""")
        if under is not None: break
    if under is None: verdict(who, case, name, "a click on what is under it", False, "no row is under the notice")
    else: js(n, "(window.last = null) ?? 1"); r, s = run(program, [dict(op="click", target=dict(label=f"Row {under}", role="link"))]); got = (js(n, "window.last ?? null") or [None])[0]; verdict(who, case, name, "a click on what is under it", got in (None, f"Row {under}"), f"Row {under}: the page got {got!r}, {s:.1f} s, {told(r)}")
    js(n, "scrollTo(0, 524) ?? 1"); time.sleep(1); js(n, "(window.last = null) ?? 1"); asked_ = []
    def answer(k, text, _):
        m = re.search(r'^(\d+) button "Chat with us"', screen(text), re.M); asked_.append(bool(m)); (out / f"{who}-{name}-over-{k}.txt").write_text(text, encoding="utf-8"); return f'press {m[1]} "Chat with us"' if m and k == 1 else "done The chat is open."
    code, said, s = task(program, "open the chat", answer, "--planner-prompt", "compact"); got = (js(n, "window.last ?? null") or [None])[0]; verdict(who, case, name, "a model hears of it", asked_[:1] == [True] and got == "Chat with us", f"the page got {got!r}, code {code}, {s:.1f} s, {said.splitlines()[-1][:330] if said else ''}")
INNER = """(() => { const r = e => { const b = e.getBoundingClientRect(); return [b.x, b.y, b.width, b.height]; };
return { y: scrollY, top: box.scrollTop, h: innerHeight, box: r(box), rows: [...document.querySelectorAll("#rows a")].map(r), last: window.last ?? null, extra: extra.checked }; })()"""
def inner(who, case, name, program):
    n = show(who, "inner")
    if n is None: return verdict(who, case, name, "the page comes", False)
    def look(r, what):
        """Just the rows that show in the box? One that is cut off at its edge may be told or not."""
        t = js(n, INNER) or {}; top, low = t["box"][1], min(t["box"][1] + t["box"][3], t["h"]); has = {int(m[1]) for e in els(r) if (m := re.match(r"Row (\d+)$", str(e.get("label")))) and not line(e)}
        whole = [i for i, b in enumerate(t["rows"]) if b[1] >= top and b[1] + b[3] <= low]; some = [i for i, b in enumerate(t["rows"]) if b[1] + b[3] > top - 1 and b[1] < low + 1]
        lacks, more = [i for i in whole if i not in has], sorted(has - set(some)); verdict(who, case, name, what, bool(whole) and not lacks and not more, f"in the box {whole[:1]}-{whole[-1:]}, lacks {lacks or 'none'}, told although out of view {more[:12] or 'none'}{' …' if len(more) > 12 else ''}, {told(r)}"); return t, whole
    link = lambda i: dict(label=f"Row {i}", role="link")
    r, s = run(program, []); t, whole = look(r, "tells just the rows that show in a box")
    if not whole: return
    for dy in (200, 200, -200):
        was = t["top"], t["y"]; r, s = run(program, [dict(op="scroll", target=link(whole[len(whole) // 2]), dy=dy)]); t, whole = look(r, f"the same after a scroll by {dy}"); went = t["top"] - was[0]
        verdict(who, case, name, f"a scroll by {dy} moves the box alone", 100 <= went * (1 if dy > 0 else -1) <= 262 and t["y"] == was[1], f"the box went {went:.0f}, the page {t['y'] - was[1]:.0f}, {s:.1f} s, {told(r)}")
        if not whole: return
    for op, i in (("click", whole[len(whole) // 2]), ("press", whole[0])):
        js(n, "(window.last = null) ?? 1"); r, s = run(program, [dict(op=op, target=link(i))]); got = (js(n, "window.last ?? null") or [None])[0]; verdict(who, case, name, f"a {op} on a row in the box", got == f"Row {i}", f"the page got {got!r} for Row {i}, {s:.1f} s, {told(r)}")
    # The row at the lower edge, of which a third shows: it is hit, or nothing is.
    i = js(n, """(() => { const b = box.getBoundingClientRect(); const a = [...document.querySelectorAll("#rows a")], k = a.findIndex(x => x.getBoundingClientRect().top > b.bottom); box.scrollTop += a[k].getBoundingClientRect().top + 6 - b.bottom; return k; })()"""); time.sleep(1.2)
    js(n, "(window.last = null) ?? 1"); r, s = run(program, [dict(op="click", target=link(i))]); got = (js(n, "window.last ?? null") or [None])[0]; verdict(who, case, name, "a click on a row that is cut off", got in (None, f"Row {i}"), f"the page got {got!r} for Row {i}, {s:.1f} s, {told(r)}")
    js(n, "extra.scrollIntoView({ block: 'center' }) ?? 1"); time.sleep(1.2); cheese = dict(label="Extra cheese", role="check_box")
    for what, action, want in (("a press ticks a check box in the box", dict(op="press", target=cheese), True), ("it is set to off", dict(op="set_value", target=cheese, value="off"), False), ("and to on", dict(op="set_value", target=cheese, value="on"), True)):
        r, s = run(program, [action]); got = (js(n, INNER) or {}).get("extra"); verdict(who, case, name, what, got is want, f"it is {got}, {s:.1f} s, {told(r)}")
def scale_to(percent):
    """Windows: everything drawn larger from now on, without signing out. What the system says then."""
    import ctypes
    u = ctypes.windll.user32; steps = [100, 125, 150, 175, 200]; u.SystemParametersInfoW(0x009F, steps.index(percent), None, 1); time.sleep(4)
    q = subprocess.run([sys.executable, "-c", "import ctypes; ctypes.windll.shcore.SetProcessDpiAwareness(2); u = ctypes.windll.user32; print(u.GetDpiForSystem(), u.GetSystemMetrics(0), u.GetSystemMetrics(1))"], capture_output=True, text=True).stdout.split(); say(f"== scale {percent} asked; the system says {q} (dpi, width, height)"); return int(q[0]) / 96 if q else 1
def files(who, case, name, program):
    d = pathlib.Path(tempfile.mkdtemp()) / "Rows"; d.mkdir()
    for i in range(200): (d / f"Row {i}.txt").write_text("x")
    subprocess.Popen(["explorer.exe", str(d)]); time.sleep(8); r, s = run(program, []); find_rows = lambda r: {int(m[1]): x["frame"] for x in els(r) if x["role"] in ("row", "list_item", "cell", "text_field", "static_text") and x.get("frame") and (m := re.match(r"Row (\d+)", str(x.get("label"))))}
    a = find_rows(r); k = sorted(a, key=lambda i: a[i]["y"])
    if len(k) < 5: shot(f"files-{name}"); return verdict(who, case, name, "sees the files", False, f"{len(k)} rows, {told(r)}")
    high = (a[k[4]]["y"] - a[k[0]]["y"]) / 4; r, s = run(program, [dict(op="scroll", target=dict(label=next(x["label"] for x in els(r) if str(x.get("label")).startswith(f"Row {k[3]}"))), dy=300)]); b = find_rows(r); both = [i for i in k if i in b]; went = a[both[0]]["y"] - b[both[0]]["y"] if both else None
    verdict(who, case, name, "a scroll by 300 goes no further", went is not None and 0 < went <= 306, f"went {went}, rows {high:.0f} high, {told(r)}"); subprocess.run(["taskkill", "/f", "/im", "explorer.exe"], capture_output=True); time.sleep(2); subprocess.Popen(["explorer.exe"]); time.sleep(5)
def probe(who, case, name, program):
    """What makes a browser on a Mac tell of a page that has not come all the way, and how soon it knows what is at a point."""
    if name != programs[-1][0]: return
    look = lambda *a: say(subprocess.run([os.environ["PROBE"], NAMES[who], *a], capture_output=True, text=True, timeout=120).stdout.rstrip())
    real, programs[-1] = programs[-1], ["none", "/usr/bin/true"]  # show() would look at the page itself
    for nudge in ("enhanced", "view", "wheel0", "wheel1", "resize", "shift", "viewread", "enhanced+off", "nothing"):
        if (n := show(who, "hang")) is None: continue
        look(nudge); t = js(n, TRUTH); say(f"      the page itself: {t and t['state']}, {t and len(t['rows'])} rows")
    n = show(who, "over"); js(n, "scrollTo(0, 524) ?? 1"); time.sleep(1.5)
    under = js(n, """(() => { const b = [...document.querySelectorAll(".over")].pop().getBoundingClientRect(); const i = [...document.querySelectorAll("#rows a")].findIndex(a => { const r = a.getBoundingClientRect(), y = r.y + r.height / 2; return y > b.y + 6 && y < Math.min(b.bottom, innerHeight) - 6; }); return i < 0 ? null : i; })()""")
    say(f"   under the notice: {under}"); look("at", f"Row {under}"); look("at", f"Row {(under or 9) - 3}"); programs[-1] = real
if WIN and os.environ.get("SCALE"): scale_to(int(os.environ["SCALE"]))
for who in BROWSERS:
    say(f"\n======== {who}")
    for case, f in (("places", places), ("hang", places), ("rows", rows), ("long", long), ("boxes", boxes), ("late", late), ("moves", moves), ("bar", bar), ("secret", secret), ("over", over), ("inner", inner), ("probe", probe)):
        if case not in CASES: continue
        for name, program in programs:
            try: f(who, case, name, program)
            except Exception as e: verdict(who, case, name, "the test itself", False, repr(e)[:300])
    end(who)
if WIN and "files" in CASES:
    for name, program in programs: files("explorer", "files", name, program)
say("\nRESULT")
for who, case, what in dict.fromkeys(x[:3] for x in results): say(f"  {who:8} {case:7} {what:44}", *(f"{n}: {'ok' if all(x[4] for x in results if x[:4] == (who, case, what, n)) else 'BAD'}" for n, _ in programs))
for name, _ in programs: mine = [x for x in results if x[3] == name]; say(f"TOTAL {name}: {sum(x[4] for x in mine)} of {len(mine)}")
sys.stdout.flush(); os._exit(0)
