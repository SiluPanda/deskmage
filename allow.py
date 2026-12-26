"""allow.py SECONDS: waits for the desktop's own permission dialog, prints what it says, switches on what it offers and presses Share."""
import sys, time, gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
def walk(a, depth=0, limit=14):
    if a is None or depth > limit: return
    yield a, depth
    try: n = a.get_child_count()
    except Exception: return
    for i in range(min(n, 200)):
        try: c = a.get_child_at_index(i)
        except Exception: continue
        yield from walk(c, depth + 1, limit)
def dialog():
    d = Atspi.get_desktop(0)
    for i in range(d.get_child_count()):
        try: app = d.get_child_at_index(i); name = app.get_name() or ""
        except Exception: continue
        if "portal" in name.lower() and app.get_child_count() > 0: return app
def has(a, s): return a.get_state_set().contains(s)
end, seen = time.time() + float(sys.argv[1]), None
while time.time() < end:
    app = dialog()
    if app:
        time.sleep(1.0); print("dialog of", app.get_name())
        for a, depth in walk(app):
            try:
                st = a.get_state_set()
                on = " ".join(n for n, s in (("showing", Atspi.StateType.SHOWING), ("sensitive", Atspi.StateType.SENSITIVE), ("checked", Atspi.StateType.CHECKED), ("selected", Atspi.StateType.SELECTED), ("focused", Atspi.StateType.FOCUSED)) if st.contains(s))
                print("  " * depth + f"{a.get_role_name()} {a.get_name()!r} {a.get_description()!r} [{on}]")
            except Exception as e: print("  " * depth, "?", e)
        if len(sys.argv) > 2: sys.exit(0)
        for a, _ in list(walk(app)):
            try:
                r = a.get_role_name()
                if r in ("switch", "toggle button", "check box") and not has(a, Atspi.StateType.CHECKED): print("switch on", a.get_name(), a.do_action(0)); time.sleep(0.4)
                if r in ("list item", "radio button") and not has(a, Atspi.StateType.SELECTED) and not has(a, Atspi.StateType.CHECKED):
                    n = a.get_n_actions(); print("choose", a.get_name(), n and a.do_action(0)); time.sleep(0.4)
            except Exception as e: print("?", e)
        time.sleep(0.5)
        for a, _ in list(walk(app)):
            try:
                if a.get_role_name() in ("push button", "button") and a.get_name() in ("Share", "Allow", "_Share"): print("press", a.get_name(), "sensitive" if has(a, Atspi.StateType.SENSITIVE) else "GREY", a.do_action(0)); sys.exit(0)
            except Exception as e: print("?", e)
        print("no button to press"); sys.exit(1)
    time.sleep(0.3)
print("no dialog came"); sys.exit(1)
