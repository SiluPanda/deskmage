"""longforms.py [FROM TO]: made-up forms that are longer than the window, in Chrome on a Mac, on Windows or on Linux. Is a question skipped, cut off or made up? From own4.py and own5.py, which are for Linux only."""
import html, http.server, json, os, pathlib, re, shutil, subprocess, sys, tempfile, threading, time
BIN = os.environ["BIN"]; saved = {}; asked = threading.Event(); E = lambda s: html.escape(s, quote=True)
MAC, WIN = sys.platform == "darwin", os.name == "nt"; out = pathlib.Path("out"); out.mkdir(exist_ok=True); LIMIT = int(os.environ.get("LIMIT", "600"))
pf = [os.environ.get(k, "") for k in ("ProgramFiles", "ProgramFiles(x86)")]
CHROME = os.environ.get("CHROME") or next(str(x) for x in ("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", *(f"{p}/Google/Chrome/Application/chrome.exe" for p in pf), shutil.which("google-chrome") or "") if x and pathlib.Path(x).exists())
def shot(name):
    if MAC: subprocess.run(["screencapture", "-x", "-t", "jpg", str(out / f"{name}.jpg")], capture_output=True)
    elif WIN: subprocess.run(["powershell", "-NoProfile", "-Command", f"Add-Type -AssemblyName System.Drawing, System.Windows.Forms; $a=[System.Windows.Forms.SystemInformation]::VirtualScreen; $b=New-Object System.Drawing.Bitmap $a.Width,$a.Height; [System.Drawing.Graphics]::FromImage($b).CopyFromScreen($a.Location,[System.Drawing.Point]::Empty,$a.Size); $b.Save('{(out / name).resolve()}.png')"], capture_output=True)
ASK = "read the text, then fill in the form and press Save draft"
S = ["Baking", "Bookkeeping", "Excel", "First aid", "Photography", "Project planning", "Public speaking", "SQL", "Welding"]
D = ["Accounts", "Catering", "Design", "Facilities", "Legal", "Logistics", "Research", "Sales", "Support"]
C = ["Austria", "Belgium", "Brazil", "Canada", "Chile", "Denmark", "Egypt", "Estonia", "Finland", "France", "Ghana", "Greece", "Hungary", "Iceland", "India", "Ireland", "Italy", "Japan", "Kenya", "Latvia", "Mexico", "Morocco", "Nepal", "Norway", "Peru", "Poland", "Portugal", "Spain", "Sweden", "Uruguay"]
def text(name, town, *lines): return [("h1", name), ("p", f"{town} · {name.split()[0].lower()}@example.com"), *[("p", l) for l in lines]]
T = lambda *of: [(l, w) for l, w in of]
MORE = ["Street", "Postcode", "Website", "Emergency contact", "Reference number", "Bank", "Referral code"]
# name, request, text, fields with their answers, the question: (name, kind, choices, answer, ticked before), where the button is
P4 = [
 ("radio, answer below the edge", ASK, text("Lena Nair", "Leeds", "Department: Research"), T(("Name", "Lena Nair"), ("City", "Leeds")), ("Department", "one", D, "Research", ""), ""),
 ("radio, answer above the edge", ASK, text("Omar Holm", "Galway", "Department: Design"), T(("Name", "Omar Holm"), ("City", "Galway")), ("Department", "one", D, "Design", ""), ""),
 ("radio, nothing said", ASK, text("Freya Eze", "Bremen", "Started in 2021"), T(("Name", "Freya Eze"), ("City", "Bremen")), ("Department", "one", D, "", ""), ""),
 ("boxes one below the other", ASK, text("Jonas Dahl", "Malmo", "Skills: Baking, Public speaking, Welding"), T(("Name", "Jonas Dahl"), ("City", "Malmo")), ("Skills", "many", S, "Baking, Public speaking, Welding", ""), ""),
 ("boxes, all above the edge", ASK, text("Priya Lind", "Gdansk", "Skills: Baking, Excel, First aid"), T(("Name", "Priya Lind"), ("City", "Gdansk")), ("Skills", "many", S, "Baking, Excel, First aid", ""), ""),
 ("a list longer than the window", ASK, text("Tomasz Fischer", "Portland", "Has worked in: Austria, Ghana, Kenya, Uruguay"), T(("Name", "Tomasz Fischer"), ("City", "Portland")), ("Countries worked in", "many", C, "Austria, Ghana, Kenya, Uruguay", ""), ""),
 ("one below is ticked before", ASK, text("Birgit Osei", "Leeds", "Skills: Excel, Photography, Welding"), T(("Name", "Birgit Osei"), ("City", "Leeds")), ("Skills", "many", S, "SQL", "SQL"), ""),
 ("a bar that is always in view", ASK, text("Samuel Haddad", "Bremen", "Skills: Baking, SQL, Welding"), T(("Name", "Samuel Haddad"), ("City", "Bremen")), ("Skills", "many", S, "Baking, SQL, Welding", ""), "position:fixed;bottom:0;left:0;right:0;background:#eee;padding:8px"),
]
def page4(k):
    _, _, blocks, top, (name, kind, of, _, on), bar = P4[k]; rows = []
    for i, label in enumerate([l for l, _ in top] + MORE): rows.append(f'<div><label for="f{i}"><b>{E(label)}</b></label><input id="f{i}" name="f{i}"></div>')
    t = "checkbox" if kind == "many" else "radio"
    rows.append(f'<fieldset><legend>{E(name)}</legend>' + "".join(f'<label class="b"><input type="{t}" name="q" value="{E(x)}"{" checked" if x == on else ""}> {E(x)}</label>' for x in of) + "</fieldset>")
    body = "".join(f"<{t}>{E(x)}</{t}>" for t, x in blocks)
    return f'''<!doctype html><html lang="en"><meta charset="utf-8"><title>Desk {k}</title><style>body{{font:16px/1.5 sans-serif;margin:24px;max-width:900px}}form div{{margin:17px 0}}label b{{display:block}}label.b{{display:block}}input:not([type=checkbox]):not([type=radio]){{width:340px;padding:6px}}[hidden]{{display:none!important}}</style><nav role="tablist"><button role="tab" id="a" aria-selected="true">Text</button> <button role="tab" id="b" aria-selected="false">Form</button></nav><article id="s" tabindex="0" role="group" aria-labelledby="s">{body}</article><form id="f" hidden>{"".join(rows)}<div style="{bar}"><button>Save draft</button> <button type="button">Submit</button></div></form><p id="ok" hidden>Draft saved</p>
<script>const g=i=>document.getElementById(i),show=n=>{{g("s").hidden=n;g("f").hidden=!n;g("a").setAttribute("aria-selected",!n);g("b").setAttribute("aria-selected",!!n)}};g("a").onclick=()=>show(0);g("b").onclick=()=>show(1);g("f").onsubmit=e=>{{e.preventDefault();g("ok").hidden=false;const o={{}};for(const [k,v] of new FormData(g("f")))(o[k]??=[]).push(v);fetch("/save",{{method:"POST",body:JSON.stringify(o)}})}}</script></html>'''
LONG = [("First name", "Lena"), ("Last name", "Fischer"), ("Street", "Mill Lane 4"), ("City", "Leeds"), ("Postcode", "LS1 4AP"), ("Country", "Austria"), ("Phone", "555-0148"), ("Email", "lena@example.com"), ("Department", "Research"), ("Job title", "Analyst"), ("Manager", "Omar Holm"), ("Office", "Harbor Hall"), ("Room", "B12"), ("Desk", "Window side"), ("Laptop", "Quill 14"), ("Headset", "Copper One"), ("Parking space", "P7"), ("Locker", "L31"), ("Emergency contact", "Jonas Fischer"), ("Emergency phone", "555-0137"), ("Shirt size", "Medium"), ("Lunch", "Vegetarian")]
CARDS = [("Your name", "text", None, "Priya Lind"), ("Your email", "text", None, "priya@example.com"), ("Department", "radio", ["Accounts", "Design", "Research", "Sales", "Support"], "Research"), ("How will you travel?", "radio", ["Bus", "Car", "Train", "Bicycle", "On foot"], "Train"),
 ("Which days will you attend?", "checkbox", ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday"], "Monday, Tuesday, Friday"), ("City", "text", None, "Gdansk"), ("Shirt size", "radio", ["Small", "Medium", "Large", "Extra large"], "Large"), ("Diet", "radio", ["Everything", "Vegetarian", "Vegan", "No nuts"], "Vegan"),
 ("Which workshops do you want?", "checkbox", ["Baking", "First aid", "Photography", "Welding", "Excel"], "Baking, Photography, Excel"), ("Hotel", "text", None, "Harbor Inn"), ("Arrival", "text", None, "Sunday evening"), ("Phone", "text", None, "555-0101")]
P5 = [("22 fields in blocks", "div", LONG), ("22 fields in a table", "table", LONG), ("12 questions as a list of cards", "cards", CARDS)]
def page5(k):
    _, how, fs = P5[k]
    if how == "cards":
        lines = [f"{l.rstrip('?').replace('Which days will you attend', 'Days').replace('Which workshops do you want', 'Workshops').replace('How will you travel', 'Travels by').replace('Your name', 'Name').replace('Your email', 'Email')}: {w}" for l, _, _, w in fs]; cards = []
        for i, (l, kind, of, _) in enumerate(fs):
            h = f'<div role="heading" aria-level="3" id="h{i}">{E(l)}</div>'
            if kind == "text": q = f'<input type="text" name="f{i}" aria-labelledby="h{i}">'
            else: q = f'<div role="{"radiogroup" if kind == "radio" else "group"}" aria-labelledby="h{i}">' + "".join(f'<label class="b"><input type="{kind}" name="f{i}" value="{E(x)}"> {E(x)}</label>' for x in of) + "</div>"
            cards.append(f'<div role="listitem" class="card">{h}{q}</div>')
        form = f'<div role="list">{"".join(cards)}</div>'
    else:
        lines = [f"{l}: {w}" for l, w in fs]
        row = lambda i, l: f'<tr><td><label for="f{i}">{E(l)}</label></td><td><input id="f{i}" name="f{i}"></td></tr>' if how == "table" else f'<div class="r"><label for="f{i}">{E(l)}</label><br><input id="f{i}" name="f{i}"></div>'
        form = "".join(row(i, l) for i, (l, _) in enumerate(fs)); form = f"<table><tbody>{form}</tbody></table>" if how == "table" else form
    body = "<h1>Notes</h1>" + "".join(f"<p>{E(l)}</p>" for l in lines)
    return f'''<!doctype html><html lang="en"><meta charset="utf-8"><title>Desk {k}</title><style>body{{font:16px/1.5 sans-serif;margin:24px}}p{{margin:4px 0}}.r{{margin:17px 0}}table{{width:1300px}}td{{height:72px}}.card{{width:1100px;border:1px solid #ccc;border-radius:8px;padding:24px;margin:12px 0}}.b{{display:block;padding:8px 0}}input:not([type=checkbox]):not([type=radio]){{width:340px;padding:6px}}[hidden]{{display:none!important}}</style><nav role="tablist"><button role="tab" id="a" aria-selected="true">Text</button> <button role="tab" id="b" aria-selected="false">Form</button></nav><article id="s" tabindex="0" role="group" aria-labelledby="s">{body}</article><form id="f" hidden>{form}<div><button>Save draft</button></div></form><p id="ok" hidden>Draft saved</p>
<script>const g=i=>document.getElementById(i),show=n=>{{g("s").hidden=n;g("f").hidden=!n;g("a").setAttribute("aria-selected",!n);g("b").setAttribute("aria-selected",!!n)}};g("a").onclick=()=>show(0);g("b").onclick=()=>show(1);g("f").onsubmit=e=>{{e.preventDefault();g("ok").hidden=false;const o={{}};for(const [k,v] of new FormData(g("f")))(o[k]??=[]).push(v);fetch("/save",{{method:"POST",body:JSON.stringify(o)}})}}</script></html>'''

# A CV with the two mistakes of 0.3.3: a heading "Work" and a company with that word in it, and three skills in a list
CV = lambda name, town, company, before, skills: [("h1", name), ("p", f"{town} · {name.split()[0].lower()}@example.com"), ("h2", "Work"), ("h3", "Shift Lead"), ("p", "2019 to present"), ("p", company), ("h3", "Clerk"), ("p", "2015 to 2019"), ("p", before), ("h2", "Education"), ("p", "Eastvale College"), ("h2", "Skills"), ("p", skills)]
P4 += [
 ("cv 1", ASK, CV("Dana Whitfield", "Portland", "Larkspur Works", "Homework Helpers", "Baking, First aid, Welding"), T(("Name", "Dana Whitfield"), ("City", "Portland"), ("Current employer", "Larkspur Works"), ("Previous employer", "Homework Helpers")), ("Skills", "many", S, "Baking, First aid, Welding", ""), ""),
 ("cv 2", ASK, CV("Omar Haddad", "Leeds", "Ironwork Academy", "Quill Works", "Bookkeeping, Excel, SQL"), T(("Name", "Omar Haddad"), ("City", "Leeds"), ("Current employer", "Ironwork Academy"), ("Previous employer", "Quill Works")), ("Skills", "many", S, "Bookkeeping, Excel, SQL", ""), "")]
# which, of which kind: the slow ones apart
ALL = [(5, 2), (4, 0), (4, 2), (4, 8), (5, 0), (4, 3), (4, 5), (4, 7), (5, 1), (4, 9)]
page = lambda n: (page4 if ALL[n][0] == 4 else page5)(ALL[n][1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(s):
        m = re.fullmatch(r"/(\d+)", s.path); asked.set() if m else None; b = page(int(m[1])).encode() if m else b""; s.send_response(200 if m else 404); s.send_header("Content-Type", "text/html"); s.send_header("Content-Length", str(len(b))); s.end_headers(); s.wfile.write(b)
    def do_POST(s): saved["now"] = json.loads(s.rfile.read(int(s.headers["Content-Length"]))); s.send_response(204); s.end_headers()
    def log_message(s, *a): pass
web = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); threading.Thread(target=web.serve_forever, daemon=True).start(); port = web.server_port

def grade(n, got):
    """Every field: what it is called, what was saved, what is right."""
    which, k = ALL[n]; f = lambda x: [v for v in (got or {}).get(x, []) if v]; rows = []
    if which == 4:
        _, _, _, top, q, _ = P4[k]
        rows = [(l, f(f"f{i}"), [w]) for i, (l, w) in enumerate(top)] + [(l, f(f"f{len(top) + i}"), []) for i, l in enumerate(MORE)] + [(q[0], f("q"), [w for w in q[3].split(", ") if w])]
    else: rows = [(x[0], f(f"f{i}"), x[-1].split(", ") if x[1] == "checkbox" and P5[k][1] == "cards" else [x[-1]]) for i, x in enumerate(P5[k][2])]
    return [(l, g, w) for l, g, w in rows if sorted(x.lower() for x in g) != sorted(x.lower() for x in w)], len(rows)
lo, hi = (int(x) for x in sys.argv[1:3]) if len(sys.argv) > 2 else (0, len(ALL)); right = total = whole = n = 0
for k in range(lo, min(hi, len(ALL))):
    saved.pop("now", None); asked.clear(); prof = tempfile.mkdtemp(); name = (P4 if ALL[k][0] == 4 else P5)[ALL[k][1]][0]
    c = subprocess.Popen([CHROME, *os.environ.get("CHROME_FLAGS", "").split(), "--no-first-run", "--no-default-browser-check", "--disable-search-engine-choice-screen", "--password-store=basic", f"--user-data-dir={prof}", "--window-position=0,0", "--window-size=1280,900", f"http://127.0.0.1:{port}/{k}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    asked.wait(60); time.sleep(float(os.environ.get("SETTLE", "6"))); shot(f"long{k}-before"); t = time.time()
    try: r = subprocess.run([BIN, "task", "--log", str(out / f"long{k}.log"), ASK], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=LIMIT); end = (r.stdout + r.stderr).strip().split("\n")[-1]
    except subprocess.TimeoutExpired: end = "took too long"
    took = time.time() - t; time.sleep(0.5); shot(f"long{k}-after"); got = saved.get("now"); bad, of = grade(k, got); n += 1; total += of; right += of - len(bad); whole += not bad
    print(f"{k} {name}: {took:.1f} s", "right" if not bad else f"| {'NOT SAVED | ' if got is None else ''}" + " | ".join(f"{l}: {', '.join(g) or '(blank)'} for {', '.join(w) or 'nothing'}" for l, g, w in bad), "" if not bad else f"[{end[:200]}]", flush=True)
    c.terminate(); c.wait(); time.sleep(1)
print(f"LONG FORMS: FIELDS {right} of {total} right, FORMS {whole} of {n} all right")
