#!/usr/bin/env bash
set -euo pipefail

toolchain="$1"
shift
cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
export PATH="$cargo_bin:$PATH"

if ! command -v rustup >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs |
    sh -s -- -y --no-modify-path --profile minimal --default-toolchain none
fi

rustup toolchain install "$toolchain" --profile minimal --no-self-update "$@"
printf '%s\n' "$cargo_bin" >> "$GITHUB_PATH"
printf 'RUSTUP_TOOLCHAIN=%s\n' "$toolchain" >> "$GITHUB_ENV"
