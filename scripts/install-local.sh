#!/usr/bin/env bash
set -euo pipefail
shopt -u patsub_replacement 2>/dev/null || true

usage() {
  cat <<'EOF'
Usage: install-local.sh [OPTIONS]

Build (unless skipped) and install RuneShell locally for the current user,
configure the systemd user service, take over org.freedesktop.Notifications
(masking hokum.service and installing RuneShell D-Bus activation), install
the bundled Hyprland key-visualizer hook, cut over to Quickshell-free mode by
default (or preserve side-by-side Quickshell coexistence with --keep-quickshell),
clean shell.json for first-party runeshell.* extensions, and rebind Hyprland
shortcuts.

Options:
  --dry-run          Print every planned action without modifying disk or invoking services
  --skip-build       Skip `cargo build --release` and use existing target/release/runeshell
  --binary <path>    Install binary from <path> instead of building
  --keep-quickshell  Preserve side-by-side Quickshell coexistence using local.runeshell-bar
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
keep_quickshell=0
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
    --keep-quickshell)
      keep_quickshell=1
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
launch_shell_shim="$bin_dir/omarchy-launch-shell"
restart_shell_shim="$bin_dir/omarchy-restart-shell"
data_dir="$data_home/runeshell"
state_dir="$state_home/runeshell"
hokum_was_enabled_marker="$state_dir/hokum-was-enabled"
dbus_services_dir="$data_home/dbus-1/services"
hokum_dbus_service="$dbus_services_dir/app.hokum.Notifications.service"
hokum_dbus_backup="$dbus_services_dir/app.hokum.Notifications.service.runeshell-bak"
runeshell_dbus_service="$dbus_services_dir/org.runeshell.Notifications.service"
extensions_dest="$data_dir/extensions"
types_dest="$data_dir/types/runeshell.d.luau"
hooks_dest_dir="$data_dir/hooks"
key_visualizer_hook_dest="$hooks_dest_dir/key-visualizer.lua"
unit_dir="$config_home/systemd/user"
unit_dest="$unit_dir/runeshell.service"
shell_json="$config_home/omarchy/shell.json"
default_shell="$omarchy_path/config/omarchy/shell.json"
omarchy_plugins_dir="$config_home/omarchy/plugins"
quickshell_bar_id="local.runeshell-bar"
quickshell_bar_dest="$omarchy_plugins_dir/$quickshell_bar_id"
# Non-bar Quickshell plugins (panel/service kinds) that RuneShell natively replaces in
# `--keep-quickshell` coexistence mode and suppresses in Quickshell via `.disabledPlugins` while
# keeping enabled in RuneShell via `.runeshellOwnedPlugins`.
runeshell_owned_candidates='["felixzsh.key-visualizer","io.github.ilkaydnc.omargb","omarchy.image-picker","omarchy.notifications"]'
# Stale/dropped third-party Quickshell plugins cleaned from shell.json in Quickshell-free mode.
dropped_plugins='["wmfeht.border-fx","com.omastorm.radar","omakade.guide"]'
bar_off_toggle="$state_home/omarchy/toggles/bar-off"
hyprland_lua="$config_home/hypr/hyprland.lua"
bindings_file="$config_home/hypr/bindings.lua"

extensions_src="$REPO_ROOT/extensions"
types_src="$REPO_ROOT/types/runeshell.d.luau"
key_visualizer_hook_src="$REPO_ROOT/hooks/key-visualizer.lua"
service_template="$REPO_ROOT/systemd/runeshell.service"
quickshell_bar_src="$REPO_ROOT/quickshell/$quickshell_bar_id"

SHIM_MARKER="# managed-by: runeshell"
KV_HOOK_START_MARKER="-- runeshell: key-visualizer-hook start"
KV_HOOK_ORIG_PREFIX="-- runeshell: key-visualizer-hook original: "
KV_HOOK_END_MARKER="-- runeshell: key-visualizer-hook end"
KV_LEGACY_PATH="/.config/omarchy/plugins/felixzsh.key-visualizer/key-visualizer.lua"
KV_BUNDLED_PATH="/.local/share/runeshell/hooks/key-visualizer.lua"
PATH_PREC_START_MARKER="-- runeshell: path-precedence start"
PATH_PREC_END_MARKER="-- runeshell: path-precedence end"

if [[ -n "$binary_override" ]]; then
  source_binary="$binary_override"
else
  source_binary="$REPO_ROOT/target/release/runeshell"
fi

CLEANUP_PATHS=()
cleanup() {
  local p
  for p in "${CLEANUP_PATHS[@]}"; do
    if [[ -n "$p" && ( -e "$p" || -L "$p" ) ]]; then
      rm -rf "$p"
    fi
  done
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

log() {
  printf '%s\n' "$*"
}

dry() {
  printf '[dry-run] %s\n' "$*"
}

# Escape a string for insertion inside a systemd double-quoted directive (`"..."`):
# backslash, double-quote, and systemd `%` specifier.
escape_systemd_quoted() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//%/%%}"
  printf '%s' "$s"
}

# POSIX shell-quote a path only when it contains whitespace or shell metacharacters.
shell_quote_if_needed() {
  local s="$1"
  if [[ "$s" =~ ^[A-Za-z0-9_./:@+-]+$ ]]; then
    printf '%s' "$s"
  else
    local sq="'\\''"
    printf "'%s'" "${s//\'/$sq}"
  fi
}

# Escape a string for insertion inside a Lua double-quoted string literal (`"..."`).
escape_lua_string() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  printf '%s' "$s"
}

# Preserve existing permissions when overwriting a regular file; otherwise default to 0644.
set_temp_mode() {
  local target="$1"
  local tmp="$2"
  if [[ -f "$target" && ! -L "$target" ]]; then
    chmod --reference="$target" "$tmp"
  else
    chmod 0644 "$tmp"
  fi
}

is_runeshell_managed_shim() {
  local path="$1"
  [[ -f "$path" && ! -L "$path" ]] && grep -Fqx -e "$SHIM_MARKER" "$path"
}

install_managed_shim() {
  local target="$1"
  local content="$2"

  if [[ -e "$target" || -L "$target" ]]; then
    if ! is_runeshell_managed_shim "$target"; then
      printf 'warning: refusing to overwrite unmanaged user script at %s\n' "$target" >&2
      return 0
    fi
  fi

  local target_dir target_base tmp_shim
  target_dir="$(dirname "$target")"
  target_base="${target##*/}"
  install -d "$target_dir"
  tmp_shim="$(mktemp "$target_dir/.${target_base}.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_shim")
  printf '%s\n' "$content" > "$tmp_shim"
  chmod 0755 "$tmp_shim"
  if [[ ! -f "$target" ]] || ! cmp -s "$target" "$tmp_shim"; then
    mv "$tmp_shim" "$target"
  fi
}

install_managed_file() {
  local target="$1"
  local content="$2"

  if [[ -e "$target" || -L "$target" ]]; then
    if ! is_runeshell_managed_shim "$target"; then
      printf 'warning: refusing to overwrite unmanaged user file at %s\n' "$target" >&2
      return 0
    fi
  fi

  local target_dir target_base tmp_file
  target_dir="$(dirname "$target")"
  target_base="${target##*/}"
  install -d "$target_dir"
  tmp_file="$(mktemp "$target_dir/.${target_base}.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_file")
  printf '%s\n' "$content" > "$tmp_file"
  set_temp_mode "$target" "$tmp_file"
  if [[ ! -f "$target" ]] || ! cmp -s "$target" "$tmp_file"; then
    mv "$tmp_file" "$target"
  fi
}

wait_for_hokum_shutdown() {
  command -v pgrep >/dev/null 2>&1 || return 0
  local max_iters=30
  local iter=0
  while ((iter < max_iters)); do
    if ! pgrep -f '(^|/)hokum[[:space:]]+service([[:space:]]|$)' >/dev/null 2>&1; then
      return 0
    fi
    if command -v sleep >/dev/null 2>&1; then
      sleep 0.1
    fi
    iter=$((iter + 1))
  done
  if command -v pkill >/dev/null 2>&1; then
    pkill -TERM -f '(^|/)hokum[[:space:]]+service([[:space:]]|$)' 2>/dev/null || true
  fi
  return 0
}

remove_managed_shim() {
  local target="$1"
  if is_runeshell_managed_shim "$target"; then
    log "Removing RuneShell-managed shim $target"
    rm -f "$target"
    hash -r 2>/dev/null || true
  fi
}

quickshell_instance_alive() {
  local shell_dir="$omarchy_path/shell"
  local shell_qml="$shell_dir/shell.qml"
  if command -v quickshell >/dev/null 2>&1; then
    local qs_json
    if qs_json="$(quickshell list -a -j 2>/dev/null)" && [[ -n "$qs_json" ]]; then
      if printf '%s' "$qs_json" | jq -e --arg cfg "$shell_qml" \
        'type == "array" and any(.[]; (.config_path // "") == $cfg)' >/dev/null 2>&1; then
        return 0
      fi
    fi
  fi
  if command -v pgrep >/dev/null 2>&1; then
    local escaped_dir
    escaped_dir="$(printf '%s' "$shell_dir" | awk '{ gsub(/[].^$*+?(){}|\\[]/, "\\\\&"); print }')"
    if pgrep -f "quickshell.*${escaped_dir}" >/dev/null 2>&1; then
      return 0
    fi
  fi
  return 1
}

unix_socket_accepting() {
  local sock="$1"
  [[ -S "$sock" ]] || return 1
  if command -v socat >/dev/null 2>&1; then
    socat -u -T 0.2 OPEN:/dev/null "UNIX-CONNECT:$sock" >/dev/null 2>&1
    return $?
  fi
  return 0
}

wait_for_quickshell_shutdown() {
  local max_iters=60
  local iter=0
  local compat_sock=""

  if [[ -n "${XDG_RUNTIME_DIR:-}" && -n "${WAYLAND_DISPLAY:-}" ]] && command -v md5sum >/dev/null 2>&1; then
    local socket_id
    socket_id="$(printf '%s\n%s' "$omarchy_path/shell" "$WAYLAND_DISPLAY" | md5sum)"
    compat_sock="$XDG_RUNTIME_DIR/omarchy-shell-${socket_id:0:16}.sock"
  fi

  while ((iter < max_iters)); do
    local still_running=0
    if command -v pgrep >/dev/null 2>&1 && pgrep -f '/omarchy-launch-shell$' >/dev/null 2>&1; then
      still_running=1
    elif quickshell_instance_alive; then
      still_running=1
    elif [[ -n "$compat_sock" ]] && unix_socket_accepting "$compat_sock"; then
      still_running=1
    fi

    if ((still_running == 0)); then
      return 0
    fi

    if command -v sleep >/dev/null 2>&1; then
      sleep 0.1
    fi
    iter=$((iter + 1))
  done

  printf 'warning: timed out waiting for Quickshell / omarchy-shell socket to close; continuing\n' >&2
  return 0
}

# Render systemd/runeshell.service substituting @BIN@ and @EXTENSIONS_DIR@ and exporting
# MALLOC_ARENA_MAX=2 and MALLOC_MMAP_THRESHOLD_=131072 so the live user service avoids per-thread
# 64 MB glibc malloc arena bloat and returns >=128 KiB image decode buffers directly via munmap()
# on drop instead of pinning them on the main [heap] brk.
render_systemd_unit() {
  local template="$1"
  local systemd_bin="$2"
  local systemd_ext_dir="$3"
  RENDER_BIN="$systemd_bin" RENDER_EXT_DIR="$systemd_ext_dir" awk '
    function replace_all(str, needle, repl,    idx, out, nlen) {
      out = ""
      nlen = length(needle)
      while ((idx = index(str, needle)) > 0) {
        out = out substr(str, 1, idx - 1) repl
        str = substr(str, idx + nlen)
      }
      return out str
    }
    function ltrim(str) {
      sub(/^[[:space:]]+/, "", str)
      return str
    }
    function print_missing_service_envs() {
      if (!has_malloc_arena_env && !inserted_malloc_arena) {
        print "Environment=MALLOC_ARENA_MAX=2"
        inserted_malloc_arena = 1
      }
      if (!has_malloc_mmap_env && !inserted_malloc_mmap) {
        print "Environment=MALLOC_MMAP_THRESHOLD_=131072"
        inserted_malloc_mmap = 1
      }
    }
    {
      line = replace_all($0, "@BIN@", ENVIRON["RENDER_BIN"])
      line = replace_all(line, "@EXTENSIONS_DIR@", ENVIRON["RENDER_EXT_DIR"])
      trimmed = ltrim(line)
      if (trimmed ~ /^\[[^]]+\][[:space:]]*$/) {
        in_service = (trimmed ~ /^\[Service\][[:space:]]*$/)
      } else if (in_service && trimmed !~ /^[#;]/ && trimmed ~ /^Environment=/) {
        if (trimmed ~ /(^|[="[:space:]])MALLOC_ARENA_MAX=/) {
          has_malloc_arena_env = 1
        }
        if (trimmed ~ /(^|[="[:space:]])MALLOC_MMAP_THRESHOLD_=/) {
          has_malloc_mmap_env = 1
        }
      }
      lines[++n] = line
    }
    END {
      in_service = 0
      inserted_malloc_arena = 0
      inserted_malloc_mmap = 0
      for (i = 1; i <= n; i++) {
        trimmed = ltrim(lines[i])
        if (trimmed ~ /^\[[^]]+\][[:space:]]*$/) {
          if (in_service) {
            print_missing_service_envs()
          }
          in_service = (trimmed ~ /^\[Service\][[:space:]]*$/)
          print lines[i]
        } else {
          print lines[i]
          if (in_service && trimmed ~ /^Environment="RUNESHELL_EXTENSIONS_DIR=/) {
            print_missing_service_envs()
          }
        }
      }
      if (in_service) {
        print_missing_service_envs()
      }
    }
  ' "$template"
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

# Validate required source assets & tools before mutating any files.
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
  if [[ ! -f "$key_visualizer_hook_src" ]]; then
    printf 'error: bundled key-visualizer hook not found at %s\n' "$key_visualizer_hook_src" >&2
    exit 1
  fi
  if [[ ! -f "$service_template" ]]; then
    printf 'error: systemd service template not found at %s\n' "$service_template" >&2
    exit 1
  fi
  if ((keep_quickshell)) && [[ ! -f "$quickshell_bar_src/manifest.json" || ! -f "$quickshell_bar_src/Bar.qml" ]]; then
    printf 'error: Quickshell bar placeholder plugin not found at %s\n' "$quickshell_bar_src" >&2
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

# 3. Atomically sync bundled extensions (removing stale bundled files without touching
#    user overrides), install Luau type definitions, and install bundled Hyprland hooks.
if ((dry_run)); then
  dry "Would sync bundled extensions: $extensions_src -> $extensions_dest (preserving $config_home/runeshell/extensions)"
  dry "Would install Luau types: $types_src -> $types_dest (0644)"
  dry "Would install bundled hook: $key_visualizer_hook_src -> $key_visualizer_hook_dest (0644)"
else
  log "Syncing bundled extensions to $extensions_dest"
  install -d "$data_dir"
  tmp_ext="$(mktemp -d "$data_dir/extensions.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_ext")
  cp -a "$extensions_src/." "$tmp_ext/"
  chmod 0755 "$tmp_ext"

  if [[ -e "$extensions_dest" || -L "$extensions_dest" ]]; then
    backup_parent="$(mktemp -d "$data_dir/extensions.bak.XXXXXX")"
    mv -T "$extensions_dest" "$backup_parent/prev"
    if mv -T "$tmp_ext" "$extensions_dest"; then
      rm -rf "$backup_parent"
    else
      mv -T "$backup_parent/prev" "$extensions_dest" 2>/dev/null || true
      rm -rf "$backup_parent" 2>/dev/null || true
      printf 'error: failed to swap bundled extensions into %s\n' "$extensions_dest" >&2
      exit 1
    fi
  else
    mv -T "$tmp_ext" "$extensions_dest"
  fi

  log "Installing Luau type definitions to $types_dest"
  install -Dm644 "$types_src" "$types_dest"

  log "Installing bundled key-visualizer hook to $key_visualizer_hook_dest"
  install -Dm644 "$key_visualizer_hook_src" "$key_visualizer_hook_dest"
fi

# 4. Stop & disable standalone omarchy-startmenu.service and cut over from hokum.service
#    (stop/disable/mask + D-Bus activation takeover) without ever touching ~/.config/hokum/.
if ((dry_run)); then
  dry "Would run: systemctl --user disable --now omarchy-startmenu.service"
  dry "Would record prior hokum.service enabled state in $hokum_was_enabled_marker (if enabled and not already masked)"
  dry "Would run: systemctl --user stop hokum.service"
  dry "Would run: systemctl --user disable hokum.service"
  dry "Would run: systemctl --user mask hokum.service"
  dry "Would back up $hokum_dbus_service -> $hokum_dbus_backup (or remove duplicate $hokum_dbus_service if backup already exists)"
  dry "Would install managed D-Bus activation file: $runeshell_dbus_service (Name=org.freedesktop.Notifications, Exec=$(shell_quote_if_needed "$bin_path") daemon, SystemdService=runeshell.service)"
else
  log "Disabling standalone omarchy-startmenu.service (if present)"
  systemctl --user disable --now omarchy-startmenu.service 2>/dev/null || true

  hokum_enabled_state="$(systemctl --user is-enabled hokum.service 2>/dev/null || true)"
  hokum_enabled_state="${hokum_enabled_state%%$'\n'*}"
  if [[ "$hokum_enabled_state" != "masked" && "$hokum_enabled_state" == "enabled" ]]; then
    log "Recording prior enabled state of hokum.service in $hokum_was_enabled_marker"
    install -d "$state_dir"
    tmp_marker="$(mktemp "$state_dir/.hokum-was-enabled.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_marker")
    printf 'enabled\n' > "$tmp_marker"
    set_temp_mode "$hokum_was_enabled_marker" "$tmp_marker"
    if [[ ! -f "$hokum_was_enabled_marker" ]] || ! cmp -s "$hokum_was_enabled_marker" "$tmp_marker"; then
      mv "$tmp_marker" "$hokum_was_enabled_marker"
    fi
  fi

  log "Stopping, disabling, and masking hokum.service (if present)"
  systemctl --user stop hokum.service 2>/dev/null || true
  systemctl --user disable hokum.service 2>/dev/null || true
  systemctl --user mask hokum.service 2>/dev/null || true
  wait_for_hokum_shutdown

  if [[ -e "$hokum_dbus_service" || -L "$hokum_dbus_service" ]]; then
    if [[ ! ( -e "$hokum_dbus_backup" || -L "$hokum_dbus_backup" ) ]]; then
      log "Backing up Hokum D-Bus activation file to $hokum_dbus_backup"
      mv "$hokum_dbus_service" "$hokum_dbus_backup"
    else
      log "Removing duplicate Hokum D-Bus activation file $hokum_dbus_service (preserving existing backup $hokum_dbus_backup)"
      rm -f "$hokum_dbus_service"
    fi
  fi

  log "Installing RuneShell D-Bus activation file to $runeshell_dbus_service"
  dbus_exec_bin="$(shell_quote_if_needed "$bin_path")"
  dbus_service_content="$(printf '%s\n[D-BUS Service]\nName=org.freedesktop.Notifications\nExec=%s daemon\nSystemdService=runeshell.service' "$SHIM_MARKER" "$dbus_exec_bin")"
  install_managed_file "$runeshell_dbus_service" "$dbus_service_content"
fi

# 5. Render systemd/runeshell.service into $XDG_CONFIG_HOME/systemd/user/runeshell.service.
if ((dry_run)); then
  dry "Would render $service_template (@BIN@=$bin_path, @EXTENSIONS_DIR@=$extensions_dest, MALLOC_ARENA_MAX=2, MALLOC_MMAP_THRESHOLD_=131072) -> $unit_dest"
else
  log "Rendering systemd user unit to $unit_dest"
  install -d "$unit_dir"
  tmp_unit="$(mktemp "$unit_dir/runeshell.service.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_unit")
  systemd_bin="$(escape_systemd_quoted "$bin_path")"
  systemd_ext_dir="$(escape_systemd_quoted "$extensions_dest")"
  render_systemd_unit "$service_template" "$systemd_bin" "$systemd_ext_dir" > "$tmp_unit"
  set_temp_mode "$unit_dest" "$tmp_unit"
  if [[ ! -f "$unit_dest" ]] || ! cmp -s "$unit_dest" "$tmp_unit"; then
    mv "$tmp_unit" "$unit_dest"
  fi
fi

# 6. Shell cutover: Quickshell-free by default, or legacy coexistence when --keep-quickshell is set.
if ((keep_quickshell)); then
  if ((dry_run)); then
    dry "Would remove RuneShell-managed shims ($launch_shell_shim, $restart_shell_shim) if present"
    dry "Would install Quickshell bar placeholder plugin: $quickshell_bar_src -> $quickshell_bar_dest"
    if [[ ! -f "$shell_json" ]]; then
      dry "Would initialize $shell_json from $default_shell (or empty JSON if absent)"
    fi
    dry "Would set .bar.id = \"$quickshell_bar_id\", suppress Quickshell duplicates ($runeshell_owned_candidates) in .disabledPlugins + .runeshellOwnedPlugins (preserving any already user-disabled plugins), and remove any stale \"omarchy.bar\" from .disabledPlugins in $shell_json"
    dry "Would remove $bar_off_toggle if present"
    dry "Would run: omarchy-restart-shell (or fallback to omarchy-shell shell rescanPlugins)"
  else
    remove_managed_shim "$launch_shell_shim"
    remove_managed_shim "$restart_shell_shim"

    log "Installing Quickshell bar placeholder plugin to $quickshell_bar_dest"
    install -d "$omarchy_plugins_dir"
    tmp_bar_plugin="$(mktemp -d "$omarchy_plugins_dir/.${quickshell_bar_id}.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_bar_plugin")
    install -Dm644 "$quickshell_bar_src/manifest.json" "$tmp_bar_plugin/manifest.json"
    install -Dm644 "$quickshell_bar_src/Bar.qml" "$tmp_bar_plugin/Bar.qml"
    chmod 0755 "$tmp_bar_plugin"

    if [[ -e "$quickshell_bar_dest" || -L "$quickshell_bar_dest" ]]; then
      backup_bar_parent="$(mktemp -d "$omarchy_plugins_dir/.${quickshell_bar_id}.bak.XXXXXX")"
      mv -T "$quickshell_bar_dest" "$backup_bar_parent/prev"
      if mv -T "$tmp_bar_plugin" "$quickshell_bar_dest"; then
        rm -rf "$backup_bar_parent"
      else
        mv -T "$backup_bar_parent/prev" "$quickshell_bar_dest" 2>/dev/null || true
        rm -rf "$backup_bar_parent" 2>/dev/null || true
        printf 'error: failed to swap Quickshell bar placeholder into %s\n' "$quickshell_bar_dest" >&2
        exit 1
      fi
    else
      mv -T "$tmp_bar_plugin" "$quickshell_bar_dest"
    fi

    log "Updating $shell_json to select $quickshell_bar_id and unload Quickshell omarchy.bar"
    install -d "$(dirname "$shell_json")"
    tmp_shell="$(mktemp "$shell_json.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_shell")

    jq_keep_qs_filter='
      $owned_candidates as $candidates
      | (if (.disabledPlugins | type) == "array" then
          .disabledPlugins | map(select(. != "omarchy.bar"))
        else [] end) as $prev_disabled
      | (if (.runeshellOwnedPlugins | type) == "array" then
          .runeshellOwnedPlugins
        else [] end) as $prev_owned
      | ($candidates | map(select(
          (. as $p | ($prev_disabled | index($p)) == null)
          or (. as $p | ($prev_owned | index($p)) != null)
        ))) as $to_own
      | ($prev_owned + ($to_own | map(select(. as $p | ($prev_owned | index($p)) == null)))) as $next_owned
      | ($prev_disabled + ($next_owned | map(select(. as $p | ($prev_disabled | index($p)) == null)))) as $next_disabled
      | .bar = (
          (if (.bar | type) == "object" then .bar else {} end)
          | .id = $bar_id
        )
      | .disabledPlugins = $next_disabled
      | (if ($next_owned | length) > 0 then
          .runeshellOwnedPlugins = $next_owned
        else
          del(.runeshellOwnedPlugins)
        end)
    '

    if [[ -f "$shell_json" ]]; then
      jq --arg bar_id "$quickshell_bar_id" --argjson owned_candidates "$runeshell_owned_candidates" "$jq_keep_qs_filter" "$shell_json" > "$tmp_shell"
    elif [[ -f "$default_shell" ]]; then
      jq --arg bar_id "$quickshell_bar_id" --argjson owned_candidates "$runeshell_owned_candidates" "$jq_keep_qs_filter" "$default_shell" > "$tmp_shell"
    else
      jq --arg bar_id "$quickshell_bar_id" --argjson owned_candidates "$runeshell_owned_candidates" "$jq_keep_qs_filter" <<< '{}' > "$tmp_shell"
    fi
    set_temp_mode "$shell_json" "$tmp_shell"
    if [[ ! -f "$shell_json" ]] || ! cmp -s "$shell_json" "$tmp_shell"; then
      mv "$tmp_shell" "$shell_json"
    fi

    if [[ -e "$bar_off_toggle" || -L "$bar_off_toggle" ]]; then
      log "Removing bar-off toggle $bar_off_toggle"
      rm -f "$bar_off_toggle"
    fi

    if command -v omarchy-restart-shell >/dev/null 2>&1; then
      log "Restarting Omarchy shell"
      omarchy-restart-shell >/dev/null 2>&1 || true
    elif command -v omarchy-shell >/dev/null 2>&1; then
      log "Rescanning Omarchy shell plugins"
      omarchy-shell shell rescanPlugins >/dev/null 2>&1 || true
    fi
  fi
else
  # Default: Quickshell-free cutover (reversible via uninstall-local.sh).
  if ((dry_run)); then
    dry "Would install managed shim: $launch_shell_shim (starts runeshell.service; preserves unmanaged scripts)"
    dry "Would install managed shim: $restart_shell_shim (restarts runeshell.service; preserves unmanaged scripts)"
    dry "Would remove temporary Quickshell bar placeholder directory: $quickshell_bar_dest (if present)"
    if [[ ! -f "$shell_json" ]]; then
      dry "Would initialize $shell_json from $default_shell (or empty JSON if absent)"
    fi
    dry "Would clean $shell_json (clear .bar.id = \"$quickshell_bar_id\", restore .runeshellOwnedPlugins, un-disable omarchy.notifications, prune \"hokum\" from omarchy.tray.pinned, drop $dropped_plugins, migrate omarchy.agents/audio/bluetooth/notifications -> runeshell.*, and ensure runeshell.audio, runeshell.bluetooth & runeshell.notifications are wired in .bar.layout)"
    dry "Would remove $bar_off_toggle if present"
    dry "Would stop live Quickshell: pkill -TERM -f '/omarchy-launch-shell$' && quickshell kill -p $omarchy_path/shell --any-display (and wait for shutdown + omarchy-shell socket release)"
  else
    log "Installing RuneShell-managed Omarchy shell shims in $bin_dir"
    launch_shim_content="$(printf '#!/usr/bin/env bash\n%s\n' "$SHIM_MARKER"; cat <<'EOF'
# Omarchy shell launcher shim installed by RuneShell.
# Starts runeshell.service instead of launching Quickshell.
# Run scripts/uninstall-local.sh to remove this shim and restore stock Quickshell.
set -euo pipefail
systemctl --user start runeshell.service
EOF
)"
    restart_shim_content="$(printf '#!/usr/bin/env bash\n%s\n' "$SHIM_MARKER"; cat <<'EOF'
# Omarchy shell restart shim installed by RuneShell.
# Restarts runeshell.service instead of restarting Quickshell.
# Run scripts/uninstall-local.sh to remove this shim and restore stock Quickshell.
set -euo pipefail

# Refuse to restart while a live lock client owns the session (mirrors stock omarchy-restart-shell).
if command -v omarchy-hyprland-session-locked >/dev/null 2>&1 \
  && command -v omarchy-shell >/dev/null 2>&1 \
  && command -v jq >/dev/null 2>&1 \
  && omarchy-hyprland-session-locked; then
  locking="$(OMARCHY_SHELL_IPC_TIMEOUT=0.5s omarchy-shell lock status 2>/dev/null | jq -r '.secure or .requested' 2>/dev/null || true)"
  if [[ "$locking" == "true" ]]; then
    printf 'Refusing to restart Omarchy shell while the session is locked.\n' >&2
    exit 1
  fi
fi

systemctl --user restart runeshell.service
EOF
)"
    install_managed_shim "$launch_shell_shim" "$launch_shim_content"
    install_managed_shim "$restart_shell_shim" "$restart_shim_content"

    if [[ -e "$quickshell_bar_dest" || -L "$quickshell_bar_dest" ]]; then
      log "Removing temporary Quickshell bar placeholder $quickshell_bar_dest"
      rm -rf "$quickshell_bar_dest"
    fi

    log "Updating $shell_json for Quickshell-free RuneShell mode"
    install -d "$(dirname "$shell_json")"
    tmp_shell="$(mktemp "$shell_json.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_shell")

    jq_qs_free_filter='
      def entry_id:
        if type == "string" then .
        elif type == "object" and (.id | type) == "string" then .id
        else null
        end;

      def rename_entry($from; $to):
        if . == $from then $to
        elif type == "object" and .id == $from then .id = $to
        else .
        end;

      def layout_has($id):
        ((.bar | type) == "object" and (.bar.layout | type) == "object")
        and (
          [.bar.layout | to_entries[] | select(.value | type == "array") | .value[] | entry_id]
          | index($id) != null
        );

      def insert_widgets($items):
        if ($items | length) == 0 then .
        else
          ([to_entries[] | select((.value | entry_id) == "omarchy.network") | .key] | first) as $net_idx
          | ([to_entries[] | select((.value | entry_id) == "runeshell.agents") | .key] | first) as $agents_idx
          | if $net_idx != null then
              .[:($net_idx + 1)] + $items + .[($net_idx + 1):]
            elif $agents_idx != null then
              .[:$agents_idx] + $items + .[$agents_idx:]
            else
              . + $items
            end
        end;

      def insert_notifications:
        ([to_entries[] | select((.value | entry_id) == "runeshell.bluetooth" or (.value | entry_id) == "runeshell.audio") | .key] | max) as $media_idx
        | ([to_entries[] | select((.value | entry_id) == "omarchy.indicators") | .key] | first) as $ind_idx
        | if $media_idx != null then
            .[:($media_idx + 1)] + [{"id": "runeshell.notifications"}] + .[($media_idx + 1):]
          elif $ind_idx != null then
            .[:$ind_idx] + [{"id": "runeshell.notifications"}] + .[$ind_idx:]
          else
            . + [{"id": "runeshell.notifications"}]
          end;

      $dropped_plugins as $dropped
      | (if (.runeshellOwnedPlugins | type) == "array" then .runeshellOwnedPlugins else [] end) as $prev_owned
      | (if (.bar | type) == "object" and .bar.id == $bar_id then del(.bar.id) else . end)
      | (if (.disabledPlugins | type) == "array" then
          .disabledPlugins |= map(select(
            . != "omarchy.bar"
            and . != "omarchy.notifications"
            and (. as $p | ($prev_owned | index($p)) == null)
            and (. as $p | ($dropped | index($p)) == null)
          ))
        else . end)
      | del(.runeshellOwnedPlugins)
      | (if (.pluginSettings | type) == "object"
            and (.pluginSettings["omarchy.tray"] | type) == "object"
            and (.pluginSettings["omarchy.tray"].pinned | type) == "array"
         then
           .pluginSettings["omarchy.tray"].pinned |= map(select(. != "hokum"))
         else . end)
      | (if (.plugins | type) == "array" then
          .plugins |= map(select((entry_id as $id | $id == null or ($dropped | index($id)) == null)))
        else . end)
      | (if (.bar | type) == "object" and (.bar.layout | type) == "object" then
          (layout_has("runeshell.agents")) as $has_rs_agents
          | (layout_has("runeshell.audio")) as $has_rs_audio
          | (layout_has("runeshell.bluetooth")) as $has_rs_bt
          | (layout_has("runeshell.notifications")) as $has_rs_notif
          | .bar.layout |= with_entries(
              if (.value | type) == "array" then
                .value |= (
                  map(select((entry_id as $id | $id == null or ($dropped | index($id)) == null)))
                  | map(
                      (if $has_rs_agents then . else rename_entry("omarchy.agents"; "runeshell.agents") end)
                      | (if $has_rs_audio then . else rename_entry("omarchy.audio"; "runeshell.audio") end)
                      | (if $has_rs_bt then . else rename_entry("omarchy.bluetooth"; "runeshell.bluetooth") end)
                      | (if $has_rs_notif then . else rename_entry("omarchy.notifications"; "runeshell.notifications") end)
                    )
                )
              else . end
            )
        else . end)
      | ([
          (if layout_has("runeshell.audio") then empty else {"id": "runeshell.audio"} end),
          (if layout_has("runeshell.bluetooth") then empty else {"id": "runeshell.bluetooth"} end)
        ]) as $missing_widgets
      | (if ($missing_widgets | length) > 0 then
          .bar = (if (.bar | type) == "object" then .bar else {} end)
          | .bar.layout = (if (.bar.layout | type) == "object" then .bar.layout else {} end)
          | .bar.layout.right = (
              (if (.bar.layout.right | type) == "array" then .bar.layout.right else [] end)
              | insert_widgets($missing_widgets)
            )
        else . end)
      | if (layout_has("runeshell.notifications") or layout_has("omarchy.notifications")) | not then
          .bar = (if (.bar | type) == "object" then .bar else {} end)
          | .bar.layout = (if (.bar.layout | type) == "object" then .bar.layout else {} end)
          | .bar.layout.right = (
              (if (.bar.layout.right | type) == "array" then .bar.layout.right else [] end)
              | insert_notifications
            )
        else . end
    '

    if [[ -f "$shell_json" ]]; then
      jq --arg bar_id "$quickshell_bar_id" --argjson dropped_plugins "$dropped_plugins" "$jq_qs_free_filter" "$shell_json" > "$tmp_shell"
    elif [[ -f "$default_shell" ]]; then
      jq --arg bar_id "$quickshell_bar_id" --argjson dropped_plugins "$dropped_plugins" "$jq_qs_free_filter" "$default_shell" > "$tmp_shell"
    else
      jq --arg bar_id "$quickshell_bar_id" --argjson dropped_plugins "$dropped_plugins" "$jq_qs_free_filter" <<< '{}' > "$tmp_shell"
    fi
    set_temp_mode "$shell_json" "$tmp_shell"
    if [[ ! -f "$shell_json" ]] || ! cmp -s "$shell_json" "$tmp_shell"; then
      mv "$tmp_shell" "$shell_json"
    fi

    if [[ -e "$bar_off_toggle" || -L "$bar_off_toggle" ]]; then
      log "Removing bar-off toggle $bar_off_toggle"
      rm -f "$bar_off_toggle"
    fi

    log "Stopping live Omarchy Quickshell supervisor and runtime (if running)"
    if command -v pkill >/dev/null 2>&1; then
      pkill -TERM -f '/omarchy-launch-shell$' 2>/dev/null || true
    fi
    if command -v quickshell >/dev/null 2>&1; then
      quickshell kill -p "$omarchy_path/shell" --any-display >/dev/null 2>&1 || true
    fi
    wait_for_quickshell_shutdown
  fi
fi

# 7. Reload systemd user daemon, enable runeshell.service, and restart once cleanly.
if ((dry_run)); then
  dry "Would run: systemctl --user daemon-reload"
  dry "Would run: systemctl --user enable runeshell.service"
  dry "Would run: systemctl --user restart runeshell.service"
else
  log "Enabling and starting runeshell.service"
  systemctl --user daemon-reload
  systemctl --user enable runeshell.service
  systemctl --user restart runeshell.service
fi

# 8. Decouple Hyprland key-visualizer hook in hyprland.lua and wire RuneShell bindings in bindings.lua.
old_start_marker="-- omarchy-startmenu: super-space start"
old_end_marker="-- omarchy-startmenu: super-space end"
start_marker="-- runeshell: bindings start"
end_marker="-- runeshell: bindings end"

quoted_bin="$(shell_quote_if_needed "$bin_path")"
quoted_startmenu="$(shell_quote_if_needed "$startmenu_link")"
lua_bin_dir="$(escape_lua_string "$bin_dir")"
lua_rebind_cmd="$(escape_lua_string "$quoted_bin ipc call shell toggle-launcher")"
lua_apps_cmd="$(escape_lua_string "$quoted_startmenu toggle apps")"
lua_capture_cmd="$(escape_lua_string "$quoted_startmenu toggle capture")"
lua_toggle_cmd="$(escape_lua_string "$quoted_startmenu toggle toggle")"
lua_hardware_cmd="$(escape_lua_string "$quoted_startmenu toggle hardware")"
lua_system_cmd="$(escape_lua_string "$quoted_startmenu toggle system")"
lua_keybindings_cmd="$(escape_lua_string "$quoted_startmenu toggle learn.keybindings")"
lua_share_cmd="$(escape_lua_string "$quoted_startmenu toggle share")"
lua_theme_picker_cmd="$(escape_lua_string "$quoted_bin picker theme")"
lua_bg_picker_cmd="$(escape_lua_string "$quoted_bin picker background")"
lua_clipboard_cmd="$(escape_lua_string "$quoted_bin ipc call shell toggle-modal runeshell.clipboard")"
lua_emojis_cmd="$(escape_lua_string "$quoted_bin ipc call shell toggle-modal runeshell.emojis")"
lua_reminders_cmd="$(escape_lua_string "$quoted_bin ipc call shell toggle-modal runeshell.reminders")"

if ((dry_run)); then
  dry "Would decouple key-visualizer hook in $hyprland_lua ($KV_LEGACY_PATH -> $KV_BUNDLED_PATH) if present"
  if ((keep_quickshell)); then
    dry "Would strip RuneShell PATH-precedence block from $hyprland_lua (if present)"
    dry "Would update $bindings_file to replace old startmenu/runeshell blocks and bind SUPER + SPACE -> $quoted_bin ipc call shell toggle-launcher, SUPER + CTRL + T / SUPER + SHIFT + CTRL + SPACE -> $quoted_bin picker theme, SUPER + CTRL + W / SUPER + CTRL + SPACE -> $quoted_bin picker background"
  else
    dry "Would ensure $bin_dir precedes \$OMARCHY_PATH/bin in Hyprland PATH via $hyprland_lua (if present)"
    dry "Would update $bindings_file to replace old startmenu/runeshell blocks and rebind Omarchy shell/menu/panel/modal/media/notification shortcuts (SUPER + SPACE, SUPER + ALT + SPACE, SUPER + CTRL + [A|B|C|D|E|H|N|O|P|R|S|T|V|W|X|1..9], SUPER + CTRL + ALT + [D|E], SUPER + ESCAPE, SUPER + K, SUPER + [ALT|SHIFT|CTRL|CTRL+ALT|SHIFT+ALT] + comma, XF86Audio*/XF86MonBrightness*/XF86PowerOff) to RuneShell / omarchy-shell"
  fi
  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
    dry "Would run: hyprctl reload && hyprctl configerrors"
  fi
else
  if [[ -f "$hyprland_lua" ]]; then
    need_hypr_update=0
    if grep -Fq -e "$KV_LEGACY_PATH" "$hyprland_lua"; then
      need_hypr_update=1
    fi
    if ((!keep_quickshell)) || grep -Fqx -e "$PATH_PREC_START_MARKER" "$hyprland_lua"; then
      need_hypr_update=1
    fi

    if ((need_hypr_update)); then
      log "Updating Hyprland hooks and PATH precedence in $hyprland_lua"
      tmp_hypr="$(mktemp "$hyprland_lua.tmp.XXXXXX")"
      CLEANUP_PATHS+=("$tmp_hypr")

      awk \
        -v s="$KV_HOOK_START_MARKER" \
        -v p="$KV_HOOK_ORIG_PREFIX" \
        -v e="$KV_HOOK_END_MARKER" \
        -v ps="$PATH_PREC_START_MARKER" \
        -v pe="$PATH_PREC_END_MARKER" \
        -v old_path="$KV_LEGACY_PATH" \
        -v new_path="$KV_BUNDLED_PATH" \
        -v append_path_block="$((1 - keep_quickshell))" '
        function replace_all(str, needle, repl,    idx, out, nlen) {
          out = ""
          nlen = length(needle)
          while ((idx = index(str, needle)) > 0) {
            out = out substr(str, 1, idx - 1) repl
            str = substr(str, idx + nlen)
          }
          return out str
        }
        $0 == ps {
          skip_path = 1
          next
        }
        skip_path {
          if ($0 == pe) {
            skip_path = 0
          }
          next
        }
        $0 == s {
          in_kv = 1
          lines[++n] = $0
          next
        }
        in_kv {
          lines[++n] = $0
          if ($0 == e) {
            in_kv = 0
          }
          next
        }
        {
          if ($0 !~ /^[[:space:]]*--/ && index($0, old_path) > 0) {
            lines[++n] = s
            lines[++n] = p $0
            lines[++n] = replace_all($0, old_path, new_path)
            lines[++n] = e
          } else {
            lines[++n] = $0
          }
        }
        END {
          while (n > 0 && lines[n] == "") n--
          for (i = 1; i <= n; i++) print lines[i]
          if (append_path_block && n > 0) print ""
        }
      ' "$hyprland_lua" > "$tmp_hypr"

      if ((!keep_quickshell)); then
        cat >> "$tmp_hypr" <<EOF
$PATH_PREC_START_MARKER
do
  local rs_bin = "$lua_bin_dir"
  local om_bin = (os.getenv("OMARCHY_PATH") or "/usr/share/omarchy") .. "/bin"
  local kept = {}
  for entry in (os.getenv("PATH") or "/usr/local/bin:/usr/bin"):gmatch("[^:]+") do
    if entry ~= rs_bin and entry ~= om_bin then
      table.insert(kept, entry)
    end
  end
  if rs_bin ~= om_bin then
    table.insert(kept, 1, om_bin)
  end
  table.insert(kept, 1, rs_bin)
  hl.env("PATH", table.concat(kept, ":"))
end
$PATH_PREC_END_MARKER
EOF
      fi

      set_temp_mode "$hyprland_lua" "$tmp_hypr"
      if ! cmp -s "$hyprland_lua" "$tmp_hypr"; then
        mv "$tmp_hypr" "$hyprland_lua"
      fi
    fi
  fi

  log "Wiring RuneShell Hyprland bindings in $bindings_file"
  install -d "$(dirname "$bindings_file")"

  tmp_bind="$(mktemp "$bindings_file.tmp.XXXXXX")"
  CLEANUP_PATHS+=("$tmp_bind")

  if [[ -f "$bindings_file" ]]; then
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
  fi

  if ((keep_quickshell)); then
    cat >> "$tmp_bind" <<EOF
$start_marker
o.rebind("SUPER + SPACE", "Start menu", "$lua_rebind_cmd")
o.rebind("SUPER + CTRL + T", "Theme picker", "$lua_theme_picker_cmd")
o.rebind("SUPER + SHIFT + CTRL + SPACE", "Theme picker", "$lua_theme_picker_cmd")
o.rebind("SUPER + CTRL + W", "Background picker", "$lua_bg_picker_cmd")
o.rebind("SUPER + CTRL + SPACE", "Background picker", "$lua_bg_picker_cmd")
$end_marker
EOF
  else
    cat >> "$tmp_bind" <<EOF
$start_marker
o.rebind("SUPER + SPACE", "Start menu", "$lua_rebind_cmd")
o.rebind("SUPER + SHIFT + code:201", "Start menu", "$lua_rebind_cmd")
o.rebind("SUPER + ALT + SPACE", "Apps", "$lua_apps_cmd")
o.rebind("SUPER + CTRL + C", "Capture menu", "$lua_capture_cmd")
o.rebind("SUPER + CTRL + O", "Toggle menu", "$lua_toggle_cmd")
o.rebind("SUPER + CTRL + H", "Hardware menu", "$lua_hardware_cmd")
o.rebind("SUPER + ESCAPE", "System menu", "$lua_system_cmd")
o.rebind("XF86PowerOff", "Power menu", "$lua_system_cmd", { locked = true })
o.rebind("SUPER + K", "Keybindings", "$lua_keybindings_cmd")
o.rebind("SUPER + CTRL + S", "Share", "$lua_share_cmd")
o.rebind("SUPER + CTRL + T", "Theme picker", "$lua_theme_picker_cmd")
o.rebind("SUPER + SHIFT + CTRL + SPACE", "Theme picker", "$lua_theme_picker_cmd")
o.rebind("SUPER + CTRL + W", "Background picker", "$lua_bg_picker_cmd")
o.rebind("SUPER + CTRL + SPACE", "Background picker", "$lua_bg_picker_cmd")
o.rebind("SUPER + CTRL + A", "Audio", "omarchy-shell shell toggle runeshell.audio")
o.rebind("SUPER + CTRL + B", "Bluetooth", "omarchy-shell shell toggle runeshell.bluetooth")
o.rebind("SUPER + CTRL + D", "Display", "omarchy-shell shell toggle omarchy.monitor")
o.rebind("SUPER + CTRL + ALT + D", "Calendar", "omarchy-shell shell toggle omarchy.clock")
o.rebind("SUPER + CTRL + E", "Emojis", "$lua_emojis_cmd")
o.rebind("SUPER + CTRL + ALT + E", "World clock", "omarchy-shell shell toggle omarchy.elsewhen")
o.rebind("SUPER + CTRL + N", "Network", "omarchy-shell shell toggle omarchy.network")
o.rebind("SUPER + CTRL + P", "Power", "omarchy-shell shell toggle omarchy.power")
o.rebind("SUPER + CTRL + R", "Set reminder", "$lua_reminders_cmd")
o.rebind("SUPER + CTRL + V", "Clipboard manager", "$lua_clipboard_cmd")
o.rebind("SUPER + CTRL + X", "Agents", "omarchy-shell shell toggle runeshell.agents")
for panel = 1, 9 do
  o.rebind(
    "SUPER + CTRL + code:" .. tostring(panel + 9),
    "Bar panel " .. panel,
    "omarchy-shell -q shell togglePanelAt right " .. panel
  )
end
o.rebind("SUPER + comma", "Invoke newest notification", "omarchy-shell notifications act")
o.rebind("SUPER + ALT + comma", "Dismiss notification", "omarchy-shell notifications dismissOne")
o.rebind("SUPER + SHIFT + comma", "Dismiss all notifications", "omarchy-shell notifications dismissAll")
o.rebind("SUPER + CTRL + ALT + comma", "Toggle Do Not Disturb", "omarchy-shell notifications toggleDnd")
o.rebind("SUPER + CTRL + comma", "Notification center", "omarchy-shell shell toggle runeshell.notifications")
o.rebind("SUPER + SHIFT + ALT + comma", "Notification history", "omarchy-shell notifications showHistory")
o.rebind("XF86AudioRaiseVolume", "Volume up", "omarchy-audio-output-volume raise", { locked = true, repeating = true })
o.rebind("XF86AudioLowerVolume", "Volume down", "omarchy-audio-output-volume lower", { locked = true, repeating = true })
o.rebind("XF86AudioMute", "Mute", "omarchy-audio-output-volume mute-toggle", { locked = true })
o.rebind("XF86MonBrightnessUp", "Brightness up", "omarchy-brightness-display +5%", { locked = true, repeating = true })
o.rebind("XF86MonBrightnessDown", "Brightness down", "omarchy-brightness-display 5%-", { locked = true, repeating = true })
o.rebind("XF86AudioNext", "Next track", "omarchy-shell media next", { locked = true })
o.rebind("ALT + XF86AudioPlay", "Next track", "omarchy-shell media next", { locked = true })
o.rebind("XF86AudioPause", "Pause", "omarchy-shell media playPause", { locked = true })
o.rebind("XF86AudioPlay", "Play", "omarchy-shell media playPause", { locked = true })
o.rebind("XF86AudioPrev", "Previous track", "omarchy-shell media previous", { locked = true })
o.rebind("ALT + SHIFT + XF86AudioPlay", "Previous track", "omarchy-shell media previous", { locked = true })
$end_marker
EOF
  fi

  set_temp_mode "$bindings_file" "$tmp_bind"
  if [[ ! -f "$bindings_file" ]] || ! cmp -s "$bindings_file" "$tmp_bind"; then
    mv "$tmp_bind" "$bindings_file"
  fi

  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]] && command -v hyprctl >/dev/null 2>&1; then
    log "Reloading Hyprland configuration"
    hyprctl reload >/dev/null
    errors="$(hyprctl configerrors 2>/dev/null || true)"
    if [[ -n "${errors//[[:space:]]/}" ]]; then
      printf 'Hyprland config errors after rebinding RuneShell shortcuts:\n%s\n' "$errors" >&2
      exit 1
    fi
  fi
fi

if ((dry_run)); then
  dry "Dry run complete; no changes were made."
else
  log "RuneShell installed successfully."
fi
