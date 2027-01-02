#!/bin/bash
# names.sh DESKMAGE: opens apps that are not running by the names that people see, without a model
if [ "${CI:-}" != true ]; then echo "names.sh opens apps, so it runs only in CI" >&2; exit 2; fi
d="$1"
while IFS='|' read -r name process; do
  pkill -x "$process"; sleep 1
  answer="$(printf '{"mode":"auto","actions":[{"op":"open_app","name":"%s"}]}' "$name" | "$d" run - 2>&1 < /dev/stdin | tr '\n' ' ' | cut -c1-300)"
  sleep 3
  if pgrep -x "$process" > /dev/null; then echo "opened  $name"; else echo "NOT OPENED  $name: $answer"; fi
done <<'END'
Safari|Safari
Voice Memos|VoiceMemos
Find My|FindMy
Text Edit|TextEdit
Photobooth|Photo Booth
Calculator|Calculator
Chrome|Google Chrome
END
