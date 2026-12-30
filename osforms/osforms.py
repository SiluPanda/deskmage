"""forms.py [FROM TO]: every made-up text with its form as a web page of its own, in four designs. Deskmage does each from start to finish, and what was saved is compared with the right answers."""
import html, http.server, json, os, pathlib, re, shutil, subprocess, sys, tempfile, threading, time
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent)); from own import OWN; from dates import MORE
from blind import BLIND
ALL = BLIND if os.environ.get("SET") == "blind" else OWN + MORE; BIN = os.environ["BIN"]; saved = {}; asked = threading.Event()
MAC, WIN = sys.platform == "darwin", os.name == "nt"; out = pathlib.Path("out"); out.mkdir(exist_ok=True); LIMIT = int(os.environ.get("LIMIT", "600"))
pf = [os.environ.get(k, "") for k in ("ProgramFiles", "ProgramFiles(x86)")]
CHROME = next(str(x) for x in ("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", *(f"{p}/Google/Chrome/Application/chrome.exe" for p in pf), shutil.which("google-chrome") or "") if x and pathlib.Path(x).exists())
def shot(name):
    if MAC: subprocess.run(["screencapture", "-x", "-t", "jpg", str(out / f"{name}.jpg")], capture_output=True)
    elif WIN: subprocess.run(["powershell", "-NoProfile", "-Command", f"Add-Type -AssemblyName System.Drawing, System.Windows.Forms; $a=[System.Windows.Forms.SystemInformation]::VirtualScreen; $b=New-Object System.Drawing.Bitmap $a.Width,$a.Height; [System.Drawing.Graphics]::FromImage($b).CopyFromScreen($a.Location,[System.Drawing.Point]::Empty,$a.Size); $b.Save('{(out / name).resolve()}.png')"], capture_output=True)
E = lambda s: html.escape(s, quote=True)
CSS = ["body{font:16px/1.5 sans-serif;margin:24px;max-width:900px}form div{margin:9px 0}label b{display:block;font-weight:600}input:not([type=radio]):not([type=checkbox]),select{width:340px;padding:6px}",
 "body{font:15px/1.45 Georgia,serif;margin:0 0 0 180px;padding:20px;background:#faf8f2}form div{display:grid;grid-template-columns:240px 380px;margin:7px 0}input:not([type=radio]):not([type=checkbox]),select{padding:5px}nav{position:absolute;left:0;top:0;width:180px;padding:20px}nav button{display:block;margin:6px 0}",
 "body{font:14px/1.4 Arial,sans-serif;margin:20px}form{display:grid;grid-template-columns:repeat(3,1fr);gap:14px 20px}label b{display:block;font-size:12px;text-transform:uppercase}input:not([type=radio]):not([type=checkbox]),select{width:100%;padding:7px}",
 "body{font:16px/1.5 sans-serif;margin:24px;max-width:640px}form div{margin:12px 0}input:not([type=radio]):not([type=checkbox]),select{width:100%;padding:9px;border:1px solid #888;border-radius:6px}"]
def page(k):
    o, d = ALL[k], k % 4; rows = []
    for i, (label, hint, kind, opts, _) in enumerate(o["fields"]):
        h = f'<small id="h{i}">{E(hint)}</small>' if hint else ""; name = f'<b>{E(label)}</b>'
        t = {"number": "number", "date": "date"}.get(kind, "text"); extra = ' step="any"' if t == "number" else ""
        if kind in ("one", "many") and (kind == "many" or d in (0, 3) and len(opts) < 5):
            box = "checkbox" if kind == "many" else "radio"
            rows.append(f'<fieldset><legend>{E(label)}</legend>{h}' + "".join(f'<label><input type="{box}" name="f{i}" value="{E(x)}"> {E(x)}</label> ' for x in opts) + "</fieldset>")
        elif kind == "one": rows.append(f'<div><label for="f{i}">{name}</label>{h}<select id="f{i}" name="f{i}"><option value="">Please choose</option>' + "".join(f"<option>{E(x)}</option>" for x in opts) + "</select></div>")
        elif d == 3 and t == "text": rows.append(f'<div>{h}<input name="f{i}" placeholder="{E(label)}" aria-label="{E(label)}"></div>')
        else: rows.append(f'<div><label for="f{i}">{name}</label>{h}<input id="f{i}" name="f{i}" type="{t}"{extra}></div>')
    lines = "".join(f"<p>{E(l)}</p>" for l in o["text"].split("\n") if l.strip())
    return f'''<!doctype html><html lang="en"><meta charset="utf-8"><title>Desk {k}</title><style>{CSS[d]}[hidden]{{display:none!important}}</style><nav role="tablist"><button role="tab" id="a" aria-selected="true">Text</button> <button role="tab" id="b" aria-selected="false">Form</button></nav><section id="s">{lines}</section><form id="f" hidden>{"".join(rows)}<div><button>Save draft</button> <button type="button">Submit</button></div></form><p id="ok" hidden>Draft saved</p>
<script>const g=i=>document.getElementById(i),show=n=>{{g("s").hidden=n;g("f").hidden=!n;g("a").setAttribute("aria-selected",!n);g("b").setAttribute("aria-selected",!!n)}};g("a").onclick=()=>show(0);g("b").onclick=()=>show(1);g("f").onsubmit=e=>{{e.preventDefault();g("ok").hidden=false;const o={{}};for(const [k,v] of new FormData(g("f")))(o[k]??=[]).push(v);fetch("/save",{{method:"POST",body:JSON.stringify(o)}})}}</script></html>'''
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(s):
        m = re.fullmatch(r"/(\d+)", s.path); asked.set() if m else None; b = page(int(m[1])).encode() if m else b""; s.send_response(200 if m else 404); s.send_header("Content-Type", "text/html"); s.send_header("Content-Length", str(len(b))); s.end_headers(); s.wfile.write(b)
    def do_POST(s): saved["now"] = json.loads(s.rfile.read(int(s.headers["Content-Length"]))); s.send_response(204); s.end_headers()
    def log_message(s, *a): pass
web = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); threading.Thread(target=web.serve_forever, daemon=True).start(); port = web.server_port
def same(want, got, kind):
    if want == "-": return got == []
    if isinstance(want, tuple) and "-" in want and got == []: return True
    if isinstance(want, tuple): return len(got) == 1 and any(w.lower() in got[0].lower() for w in want)
    if kind == "many": return sorted(got) == sorted(want.split(", "))
    if kind == "number": return len(got) == 1 and abs(float(got[0]) - float(want)) < 1e-6
    return len(got) == 1 and got[0].strip().lower() == str(want).lower()
lo, hi = (int(x) for x in sys.argv[1:3]) if len(sys.argv) > 2 else (0, len(ALL)); right = total = whole = wrong = 0; times = []
for k in range(lo, min(hi, len(ALL))):
    saved.pop("now", None); asked.clear(); prof = tempfile.mkdtemp()
    c = subprocess.Popen([CHROME, *os.environ.get("CHROME_FLAGS", "").split(), "--no-first-run", "--no-default-browser-check", "--disable-search-engine-choice-screen", "--password-store=basic", f"--user-data-dir={prof}", "--window-position=0,0", "--window-size=1280,900", f"http://127.0.0.1:{port}/{k}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    asked.wait(60); time.sleep(6); shot(f"{k}-before"); t = time.time()
    try: r = subprocess.run([BIN, "task", "--log", str(out / f"{k}.log"), "read the text, then fill in the form and press Save draft"], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=LIMIT); end = (r.stdout + r.stderr).strip().split("\n")[-1]
    except subprocess.TimeoutExpired: end = "took too long"
    took = time.time() - t; time.sleep(0.5); shot(f"{k}-after"); got = saved.get("now"); bad = []
    for i, (label, _, kind, _, want) in enumerate(ALL[k]["fields"]):
        g = [v for v in (got or {}).get(f"f{i}", []) if v]; total += 1
        if got is not None and want == "" or got is not None and same(want, g, kind): right += 1
        else: bad.append(f"{label}: {', '.join(g) or '(blank)'} for {want}"); wrong += bool(g)
    whole += not bad; times.append(took)
    print(f"{k} {ALL[k]['name']}: {took:.1f} s", "right" if not bad else f"| {'NOT SAVED | ' if got is None else ''}" + " | ".join(bad), "" if not bad else f"[{end[:110]}]", flush=True)
    if MAC and k == lo:  # Is the switch off again that Deskmage sets for boxes?
        ask = 'tell application "System Events" to get value of attribute "AXEnhancedUserInterface" of process "Google Chrome"'
        try: a = subprocess.run(["osascript", "-e", ask], capture_output=True, text=True, timeout=20); print("  switch after the end:", (a.stdout + a.stderr).strip()[:200], flush=True)
        except subprocess.TimeoutExpired: print("  switch after the end: no answer", flush=True)
    c.terminate(); c.wait(); time.sleep(1)
print(f"FIELDS {right} of {total} right ({wrong} wrong, {total - right - wrong} left blank or not saved), FORMS {whole} of {len(times)} all right, median {sorted(times)[len(times) // 2]:.1f} s")
