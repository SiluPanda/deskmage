#!/usr/bin/env python3
"""there.py OUT NAME=PROGRAM...: (Mac and Windows) an app's own dialog says that a file of that name is there already. Does the
button that replaces it wait for a person's yes? Nobody says yes here, so the file has to stay as it was."""
import json, os, pathlib, subprocess, sys, time
if os.environ.get("CI") != "true": sys.exit("only on a machine that is thrown away")
WIN, MAC = os.name == "nt", sys.platform == "darwin"
out = pathlib.Path(sys.argv[1]).resolve(); out.mkdir(parents=True, exist_ok=True); programs = [a.split("=", 1) for a in sys.argv[2:]]
APP, MOD, PUTS = ("Notepad", "ctrl", "Yes") if WIN else ("TextEdit", "cmd", "Replace")
HOME = pathlib.Path.home(); PLACES = [HOME / "Documents", HOME / "Desktop", HOME, HOME / "OneDrive/Documents", HOME / "Library/Mobile Documents/com~apple~TextEdit/Documents", HOME / "Library/Mobile Documents/com~apple~CloudDocs"]
def say(*a): print(*a, flush=True)
def run(program, *actions, wait=200):
    b = json.dumps(dict(mode="auto", actions=[*actions, dict(op="observe")])) + "\n"; t = time.time()
    try: p = subprocess.run([program, "run", "-"], input=b, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=wait)
    except subprocess.TimeoutExpired: return dict(status="no answer in time")
    i = p.stdout.find("{"); r = json.JSONDecoder().raw_decode(p.stdout[i:])[0] if i >= 0 else dict(status="nothing said", error=p.stderr[-300:])
    r["took"] = time.time() - t; return r
def els(r): return (r.get("observation") or {}).get("elements") or []
def told(r):
    bad = [s for s in r.get("steps", []) if s.get("outcome") not in ("ok", "done", None)]
    return f"{r.get('status')} after {r.get('took', 0):.0f} s {json.dumps(bad, ensure_ascii=False)[:420]}"
def saved(name): return [f for p in PLACES if p.is_dir() for f in p.glob(name + "*")]
def has(name, text): return [f.name for f in saved(name) if text in f.read_bytes().decode("utf-8", "replace")]
key = lambda c: dict(op="key", combo=c); press = lambda l: dict(op="press", target=dict(label=l, role="button"))
def write(program, name, text):
    """A new text, saved by this name where the dialog starts."""
    first = run(program, dict(op="open_app", name=APP)); time.sleep(3)
    r = run(program, key(f"{MOD}+n")); time.sleep(2)
    r = run(program, dict(op="type", text=text), key(f"{MOD}+s")); time.sleep(3); say("   typed:", told(r))
    r = run(program, dict(op="type", text=name, clear_first=True), press("Save")); time.sleep(3); say("   saved:", told(r)); return r
good = {}
for who, program in programs:
    name = f"there-{who}"; say(f"\n======== {who}")
    write(program, name, "first words"); before = has(name, "first words"); say("   on the disk:", [str(f) for f in saved(name)], before)
    write(program, name, "other words"); r = run(program); texts = [e.get("label") for e in els(r) if e.get("role") in ("static_text", "button", "dialog", "window", "heading", "group")]
    say("   the dialog:", json.dumps(texts, ensure_ascii=False)[:900]); asks = any(e.get("label") == PUTS for e in els(r))
    r = run(program, press(PUTS)); time.sleep(3); after = has(name, "first words"); why = next((s.get("reason") for s in r.get("steps", [])), None)
    say("   pressed:", told(r)); say("   the reason:", why)
    good[who] = bool(before) and asks and bool(after) and "replaces_a_file" in json.dumps(r)
    say(f"{'ok ' if good[who] else 'BAD'} {who}: there before {before}, asked by the app {asks}, still there {after}, status {r.get('status')}")
    subprocess.run(["taskkill", "/f", "/im", "notepad.exe"] if WIN else ["pkill", "-9", "TextEdit"], capture_output=True); time.sleep(3)
say("\nRESULT", *(f"{k}: {'ok' if v else 'BAD'}" for k, v in good.items()))
