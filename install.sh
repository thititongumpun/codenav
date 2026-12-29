#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${PREFIX:-$HOME/.local/bin}"
TARGET_DIR="${CARGO_TARGET_DIR:-$SCRIPT_DIR/target}"

if ! command -v cargo >/dev/null 2>&1; then
  echo "Error: 'cargo' not found in PATH." >&2
  echo "Install Rust and Cargo from https://rustup.rs/ and re-run this script." >&2
  exit 1
fi

mkdir -p "$PREFIX"

echo "Building codenav release binaries (wire, twgrep, cw)..."
cargo build --release --workspace --manifest-path "$SCRIPT_DIR/Cargo.toml"

for bin in wire twgrep cw; do
  # Remove existing binary first to avoid macOS Apple Silicon code-signature cache SIGKILL
  rm -f "$PREFIX/$bin"
  install -m 755 "$TARGET_DIR/release/$bin" "$PREFIX/$bin"
  echo "Installed $PREFIX/$bin"
done

case ":$PATH:" in
  *":$PREFIX:"*) ;;
  *)
    echo ""
    echo "Note: $PREFIX is not in your PATH. Add it to your shell profile:"
    echo "  export PATH=\"$PREFIX:\$PATH\""
    ;;
esac

echo ""
echo "Done! Verify with:"
echo "  wire --version && twgrep --version && cw --version"
