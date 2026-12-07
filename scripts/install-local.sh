#!/usr/bin/env bash
set -euo pipefail
shopt -u patsub_replacement 2>/dev/null || true

usage() {
  cat <<'EOF'
Usage: install-local.sh [OPTIONS]

Build (unless skipped) and install RuneShell locally for the current user,
configure the systemd user service, switch Quickshell to RuneShell's no-op bar
placeholder so omarchy.bar is unloaded, suppress duplicated Quickshell plugins,
and rebind Hyprland shortcuts for RuneShell's embedded Start Menu and Theme /
Background pickers.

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
omarchy_plugins_dir="$config_home/omarchy/plugins"
quickshell_bar_id="local.runeshell-bar"
quickshell_bar_dest="$omarchy_plugins_dir/$quickshell_bar_id"
# Non-bar Quickshell plugins (panel/service kinds) that RuneShell natively replaces and must
# suppress in Quickshell via `.disabledPlugins` while keeping enabled in RuneShell via
# `.runeshellOwnedPlugins`.
runeshell_owned_candidates='["felixzsh.key-visualizer","io.github.ilkaydnc.omargb","omarchy.image-picker"]'
bar_off_toggle="$state_home/omarchy/toggles/bar-off"
bindings_file="$config_home/hypr/bindings.lua"

extensions_src="$REPO_ROOT/extensions"
types_src="$REPO_ROOT/types/runeshell.d.luau"
service_template="$REPO_ROOT/systemd/runeshell.service"
quickshell_bar_src="$REPO_ROOT/quickshell/$quickshell_bar_id"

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

# Render systemd/runeshell.service substituting @BIN@ and @EXTENSIONS_DIR@ and exporting
# RUNESHELL_HOKUM_CONFIG_HOME=%h/.config, MALLOC_ARENA_MAX=2, and MALLOC_MMAP_THRESHOLD_=131072 so
# the live user service syncs Hokum's runeshell.kdl without mutating host configs during isolated
# tests, avoids per-thread 64 MB glibc malloc arena bloat, and returns >=128 KiB image decode
# buffers directly via munmap() on drop instead of pinning them on the main [heap] brk.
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
      if (!has_hokum_env && !inserted_hokum) {
        print "Environment=RUNESHELL_HOKUM_CONFIG_HOME=%h/.config"
        inserted_hokum = 1
      }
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
        if (trimmed ~ /(^|[="[:space:]])RUNESHELL_HOKUM_CONFIG_HOME=/) {
          has_hokum_env = 1
        }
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
      inserted_hokum = 0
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
  if [[ ! -f "$service_template" ]]; then
    printf 'error: systemd service template not found at %s\n' "$service_template" >&2
    exit 1
  fi
  if [[ ! -f "$quickshell_bar_src/manifest.json" || ! -f "$quickshell_bar_src/Bar.qml" ]]; then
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
#    user overrides) and install Luau type definitions.
if ((dry_run)); then
  dry "Would sync bundled extensions: $extensions_src -> $extensions_dest (preserving $config_home/runeshell/extensions)"
  dry "Would install Luau types: $types_src -> $types_dest (0644)"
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
  dry "Would render $service_template (@BIN@=$bin_path, @EXTENSIONS_DIR@=$extensions_dest, RUNESHELL_HOKUM_CONFIG_HOME=%h/.config, MALLOC_ARENA_MAX=2, MALLOC_MMAP_THRESHOLD_=131072) -> $unit_dest"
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

# 6. Install the no-op Quickshell bar placeholder (`local.runeshell-bar`), select it via
#    `.bar.id` in shell.json so Quickshell unloads `omarchy.bar`, clear any bar-off toggle, and
#    restart Omarchy shell BEFORE starting runeshell.service so Quickshell drops its bar first.
#    (Omarchy's PluginRegistry ignores `disabledPlugins` for `kinds: ["bar"]` plugins and only
#    unloads `omarchy.bar` when `.bar.id` selects another valid `bar` plugin.)
if ((dry_run)); then
  dry "Would install Quickshell bar placeholder plugin: $quickshell_bar_src -> $quickshell_bar_dest"
  if [[ ! -f "$shell_json" ]]; then
    dry "Would initialize $shell_json from $default_shell (or empty JSON if absent)"
  fi
  dry "Would set .bar.id = \"$quickshell_bar_id\", suppress Quickshell duplicates ($runeshell_owned_candidates) in .disabledPlugins + .runeshellOwnedPlugins (preserving any already user-disabled plugins), and remove any stale \"omarchy.bar\" from .disabledPlugins in $shell_json"
  dry "Would remove $bar_off_toggle if present"
  dry "Would run: omarchy-restart-shell (or fallback to omarchy-shell shell rescanPlugins)"
else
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

  jq_filter='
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
    jq --arg bar_id "$quickshell_bar_id" --argjson owned_candidates "$runeshell_owned_candidates" "$jq_filter" "$shell_json" > "$tmp_shell"
  elif [[ -f "$default_shell" ]]; then
    jq --arg bar_id "$quickshell_bar_id" --argjson owned_candidates "$runeshell_owned_candidates" "$jq_filter" "$default_shell" > "$tmp_shell"
  else
    jq --arg bar_id "$quickshell_bar_id" --argjson owned_candidates "$runeshell_owned_candidates" "$jq_filter" <<< '{}' > "$tmp_shell"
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

# 8. Wire Hyprland Start Menu and Theme/Background picker bindings in bindings.lua.
old_start_marker="-- omarchy-startmenu: super-space start"
old_end_marker="-- omarchy-startmenu: super-space end"
start_marker="-- runeshell: bindings start"
end_marker="-- runeshell: bindings end"

quoted_bin="$(shell_quote_if_needed "$bin_path")"
lua_rebind_cmd="$(escape_lua_string "$quoted_bin ipc call shell toggle-launcher")"
lua_theme_picker_cmd="$(escape_lua_string "$quoted_bin picker theme")"
lua_bg_picker_cmd="$(escape_lua_string "$quoted_bin picker background")"

if ((dry_run)); then
  dry "Would update $bindings_file to replace old startmenu/runeshell blocks and bind SUPER + SPACE -> $quoted_bin ipc call shell toggle-launcher, SUPER + CTRL + T / SUPER + SHIFT + CTRL + SPACE -> $quoted_bin picker theme, SUPER + CTRL + W / SUPER + CTRL + SPACE -> $quoted_bin picker background"
  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
    dry "Would run: hyprctl reload && hyprctl configerrors"
  fi
else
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

  cat >> "$tmp_bind" <<EOF
$start_marker
o.rebind("SUPER + SPACE", "Start menu", "$lua_rebind_cmd")
o.rebind("SUPER + CTRL + T", "Theme picker", "$lua_theme_picker_cmd")
o.rebind("SUPER + SHIFT + CTRL + SPACE", "Theme picker", "$lua_theme_picker_cmd")
o.rebind("SUPER + CTRL + W", "Background picker", "$lua_bg_picker_cmd")
o.rebind("SUPER + CTRL + SPACE", "Background picker", "$lua_bg_picker_cmd")
$end_marker
EOF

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
