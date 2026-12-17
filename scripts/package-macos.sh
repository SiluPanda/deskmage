#!/usr/bin/env bash
# Builds OpenDive.app and a disk image from this checkout:
#
#   scripts/package-macos.sh
#
# Output goes to target/package/: OpenDive.app, OpenDive-<version>.dmg, and the
# debug symbols (opendive.dSYM), which stay out of the app.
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
#                      rebuilds.
#   (none of these)    Ad-hoc signing. The app runs on this Mac. To macOS privacy
#                      settings each rebuild is a new app, and Gatekeeper on other
#                      Macs refuses it.
#
# Every build is the same build: dependencies are --locked, its target directory is
# separate from development builds, and the binary carries no build-machine paths
# (checked).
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
for tool in cargo codesign ditto hdiutil plutil shasum spctl strings xcrun; do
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
step "building opendive $VERSION (build $BUILD, $COMMIT)"
export CARGO_TARGET_DIR="$OUT/cargo"
# Paths in panic messages are rewritten (the last matching prefix wins); the
# debug map, which names object files by absolute path, is stripped into a dSYM.
SEP=$'\x1f'
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/home"
CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup"
CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=$ROOT=/opendive"
export CARGO_ENCODED_RUSTFLAGS
unset RUSTFLAGS
export CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed
export CARGO_PROFILE_RELEASE_STRIP=debuginfo
cargo build --release --locked -p opendive-cli --bin opendive
BIN="$CARGO_TARGET_DIR/release/opendive"
[[ -x "$BIN" ]] || die "cargo did not produce $BIN"

leaks="$(strings - "$BIN" | grep -cF "$HOME" || true)"
if [[ "$leaks" != 0 ]]; then
	strings - "$BIN" | grep -F "$HOME" | head -5 >&2
	die "the binary holds $leaks build-machine paths (above); it would publish them"
fi
rm -rf "$OUT/opendive.dSYM"
if [[ -d "$BIN.dSYM" ]]; then
	ditto "$BIN.dSYM" "$OUT/opendive.dSYM"
fi

# ---------------------------------------------------------------- bundle
step "assembling OpenDive.app"
APP="$OUT/OpenDive.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# Started with no arguments under this name, the binary is the menu-bar app;
# with arguments it is the CLI (see launched_as_app in crates/cli/src/main.rs).
ditto "$BIN" "$APP/Contents/MacOS/OpenDive"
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
	<string>OpenDive</string>
	<key>CFBundleExecutable</key>
	<string>OpenDive</string>
	<key>CFBundleIdentifier</key>
	<string>dev.opendive.app</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>OpenDive</string>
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
	<string>OpenDive listens for your voice commands while voice mode is on.</string>
	<key>NSSupportsSuddenTermination</key>
	<false/>
	<key>OpenDiveCommit</key>
	<string>$COMMIT</string>
</dict>
</plist>
EOF
plutil -lint -s "$APP/Contents/Info.plist" || die "Info.plist is malformed"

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
codesign --force --options runtime "$TIMESTAMP" --entitlements scripts/OpenDive.entitlements \
	--sign "$IDENTITY" "$APP"
codesign --verify --strict --deep --verbose=1 "$APP"
codesign -d --entitlements - --xml "$APP" 2>/dev/null | grep -q "com.apple.security.device.audio-input" ||
	die "the app is missing the microphone entitlement"

step "checking that the bundled binary runs"
doctor="$("$APP/Contents/MacOS/OpenDive" doctor --json)" || die "the bundled binary does not run"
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
	zip="$OUT/OpenDive-$VERSION-notarize.zip"
	ditto -c -k --keepParent "$APP" "$zip"
	notarize "$zip"
	rm -f "$zip"
	xcrun stapler staple "$APP"
fi

# ---------------------------------------------------------------- disk image
step "making the disk image"
DMG="$OUT/OpenDive-$VERSION.dmg"
stage="$OUT/dmg-stage"
rm -rf "$stage" "$DMG"
mkdir -p "$stage"
ditto "$APP" "$stage/OpenDive.app"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname OpenDive -srcfolder "$stage" -format UDZO -ov "$DMG"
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
