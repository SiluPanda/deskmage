#!/bin/sh
# Installs deskmage from its GitHub release. No sudo.
#
#   curl -fsSL https://raw.githubusercontent.com/SiluPanda/deskmage/main/scripts/install.sh | sh
#   wget -qO- https://raw.githubusercontent.com/SiluPanda/deskmage/main/scripts/install.sh | sh
#
# It downloads the package for this machine and SHA256SUMS from the same release,
# and installs nothing unless the checksum matches.
#
#   macOS (Apple Silicon)  Deskmage.app in /Applications, and a `deskmage` link
#   Linux (x86_64, ARM)    the tarball's files under ~/.local (needs glibc 2.35)
#
# Environment:
#   DESKMAGE_VERSION   a release to install, such as v0.2.0 (default: the latest)
#   DESKMAGE_PREFIX    where bin/ goes (default: ~/.local)
#   DESKMAGE_APPS      where Deskmage.app goes on macOS (default: /Applications, or
#                      ~/Applications for a user who may not write there)
#   DESKMAGE_BASE_URL  a mirror holding the release files (used by the tests)
set -eu

REPO="SiluPanda/deskmage"
PREFIX="${DESKMAGE_PREFIX:-$HOME/.local}"
APPS="${DESKMAGE_APPS:-/Applications}"
[ -n "${DESKMAGE_APPS:-}" ] || [ -w "$APPS" ] || APPS="$HOME/Applications"
VERSION="${DESKMAGE_VERSION:-latest}"

say() { printf '%s\n' "deskmage: $*"; }
die() {
	printf '%s\n' "deskmage: $*" >&2
	exit 1
}

# Ubuntu's desktop comes with wget, and without curl.
if command -v curl >/dev/null 2>&1; then
	fetch() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
	fetch() { wget -q "$1" -O "$2"; }
else
	die "curl or wget is needed"
fi

if [ -n "${DESKMAGE_BASE_URL:-}" ]; then
	BASE="$DESKMAGE_BASE_URL"
elif [ "$VERSION" = latest ]; then
	BASE="https://github.com/$REPO/releases/latest/download"
else
	BASE="https://github.com/$REPO/releases/download/$VERSION"
fi

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS/$ARCH" in
Darwin/arm64) PATTERN='Deskmage-.*\.dmg$' ;;
Darwin/*) die "the macOS build is for Apple Silicon only; build from source on Intel" ;;
Linux/x86_64) PATTERN='deskmage-.*-linux-x86_64\.tar\.gz$' ;;
Linux/aarch64 | Linux/arm64) PATTERN='deskmage-.*-linux-aarch64\.tar\.gz$' ;;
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

fetch "$BASE/SHA256SUMS" "$TMP/SHA256SUMS" || die "could not read $BASE/SHA256SUMS"
FILE="$(awk '{ sub(/^\*/, "", $2); print $2 }' "$TMP/SHA256SUMS" | grep -E "^$PATTERN" | head -n 1 || true)"
[ -n "$FILE" ] || die "this release has no package for $OS/$ARCH"
WANT="$(awk -v f="$FILE" '{ sub(/^\*/, "", $2) } $2 == f { print $1; exit }' "$TMP/SHA256SUMS")"

say "downloading $FILE"
fetch "$BASE/$FILE" "$TMP/$FILE" || die "could not download $FILE"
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
	rm -rf "$APPS/.Deskmage.app.new"
	ditto "$TMP/mnt/Deskmage.app" "$APPS/.Deskmage.app.new"
	rm -rf "$APPS/Deskmage.app" ||
		die "could not replace $APPS/Deskmage.app. Move it to the Trash, then run this again"
	mv "$APPS/.Deskmage.app.new" "$APPS/Deskmage.app"
	ln -sf "$APPS/Deskmage.app/Contents/MacOS/Deskmage" "$PREFIX/bin/deskmage"
	say "installed $APPS/Deskmage.app"
	# Up to 0.2.0 it went to the home folder, and one copy is enough. Unless that
	# folder is a link to this one: then they are the same.
	OLD="$HOME/Applications/Deskmage.app"
	if [ "$APPS" = /Applications ] && [ -d "$OLD" ] && ! [ "$OLD" -ef "$APPS/Deskmage.app" ]; then
		if rm -rf "$OLD"; then
			say "removed the older one, $OLD"
		else
			say "you can delete the older one now, $OLD"
		fi
	fi
else
	tar -xzf "$TMP/$FILE" -C "$PREFIX" --strip-components=1
	say "installed under $PREFIX"
fi

"$PREFIX/bin/deskmage" --version || die "it is installed, but does not run here. On Linux it needs glibc 2.35 or
newer (Ubuntu 22.04, Debian 12, Fedora 36); otherwise see 'Build from source' in the README"
case ":$PATH:" in
*":$PREFIX/bin:"*) RUN=deskmage ;;
*)
	RUN="$PREFIX/bin/deskmage"
	SHELL_NAME="${SHELL:-sh}"
	ADD=""
	case "${SHELL_NAME##*/}/$OS" in
	fish/*) ADD="fish_add_path '$PREFIX/bin'" ;;
	zsh/*) PROFILE=.zshrc ;;
	bash/Darwin) PROFILE=.bash_profile ;;
	bash/*) PROFILE=.bashrc ;;
	*) PROFILE=.profile ;;
	esac
	say "$PREFIX/bin is not on your PATH yet. This adds it, for the next terminal you open:"
	[ -n "$ADD" ] || ADD="echo 'export PATH=\"$PREFIX/bin:\$PATH\"' >> ~/$PROFILE"
	printf '\n    %s\n\n' "$ADD"
	;;
esac
say "try it, with no key and no permission: $RUN demo"
say "get the model that runs on this computer (3.4 GB, it asks first): $RUN models pull"
if [ "$OS" = Darwin ]; then
	say "start it, then press Control-Option-Space anywhere to ask: open \"$APPS/Deskmage.app\""
fi
