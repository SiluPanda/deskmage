#!/bin/bash
# An update as a person meets it: the old version was allowed everything, and the new one is put over it.
#   1. both signed with the same key: nothing is asked again
#   2. signed another way: the app asks again, and clears its old entries first
#   3. from public 0.2.0, as its own script installs it, to this build, as the new script does
#      (0.2.0 is the control too: it leaves the old entries where they are)
#   4. the window for macOS 27.3, on this macOS: its version check is changed for this test only
#   5. the guide's commands remove it
set -uo pipefail
[ "${CI:-}" = true ] || exit 2
out=update; mkdir -p "$out"; sw_vers
app=/Applications/Deskmage.app; home_app="$HOME/Applications/Deskmage.app"; tools="$(mktemp -d)"; built=target/package/Deskmage.app
db="/Library/Application Support/com.apple.TCC/TCC.db"
sed -n '/^import AppKit/,/^END/p' scripts/live-macos.sh | sed '$d' > "$tools/shown.swift"
swiftc -o "$tools/shown" "$tools/shown.swift" || exit 1
ok() { echo "ok   $*"; }
miss() { echo "MISS $*"; missed=1; }
missed=0
shown() { "$tools/shown" Deskmage 2> /dev/null | tr '\n' ' '; }
shot() { screencapture -x -t jpg "$out/$1.jpg"; }
press() { osascript -e "tell application \"System Events\" to tell process \"$1\" to click (first button of window 1 whose name is \"$2\")" 2>&1 | tail -1; }
sql() { sudo sqlite3 "$db" "$1"; }
known_by() { codesign -d -r- "$1" 2> /dev/null | sed -nE 's/^(# )?designated => //p'; }
# Who each entry is for, as macOS wrote it down.
rows() {
  sql "SELECT service || ' ' || auth_value || ' ' || ifnull(hex(csreq), '') FROM access WHERE client = 'dev.deskmage.app' ORDER BY service" |
    while read -r service auth hex; do
      echo "$hex" | xxd -r -p > "$tools/req"; echo "      $service allowed=$auth for: $(csreq -r "$tools/req" -t 2> /dev/null)"
    done
}
entry() { sql "SELECT ifnull(hex(csreq), '') FROM access WHERE client = 'dev.deskmage.app' AND service = '$1'" | xxd -r -p > "$tools/req"; csreq -r "$tools/req" -t 2> /dev/null; }
quit() { pkill -x Deskmage; for _ in $(seq 1 20); do pgrep -x Deskmage > /dev/null || return 0; sleep 0.5; done; pkill -9 -x Deskmage; }
# A release of our own from an app, and the script a person runs, on it.
release() { mkdir -p "$tools/r-$1/src"; ditto "$2" "$tools/r-$1/src/Deskmage.app"; hdiutil create -quiet -volname "Deskmage $1" -srcfolder "$tools/r-$1/src" -format UDZO "$tools/r-$1/Deskmage-$1.dmg" && ( cd "$tools/r-$1" && shasum -a 256 "Deskmage-$1.dmg" > SHA256SUMS ); }
put() { quit; DESKMAGE_BASE_URL="file://$tools/r-$1" sh scripts/install.sh > "$out/install-$1.txt" 2>&1 && ok "the script installs $1" || { miss "the script fails with $1"; tail -3 "$out/install-$1.txt"; }; echo "      installed: $(known_by "$app")"; }
settled() { for p in universalAccessAuthWarn "System Settings"; do pkill -x "$p"; done; }
# "asks" or "ready", whichever comes first.
opened() {
  open "${1:-$app}"
  for _ in $(seq 1 40); do
    case "$(shown)" in *"needs your permission"*) echo asks; return ;; *"Deskmage is ready"*) echo ready; return ;; esac
    osascript -e 'tell application "System Events" to exists process "UserNotificationCenter"' 2> /dev/null | grep -q true && press UserNotificationCenter Allow > /dev/null
    sleep 0.5
  done
  echo "neither: $(shown)"
}
# Turn on what the window asks for, as a person does in System Settings: the entry that macOS made is switched on.
turn_on() {
  local s want; want="$(known_by "$app")"
  for s in kTCCServiceAccessibility kTCCServiceScreenCapture kTCCServiceListenEvent; do
    press Deskmage "Turn On…" > /dev/null; sleep 3; shot "$1-$s"
    echo "      $s is now for: $(entry $s)"
    [ "$(entry $s)" = "$want" ] && ok "$1: $s lists this build" || miss "$1: $s does not list this build"
    sql "UPDATE access SET auth_value = 2 WHERE client = 'dev.deskmage.app' AND service = '$s'"; sleep 3
  done
  settled; sleep 6; shot "$1-done"
  case "$(shown)" in *"Deskmage is ready"* | "") pgrep -x Deskmage > /dev/null && ok "$1: it started by itself" || miss "$1: it is gone" ;; *) miss "$1: $(shown)" ;; esac
}

echo "##### two builds with one key, and one without"
openssl=/usr/bin/openssl
"$openssl" req -x509 -newkey rsa:2048 -sha256 -days 30 -nodes -keyout "$tools/key.pem" -out "$tools/cert.pem" -subj "/CN=Deskmage throwaway test" \
  -addext "basicConstraints=critical,CA:false" -addext "keyUsage=critical,digitalSignature" -addext "extendedKeyUsage=critical,codeSigning" 2> /dev/null
"$openssl" pkcs12 -export -inkey "$tools/key.pem" -in "$tools/cert.pem" -name "Deskmage throwaway test" -out "$tools/key.p12" -passout pass:try
CODESIGN_IDENTITY="$(SIGNING_KEY="$(base64 < "$tools/key.p12")" SIGNING_PASSWORD=try scripts/signing-key.sh)" || exit 1
export CODESIGN_IDENTITY; echo "identity $CODESIGN_IDENTITY"
scripts/package-macos.sh 2>&1 | tail -32 || exit 1
variant() { # name, version, identity
  ditto "$built" "$tools/$1/Deskmage.app"; plutil -replace CFBundleShortVersionString -string "$2" "$tools/$1/Deskmage.app/Contents/Info.plist"
  codesign --force --options runtime --timestamp=none --entitlements scripts/Deskmage.entitlements --sign "$3" "$tools/$1/Deskmage.app" && codesign --verify --strict --deep "$tools/$1/Deskmage.app" && echo "$1: $(known_by "$tools/$1/Deskmage.app")"
}
variant one 1.0.0 "$CODESIGN_IDENTITY"; variant two 2.0.0 "$CODESIGN_IDENTITY"; variant bare 3.0.0 -
for v in one two bare; do release $v "$tools/$v/Deskmage.app"; done

echo "##### 1. the same key"
put one; now="$(opened)"; shot first; [ "$now" = asks ] && ok "a new user is asked" || miss "a new user is not asked: $now"
turn_on first; rows
put two; now="$(opened)"; shot same-key; [ "$now" = ready ] && ok "after the update it starts, and asks nothing" || miss "after the update: $now"

echo "##### 2. signed another way"
put bare; now="$(opened)"; shot other-key; [ "$now" = asks ] && ok "macOS does not know it any more, and it asks" || miss "it should ask: $now"
echo "      before:"; rows; turn_on other-key; echo "      after:"; rows

echo "##### 3. from 0.2.0, as it is out"
quit; rm -rf "$app"
curl -fsSL https://raw.githubusercontent.com/SiluPanda/deskmage/v0.2.0/scripts/install.sh -o "$tools/old.sh" && DESKMAGE_VERSION=v0.2.0 sh "$tools/old.sh" 2>&1 | head -4
[ -d "$home_app" ] && ok "0.2.0 is in the home folder" || miss "0.2.0 is not where we think"
now="$(opened "$home_app")"; echo "      $now"; press Deskmage "Turn On…" > /dev/null; sleep 3; shot control; rows
[ "$(entry kTCCServiceAccessibility)" = "$(known_by "$home_app")" ] && echo "      (macOS replaced the entry by itself: the fix is not needed here)" || ok "0.2.0 leaves the old entry, as we thought"
settled; put two
[ -d "$app" ] && [ ! -e "$home_app" ] && ok "one copy, in /Applications" || miss "two copies, or none"
[ "$(readlink "$HOME/.local/bin/deskmage")" = "$app/Contents/MacOS/Deskmage" ] && ok "the command runs the new one" || miss "the command runs $(readlink "$HOME/.local/bin/deskmage")"
now="$(opened)"; [ "$now" = asks ] && ok "it asks, once more" || echo "      $now"; [ "$now" = asks ] && turn_on from-020

echo "##### 4. the window for macOS 27.3"
quit; settled; sql "DELETE FROM access WHERE client = 'dev.deskmage.app'"; sleep 2
sed -i '' 's/#available(macOS 27.3, \*)/#available(macOS 14, *)/' crates/platform-macos/swift/PermissionWindow.swift crates/platform-macos/swift/System.swift
scripts/package-macos.sh > "$out/package-273.txt" 2>&1 || miss "the changed one does not build"
release as273 "$built"; git checkout -q crates; put as273; now="$(opened)"; [ "$now" = asks ] || miss "the changed one does not ask: $now"; shot as273-start
where() { osascript -e "tell application \"System Events\" to tell process \"$1\" to get {position, size} of window 1" 2>&1 | tail -1; }
for s in 1 2 3; do
  echo "      ours before: $(where Deskmage)"; press Deskmage "Turn On…" > /dev/null; sleep 6; shot "as273-$s"
  echo "      ours: $(where Deskmage)   System Settings: $(where "System Settings")"
  t="$(echo kTCCServiceAccessibility kTCCServiceScreenCapture kTCCServiceListenEvent | cut -d' ' -f$s)"
  sql "UPDATE access SET auth_value = 2 WHERE client = 'dev.deskmage.app' AND service = '$t'"; sleep 4; shot "as273-$s-on"
done
settled

echo "##### 5. gone"
quit; sed -n '/^\*\*Remove it from a Mac/,/^\*\*Remove it from Linux/p' docs/GUIDE.md | sed -n '/^```sh/,/^```/p' | grep -v '^```' > "$tools/remove.sh"; cat "$tools/remove.sh"
sh -e "$tools/remove.sh" && [ ! -e "$app" ] && [ ! -e "$HOME/.local/bin/deskmage" ] && [ ! -e "$HOME/Library/Application Support/Deskmage" ] && [ -z "$(rows)" ] && ok "nothing is left" || { miss "something is left"; rows; }

echo "##### downloaded with a browser"
ditto "$tools/two/Deskmage.app" "$tools/dl/Deskmage.app"; xattr -w com.apple.quarantine "0081;$(printf %x "$(date +%s)");Safari;" "$tools/dl/Deskmage.app"
spctl --assess --type execute --verbose=2 "$tools/dl/Deskmage.app" 2>&1 | sed 's/^/      /'; open "$tools/dl/Deskmage.app" 2>&1 | head -2; sleep 5; shot quarantine
osascript -e 'tell application "System Events" to tell process "CoreServicesUIAgent" to get value of every static text of window 1' 2>&1 | head -3
[ $missed = 0 ] && echo "ALL OK" || echo "SOMETHING MISSED"
