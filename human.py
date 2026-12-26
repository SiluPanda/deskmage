"""human.py SOCKET COMMAND…: the person at the virtual PC, through QEMU's monitor (a USB keyboard and a USB tablet).
shot FILE.png | move X Y | push DX DY (with a mouse, from wherever the pointer is) | click X Y [TIMES] | rclick X Y | key ctrl+alt+t | type TEXT | card [cancel] | pill | record FOLDER SECONDS
The screen's size is in PC (1440x900), and how much larger the desktop draws in SCALE."""
import json, os, socket, sys, time
W, H = map(int, os.environ.get("PC", "1440x900").split("x")); K = float(os.environ.get("SCALE", "1"))
class Qmp:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX); self.s.connect(path); self.f = self.s.makefile("rw"); self.f.readline(); self.do("qmp_capabilities")
    def do(self, cmd, **args):
        self.f.write(json.dumps({"execute": cmd, "arguments": args}) + "\n"); self.f.flush()
        while True:
            r = json.loads(self.f.readline())
            if "error" in r: raise SystemExit(f"{cmd}: {r['error']}")
            if "return" in r: return r["return"]
    def send(self, *events): self.do("input-send-event", events=list(events))
SHIFT = dict(zip('!@#$%^&*()_+{}|:"<>?~', ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "minus", "equal", "bracket_left", "bracket_right", "backslash", "semicolon", "apostrophe", "comma", "dot", "slash", "grave_accent"]))
PLAIN = dict(zip(" -=[]\\;',./`\n\t", ["spc", "minus", "equal", "bracket_left", "bracket_right", "backslash", "semicolon", "apostrophe", "comma", "dot", "slash", "grave_accent", "ret", "tab"]))
NAMES = {"super": "meta_l", "enter": "ret", "space": "spc", "esc": "esc", "del": "delete"}
def key(q, code, down): q.send({"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": code}}})
def tap(q, code, mods=()):
    for m in mods: key(q, m, True); time.sleep(0.02)
    key(q, code, True); time.sleep(0.03); key(q, code, False)
    for m in reversed(mods): time.sleep(0.02); key(q, m, False)
    time.sleep(0.03)
def char(q, c):
    if c in SHIFT: tap(q, SHIFT[c], ["shift"])
    elif c in PLAIN: tap(q, PLAIN[c])
    elif c.isupper(): tap(q, c.lower(), ["shift"])
    else: tap(q, c)
def leap(q, x, y): q.send({"type": "abs", "data": {"axis": "x", "value": int(x * 32767 / W)}}, {"type": "abs", "data": {"axis": "y", "value": int(y * 32767 / H)}})
AT = "/tmp/human.at"
def move(q, x, y):
    """As a hand does: in small steps from where it was the last time."""
    try: x0, y0 = map(float, open(AT).read().split())
    except Exception: x0, y0 = W / 2, H / 2
    n = max(1, int(max(abs(x - x0), abs(y - y0)) / 14))
    for i in range(1, n + 1): leap(q, x0 + (x - x0) * i / n, y0 + (y - y0) * i / n); time.sleep(0.008)
    open(AT, "w").write(f"{x} {y}"); time.sleep(0.08)
def push(q, dx, dy):
    n = max(1, int(max(abs(dx), abs(dy)) / 6))
    for _ in range(n): q.send({"type": "rel", "data": {"axis": "x", "value": round(dx / n)}}, {"type": "rel", "data": {"axis": "y", "value": round(dy / n)}}); time.sleep(0.008)
def click(q, button="left"):
    q.send({"type": "btn", "data": {"down": True, "button": button}}); time.sleep(0.07); q.send({"type": "btn", "data": {"down": False, "button": button}}); time.sleep(0.07)
q, cmd, a = Qmp(sys.argv[1]), sys.argv[2], sys.argv[3:]
if cmd == "shot": q.do("screendump", filename=os.path.abspath(a[0]), format="png")
elif cmd == "move": move(q, float(a[0]), float(a[1]))
elif cmd == "push": push(q, float(a[0]), float(a[1]))
elif cmd in ("click", "rclick"):
    move(q, float(a[0]) - 3, float(a[1]) - 2); move(q, float(a[0]), float(a[1])); time.sleep(0.15)
    for _ in range(int(a[2]) if len(a) > 2 else 1): click(q, "right" if cmd == "rclick" else "left")
elif cmd == "key":
    for combo in a:
        *mods, k = [NAMES.get(p, p) for p in combo.split("+")]; tap(q, k, mods)
elif cmd == "type":
    for c in " ".join(a): char(q, c)
elif cmd == "card":
    # The approval card's Continue: orange as only deskmage's is, 60 wide or more, and higher than the frame around what it is about. With "cancel": the button beside it.
    import subprocess
    f = "/tmp/card.png"; q.do("screendump", filename=f, format="png"); raw = subprocess.run(["convert", f, "-depth", "8", "rgb:-"], capture_output=True).stdout
    rows, last, found = 0, None, None
    for y in range(H):
        at = raw[y * W * 3:(y + 1) * W * 3].find(bytes((255, 107, 51)) * 60)
        if at < 0: rows, last = 0, None; continue
        rows = rows + 1 if last is not None and abs(at // 3 - last) < 8 else 1; last = at // 3
        if rows == int(9 * K): found = (last + 45 * K, y + 5 * K); break
    print("the card's Continue:", found)
    if found:
        x, y = found[0] - (int(114 * K) if a else 0), found[1]; move(q, x - 3, y - 2); move(q, x, y); time.sleep(0.8); click(q)
elif cmd == "pill": x, y = W / 2, 58 * K; move(q, x - 40, y + 60); move(q, x - 3, y - 2); move(q, x, y); time.sleep(0.6); click(q)
elif cmd == "record":
    os.makedirs(a[0], exist_ok=True); end = time.time() + float(a[1]); n = 0
    while time.time() < end and not os.path.exists(os.path.join(a[0], "stop")):
        n += 1; t = time.time(); q.do("screendump", filename=os.path.abspath(f"{a[0]}/{n:05d}.png"), format="png"); time.sleep(max(0.0, float(os.environ.get("EVERY", "1")) - (time.time() - t)))
