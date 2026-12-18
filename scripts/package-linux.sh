#!/usr/bin/env bash
# Builds opendive for Linux and packs it:
#
#   scripts/package-linux.sh
#
# Output goes to target/package/:
#
#   opendive-<version>-linux-<arch>.tar.gz   always. Install it into ~/.local
#       with: tar -xzf opendive-*.tar.gz -C ~/.local --strip-components=1
#       It holds bin/opendive, the desktop entry and icon under share/, and
#       the licences under share/doc/opendive/.
#   OpenDive-<version>-<arch>.AppImage       when appimagetool is installed
#       (on PATH, or named by $APPIMAGETOOL). Without it, this step is skipped
#       and says so.
#
# Both carry the same binary, and the desktop entry for app launchers. The
# entry starts `opendive daemon` in a terminal, and its one action runs the
# demo. (A terminal opened by a launcher closes when its command ends, so
# commands that print and exit, like the doctor, are left to a terminal of
# one's own.)
#
#   OPENDIVE_BIN   Package this binary instead of building one. It must be
#                  this version's opendive, built for Linux.
#
# The build is reproducible in the same way as the macOS one:
# - its dependencies are --locked;
# - its target directory is separate from development builds;
# - the binary carries no build-machine paths (checked by
#   scripts/check-build-paths.sh, on every binary packaged, built here or
#   given with OPENDIVE_BIN).
set -euo pipefail

die() {
	echo "package-linux: $*" >&2
	exit 1
}
step() { printf '\n==> %s\n' "$*"; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! command -v cargo >/dev/null && [[ -f "$HOME/.cargo/env" ]]; then
	# shellcheck source=/dev/null
	. "$HOME/.cargo/env"
fi

VERSION="$(awk -F'"' '/^\[workspace\.package\]/ { p = 1; next } /^\[/ { p = 0 }
	p && /^version *=/ { print $2; exit }' Cargo.toml)"
[[ -n "$VERSION" ]] || die "no [workspace.package] version in Cargo.toml"
COMMIT="$(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
if ! git diff --quiet HEAD 2>/dev/null; then
	COMMIT="$COMMIT-dirty"
fi
ARCH="$(uname -m)"
case "$ARCH" in
arm64) ARCH=aarch64 ;;
amd64) ARCH=x86_64 ;;
esac

OUT="$ROOT/target/package"
mkdir -p "$OUT"

# ---------------------------------------------------------------- build
if [[ -n "${OPENDIVE_BIN:-}" ]]; then
	step "packaging $OPENDIVE_BIN (not built here)"
	BIN="$OPENDIVE_BIN"
	[[ -x "$BIN" ]] || die "$BIN is not an executable"
else
	[[ "$(uname -s)" == Linux ]] || die "this builds for Linux; run it on Linux (or set OPENDIVE_BIN)"
	command -v cargo >/dev/null || die "cargo not found"
	step "building opendive $VERSION ($COMMIT) for $ARCH"
	export CARGO_TARGET_DIR="$OUT/cargo"
	# Paths in panic messages are rewritten (the last matching prefix wins).
	SEP=$'\x1f'
	CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/home"
	CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
	CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup"
	CARGO_ENCODED_RUSTFLAGS+="$SEP--remap-path-prefix=$ROOT=/opendive"
	export CARGO_ENCODED_RUSTFLAGS
	unset RUSTFLAGS
	export CARGO_PROFILE_RELEASE_STRIP=debuginfo
	cargo build --release --locked -p opendive-cli --bin opendive
	BIN="$CARGO_TARGET_DIR/release/opendive"
	[[ -x "$BIN" ]] || die "cargo did not produce $BIN"
fi
# Built here or not, before it runs: no path of this machine in it.
"$ROOT/scripts/check-build-paths.sh" "$BIN" ||
	die "the binary holds build-machine paths (above); it would publish them"

step "checking that the binary runs"
said="$("$BIN" version)" || die "the binary does not run"
grep -qF "opendive $VERSION " <<<"$said" || die "the binary is not opendive $VERSION: $said"
doctor="$("$BIN" doctor --json)" || die "opendive doctor failed"
grep -qF "\"$VERSION\"" <<<"$doctor" || die "the doctor does not report version $VERSION"
echo "$said"

# ---------------------------------------------------------------- tree
# One tree for both packages, laid out like a prefix (bin/, share/).
NAME="opendive-$VERSION-linux-$ARCH"
STAGE="$OUT/$NAME"
rm -rf "$STAGE"
mkdir -p "$STAGE/bin" "$STAGE/share/applications" \
	"$STAGE/share/icons/hicolor/scalable/apps" "$STAGE/share/doc/opendive"
cp "$BIN" "$STAGE/bin/opendive"
chmod 755 "$STAGE/bin/opendive"
cp scripts/opendive.svg "$STAGE/share/icons/hicolor/scalable/apps/opendive.svg"
cp LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.md "$STAGE/share/doc/opendive/"
grep -qF "based in part on the work of the Independent JPEG Group" \
	"$STAGE/share/doc/opendive/THIRD-PARTY-NOTICES.md" || die "the IJG notice is missing"
DESKTOP="$STAGE/share/applications/opendive.desktop"
cat >"$DESKTOP" <<EOF
[Desktop Entry]
Type=Application
Name=OpenDive
GenericName=Computer-use agent runtime
Comment=Fast, safe computer use, with a code-enforced risk firewall
Exec=opendive daemon
Icon=opendive
Terminal=true
Categories=Utility;
Keywords=agent;automation;accessibility;voice;
Actions=demo;
X-OpenDive-Version=$VERSION
X-OpenDive-Commit=$COMMIT

[Desktop Action demo]
Name=Demo on a simulated desktop
Exec=opendive demo
EOF
if command -v desktop-file-validate >/dev/null; then
	desktop-file-validate "$DESKTOP" || die "the desktop entry does not validate"
	echo "desktop entry: valid"
else
	echo "desktop entry: not validated (desktop-file-validate is not installed)"
fi

# ---------------------------------------------------------------- tarball
step "making the tarball"
TARBALL="$OUT/$NAME.tar.gz"
rm -f "$TARBALL"
# Owned by no one in particular, and the same order every time.
tar_flags=(--owner=0 --group=0 --numeric-owner --sort=name)
if ! tar --version 2>/dev/null | grep -q "GNU tar"; then
	tar_flags=() # bsdtar (macOS, with OPENDIVE_BIN) has neither flag
fi
tar -C "$OUT" ${tar_flags[@]+"${tar_flags[@]}"} -czf "$TARBALL" "$NAME"
listed="$(tar -tzf "$TARBALL")"
for f in bin/opendive share/applications/opendive.desktop \
	share/icons/hicolor/scalable/apps/opendive.svg share/doc/opendive/LICENSE-MIT; do
	grep -qxF "$NAME/$f" <<<"$listed" || die "the tarball is missing $f"
done

# ---------------------------------------------------------------- AppImage
APPIMAGE=""
tool="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [[ -n "$tool" ]]; then
	step "making the AppImage"
	APPDIR="$OUT/OpenDive.AppDir"
	rm -rf "$APPDIR"
	mkdir -p "$APPDIR/usr"
	cp -R "$STAGE/bin" "$STAGE/share" "$APPDIR/usr/"
	cp "$DESKTOP" "$APPDIR/opendive.desktop"
	cp scripts/opendive.svg "$APPDIR/opendive.svg"
	cat >"$APPDIR/AppRun" <<'EOF'
#!/bin/sh
# The AppImage is the opendive command: `./OpenDive.AppImage demo`.
exec "$(dirname "$(readlink -f "$0")")/usr/bin/opendive" "$@"
EOF
	chmod 755 "$APPDIR/AppRun"
	APPIMAGE="$OUT/OpenDive-$VERSION-$ARCH.AppImage"
	rm -f "$APPIMAGE"
	ARCH="$ARCH" "$tool" --no-appstream "$APPDIR" "$APPIMAGE" || die "appimagetool failed"
	rm -rf "$APPDIR"
	"$APPIMAGE" --appimage-extract-and-run version | grep -qF "opendive $VERSION " ||
		die "the AppImage does not run opendive $VERSION"
else
	step "no AppImage: appimagetool is not installed (set APPIMAGETOOL to make one)"
fi
rm -rf "$STAGE"

# ---------------------------------------------------------------- report
step "done"
echo "tarball:  $TARBALL ($(du -h "$TARBALL" | cut -f1 | tr -d ' '))"
if [[ -n "$APPIMAGE" ]]; then
	echo "AppImage: $APPIMAGE ($(du -h "$APPIMAGE" | cut -f1 | tr -d ' '))"
fi
if command -v sha256sum >/dev/null; then
	(cd "$OUT" && sha256sum "$(basename "$TARBALL")" ${APPIMAGE:+"$(basename "$APPIMAGE")"})
else
	(cd "$OUT" && shasum -a 256 "$(basename "$TARBALL")" ${APPIMAGE:+"$(basename "$APPIMAGE")"})
fi
echo "install:  tar -xzf $(basename "$TARBALL") -C ~/.local --strip-components=1"
