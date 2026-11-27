#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Install seekertui from this source checkout.

Usage: ./install.sh [--prefix DIR] [--offline] [--help]

Options:
  --prefix DIR  Install into DIR/bin (default: ~/.local)
  --offline     Build with Cargo's offline mode
  --help        Show this help

Requires Rust and Cargo. Local slskd setup is available in seekertui and
requires Docker; you can also connect to an existing slskd instance.
EOF
}

prefix="${HOME}/.local"
offline=0
while (($#)); do
  case "$1" in
    --prefix)
      if (($# < 2)); then echo "error: --prefix requires a directory" >&2; exit 2; fi
      prefix="$2"
      shift 2
      ;;
    --offline)
      offline=1
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: Cargo is required. Install Rust from https://rustup.rs/" >&2
  exit 1
fi

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
build_args=(build --release)
if ((offline)); then build_args+=(--offline); fi

echo "Building seekertui..."
cargo "${build_args[@]}" --manifest-path "${script_dir}/Cargo.toml"

install_dir="${prefix%/}/bin"
mkdir -p "$install_dir"
install -m 0755 "${script_dir}/target/release/seekertui" "${install_dir}/seekertui"

echo "Installed seekertui to ${install_dir}/seekertui"
case ":${PATH}:" in
  *":${install_dir}:"*) ;;
  *) echo "Add this directory to PATH if needed: ${install_dir}" ;;
esac
echo "Run: seekertui"
