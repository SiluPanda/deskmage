#!/usr/bin/env bash
# Builds Deskmage.app and a disk image from this checkout:
#
#   scripts/package-macos.sh
#
# Output goes to target/package/: Deskmage.app, Deskmage-<version>.dmg, and the
# debug symbols (deskmage.dSYM), which stay out of the app.
#
# Signing depends on the environment:
#
#   DEVELOPER_ID       A "Developer ID Application: …" identity in your keychain.
#                      Signs with the hardened runtime and a secure timestamp.
#   NOTARY_PROFILE     Used with DEVELOPER_ID: a notarytool keychain profile, made
#                      once with `xcrun notarytool store-credentials`. The app and the
#                      disk image are then notarized and stapled, so Gatekeeper
#                      accepts them on any Mac.
#   CODESIGN_IDENTITY  Used without DEVELOPER_ID: any code-signing identity in your
#                      keychain, such as a self-signed certificate made once in
#                      Keychain Access (Certificate Assistant › Create a Certificate,
#                      type Code Signing). macOS privacy grants then survive
#                      rebuilds. Our releases are signed this way, with a key that
#                      scripts/signing-key.sh takes from the repository's secrets.
#   (none of these)    Ad-hoc signing. The app runs on this Mac. To macOS privacy
#                      settings each rebuild is a new app, and Gatekeeper on other
#                      Macs refuses it.
#
# Every build is the same build: dependencies are --locked, its target directory is
# separate from development builds, and the binary carries no build-machine paths
# (checked by scripts/check-build-paths.sh).
set -euo pipefail

die() {
	echo "package-macos: $*" >&2
	exit 1
}
step() { printf '\n==> %s\n' "$*"; }

[[ "$(uname -s)" == Darwin ]] || die "this builds a macOS app; run it on macOS"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! command -v cargo >/dev/null && [[ -f "$HOME/.cargo/env" ]]; then
	# shellcheck source=/dev/null
	. "$HOME/.cargo/env"
fi
for tool in cargo codesign ditto hdiutil iconutil plutil shasum sips spctl strings xcrun; do
	command -v "$tool" >/dev/null || die "$tool not found"
done
if [[ -n "${NOTARY_PROFILE:-}" && -z "${DEVELOPER_ID:-}" ]]; then
	die "NOTARY_PROFILE needs DEVELOPER_ID: Apple notarizes only Developer ID signatures"
fi

VERSION="$(awk -F'"' '/^\[workspace\.package\]/ { p = 1; next } /^\[/ { p = 0 }
	p && /^version *=/ { print $2; exit }' Cargo.toml)"
[[ -n "$VERSION" ]] || die "no [workspace.package] version in Cargo.toml"
BUILD="$(git rev-list --count HEAD 2>/dev/null || echo 0)"
COMMIT="$(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
if ! git diff --quiet HEAD 2>/dev/null; then
	COMMIT="$COMMIT-dirty"
fi

OUT="$ROOT/target/package"
mkdir -p "$OUT"

# ---------------------------------------------------------------- build
step "building deskmage $VERSION (build $BUILD, $COMMIT)"
export CARGO_TARGET_DIR="$OUT/cargo"
# Paths in panic messages are rewritten (the last matching prefix wins); the
# debug map, which names object files by absolute path, is stripped into a dSYM.
SEP=$'\x1f'
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/home"
CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup"
CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=$ROOT=/deskmage"
export CARGO_ENCODED_RUSTFLAGS
unset RUSTFLAGS
export CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed
export CARGO_PROFILE_RELEASE_STRIP=debuginfo
cargo build --release --locked -p deskmage-cli --bin deskmage
BIN="$CARGO_TARGET_DIR/release/deskmage"
[[ -x "$BIN" ]] || die "cargo did not produce $BIN"

"$ROOT/scripts/check-build-paths.sh" "$BIN" ||
	die "the binary holds build-machine paths (above); it would publish them"
rm -rf "$OUT/deskmage.dSYM"
if [[ -d "$BIN.dSYM" ]]; then
	ditto "$BIN.dSYM" "$OUT/deskmage.dSYM"
fi

# ---------------------------------------------------------------- bundle
step "assembling Deskmage.app"
APP="$OUT/Deskmage.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# Started with no arguments under this name, the binary is the menu-bar app;
# with arguments it is the CLI (see launched_as_app in crates/cli/src/main.rs).
ditto "$BIN" "$APP/Contents/MacOS/Deskmage"
printf 'APPL????' >"$APP/Contents/PkgInfo"
# The licences, and the notices dependencies ask a binary to carry.
cp LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.md "$APP/Contents/Resources/"
grep -qF "based in part on the work of the Independent JPEG Group" \
	"$APP/Contents/Resources/THIRD-PARTY-NOTICES.md" || die "the IJG notice is missing"
cat >"$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>Deskmage</string>
	<key>CFBundleExecutable</key>
	<string>Deskmage</string>
	<key>CFBundleIconFile</key>
	<string>Deskmage</string>
	<key>CFBundleIdentifier</key>
	<string>dev.deskmage.app</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Deskmage</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$VERSION</string>
	<key>CFBundleVersion</key>
	<string>$BUILD</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.productivity</string>
	<key>LSMinimumSystemVersion</key>
	<string>14.0</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSHumanReadableCopyright</key>
	<string>Dual-licensed MIT OR Apache-2.0</string>
	<key>NSMicrophoneUsageDescription</key>
	<string>Deskmage listens while you hold its shortcut to speak, and while voice mode is on.</string>
	<key>NSSpeechRecognitionUsageDescription</key>
	<string>macOS says this about every app. Deskmage lets only this Mac turn what you say into text, while you hold its shortcut, and sends the audio nowhere.</string>
	<key>NSSupportsSuddenTermination</key>
	<false/>
	<key>DeskmageCommit</key>
	<string>$COMMIT</string>
</dict>
</plist>
EOF
plutil -lint -s "$APP/Contents/Info.plist" || die "Info.plist is malformed"

# The icon, in every size macOS asks for, from the SVG the other packages use.
ICONSET="$OUT/Deskmage.iconset"
rm -rf "$ICONSET"
mkdir -p "$ICONSET"
sed 's/width="256" height="256"/width="1024" height="1024"/' scripts/deskmage.svg >"$OUT/icon.svg"
sips -s format png "$OUT/icon.svg" --out "$OUT/icon.png" >/dev/null || die "could not draw the icon"
for size in 16 32 128 256 512; do
	sips -z "$size" "$size" "$OUT/icon.png" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
	sips -z "$((size * 2))" "$((size * 2))" "$OUT/icon.png" \
		--out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns -o "$APP/Contents/Resources/Deskmage.icns" "$ICONSET" || die "could not make the icon"
rm -rf "$ICONSET" "$OUT/icon.svg" "$OUT/icon.png"

# ---------------------------------------------------------------- sign
if [[ -n "${DEVELOPER_ID:-}" ]]; then
	IDENTITY="$DEVELOPER_ID" KIND="Developer ID" TIMESTAMP=--timestamp
elif [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
	IDENTITY="$CODESIGN_IDENTITY" KIND="local identity" TIMESTAMP=--timestamp=none
else
	IDENTITY="-" KIND="ad-hoc" TIMESTAMP=--timestamp=none
fi
step "signing ($KIND)"
xattr -cr "$APP"
codesign --force --options runtime "$TIMESTAMP" --entitlements scripts/Deskmage.entitlements \
	--sign "$IDENTITY" "$APP"
codesign --verify --strict --deep --verbose=1 "$APP"
codesign -d --entitlements - --xml "$APP" 2>/dev/null | grep -q "com.apple.security.device.audio-input" ||
	die "the app is missing the microphone entitlement"
# How macOS will know the app again, and with it what the user allowed.
known="$(codesign -d -r- "$APP" 2>/dev/null | sed -nE 's/^(# )?designated => //p')"
echo "known by: $known"
if [[ "$IDENTITY" != "-" && "$known" != *certificate* && "$known" != *anchor* ]]; then
	die "the next version would not be known as the same app"
fi

step "checking that the bundled binary runs"
doctor="$("$APP/Contents/MacOS/Deskmage" doctor --json)" || die "the bundled binary does not run"
grep -qF "\"$VERSION\"" <<<"$doctor" || die "the bundled binary does not report version $VERSION"
echo "doctor reports version $VERSION"

notarize() {
	local result status id
	result="$(xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" \
		--wait --output-format plist)" || die "notarytool could not submit $(basename "$1")"
	status="$(plutil -extract status raw -o - - <<<"$result")"
	id="$(plutil -extract id raw -o - - <<<"$result")"
	if [[ "$status" != Accepted ]]; then
		xcrun notarytool log "$id" --keychain-profile "$NOTARY_PROFILE" >&2 || true
		die "notarization of $(basename "$1") ended $status (log above)"
	fi
	echo "notarized $(basename "$1") (submission $id)"
}

if [[ -n "${NOTARY_PROFILE:-}" ]]; then
	step "notarizing the app"
	zip="$OUT/Deskmage-$VERSION-notarize.zip"
	ditto -c -k --keepParent "$APP" "$zip"
	notarize "$zip"
	rm -f "$zip"
	xcrun stapler staple "$APP"
fi

# ---------------------------------------------------------------- disk image
step "making the disk image"
DMG="$OUT/Deskmage-$VERSION.dmg"
stage="$OUT/dmg-stage"
rm -rf "$stage" "$DMG"
mkdir -p "$stage"
ditto "$APP" "$stage/Deskmage.app"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname Deskmage -srcfolder "$stage" -format UDZO -ov "$DMG"
rm -rf "$stage"
if [[ "$IDENTITY" != "-" ]]; then
	codesign --force "$TIMESTAMP" --sign "$IDENTITY" "$DMG"
fi
if [[ -n "${NOTARY_PROFILE:-}" ]]; then
	step "notarizing the disk image"
	notarize "$DMG"
	xcrun stapler staple "$DMG"
fi
hdiutil verify -quiet "$DMG" || die "the disk image does not verify"

# ---------------------------------------------------------------- report
step "Gatekeeper's verdict"
if verdict="$(spctl --assess --type execute --verbose=2 "$APP" 2>&1)"; then
	echo "app: accepted"
else
	echo "app: rejected"
fi
sed 's/^/  /' <<<"$verdict"
if [[ "$IDENTITY" != "-" ]]; then
	if verdict="$(spctl --assess --type open --context context:primary-signature \
		--verbose=2 "$DMG" 2>&1)"; then
		echo "disk image: accepted"
	else
		echo "disk image: rejected"
	fi
	sed 's/^/  /' <<<"$verdict"
fi
if [[ "$IDENTITY" == "-" ]]; then
	echo "  (expected for ad-hoc signing: set DEVELOPER_ID and NOTARY_PROFILE to ship)"
fi

step "done"
echo "app:        $APP"
echo "disk image: $DMG ($(du -h "$DMG" | cut -f1 | tr -d ' '))"
echo "sha256:     $(shasum -a 256 "$DMG" | cut -d' ' -f1)"
echo "signed:     $KIND"
