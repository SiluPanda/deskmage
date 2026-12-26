# What someone new types first, on a desktop as Ubuntu comes: Firefox is a snap, and accessibility is off.
clean() { g 'pkill -f "(^|/)(gnome-calculator|nautilus|gnome-calendar|gnome-control-center)( |$)"; pkill -9 -f lib/firefox/firefox; pkill -f "gnome-terminal-server|ptyxis"; sleep 2'; }
# ask NAME ANSWER REQUEST: typed into a new terminal. ANSWER is for a question that comes, or "-". With KEEP, what is open stays, behind it.
ask() {
  local n=$1 a=$2 t0 secs i; shift 2; [ -n "${KEEP:-}" ] || clean
  g 'rm -f ~/t.done; cat > ~/t.sh' <<< "script -qec \"deskmage task '$*'\" ~/$n.txt; echo \$? > ~/t.done"
  person key esc; sleep 0.5; person key ctrl+alt+t; sleep 5; t0=$(date +%s.%N); person type ". ./t.sh"; person key enter
  if [ "$a" != - ]; then sleep 4; shot "$n-asked"; person type "$a"; person key enter; fi
  for i in $(seq 1 240); do g 'test -f ~/t.done' && break; sleep 0.3; done
  secs=$(python3 -c "import time; print(round(time.time() - $t0, 1))"); sleep 1; shot "$n"
  say "$n: \"$*\" ${KEEP:+(with the others open) }$secs s, exit $(g 'cat ~/t.done')"; g "tr -d '\\r' < ~/$n.txt | grep -v '^Script' | head -20"; sleep 3; shot "$n-later"
}
a11y() { s "gsettings set org.gnome.desktop.interface toolkit-accessibility $1; echo accessibility \$(gsettings get org.gnome.desktop.interface toolkit-accessibility)"; }
say "what is there"; g 'snap list; command -v curl wget pactl wpctl bwrap'; s 'xdg-settings get default-web-browser; gsettings get org.gnome.desktop.interface toolkit-accessibility'
ask ff-first n open firefox
KEEP=1 ask ff-behind - open firefox
KEEP=1 ask page-behind - go to example.com
ask page-first - go to example.com
ask files - open files
ask calendar - open calendar
ask settings - open settings
ask calculator - open calculator
a11y true
ask on-ff-first - open firefox
KEEP=1 ask on-ff-behind - open firefox
KEEP=1 ask on-page-behind - go to example.org
ask on-page-first - go to example.org
s 'python3 ~/apps.py' 2>&1 | grep -v " 1 elements"
a11y false
s 'wpctl get-volume @DEFAULT_AUDIO_SINK@'; ask mute - mute; s 'wpctl get-volume @DEFAULT_AUDIO_SINK@'; ask unmute - unmute; s 'wpctl get-volume @DEFAULT_AUDIO_SINK@'
