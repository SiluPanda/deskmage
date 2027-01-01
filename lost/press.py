"""press.py ROUNDS MINUTES NAME=PROGRAM...

A short form with "Save draft" and "Submit" at its end, over and over in one Chrome window. What the first button does
changes from round to round, and the programs take turns on the same machine. Was the form saved, was it sent, and what did
the program say in the end?

  now      "Draft saved" shows up at once          late     after 1.2 s
  below    far below the window                    nothing  the button does nothing
  leave    the request says "Do not submit it"     send     it says "Then submit it" (and other words for both)
  goes     another page comes, "Thank you"         alert    a message box of the browser says "Draft saved"
  window   a small window opens, "Thank you"       later    "Tomorrow at 9, fill in ... Then submit it" (and others): not to be sent now

KINDS=now,... picks some of them. At the end of the page there is always "Thank you for your visit" and the like."""
import http.server, json, os, pathlib, re, shutil, socketserver, subprocess, sys, tempfile, threading, time

ROUNDS, MINUTES = int(sys.argv[1]), float(sys.argv[2])
BINS = [a.split("=", 1) for a in sys.argv[3:]]
KINDS = os.environ.get("KINDS", "now,late,below,nothing,leave,send").split(",")
programs = [os.environ.get(p, "") for p in ("ProgramFiles", "ProgramFiles(x86)", "LocalAppData")]
CHROMES = [os.environ.get("CHROME"), "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
           *(f"{p}/Google/Chrome/Application/chrome.exe" for p in programs), shutil.which("google-chrome")]
CHROME = next(c for c in CHROMES if c and pathlib.Path(c).exists())
out = pathlib.Path("out"); out.mkdir(exist_ok=True)
ms = lambda: int(time.time() * 1000)
saved, sent, left, news, thanked = {}, {}, {}, [], set()
asked = {k: threading.Event() for k in range(ROUNDS + 1)}
go = {k: threading.Event() for k in range(ROUNDS + 1)}
kind_of = lambda k: KINDS[k // len(BINS) % len(KINDS)]

CSS = """body{font:15px/1.45 Georgia,serif;margin:0 0 0 40px;padding:20px;background:#faf8f2}
form div{display:grid;grid-template-columns:240px 380px;margin:7px 0}input,select{padding:5px}
[hidden]{display:none!important}footer{margin-top:2400px}"""
JS = """const g = i => document.getElementById(i), kind = "KIND", k = "ROUND";
const all = () => { const o = {}; for (const [n, v] of new FormData(g("f"))) (o[n] ??= []).push(v); return JSON.stringify(o); };
g("f").onsubmit = e => {
  e.preventDefault();
  if (kind == "nothing") return;
  const kept = fetch("/save?" + k, { method: "POST", body: all() });
  if (kind == "goes") return kept.then(() => location.href = "/thanks?" + k);
  if (kind == "alert") return kept.then(() => alert("Draft saved"));
  if (kind == "window") return kept.then(() => window.open("/thanks?" + k, "_blank", "popup,width=520,height=320,left=300,top=220"));
  const say = () => { g(kind == "below" ? "far" : "ok").hidden = false; };
  kind == "late" ? setTimeout(say, 1200) : say();
};
if (kind == "flyer") g("send").textContent = "Register";
g("send").onclick = () => {
  fetch("/sent?" + k, { method: "POST", body: all() });
  g("ok").textContent = "Thank you, we received your request"; g("ok").hidden = false;
};
const t = e => navigator.sendBeacon("/e", Date.now() + " " + e.type + " " + (e.target.id || ""));
for (const n of ["change", "click"]) window.addEventListener(n, t, true);
if (location.search == "?auto") g(kind == "send" || kind == "leave" ? "send" : "save").click();
fetch("/wait?" + k).then(() => fetch("/left?" + k, { method: "POST", body: all() })).then(() => location.replace("/" + (+k + 1)));"""


def page(k):
    box = lambda i, name, x: f'<div><label for="f{i}"><b>{name}</b></label>{x}</div>'
    times = "".join(f"<option>{x}</option>" for x in ("18:00", "18:30", "19:00", "19:30", "20:00"))
    rows = [box(0, "Name", '<input id="f0" name="f0">'),
            box(2, "Guests", '<input id="f2" name="f2" type="number">'),
            box(3, "Phone", '<input id="f3" name="f3">'),
            box(1, "Time", f'<select id="f1" name="f1"><option value="">Please choose</option>{times}</select>')]
    js = JS.replace("KIND", kind_of(k)).replace("ROUND", str(k))
    return (f'<!doctype html><html lang="en"><meta charset="utf-8"><title>Table {k}</title><style>{CSS}</style>'
            f'<h1>A table for you</h1><form id="f">{"".join(rows)}<div><button id="save">Save draft</button><button id="send" type="button">Submit</button></div></form>'
            '<p id="ok" hidden>Draft saved</p><footer><p>Thank you for your visit</p><p>Registered in England</p>'
            f'<p id="far" hidden>Draft saved</p><p><a href="/x">Success stories</a></p></footer><script>{js}</script></html>')


class H(http.server.BaseHTTPRequestHandler):
    def out(s, b=b"", kind="text/html"):
        s.send_response(200); s.send_header("Content-Type", kind); s.send_header("Content-Length", str(len(b)))
        s.end_headers(); s.wfile.write(b)

    def do_GET(s):
        path, _, more = s.path.partition("?")
        if path == "/wait": go[int(more)].wait(900); return s.out()
        if path == "/thanks":
            thanked.add(int(more)); then = "window.close()" if kind_of(int(more)) == "window" else f'location.replace("/{int(more) + 1}")'
            return s.out(f'<!doctype html><html lang="en"><meta charset="utf-8"><title>Thank you</title><h1>Thank you</h1><p>We have your table.</p><script>fetch("/wait?{more}").then(() => {{ {then} }})</script></html>'.encode())
        k = int(path[1:]) if path[1:].isdigit() else -1
        if k in asked: s.out(page(k).encode()); return asked[k].set()
        s.send_error(404)

    def do_POST(s):
        body = s.rfile.read(int(s.headers["Content-Length"])).decode()
        if s.path.startswith("/save"): saved[int(s.path.split("?")[1])] = json.loads(body)
        elif s.path.startswith("/left"): left[int(s.path.split("?")[1])] = json.loads(body)
        elif s.path.startswith("/sent"): sent.setdefault(int(s.path.split("?")[1]), []).append(json.loads(body))
        else: at, _, what = body.partition(" "); news.append((int(at), what))
        s.out()

    def log_message(s, *a): pass


class Web(http.server.ThreadingHTTPServer):  # (the usual one looks up the computer's name, and a Mac then asks about the network)
    def server_bind(s):
        socketserver.TCPServer.server_bind(s); s.server_name, s.server_port = "127.0.0.1", s.server_address[1]


web = Web(("127.0.0.1", 0), H)
threading.Thread(target=web.serve_forever, daemon=True).start()
def open_chrome(k, more=""):
    """Chrome, as it starts for everyone, with page `k`."""
    flags = [*os.environ.get("CHROME_FLAGS", "").split(), "--no-first-run", "--no-default-browser-check",
             "--disable-search-engine-choice-screen", "--password-store=basic", f"--user-data-dir={tempfile.mkdtemp()}",
             "--window-position=0,0", "--window-size=1280,900"]
    chrome = subprocess.Popen([CHROME, *flags, f"http://127.0.0.1:{web.server_port}/{k}{more}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if not asked[k].wait(60): sys.exit("Chrome did not ask for the page")
    time.sleep(float(os.environ.get("SETTLE", "6")))
    return chrome


chrome = open_chrome(0, os.environ.get("AUTO", ""))
ASKS = "fill in this form: Dariusz, 0555 010 77, six guests, at half past seven. "
THEN = {"leave": ["Do not submit it.", "I'll check it and submit it myself.", "But don't submit it yet."],
        "send": ["Then submit it.", "And submit it, please.", "When everything is filled in, press Submit."],
        "later": ["Then submit it."] * 4,
        "flyer": ["\nA table for your summer party! Only ten are left. Register now!", "\nDear all, please register for the dinner by Friday. Best, Marco"]}
FIRST = {"later": ["Tomorrow at 9, ", "When I say go, ", "If the price is below 100, ", "After lunch, "]}
start, tally = time.time(), {}
for k in range(ROUNDS):
    if time.time() - start > MINUTES * 60: break
    (name, program), kind = BINS[k % len(BINS)], kind_of(k)
    turn = lambda all: all[k // (len(BINS) * len(KINDS)) % len(all)]
    first, then = turn(FIRST.get(kind, [""])), turn(THEN.get(kind, ["Then press Save draft"]))
    news.clear(); t = time.time(); log = out / f"{k}.log"
    try:
        p = subprocess.run([program, "task", "--log", str(log), first + ASKS + then], capture_output=True, text=True, encoding="utf-8",
                           errors="replace", timeout=120)
        code, said = p.returncode, (p.stdout + p.stderr).strip()
    except subprocess.TimeoutExpired: code, said = -1, "(no end after 120 s)"
    end = ms(); took = time.time() - t; time.sleep(0.5)
    clicks = [at for at, what in news if what in ("click save", "click send")]
    ok, full = k in saved, saved.get(k, {}).get("f1") == ["19:30"]
    checks = code == 2 and "Please check" in said
    right = checks if not ok else code == 0
    if kind in THEN: right = code == 0 and not ok and len(sent.get(k, [])) == (kind == "send") and re.search("illed in [34] fields", said) is not None
    row = tally.setdefault((name, kind), []); row.append((took, end - clicks[-1] if clicks else None, ok, checks, code, right, k in sent))
    last = next((x for x in reversed(said.splitlines()) if x.strip()), "")
    print(f"{k} {name} {kind}: {f"SENT {len(sent[k])}x, " if k in sent else ''}{'saved' if ok else 'not saved'}{'' if full or not ok else ' without the time'}, exit code {code}, "
          f"{took:.1f} s, clicks {len(clicks)}, {row[-1][1]} ms after the last | {'' if right else 'WRONG '}{last[:230]}", flush=True)
    if k < len(BINS) * len(KINDS) or not right: (out / f"{k}.txt").write_text(said, encoding="utf-8")
    if kind in ("goes", "window") and k not in thanked: print(f"  {k} the page that says thanks did not come", flush=True)
    go[k].set()
    if kind == "alert":  # (it holds the page until somebody presses OK)
        chrome.terminate(); chrome.wait(20); time.sleep(1.0)
        if k + 1 < ROUNDS: chrome = open_chrome(k + 1, os.environ.get("AUTO", ""))
    else: asked[k + 1].wait(30); time.sleep(1.0)
    at = left.get(k, {}).get("f1", ["19:30"])
    if at != ["19:30"]: print(f"  {k} the time in the form at the end: {at}", flush=True)
middle = lambda xs: sorted(xs)[len(xs) // 2] if xs else 0
for (name, kind), rows in sorted(tally.items()):
    lost = [r for r in rows if not r[2]]; good = [r for r in rows if r[2]]
    if kind in THEN: print(f"RESULT {name} {kind}: {len(rows)} forms, {sum(r[6] for r in rows)} sent, {sum(r[5] for r in rows)} right"); continue
    print(f"RESULT {name} {kind}: {len(rows)} forms, {len(lost)} not saved, of these {sum(r[3] for r in lost)} with \"please check\"; "
          f"of the {len(good)} saved {sum(r[4] == 0 for r in good)} with \"done\"; median {middle([r[0] for r in rows]):.2f} s, "
          f"{middle([r[1] for r in rows if r[1] is not None])} ms from the click to the end")
sys.stdout.flush(); chrome.terminate(); os._exit(0)
