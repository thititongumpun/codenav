#!/usr/bin/env bash
set -euo pipefail

REPO="thititongumpun/codenav"
PREFIX="${PREFIX:-${HOME:+$HOME/.local/bin}}"
FROM_SOURCE=0

for arg in "$@"; do
  case "$arg" in
    --from-source)
      FROM_SOURCE=1
      ;;
    -h|--help)
      echo "Usage: install.sh [--from-source]"
      echo "Installs codenav binaries (wire, twgrep, cw, lognav) into \${PREFIX:-\$HOME/.local/bin}."
      echo ""
      echo "Options:"
      echo "  --from-source  Build from a local checkout with cargo instead of downloading prebuilt binaries"
      exit 0
      ;;
    *)
      echo "Error: unknown option '$arg'" >&2
      exit 1
      ;;
  esac
done

if [ -z "$PREFIX" ]; then
  echo "Error: HOME is not set. Set PREFIX to the install directory and re-run." >&2
  exit 1
fi
while [ "$PREFIX" != "/" ] && [ "${PREFIX%/}" != "$PREFIX" ]; do
  PREFIX="${PREFIX%/}"
done

TMP_DIR=""
cleanup() {
  if [ -n "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
  rm -f "$PREFIX"/.codenav-new.$$.*
}
trap cleanup EXIT

SCRIPT_DIR=""
if [ -n "${BASH_SOURCE[0]:-}" ] && [ -f "${BASH_SOURCE[0]}" ]; then
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi

find_manifest() {
  local dir
  for dir in "$SCRIPT_DIR" "$PWD"; do
    if [ -n "$dir" ] && [ -f "$dir/Cargo.toml" ] && [ -d "$dir/crates/wire" ] && [ -d "$dir/crates/classwise" ]; then
      printf '%s\n' "$dir/Cargo.toml"
      return
    fi
  done
}

# Checks all new binaries before replacing any old one.
install_binaries() {
  local source_dir="$1" bin staged output
  mkdir -p "$PREFIX"

  for bin in wire twgrep cw lognav; do
    if [ ! -f "$source_dir/$bin" ]; then
      echo "Error: $source_dir/$bin was not produced. Nothing was replaced." >&2
      exit 1
    fi
    if [ -d "$PREFIX/$bin" ]; then
      echo "Error: $PREFIX/$bin is a directory. Nothing was replaced." >&2
      exit 1
    fi
    # Staged in $PREFIX so that mv is an atomic rename and a noexec temp dir does not matter.
    staged="$PREFIX/.codenav-new.$$.$bin"
    install -m 755 "$source_dir/$bin" "$staged"
    # stdin is this script under `curl | bash`; the binary must not read it.
    if ! output="$("$staged" --version </dev/null 2>&1)"; then
      echo "Error: the new $bin does not run on this machine. Nothing was replaced." >&2
      echo "  $output" >&2
      echo "Build from source instead:" >&2
      echo "  cargo install --git https://github.com/${REPO} wire twgrep classwise lognav" >&2
      exit 1
    fi
  done

  for bin in wire twgrep cw lognav; do
    # A rename gives the path a new inode; writing over the old file would trip the
    # macOS Apple Silicon code-signature cache (SIGKILL).
    mv -f "$PREFIX/.codenav-new.$$.$bin" "$PREFIX/$bin"
    echo "Installed $PREFIX/$bin"
  done
}

print_path_hint() {
  case ":$PATH:" in
    *":$PREFIX:"*|*":$PREFIX/:"*) ;;
    *)
      echo ""
      echo "Note: $PREFIX is not in your PATH. Add it to your shell profile:"
      echo "  export PATH=\"$PREFIX:\$PATH\""
      ;;
  esac
}

install_from_source() {
  local manifest="$1"
  local source_dir
  source_dir="$(dirname "$manifest")"
  local target_dir="${CARGO_TARGET_DIR:-$source_dir/target}"

  if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: 'cargo' not found in PATH." >&2
    echo "Install Rust and Cargo from https://rustup.rs/ and re-run this script." >&2
    exit 1
  fi

  echo "Building codenav release binaries (wire, twgrep, cw, lognav)..."
  cargo build --release --workspace --manifest-path "$manifest" --target-dir "$target_dir"

  install_binaries "$target_dir/release"
}

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os:$arch" in
    Linux:x86_64|Linux:amd64)
      printf '%s\n' "x86_64-unknown-linux-gnu"
      ;;
    Darwin:arm64)
      printf '%s\n' "aarch64-apple-darwin"
      ;;
    Darwin:x86_64)
      printf '%s\n' "x86_64-apple-darwin"
      ;;
    *)
      return 1
      ;;
  esac
}

compute_sha256() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
  else
    echo "Error: neither 'sha256sum' nor 'shasum' found in PATH." >&2
    exit 1
  fi
}

install_prebuilt() {
  local target="$1"
  local asset="codenav-${target}.tar.gz"
  local base_url="https://github.com/${REPO}/releases/latest/download"

  if ! command -v curl >/dev/null 2>&1; then
    echo "Error: 'curl' not found in PATH." >&2
    exit 1
  fi
  if ! command -v tar >/dev/null 2>&1; then
    echo "Error: 'tar' not found in PATH." >&2
    exit 1
  fi

  TMP_DIR="$(mktemp -d)"

  echo "Downloading ${asset}..."
  curl -fsSL "${base_url}/${asset}" -o "${TMP_DIR}/${asset}"
  curl -fsSL "${base_url}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

  local expected actual
  expected="$(awk -v file="$asset" '$2 == file || $2 == "*" file {print $1; exit}' "${TMP_DIR}/SHA256SUMS.txt")"
  if [ -z "$expected" ]; then
    echo "Error: checksum entry for ${asset} not found in SHA256SUMS.txt." >&2
    exit 1
  fi

  actual="$(compute_sha256 "${TMP_DIR}/${asset}")"
  if [ "$actual" != "$expected" ]; then
    echo "Error: SHA-256 mismatch for ${asset}." >&2
    echo "  expected: $expected" >&2
    echo "  actual:   $actual" >&2
    exit 1
  fi
  echo "Verified SHA-256 for ${asset}"

  tar -xzf "${TMP_DIR}/${asset}" -C "$TMP_DIR" wire twgrep cw lognav

  install_binaries "$TMP_DIR"
}

MANIFEST="$(find_manifest || true)"

if [ "$FROM_SOURCE" -eq 1 ]; then
  if [ -z "$MANIFEST" ]; then
    echo "Error: --from-source requires a local codenav checkout (no codenav Cargo.toml here)." >&2
    echo "Clone https://github.com/${REPO}.git and re-run ./install.sh --from-source." >&2
    exit 1
  fi
  install_from_source "$MANIFEST"
elif TARGET="$(detect_target)"; then
  install_prebuilt "$TARGET"
elif [ -n "$MANIFEST" ]; then
  echo "No prebuilt binary for $(uname -s)/$(uname -m); building from source..."
  install_from_source "$MANIFEST"
else
  echo "Error: no prebuilt binary available for $(uname -s)/$(uname -m)." >&2
  echo "Install from source with:" >&2
  echo "  cargo install --git https://github.com/${REPO} wire twgrep classwise lognav" >&2
  exit 1
fi

print_path_hint

echo ""
echo "Done! Verify with:"
echo "  wire --version && twgrep --version && cw --version && lognav --version"
