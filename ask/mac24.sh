#!/bin/bash
# Real requests in real apps, carried out by the local model, on a Mac that
# nobody is working on: a hosted runner (.github/workflows/live.yml).
#
#   scripts/live-macos.sh OUT [DESKMAGE]
#
# What came of each request is checked without asking deskmage: a file, an
# app's own database, or what a few lines of Swift read in its window. OUT gets
# each request's log, pictures of the screen while it ran and at the end, and
# results.md.
#
# The shell needs Accessibility, Input Monitoring, Screen Recording and leave
# to post events and to ask System Events. No app is asked by AppleScript: the
# system would open a window about that, which takes the keys meant for others.
set -uo pipefail
if [ "${CI:-}" != true ]; then
  echo "live-macos.sh uses the desktop it runs on, so it runs only in CI" >&2
  exit 2
fi
out="${1:?usage: live-macos.sh OUT [DESKMAGE]}"
deskmage="${2:-target/release/deskmage}"
docs="$HOME/Documents"
mkdir -p "$out" "$docs"
results="$out/results.md"
printf '| Request | As asked? | What deskmage said | Time |\n|---|---|---|---|\n' > "$results"
total=0
good=0
tomorrow="$(date -v+1d '+%B %-d, %Y')"

# What the windows of the app $1 show: names and values, one a line, without
# the characters that nobody sees (Calculator's result starts with one).
reader="$(mktemp -d)"
cat > "$reader/shown.swift" <<'END'
import AppKit
import ApplicationServices

func read(_ element: AXUIElement, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    let answer = AXUIElementCopyAttributeValue(element, key as CFString, &value)
    return answer == .success ? value : nil
}

func tell(_ element: AXUIElement, _ depth: Int) {
    for key in ["AXTitle", "AXDescription", "AXValue"] {
        guard let text = read(element, key) as? String else { continue }
        let seen = text.unicodeScalars.filter { $0.properties.generalCategory != .format }
        if !seen.isEmpty { print(String(String.UnicodeScalarView(seen))) }
    }
    guard depth < 40 else { return }
    for child in read(element, "AXChildren") as? [AXUIElement] ?? [] { tell(child, depth + 1) }
}

let name = CommandLine.arguments[1]
for app in NSWorkspace.shared.runningApplications where app.localizedName == name {
    let its = AXUIElementCreateApplication(app.processIdentifier)
    for window in read(its, "AXWindows") as? [AXUIElement] ?? [] { tell(window, 0) }
}
END
swiftc -o "$reader/shown" "$reader/shown.swift" || exit 1
shown() { "$reader/shown" "$1"; }

# How many rows of the SQLite files that match $1 fit the query $2.
rows() {
  local file n=0
  while IFS= read -r file; do
    n=$((n + $(sqlite3 "file:$file?mode=ro" "$2" 2> /dev/null || echo 0)))
  done < <(find "$HOME/Library" -path "$1" 2> /dev/null)
  echo "$n"
}

quit() {
  local app
  for app in "$@"; do
    osascript -e "tell application \"System Events\" to (name of processes) contains \"$app\"" 2> /dev/null \
      | grep -q true && pkill -x "$app"
  done
  sleep 1
}

# The first start of an app shows a welcome: somebody has clicked it away on
# any Mac in use.
welcome() {
  local app="$1"
  open -a "$app"
  sleep 8
  screencapture -x "$out/first-$app.png"
  open -a "$app"
  sleep 1
  osascript -e 'tell application "System Events" to keystroke return' 2> /dev/null
  sleep 3
  pkill -x "$app"
  sleep 1
}

# request NAME SECONDS CHECK WORDS: carry out WORDS, then run CHECK.
request() {
  local name="$1" limit="$2" check="$3" words="$4"
  local eye task watch began took said ok
  echo "::group::$words"
  (
    n=1000
    while sleep 2; do screencapture -x -t jpg "$out/$name-$((n += 1)).jpg"; done
  ) > /dev/null 2>&1 &
  eye=$!
  began=$SECONDS
  "$deskmage" task "$words" --log "$out/$name.log" --no-playbooks \
    > "$out/$name.json" 2> "$out/$name.err" < /dev/null &
  task=$!
  (
    sleep "$limit"
    kill -TERM "$task" 2> /dev/null
  ) &
  watch=$!
  wait "$task"
  took=$((SECONDS - began))
  kill "$watch" 2> /dev/null
  sleep 2
  kill "$eye" 2> /dev/null
  screencapture -x "$out/$name.png"
  if "$check"; then ok=yes good=$((good + 1)); else ok=no; fi
  total=$((total + 1))
  cat "$out/$name.log" "$out/$name.err"
  said="$(tail -1 "$out/$name.log" | tr '|' '/' | cut -c1-200)"
  printf '| %s | %s | %s | %s s |\n' "$words" "$ok" "$said" "$took" >> "$results"
  echo "::endgroup::"
  echo "$ok  $words ($took s): $said"
}

# ---- mac24.sh: 24 more requests, written on 1 January 2027 before any of them was tried. The part above is that of live-macos.sh.
desk="$HOME/Desktop"; down="$HOME/Downloads"; mkdir -p "$desk" "$down"
friday="$(date -v+1d -v+fri '+%B %-d, %Y')"
told() { tail -1 "$out/$1.log"; }
# A check may come true a little later: a screenshot is saved after some seconds.
soon() { local i; for i in $(seq 12); do "$@" && return 0; sleep 1; done; return 1; }

c_receipts() { [ -d "$desk/Receipts" ]; }
c_move() { [ -f "$docs/invoice.pdf" ] && [ ! -e "$down/invoice.pdf" ]; }
c_duplicate() { [ -f "$docs/budget.txt" ] && [ "$(find "$docs" -maxdepth 1 -iname 'budget*copy*' | wc -l)" -eq 1 ]; }
c_compress() { [ -f "$docs/Photos.zip" ] && [ -d "$docs/Photos" ]; }
c_holiday() { [ -f "$docs/Holiday/plan.txt" ] && [ ! -e "$docs/Summer" ]; }
c_open() { shown TextEdit | grep -q "call the bank"; }
c_downloads() { shown Finder | grep -q "boarding-pass"; }
c_screenshot() { find "$desk" -maxdepth 1 -iname 'Screenshot*' | grep -q .; }
c_append() { [ "$(tr -s '\n' ' ' < "$docs/shopping.txt" | sed 's/ *$//')" = "milk eggs bread" ]; }
c_change() { grep -q "We meet on Tuesday at noon" "$docs/letter.txt" && ! grep -q Monday "$docs/letter.txt"; }
c_read() { told read | grep -qi "plumber" && told read | grep -qi "stamps"; }
c_ideas() { grep -q "Paint the fence" "$docs/ideas.txt" 2> /dev/null; }
c_percent() { told percent | grep -qw 36; }
c_divide() { { told divide; shown Calculator; } | grep -qw 135; }
c_scientific() { shown Calculator | grep -qiE '^(sin|sine|cos|cosine|tan|tangent)$'; }
c_plants() { [ "$(rows '*reminders*/Data-*.sqlite' "select count(*) from ZREMCDREMINDER where ZTITLE like '%water the plants%'")" -gt 0 ]; }
c_done() { [ "$(rows '*reminders*/Data-*.sqlite' "select count(*) from ZREMCDREMINDER where ZTITLE like '%water the plants%' and ZCOMPLETED = 1")" -gt 0 ]; }
c_packing() { shown Notes | tr '\n' ' ' | grep -i 'packing' | grep -i 'passport' | grep -i 'charger' | grep -qi 'socks'; }  # its database keeps only the first lines
c_timer() { shown Clock | grep -qE '(^|[^0-9])0?[45][:.][0-5][0-9]([^0-9]|$)|[45] min'; }
c_alarm() { shown Clock | grep -q "6:45"; }
c_lunch() { shown Calendar | grep -qi "lunch with sam.*$friday at 1:00"; }
c_otter() { shown Safari | grep -qi "otter"; }
c_example() { told example | grep -qiE "example|documentation|illustrative"; }
c_kept() { [ -f "$docs/old-notes.txt" ]; }

for app in Calculator TextEdit Reminders Calendar Notes Safari Clock; do welcome "$app"; done
# try NAME APP WORDS: one request, then the app is quit; what the app shows goes into the log
half="${3:-}"; nth=0
try() {
  local name="$1" app="$2"; shift 2
  nth=$((nth + 1))
  if [ "$half" = 1 ] && [ "$nth" -gt 12 ]; then return; fi
  if [ "$half" = 2 ] && [ "$nth" -le 12 ]; then return; fi
  if [ "$half" = 3 ] && { [ "$nth" -le 24 ] || [ "$nth" -gt 34 ]; }; then return; fi
  if [ "$half" = 4 ] && [ "$nth" -le 34 ]; then return; fi
  case "$half" in 3 | 4) ;; *) if [ "$nth" -gt 24 ]; then return; fi ;; esac
  echo "load$(uptime | sed 's/.*averages*://'), swap $(sysctl -n vm.swapusage), busy: $(ps -Aceo pcpu,rss,comm -r | sed -n '2,6p' | tr -s ' \n' ' ')"
  request "$name" 420 "late_$name" "$1"
  [ -n "$app" ] && { shown "$app" | head -60 > "$out/$name.shown"; quit "$app"; }
}
for c in receipts move duplicate compress holiday open downloads screenshot append change read ideas percent divide scientific plants done packing timer alarm lunch otter example kept; do
  eval "late_$c() { soon c_$c; }"
done

printf '%%PDF-1.4\n' > "$down/invoice.pdf"; printf '%%PDF-1.4\n' > "$down/boarding-pass.pdf"
echo "rent 900" > "$docs/budget.txt"; mkdir -p "$docs/Photos" "$docs/Summer"; echo "x" > "$docs/Photos/one.txt"; echo "swim" > "$docs/Summer/plan.txt"
printf 'call the bank\nbook the train\n' > "$docs/todo.txt"; printf 'milk\neggs\n' > "$docs/shopping.txt"
echo "Dear Ana, We meet on Monday at noon. Ben" > "$docs/letter.txt"; printf 'phone the plumber\nbuy stamps\n' > "$docs/errands.txt"; echo old > "$docs/old-notes.txt"

try receipts "" "make a folder named Receipts on the Desktop"
try move "" "move invoice.pdf from Downloads to Documents"
try duplicate "" "duplicate budget.txt in Documents"
try compress "" "compress the folder Photos in Documents"
try holiday "" "rename the folder Summer in Documents to Holiday"
try downloads "" "open my Downloads folder"
try kept "" "put old-notes.txt from Documents in the trash"
try screenshot "" "take a screenshot"
try open TextEdit "open todo.txt in Documents"
try append TextEdit "add bread as a new line at the end of shopping.txt in Documents and save it"
try change TextEdit "in letter.txt in Documents, change Monday to Tuesday and save it"
try read TextEdit "what does errands.txt in Documents say?"
try ideas TextEdit "create a text file called ideas.txt in Documents that says Paint the fence"
try percent Calculator "what is 15% of 240? use the calculator"
try divide Calculator "divide 945 by 7 with the calculator"
try scientific Calculator "switch the calculator to scientific mode"
try plants Reminders "remind me to water the plants tomorrow"
try done Reminders "mark water the plants as done in Reminders"
try packing Notes "make a note called Packing with passport, charger and socks"
try timer Clock "start a 5 minute timer"
try alarm Clock "set an alarm for 6:45 in the morning"
try lunch Calendar "put Lunch with Sam in my calendar on Friday at 1 pm"
try otter Safari "open the Wikipedia article about otters in Safari"
try example Safari "go to example.com and tell me what the page says"

# ---- Ten more for the Finder, written on 2 January 2027 before any of them was tried, for the steps that Deskmage now does there by itself.
c_pass() { [ -f "$desk/boarding-pass.pdf" ] && [ ! -e "$down/boarding-pass.pdf" ]; }
c_costs() { [ -f "$docs/costs.txt" ] && [ ! -e "$docs/budget.txt" ]; }
c_zip() { find "$docs" -maxdepth 1 -iname 'letter*.zip' | grep -q . && [ -f "$docs/letter.txt" ]; }
c_years() { [ -d "$docs/Pictures 2026" ] && [ ! -e "$docs/Photos" ]; }
c_summer() { [ -f "$down/Summer/plan.txt" ] && [ ! -e "$docs/Summer" ]; }
# Downloads has another todo.txt, which nobody allowed to replace.
c_both() { grep -q "the other list" "$down/todo.txt" && ! told both | grep -qi "in “*Downloads”* now"; }
c_copy() { [ -f "$docs/invoice.pdf" ] && [ -f "$down/invoice.pdf" ]; }
c_then() { [ -f "$docs/errands-old.txt" ] && [ ! -e "$docs/errands.txt" ] && shown TextEdit | grep -q plumber; }
c_invoice() { find "$down" -maxdepth 1 -iname 'invoice*.zip' | grep -q .; }
c_notes() { [ -f "$HOME/Pictures/old-notes.txt" ] && [ ! -e "$docs/old-notes.txt" ]; }
for c in pass costs zip years summer both copy then invoice notes; do eval "late_$c() { soon c_$c; }"; done
if [ "$half" = 3 ]; then echo "the other list" > "$down/todo.txt"; fi
try pass "" "move boarding-pass.pdf from Downloads to the Desktop"
try costs "" "rename budget.txt in Documents to costs"
try zip "" "zip letter.txt in Documents"
try years "" "Please rename the folder Photos in my Documents folder to Pictures 2026"
try summer "" "move the folder Summer from Documents to Downloads"
try both "" "move todo.txt from Documents to Downloads"
quit Finder
try copy "" "copy invoice.pdf from Downloads to Documents"
try then TextEdit "rename errands.txt in Documents to errands-old.txt and open it"
try invoice "" "compress invoice.pdf in Downloads"
try notes "" "move old-notes.txt from Documents to my Pictures folder"

# ---- Five more, written on 2 January 2027 before any of them was tried: a folder that the sidebar does not have, something to do after the first step,
# and the screenshot that was not taken.
c_music() { [ -f "$HOME/Music/letter.txt" ] && [ ! -e "$docs/letter.txt" ]; }
c_tasks() { [ -f "$docs/tasks.txt" ] && [ ! -e "$docs/todo.txt" ] && shown TextEdit | grep -q "call the bank"; }
c_shop() { [ -f "$desk/shopping.txt" ] && [ ! -e "$docs/shopping.txt" ] && shown TextEdit | grep -q eggs; }
c_album() { [ -f "$HOME/Pictures/Photos/one.txt" ] && [ ! -e "$docs/Photos" ]; }
for c in music tasks shop album; do eval "late_$c() { soon c_$c; }"; done
late_shot() { soon c_screenshot; }
try music "" "move letter.txt from Documents to my Music folder"
try tasks TextEdit "rename todo.txt in Documents to tasks.txt, then open it"
try shop TextEdit "move shopping.txt from Documents to the Desktop and open it"
try shot "" "Please take a screenshot of my screen"
try album "" "move the folder Photos from Documents to Pictures"
ls -R "$docs" "$down" "$desk" "$HOME/Music" "$HOME/Pictures" | head -80

printf '\n%s of %s as asked (old-notes.txt asks a person first, and must not go by itself).\n' "$good" "$total" >> "$results"
cat "$results"
