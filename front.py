"""The app whose window is active."""
import gi; gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
d = Atspi.get_desktop(0)
for i in range(d.get_child_count()):
    try:
        a = d.get_child_at_index(i)
        for k in range(a.get_child_count()):
            if a.get_child_at_index(k).get_state_set().contains(Atspi.StateType.ACTIVE) and a.get_name() != "gnome-shell": print(a.get_name()); raise SystemExit
    except SystemExit: raise
    except Exception: pass
print("none")
