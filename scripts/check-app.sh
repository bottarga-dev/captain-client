#!/bin/sh
# Checks that the menu bar app compiles for a Mac, on a computer that is not one.
# A few of its parts compile a little C or Objective-C while building. Checking needs none of that code,
# so a stand-in compiler writes empty files in its place. This cannot build the app, only check it.
set -eu
cd "$(dirname "$0")/../crates/app"
tools=$(mktemp -d)
trap 'rm -rf "$tools"' EXIT
cat > "$tools/cc" <<'EOF'
#!/bin/sh
out=""; while [ $# -gt 0 ]; do [ "$1" = "-o" ] && out="$2"; shift; done
[ -n "$out" ] && : > "$out"; exit 0
EOF
cat > "$tools/ar" <<'EOF'
#!/bin/sh
for a in "$@"; do case "$a" in *.a) : > "$a";; esac; done; exit 0
EOF
chmod +x "$tools/cc" "$tools/ar"
rustup target add aarch64-apple-darwin >/dev/null 2>&1 || true
CC_aarch64_apple_darwin="$tools/cc" CXX_aarch64_apple_darwin="$tools/cc" AR_aarch64_apple_darwin="$tools/ar" \
  RUSTFLAGS="-D warnings" cargo check --locked --target aarch64-apple-darwin
