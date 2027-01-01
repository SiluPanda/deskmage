#!/bin/bash
# desk.sh COMMAND…: runs it on an X11 desktop of its own, with accessibility on.
set -u
[ "${CI:-}" = true ] || { echo "only on a machine that is thrown away" >&2; exit 2; }
export DISPLAY=:98 XDG_SESSION_TYPE=x11 XDG_CURRENT_DESKTOP=openbox LIBGL_ALWAYS_SOFTWARE=1 XDG_RUNTIME_DIR="$(mktemp -d)"; unset WAYLAND_DISPLAY
chmod 700 "$XDG_RUNTIME_DIR"
Xvfb :98 -screen 0 1280x960x24 > xvfb.log 2>&1 & sleep 2
openbox > openbox.log 2>&1 & sleep 2
gsettings set org.gnome.desktop.interface toolkit-accessibility true
busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true
"$@"
