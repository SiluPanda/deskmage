#!/bin/sh
# Installs opendive from its GitHub release. No sudo.
#
#   curl -fsSL https://raw.githubusercontent.com/SiluPanda/opendive/main/scripts/install.sh | sh
#
# It downloads the package for this machine and SHA256SUMS from the same release,
# and installs nothing unless the checksum matches.
#
#   macOS (Apple Silicon)  OpenDive.app in ~/Applications, and an `opendive` link
#   Linux (x86_64)         the tarball's files under ~/.local
#
# Environment:
#   OPENDIVE_VERSION   a release to install, such as v0.1.1 (default: the latest)
#   OPENDIVE_PREFIX    where bin/ goes (default: ~/.local)
#   OPENDIVE_APPS      where OpenDive.app goes on macOS (default: ~/Applications)
#   OPENDIVE_BASE_URL  a mirror holding the release files (used by the tests)
set -eu

REPO="SiluPanda/opendive"
PREFIX="${OPENDIVE_PREFIX:-$HOME/.local}"
APPS="${OPENDIVE_APPS:-$HOME/Applications}"
VERSION="${OPENDIVE_VERSION:-latest}"

say() { printf '%s\n' "opendive: $*"; }
die() {
	printf '%s\n' "opendive: $*" >&2
	exit 1
}

command -v curl >/dev/null 2>&1 || die "curl is needed"

if [ -n "${OPENDIVE_BASE_URL:-}" ]; then
	BASE="$OPENDIVE_BASE_URL"
elif [ "$VERSION" = latest ]; then
	BASE="https://github.com/$REPO/releases/latest/download"
else
	BASE="https://github.com/$REPO/releases/download/$VERSION"
fi

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS/$ARCH" in
Darwin/arm64) PATTERN='OpenDive-.*\.dmg$' ;;
Darwin/*) die "the macOS build is for Apple Silicon only; build from source on Intel" ;;
Linux/x86_64) PATTERN='opendive-.*-linux-x86_64\.tar\.gz$' ;;
*) die "no prebuilt package for $OS/$ARCH; see 'Build from source' in the README" ;;
esac

TMP="$(mktemp -d)"
MOUNTED=""
cleanup() {
	[ -z "$MOUNTED" ] || hdiutil detach "$MOUNTED" >/dev/null 2>&1 || true
	rm -rf "$TMP"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

curl -fsSL "$BASE/SHA256SUMS" -o "$TMP/SHA256SUMS" || die "could not read $BASE/SHA256SUMS"
FILE="$(awk '{ sub(/^\*/, "", $2); print $2 }' "$TMP/SHA256SUMS" | grep -E "^$PATTERN" | head -n 1 || true)"
[ -n "$FILE" ] || die "this release has no package for $OS/$ARCH"
WANT="$(awk -v f="$FILE" '{ sub(/^\*/, "", $2) } $2 == f { print $1; exit }' "$TMP/SHA256SUMS")"

say "downloading $FILE"
curl -fsSL "$BASE/$FILE" -o "$TMP/$FILE" || die "could not download $FILE"
if command -v shasum >/dev/null 2>&1; then
	GOT="$(shasum -a 256 "$TMP/$FILE" | awk '{ print $1 }')"
else
	GOT="$(sha256sum "$TMP/$FILE" | awk '{ print $1 }')"
fi
[ "$GOT" = "$WANT" ] || die "checksum mismatch for $FILE; nothing was installed"
say "checksum matches"

mkdir -p "$PREFIX/bin"
if [ "$OS" = Darwin ]; then
	mkdir "$TMP/mnt"
	hdiutil attach -nobrowse -readonly -mountpoint "$TMP/mnt" "$TMP/$FILE" >/dev/null ||
		die "could not open $FILE"
	MOUNTED="$TMP/mnt"
	mkdir -p "$APPS"
	# Copy beside the old app first, so a failed copy leaves it in place.
	rm -rf "$APPS/.OpenDive.app.new"
	ditto "$TMP/mnt/OpenDive.app" "$APPS/.OpenDive.app.new"
	rm -rf "$APPS/OpenDive.app"
	mv "$APPS/.OpenDive.app.new" "$APPS/OpenDive.app"
	ln -sf "$APPS/OpenDive.app/Contents/MacOS/OpenDive" "$PREFIX/bin/opendive"
	say "installed $APPS/OpenDive.app"
else
	tar -xzf "$TMP/$FILE" -C "$PREFIX" --strip-components=1
	say "installed under $PREFIX"
fi

"$PREFIX/bin/opendive" --version
case ":$PATH:" in
*":$PREFIX/bin:"*) RUN=opendive ;;
*)
	RUN="$PREFIX/bin/opendive"
	say "$PREFIX/bin is not on your PATH; add it, or use the full path"
	;;
esac
say "try it, with no key and no permission: $RUN demo"
