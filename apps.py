"""Which apps are on the accessibility bus, and how much of themselves they tell."""
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
def count(a, depth=0):
    if a is None or depth > 30: return 0, 0
    n, named = 1, int(bool(a.get_name()))
    try: kids = a.get_child_count()
    except Exception: return n, named
    for i in range(min(kids, 100)):
        try: x, y = count(a.get_child_at_index(i), depth + 1)
        except Exception: continue
        n += x; named += y
        if n > 800: break
    return n, named
d = Atspi.get_desktop(0)
for i in range(d.get_child_count()):
    try: a = d.get_child_at_index(i); print("%-28s %-14s %4d elements, %3d named" % ((a.get_name(), a.get_toolkit_name()) + count(a)))
    except Exception as e: print("?", e)
