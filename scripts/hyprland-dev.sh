#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
base_config="$repo_root/dev/hyprland/hyprland-dev.conf"

build_profile="debug"
do_build=1
floating=0
theme_arg=""
resolution="${RUNESHELL_DEV_RES:-1440x900@60}"
launcher_bin="${RUNESHELL_LAUNCHER_BIN:-}"
disable_launcher=0
hokum_bin="${RUNESHELL_HOKUM_BIN:-}"
disable_hokum=0

usage() {
  cat <<'EOF'
Usage: scripts/hyprland-dev.sh [options]

Launches an isolated, windowed development instance of Hyprland (Aquamarine WL-1)
with its own private D-Bus session hosting runeshell, ../startmenu-concept
(omarchy-startmenu), and Anomalyco's Hokum (notifications, sound, Bluetooth).

Options:
  --release              Build and run the release binary instead of debug
  --no-build             Skip `cargo build` and use the existing binary
  --floating             Start the status bar in floating island mode
  --theme <id|omarchy>   Override the initial theme source
  --res <WxH@Hz>         Nested Hyprland window mode (default: 1440x900@60)
  --launcher-bin <path>  Explicit path to the omarchy-startmenu binary
  --no-launcher          Do not launch the co-hosted startmenu-concept daemon
  --hokum-bin <path>     Explicit path to the hokum binary
  --no-hokum             Do not launch Hokum notification/control center service
  -h, --help             Show this help text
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
    --launcher-bin)
      shift
      if (( $# == 0 )); then
        echo "--launcher-bin requires a binary path" >&2
        exit 2
      fi
      launcher_bin="$1"
      ;;
    --no-launcher) disable_launcher=1 ;;
    --hokum-bin)
      shift
      if (( $# == 0 )); then
        echo "--hokum-bin requires a binary path" >&2
        exit 2
      fi
      hokum_bin="$1"
      ;;
    --no-hokum) disable_hokum=1 ;;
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
launcher_socket="$dev_dir/startmenu.sock"
pointer_file="$runtime_base/runeshell-dev.socket"

if (( disable_launcher )); then
  launcher_bin=""
elif [[ -z "$launcher_bin" ]]; then
  for candidate in \
    "$repo_root/../startmenu-concept/target/release/omarchy-startmenu" \
    "$repo_root/../startmenu-concept/target/debug/omarchy-startmenu"
  do
    if [[ -x "$candidate" ]]; then
      launcher_bin="$candidate"
      break
    fi
  done
  if [[ -z "$launcher_bin" ]] && command -v omarchy-startmenu >/dev/null 2>&1; then
    launcher_bin="$(command -v omarchy-startmenu)"
  fi
fi

if [[ -n "$launcher_bin" && ! -x "$launcher_bin" ]]; then
  echo "Specified launcher binary is not executable: $launcher_bin" >&2
  exit 1
fi

hokum_config_home=""
if (( disable_hokum )); then
  hokum_bin=""
elif [[ -z "$hokum_bin" ]]; then
  for candidate in \
    "$repo_root/.cache/hokum/hokum" \
    "$repo_root/../hokum/target/release/hokum" \
    "$repo_root/../hokum/target/debug/hokum"
  do
    if [[ -x "$candidate" ]]; then
      hokum_bin="$candidate"
      break
    fi
  done
  if [[ -z "$hokum_bin" ]] && command -v hokum >/dev/null 2>&1; then
    hokum_bin="$(command -v hokum)"
  fi
fi

if [[ -n "$hokum_bin" ]]; then
  if [[ ! -x "$hokum_bin" ]]; then
    echo "Specified hokum binary is not executable: $hokum_bin" >&2
    exit 1
  fi
  hokum_config_home="$dev_dir/hokum-config"
  mkdir -p "$hokum_config_home/hokum/themes"
  cp "$repo_root/dev/hokum/config.kdl" "$hokum_config_home/hokum/config.kdl"
  cp "$repo_root/dev/hokum/themes/runeshell.kdl" "$hokum_config_home/hokum/themes/runeshell.kdl"
fi

cleanup() {
  if [[ -f "$pointer_file" ]] && [[ "$(cat "$pointer_file" 2>/dev/null || true)" == "$dev_socket" ]]; then
    rm -f "$pointer_file"
  fi
  rm -rf "$dev_dir"
}
trap cleanup EXIT INT TERM

printf '%s\n' "$dev_socket" > "$pointer_file"

launch_cfg="$base_config"
if [[ "$resolution" != "1440x900@60" ]]; then
  launch_cfg="$dev_dir/hyprland-dev-override.conf"
  cat > "$launch_cfg" <<EOF
source = $base_config
monitor = WL-1, $resolution, 0x0, 1
EOF
fi

extra_flags=""
if (( floating )); then
  extra_flags+=" --floating"
fi
if [[ -n "$theme_arg" ]]; then
  extra_flags+=" --theme $theme_arg"
fi

cat <<EOF
Starting isolated nested Hyprland dev instance:
  Config:     $launch_cfg
  Binary:     $runeshell_bin
  IPC socket: $dev_socket
  Launcher:   ${launcher_bin:-"(disabled/not found — build ../startmenu-concept)"}
  L-Socket:   ${launcher_bin:+$launcher_socket}
  Hokum:      ${hokum_bin:-"(disabled/not found — run mise run fetch-hokum)"}
  Terminal:   $terminal_bin
  Keybinds:   Alt+Space Start Menu | Alt+Shift+Space All Apps | Alt+D Quick Panel
              Alt+N Hokum Notif    | Alt+V Sound | Alt+B BT   | Alt+Shift+N Test Card
              Alt+, Dismiss | Alt+Ctrl+, DND | Alt+1..5 WS    | Alt+Shift+E quit
  Host IPC:   mise run hypr-ipc -- status
              mise run hypr-ipc -- call shell test-notification
EOF

hypr_cmd=(Hyprland --config "$launch_cfg")
if command -v dbus-run-session >/dev/null 2>&1; then
  hypr_cmd=(dbus-run-session -- "${hypr_cmd[@]}")
fi

# Unset host compositor session identifiers so Aquamarine opens a clean nested window with a
# private D-Bus session (allowing Hokum to own org.freedesktop.Notifications without touching the
# host desktop).
env \
  -u HYPRLAND_INSTANCE_SIGNATURE \
  -u HYPRLAND_CMD \
  -u SWAYSOCK \
  -u I3SOCK \
  RUNESHELL_BIN="$runeshell_bin" \
  RUNESHELL_SOCKET="$dev_socket" \
  RUNESHELL_LAUNCHER_BIN="$launcher_bin" \
  RUNESHELL_LAUNCHER_SOCKET="${launcher_bin:+$launcher_socket}" \
  RUNESHELL_HOKUM_BIN="$hokum_bin" \
  RUNESHELL_HOKUM_CONFIG_HOME="$hokum_config_home" \
  RUNESHELL_FLAGS="$extra_flags" \
  RUNESHELL_TERMINAL="$terminal_bin" \
  RUST_LOG="${RUST_LOG:-runeshell=info,runeshell_core=info,runeshell_services=info}" \
  "${hypr_cmd[@]}"
