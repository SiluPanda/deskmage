#!/usr/bin/env bash
# Type-check and lint the whole workspace for another OS, from this machine.
#
#   scripts/xcheck.sh x86_64-unknown-linux-gnu
#   scripts/xcheck.sh x86_64-pc-windows-msvc
#
# rustc compiles every Rust crate (ours and every dependency) for the target
# up to code generation: types, borrows, cfg gates and lints, with warnings
# as errors. It does not link, so it needs no target linker. A warning from
# cargo itself (an unused dependency, say) fails it too.
#
# What it does NOT do: compile the C inside -sys crates (aws-lc-sys, under
# rustls). There is no C toolchain for the target here, so a stand-in
# compiler writes empty objects, into a separate target directory
# (target/xcheck) that nothing ever links against. The CI matrix builds and
# tests natively on Linux and Windows, C included.
set -euo pipefail

target="${1:?usage: scripts/xcheck.sh <target-triple>}"
root="$(cd "$(dirname "$0")/.." && pwd)"
dir="$root/target/xcheck"
bin="$dir/stub-bin"
mkdir -p "$bin"

# The stand-in C compiler: an empty file wherever an output is asked for.
cat > "$bin/cc" <<'EOF'
#!/usr/bin/env bash
out="" prev=""
for a in "$@"; do
  case "$a" in
    -E) exit 0 ;;                      # preprocess only: nothing to say
    --version|-v|-V|-dumpversion) echo "xcheck stand-in 1.0"; exit 0 ;;
    -o) ;;
    -o*) out="${a#-o}" ;;
    /Fo*|-Fo*) out="${a#?Fo}" ;;
  esac
  [ "$prev" = "-o" ] && out="$a"
  prev="$a"
done
if [ -n "$out" ]; then mkdir -p "$(dirname "$out")"; : > "$out"; fi
exit 0
EOF

# The stand-in archiver: an empty archive (GNU `ar cq x.a ...` or MSVC
# `lib -out:x.lib ...`).
cat > "$bin/ar" <<'EOF'
#!/usr/bin/env bash
out=""
for a in "$@"; do
  case "$a" in
    /OUT:*|-out:*|-OUT:*) out="${a#*:}" ;;
  esac
done
if [ -z "$out" ] && [ $# -ge 2 ]; then
  case "$1" in
    *c*|*r*|*q*) out="$2" ;;
  esac
fi
if [ -n "$out" ]; then mkdir -p "$(dirname "$out")"; printf '!<arch>\n' > "$out"; fi
exit 0
EOF
chmod +x "$bin/cc" "$bin/ar"

var="$(echo "$target" | tr '-' '_')"
export "CC_$var=$bin/cc" "CXX_$var=$bin/cc" "AR_$var=$bin/ar"
# aws-lc-sys on Windows x86-64 assembles with NASM, or links the prebuilt
# objects it ships; there is no NASM here.
export AWS_LC_SYS_PREBUILT_NASM=1
# A one-off check: no incremental caches (gigabytes on a small disk).
export CARGO_INCREMENTAL=0

# Run a cargo command; fail on its errors, and on any warning it prints.
run() {
  echo "==> cargo $*"
  local log="$dir/last.log"
  if ! cargo "$@" 2>&1 | tee "$log"; then
    exit 1
  fi
  if grep -q '^warning' "$log"; then
    echo "xcheck: cargo printed warnings (above)" >&2
    exit 1
  fi
}

run check --workspace --all-targets --target "$target" --target-dir "$dir" --quiet
run clippy --workspace --all-targets --all-features --target "$target" --target-dir "$dir" --quiet -- -D warnings
echo "==> $target: every Rust crate type-checks and lints clean, no warnings (C in -sys crates not compiled here; see the header)"
