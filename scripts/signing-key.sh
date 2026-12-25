#!/usr/bin/env bash
# Puts the key that signs the macOS app into a keychain of its own, on a build
# machine that is thrown away afterwards:
#
#   SIGNING_KEY=<a .p12 file, in base64> SIGNING_PASSWORD=<its password> \
#     scripts/signing-key.sh
#
# Prints the certificate's SHA-1, which is what CODESIGN_IDENTITY wants (see
# scripts/package-macos.sh).
#
# It changes which keychains codesign looks in, so it runs in CI only. On your
# own Mac, Keychain Access makes and keeps such a key.
set -euo pipefail

die() {
	echo "signing-key: $*" >&2
	exit 1
}

[[ "$(uname -s)" == Darwin ]] || die "this is for a Mac"
[[ "${CI:-}" == true ]] || die "this is for a build machine that is thrown away; not for your Mac"
[[ -n "${SIGNING_KEY:-}" && -n "${SIGNING_PASSWORD:-}" ]] || die "SIGNING_KEY and SIGNING_PASSWORD are needed"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
base64 -D <<<"$SIGNING_KEY" >"$work/key.p12" || die "SIGNING_KEY is not base64"

keychain="${RUNNER_TEMP:-$HOME}/deskmage-signing.keychain-db"
password="$(/usr/bin/openssl rand -hex 24)"
security create-keychain -p "$password" "$keychain"
security set-keychain-settings "$keychain" # stays unlocked
security unlock-keychain -p "$password" "$keychain"
security import "$work/key.p12" -k "$keychain" -P "$SIGNING_PASSWORD" -T /usr/bin/codesign >&2 ||
	die "the key could not be read with that password"
# Lets codesign use it without a question that nobody is there to answer.
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
others=()
while IFS= read -r k; do
	others+=("$k")
done < <(security list-keychains -d user | sed -E 's/^ *"//; s/"$//')
security list-keychains -d user -s "$keychain" ${others[@]+"${others[@]}"}

sha1="$(security find-certificate -a -Z "$keychain" | awk '/^SHA-1/ { print $NF; exit }')"
[[ "$sha1" =~ ^[0-9A-F]{40}$ ]] || die "there is no certificate in it"
echo "$sha1"
