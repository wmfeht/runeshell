#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
base_config="$repo_root/dev/hyprland/hyprland-dev.lua"

build_profile="debug"
do_build=1
floating=0
theme_arg=""
resolution="${RUNESHELL_DEV_RES:-1440x900@60}"
extensions_dir="${RUNESHELL_EXTENSIONS_DIR:-$repo_root/extensions}"

usage() {
  cat <<'EOF'
Usage: scripts/hyprland-dev.sh [options]

Launches an isolated, windowed development instance of Hyprland (Aquamarine WAYLAND-1)
with its own private D-Bus session hosting the single unified `runeshell daemon`
(Luau bar, panels, native notifications, HUD, in-process Start Menu, Unified Settings).

Options:
  --release                  Build and run the release binary instead of debug
  --no-build                 Skip `cargo build` and use the existing binary
  --floating                 Start the status bar in floating island mode
  --theme <id|omarchy>       Override the initial theme source
  --res <WxH@Hz>             Nested Hyprland window mode (default: 1440x900@60)
  --extensions-dir <path>    Bundled .luau extensions dir (default: ./extensions)
  -h, --help                 Show this help text
EOF
}

while (( $# > 0 )); do
  case "$1" in
    --release) build_profile="release" ;;
    --no-build) do_build=0 ;;
    --floating) floating=1 ;;
    --theme)
      shift
      if (( $# == 0 )); then
        echo "--theme requires an argument" >&2
        exit 2
      fi
      theme_arg="$1"
      ;;
    --res)
      shift
      if (( $# == 0 )); then
        echo "--res requires a mode such as 1440x900@60" >&2
        exit 2
      fi
      resolution="$1"
      ;;
    --extensions-dir)
      shift
      if (( $# == 0 )); then
        echo "--extensions-dir requires a directory path" >&2
        exit 2
      fi
      extensions_dir="$1"
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

if ! command -v Hyprland >/dev/null 2>&1; then
  echo "Hyprland binary not found in PATH." >&2
  exit 1
fi

if [[ -z "${WAYLAND_DISPLAY:-}" && -z "${DISPLAY:-}" ]]; then
  echo "No parent WAYLAND_DISPLAY or DISPLAY detected. Run from a graphical session to open a nested Hyprland window." >&2
  exit 1
fi

if (( do_build )); then
  if [[ "$build_profile" == "release" ]]; then
    cargo build --release --manifest-path "$repo_root/Cargo.toml"
  else
    cargo build --manifest-path "$repo_root/Cargo.toml"
  fi
fi

runeshell_bin="$repo_root/target/$build_profile/runeshell"
if [[ ! -x "$runeshell_bin" ]]; then
  echo "Expected runeshell binary at $runeshell_bin" >&2
  exit 1
fi

if [[ ! -d "$extensions_dir" ]]; then
  echo "Bundled extensions directory not found: $extensions_dir" >&2
  exit 1
fi

terminal_bin="${RUNESHELL_TERMINAL:-}"
if [[ -z "$terminal_bin" ]]; then
  for candidate in foot kitty ghostty alacritty; do
    if command -v "$candidate" >/dev/null 2>&1; then
      terminal_bin="$candidate"
      break
    fi
  done
fi
terminal_bin="${terminal_bin:-foot}"

runtime_base="${XDG_RUNTIME_DIR:-/tmp}"
dev_dir="$(mktemp -d "$runtime_base/runeshell-hypr-dev.XXXXXX")"
dev_socket="$dev_dir/runeshell.sock"
pointer_file="$runtime_base/runeshell-dev.socket"

cleanup() {
  if [[ -f "$pointer_file" ]] && [[ "$(cat "$pointer_file" 2>/dev/null || true)" == "$dev_socket" ]]; then
    rm -f "$pointer_file"
  fi
  rm -rf "$dev_dir"
}
trap cleanup EXIT INT TERM

printf '%s\n' "$dev_socket" > "$pointer_file"

launch_cfg="$base_config"

cat <<EOF
Starting isolated nested Hyprland dev instance:
  Config:     $launch_cfg
  Resolution: $resolution
  Binary:     $runeshell_bin (unified daemon + embedded Start Menu)
  Extensions: $extensions_dir
  IPC socket: $dev_socket
  Terminal:   $terminal_bin
  Keybinds:   Alt+Space Start Menu | Alt+Shift+Space All Apps | Alt+S Unified Settings
              Alt+D Quick Panel    | Alt+T Theme | Alt+F Float | Alt+R Reload
              Alt+N Notif Center   | Alt+V Sound | Alt+B BT   | Alt+Shift+N Test Card
              Alt+, Dismiss | Alt+Ctrl+, DND | Alt+1..5 WS    | Alt+Shift+E quit
  Host IPC:   mise run hypr-ipc -- status
              mise run hypr-ipc -- call shell settings
              mise run hypr-ipc -- call omarchy.clock toggle
EOF

hypr_cmd=(Hyprland --config "$launch_cfg")
if command -v dbus-run-session >/dev/null 2>&1; then
  hypr_cmd=(dbus-run-session -- "${hypr_cmd[@]}")
fi

# Unset host compositor session identifiers so Aquamarine opens a clean nested window with a
# private D-Bus session (allowing runeshell to own org.freedesktop.Notifications without touching
# the host desktop).
env \
  -u HYPRLAND_INSTANCE_SIGNATURE \
  -u HYPRLAND_CMD \
  -u SWAYSOCK \
  -u I3SOCK \
  RUNESHELL_DEV_RES="$resolution" \
  RUNESHELL_BIN="$runeshell_bin" \
  RUNESHELL_SOCKET="$dev_socket" \
  RUNESHELL_EXTENSIONS_DIR="$extensions_dir" \
  RUNESHELL_FLOATING="$floating" \
  RUNESHELL_THEME="$theme_arg" \
  RUNESHELL_TERMINAL="$terminal_bin" \
  RUST_LOG="${RUST_LOG:-runeshell=info,runeshell_core=info,runeshell_services=info,runeshell_luau=info}" \
  "${hypr_cmd[@]}"
