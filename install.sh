#!/usr/bin/env bash
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local/bin}"
mkdir -p "$PREFIX"

echo "Building codenav release binaries (wire, twgrep, cw)..."
cargo build --release --workspace

for bin in wire twgrep cw; do
  install -m 755 "target/release/$bin" "$PREFIX/$bin"
  echo "Installed $PREFIX/$bin"
done

echo ""
echo "Done! Verify with:"
echo "  wire --version && twgrep --version && cw --version"
