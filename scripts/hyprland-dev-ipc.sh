#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
runtime_base="${XDG_RUNTIME_DIR:-/tmp}"
pointer_file="$runtime_base/runeshell-dev.socket"

if [[ -n "${RUNESHELL_SOCKET:-}" ]]; then
  socket_path="$RUNESHELL_SOCKET"
elif [[ -f "$pointer_file" ]]; then
  socket_path="$(cat "$pointer_file")"
else
  echo "No active nested Hyprland dev socket found ($pointer_file)." >&2
  echo "Start one first with: mise run hypr-dev" >&2
  exit 1
fi

bin="$repo_root/target/debug/runeshell"
if [[ ! -x "$bin" ]]; then
  bin="$repo_root/target/release/runeshell"
fi

if [[ -x "$bin" ]]; then
  exec "$bin" ipc --socket "$socket_path" "$@"
else
  exec cargo run --quiet --manifest-path "$repo_root/Cargo.toml" -- ipc --socket "$socket_path" "$@"
fi
