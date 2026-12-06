#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: install-local.sh [OPTIONS]

Build (unless skipped) and install RuneShell locally for the current user,
configure the systemd user service, disable Quickshell's omarchy.bar plugin,
and rebind Hyprland SUPER + SPACE to RuneShell's embedded Start Menu.

Options:
  --dry-run          Print every planned action without modifying disk or invoking services
  --skip-build       Skip `cargo build --release` and use existing target/release/runeshell
  --binary <path>    Install binary from <path> instead of building
  -h, --help         Show this help message

Environment overrides:
  BIN_DIR            Target binary directory (default: $HOME/.local/bin)
  XDG_CONFIG_HOME    Config root (default: $HOME/.config)
  XDG_DATA_HOME      Data root (default: $HOME/.local/share)
  XDG_STATE_HOME     State root (default: $HOME/.local/state)
  OMARCHY_PATH       Omarchy installation root (default: /usr/share/omarchy)
EOF
}

dry_run=0
skip_build=0
binary_override=""

while (($# > 0)); do
  case "$1" in
    --dry-run)
      dry_run=1
      shift
      ;;
    --skip-build)
      skip_build=1
      shift
      ;;
    --binary)
      if (($# < 2)) || [[ -z "$2" ]]; then
        printf 'error: --binary requires a non-empty path argument\n' >&2
        exit 2
      fi
      binary_override="$2"
      shift 2
      ;;
    --binary=*)
      binary_override="${1#--binary=}"
      if [[ -z "$binary_override" ]]; then
        printf 'error: --binary requires a non-empty path argument\n' >&2
        exit 2
      fi
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'error: unknown option: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd -P)"

bin_dir="${BIN_DIR:-$HOME/.local/bin}"
config_home="${XDG_CONFIG_HOME:-$HOME/.config}"
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
state_home="${XDG_STATE_HOME:-$HOME/.local/state}"
omarchy_path="${OMARCHY_PATH:-/usr/share/omarchy}"

bin_path="$bin_dir/runeshell"
startmenu_link="$bin_dir/omarchy-startmenu"
data_dir="$data_home/runeshell"
extensions_dest="$data_dir/extensions"
types_dest="$data_dir/types/runeshell.d.luau"
unit_dir="$config_home/systemd/user"
unit_dest="$unit_dir/runeshell.service"
shell_json="$config_home/omarchy/shell.json"
default_shell="$omarchy_path/config/omarchy/shell.json"
bar_off_toggle="$state_home/omarchy/toggles/bar-off"
bindings_file="$config_home/hypr/bindings.lua"

extensions_src="$REPO_ROOT/extensions"
types_src="$REPO_ROOT/types/runeshell.d.luau"
service_template="$REPO_ROOT/systemd/runeshell.service"

if [[ -n "$binary_override" ]]; then
  source_binary="$binary_override"
else
  source_binary="$REPO_ROOT/target/release/runeshell"
fi

CLEANUP_PATHS=()
cleanup() {
  local p
  for p in "${CLEANUP_PATHS[@]}"; do
    if [[ -n "$p" && -e "$p" ]]; then
      rm -rf "$p"
    fi
  done
}
trap cleanup EXIT

log() {
  printf '%s\n' "$*"
}

dry() {
  printf '[dry-run] %s\n' "$*"
}

# 1. Build release binary unless --skip-build or --binary was passed.
if [[ -z "$binary_override" && "$skip_build" -eq 0 ]]; then
  if ((dry_run)); then
    dry "Would run: cargo build --release (in $REPO_ROOT)"
  else
    log "Building release binary..."
    (cd "$REPO_ROOT" && cargo build --release)
  fi
fi

# Validate required source assets when performing a real install.
if ((!dry_run)); then
  if [[ ! -f "$source_binary" ]]; then
    printf 'error: runeshell binary not found at %s\n' "$source_binary" >&2
    printf 'hint: run `cargo build --release` or pass `--binary <path>`\n' >&2
    exit 1
  fi
  if [[ ! -d "$extensions_src" ]]; then
    printf 'error: bundled extensions directory not found at %s\n' "$extensions_src" >&2
    exit 1
  fi
  if [[ ! -f "$types_src" ]]; then
    printf 'error: Luau type definitions not found at %s\n' "$types_src" >&2
    exit 1
  fi
  if [[ ! -f "$service_template" ]]; then
    printf 'error: systemd service template not found at %s\n' "$service_template" >&2
    exit 1
  fi
  if ! command -v jq >/dev/null 2>&1; then
    printf 'error: `jq` is required to update %s\n' "$shell_json" >&2
    exit 1
  fi
fi

# 2. Install runeshell binary and omarchy-startmenu multi-call symlink.
if ((dry_run)); then
  dry "Would install binary: $source_binary -> $bin_path (0755)"
  dry "Would create symlink: $startmenu_link -> $bin_path"
else
  log "Installing binary to $bin_path"
  install -Dm755 "$source_binary" "$bin_path"
  log "Creating symlink $startmenu_link -> $bin_path"
  ln -sfn "$bin_path" "$startmenu_link"
fi

# 3. Sync bundled extensions (removing stale bundled files without touching user overrides)
#    and install Luau type definitions.
if ((dry_run)); then
  dry "Would sync bundled extensions: $extensions_src -> $extensions_dest (preserving $config_home/runeshell/extensions)"
  dry "Would install Luau types: $types_src -> $types_dest (0644)"
else
  log "Syncing bundled extensions to $extensions_dest"
  install -d "$data_dir"
  tmp_ext="$(mktemp -d "$data_dir/extensions.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_ext")
  cp -a "$extensions_src/." "$tmp_ext/"
  rm -rf "$extensions_dest"
  mv "$tmp_ext" "$extensions_dest"

  log "Installing Luau type definitions to $types_dest"
  install -Dm644 "$types_src" "$types_dest"
fi

# 4. Stop & disable standalone omarchy-startmenu.service if present.
if ((dry_run)); then
  dry "Would run: systemctl --user disable --now omarchy-startmenu.service"
else
  log "Disabling standalone omarchy-startmenu.service (if present)"
  systemctl --user disable --now omarchy-startmenu.service 2>/dev/null || true
fi

# 5. Render systemd/runeshell.service into $XDG_CONFIG_HOME/systemd/user/runeshell.service.
if ((dry_run)); then
  dry "Would render $service_template (@BIN@=$bin_path, @EXTENSIONS_DIR@=$extensions_dest) -> $unit_dest"
else
  log "Rendering systemd user unit to $unit_dest"
  install -d "$unit_dir"
  tmp_unit="$(mktemp "$unit_dir/runeshell.service.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_unit")
  RENDER_BIN="$bin_path" RENDER_EXT_DIR="$extensions_dest" awk '
    function replace_all(str, needle, repl,    idx, out, nlen) {
      out = ""
      nlen = length(needle)
      while ((idx = index(str, needle)) > 0) {
        out = out substr(str, 1, idx - 1) repl
        str = substr(str, idx + nlen)
      }
      return out str
    }
    {
      line = replace_all($0, "@BIN@", ENVIRON["RENDER_BIN"])
      line = replace_all(line, "@EXTENSIONS_DIR@", ENVIRON["RENDER_EXT_DIR"])
      print line
    }
  ' "$service_template" > "$tmp_unit"
  chmod 0644 "$tmp_unit"
  if [[ ! -f "$unit_dest" ]] || ! cmp -s "$unit_dest" "$tmp_unit"; then
    mv "$tmp_unit" "$unit_dest"
  fi
fi

# 6. Disable Quickshell's omarchy.bar in shell.json and clear bar-off toggle.
if ((dry_run)); then
  if [[ ! -f "$shell_json" ]]; then
    dry "Would initialize $shell_json from $default_shell (or empty JSON if absent)"
  fi
  dry "Would ensure \"omarchy.bar\" is present in .disabledPlugins in $shell_json"
  dry "Would remove $bar_off_toggle if present"
else
  log "Updating $shell_json to disable Quickshell omarchy.bar"
  install -d "$(dirname "$shell_json")"
  if [[ ! -f "$shell_json" ]]; then
    if [[ -f "$default_shell" ]]; then
      install -Dm644 "$default_shell" "$shell_json"
    else
      printf '{}\n' > "$shell_json"
    fi
  fi
  tmp_shell="$(mktemp "$shell_json.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_shell")
  jq '
    def dedup: reduce .[] as $item ([]; if index($item) then . else . + [$item] end);
    .disabledPlugins = (
      ((if (.disabledPlugins | type) == "array" then .disabledPlugins else [] end) + ["omarchy.bar"])
      | dedup
    )
  ' "$shell_json" > "$tmp_shell"
  if ! cmp -s "$shell_json" "$tmp_shell"; then
    mv "$tmp_shell" "$shell_json"
  fi

  if [[ -e "$bar_off_toggle" ]]; then
    log "Removing bar-off toggle $bar_off_toggle"
    rm -f "$bar_off_toggle"
  fi
fi

# 7. Reload systemd user daemon and enable/restart runeshell.service.
if ((dry_run)); then
  dry "Would run: systemctl --user daemon-reload"
  dry "Would run: systemctl --user enable --now runeshell.service"
  dry "Would run: systemctl --user restart runeshell.service"
else
  log "Enabling and restarting runeshell.service"
  systemctl --user daemon-reload
  systemctl --user enable --now runeshell.service
  systemctl --user restart runeshell.service
fi

# 8. Restart Omarchy shell so Quickshell drops its bar cleanly.
if ((dry_run)); then
  dry "Would run: omarchy-restart-shell (if available)"
else
  if command -v omarchy-restart-shell >/dev/null 2>&1; then
    log "Restarting Omarchy shell"
    omarchy-restart-shell >/dev/null 2>&1 || true
  fi
fi

# 9. Wire Hyprland SUPER + SPACE in bindings.lua.
old_start_marker="-- omarchy-startmenu: super-space start"
old_end_marker="-- omarchy-startmenu: super-space end"
start_marker="-- runeshell: bindings start"
end_marker="-- runeshell: bindings end"

escaped_bin="${bin_path//\\/\\\\}"
escaped_bin="${escaped_bin//\"/\\\"}"

if ((dry_run)); then
  dry "Would update $bindings_file to replace old startmenu/runeshell blocks and bind SUPER + SPACE -> $bin_path ipc call shell toggle-launcher"
  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
    dry "Would run: hyprctl reload && hyprctl configerrors"
  fi
else
  log "Wiring SUPER + SPACE in $bindings_file"
  install -d "$(dirname "$bindings_file")"
  touch "$bindings_file"

  tmp_bind="$(mktemp "$bindings_file.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_bind")

  awk \
    -v s1="$old_start_marker" -v e1="$old_end_marker" \
    -v s2="$start_marker" -v e2="$end_marker" '
    $0 == s1 { skipping = 1; next }
    $0 == e1 { if (skipping == 1) { skipping = 0; next } }
    $0 == s2 { skipping = 2; next }
    $0 == e2 { if (skipping == 2) { skipping = 0; next } }
    !skipping { lines[++n] = $0 }
    END {
      while (n > 0 && lines[n] == "") n--
      for (i = 1; i <= n; i++) print lines[i]
      if (n > 0) print ""
    }
  ' "$bindings_file" > "$tmp_bind"

  cat >> "$tmp_bind" <<EOF
$start_marker
o.rebind("SUPER + SPACE", "Start menu", "$escaped_bin ipc call shell toggle-launcher")
$end_marker
EOF

  if ! cmp -s "$bindings_file" "$tmp_bind"; then
    mv "$tmp_bind" "$bindings_file"
  fi

  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]] && command -v hyprctl >/dev/null 2>&1; then
    log "Reloading Hyprland configuration"
    hyprctl reload >/dev/null
    errors="$(hyprctl configerrors 2>/dev/null || true)"
    if [[ -n "${errors//[[:space:]]/}" ]]; then
      printf 'Hyprland config errors after rebinding SUPER + SPACE:\n%s\n' "$errors" >&2
      exit 1
    fi
  fi
fi

if ((dry_run)); then
  dry "Dry run complete; no changes were made."
else
  log "RuneShell installed successfully."
fi
