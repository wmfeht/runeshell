#!/usr/bin/env bash
set -euo pipefail
shopt -u patsub_replacement 2>/dev/null || true

usage() {
  cat <<'EOF'
Usage: uninstall-local.sh [OPTIONS]

Remove the local RuneShell installation, disable runeshell.service and any
legacy omarchy-startmenu.service, revert Hyprland RuneShell bindings, and
restore the full default Omarchy bar, menu, and pickers.

Options:
  --dry-run        Print every planned action without modifying disk or invoking services
  --purge-config   Also remove user configuration under $XDG_CONFIG_HOME/runeshell
  -h, --help       Show this help message

Environment overrides:
  BIN_DIR          Target binary directory (default: $HOME/.local/bin)
  XDG_CONFIG_HOME  Config root (default: $HOME/.config)
  XDG_DATA_HOME    Data root (default: $HOME/.local/share)
  XDG_STATE_HOME   State root (default: $HOME/.local/state)
  OMARCHY_PATH     Omarchy installation root (default: /usr/share/omarchy)
EOF
}

dry_run=0
purge_config=0

while (($# > 0)); do
  case "$1" in
    --dry-run)
      dry_run=1
      shift
      ;;
    --purge-config)
      purge_config=1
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

bin_dir="${BIN_DIR:-$HOME/.local/bin}"
config_home="${XDG_CONFIG_HOME:-$HOME/.config}"
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
state_home="${XDG_STATE_HOME:-$HOME/.local/state}"
# Kept for environment symmetry with install-local.sh.
: "${OMARCHY_PATH:=/usr/share/omarchy}"

bin_path="$bin_dir/runeshell"
startmenu_link="$bin_dir/omarchy-startmenu"
data_dir="$data_home/runeshell"
state_dir="$state_home/runeshell"
config_dir="$config_home/runeshell"
unit_dir="$config_home/systemd/user"
runeshell_unit="$unit_dir/runeshell.service"
startmenu_unit="$unit_dir/omarchy-startmenu.service"
bindings_file="$config_home/hypr/bindings.lua"
shell_json="$config_home/omarchy/shell.json"
quickshell_bar_id="local.runeshell-bar"
quickshell_bar_dir="$config_home/omarchy/plugins/$quickshell_bar_id"
legacy_plugin_dir="$config_home/omarchy/plugins/local.omarchy-startmenu"
bar_off_toggle="$state_home/omarchy/toggles/bar-off"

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

# Pre-flight validation before mutating any files or stopping services.
if ((!dry_run)) && [[ -f "$shell_json" ]] && ! command -v jq >/dev/null 2>&1; then
  printf 'error: `jq` is required to update %s\n' "$shell_json" >&2
  exit 1
fi

# 1. Stop, disable, and remove systemd user units.
if ((dry_run)); then
  dry "Would run: systemctl --user disable --now runeshell.service omarchy-startmenu.service"
  dry "Would remove: $runeshell_unit $startmenu_unit"
  dry "Would run: systemctl --user daemon-reload"
else
  log "Stopping and disabling runeshell.service and omarchy-startmenu.service"
  systemctl --user disable --now runeshell.service omarchy-startmenu.service 2>/dev/null || true
  rm -f "$runeshell_unit" "$startmenu_unit"
  systemctl --user daemon-reload 2>/dev/null || true
fi

# 2. Remove binaries, data, state (and user config only when --purge-config is given).
if ((dry_run)); then
  dry "Would remove: $bin_path $startmenu_link"
  dry "Would remove directory: $data_dir"
  dry "Would remove directory: $state_dir"
  if ((purge_config)); then
    dry "Would purge user config directory: $config_dir"
  else
    dry "Would preserve user config directory: $config_dir (pass --purge-config to remove)"
  fi
else
  log "Removing binaries and RuneShell data/state directories"
  rm -f "$bin_path" "$startmenu_link"
  rm -rf "$data_dir" "$state_dir"
  if ((purge_config)); then
    log "Purging user config directory $config_dir"
    rm -rf "$config_dir"
  elif [[ -e "$config_dir" || -L "$config_dir" ]]; then
    log "Preserving user config directory $config_dir (pass --purge-config to remove)"
  fi
fi

# 3. Revert Hyprland bindings.lua (strip both runeshell and legacy omarchy-startmenu blocks).
#    Record any Hyprland config errors and defer failing until after Omarchy's default bar &
#    shell have been restored so the user is never stranded without a bar.
runeshell_start_marker="-- runeshell: bindings start"
runeshell_end_marker="-- runeshell: bindings end"
legacy_start_marker="-- omarchy-startmenu: super-space start"
legacy_end_marker="-- omarchy-startmenu: super-space end"
hypr_failed=0

if ((dry_run)); then
  dry "Would strip runeshell and omarchy-startmenu blocks from $bindings_file (if present)"
  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
    dry "Would run: hyprctl reload && hyprctl configerrors"
  fi
else
  if [[ -f "$bindings_file" ]] && grep -Fqx -e "$runeshell_start_marker" -e "$legacy_start_marker" "$bindings_file"; then
    log "Reverting RuneShell bindings in $bindings_file"
    tmp_bind="$(mktemp "$bindings_file.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_bind")

    awk \
      -v s1="$runeshell_start_marker" -v e1="$runeshell_end_marker" \
      -v s2="$legacy_start_marker" -v e2="$legacy_end_marker" '
      $0 == s1 { skipping = 1; next }
      $0 == e1 { if (skipping == 1) { skipping = 0; next } }
      $0 == s2 { skipping = 2; next }
      $0 == e2 { if (skipping == 2) { skipping = 0; next } }
      !skipping { lines[++n] = $0 }
      END {
        while (n > 0 && lines[n] == "") n--
        for (i = 1; i <= n; i++) print lines[i]
      }
    ' "$bindings_file" > "$tmp_bind"

    set_temp_mode "$bindings_file" "$tmp_bind"
    if ! cmp -s "$bindings_file" "$tmp_bind"; then
      mv "$tmp_bind" "$bindings_file"
    fi
  fi

  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]] && command -v hyprctl >/dev/null 2>&1; then
    log "Reloading Hyprland configuration"
    if ! hyprctl reload >/dev/null; then
      printf 'warning: `hyprctl reload` exited non-zero\n' >&2
      hypr_failed=1
    else
      errors="$(hyprctl configerrors 2>/dev/null || true)"
      if [[ -n "${errors//[[:space:]]/}" ]]; then
        printf 'Hyprland config errors after reverting RuneShell bindings:\n%s\n' "$errors" >&2
        hypr_failed=1
      fi
    fi
  fi
fi

# 4. Restore full default Omarchy bar & menu in shell.json, remove Quickshell bar placeholder,
#    legacy plugin, and bar-off toggle.
if ((dry_run)); then
  dry "Would clear .bar.id = \"$quickshell_bar_id\", restore .runeshellOwnedPlugins out of .disabledPlugins, remove any legacy \"omarchy.bar\" from .disabledPlugins, and replace \"local.omarchy-startmenu\" -> \"omarchy.menu\" in $shell_json (if present)"
  dry "Would remove Quickshell bar placeholder directory: $quickshell_bar_dir"
  dry "Would remove legacy plugin directory: $legacy_plugin_dir"
  dry "Would remove bar-off toggle: $bar_off_toggle"
  dry "Would restart Omarchy shell (omarchy-restart-shell, or fallback to omarchy-shell shell rescanPlugins)"
else
  if [[ -f "$shell_json" ]]; then
    log "Restoring default Omarchy bar and menu in $shell_json"
    tmp_shell="$(mktemp "$shell_json.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_shell")

    jq --arg bar_id "$quickshell_bar_id" '
      (if (.runeshellOwnedPlugins | type) == "array" then
        .runeshellOwnedPlugins
      else [] end) as $owned
      | (if (.bar | type) == "object" and .bar.id == $bar_id then
        del(.bar.id)
      else . end)
      | (if (.disabledPlugins | type) == "array" then
        .disabledPlugins |= map(select(. != "omarchy.bar" and (. as $p | ($owned | index($p)) == null)))
      else . end)
      | del(.runeshellOwnedPlugins)
      | (if (.bar | type) == "object" and (.bar.layout | type) == "object" then
        .bar.layout |= with_entries(
          if (.value | type) == "array" then
            .value |= map(
              if . == "local.omarchy-startmenu" then
                "omarchy.menu"
              elif (. | type) == "object" and .id == "local.omarchy-startmenu" then
                .id = "omarchy.menu"
              else . end
            )
          else . end
        )
      else . end)
    ' "$shell_json" > "$tmp_shell"

    set_temp_mode "$shell_json" "$tmp_shell"
    if ! cmp -s "$shell_json" "$tmp_shell"; then
      mv "$tmp_shell" "$shell_json"
    fi
  fi

  if [[ -e "$quickshell_bar_dir" || -L "$quickshell_bar_dir" ]]; then
    log "Removing Quickshell bar placeholder $quickshell_bar_dir"
    rm -rf "$quickshell_bar_dir"
  fi

  if [[ -e "$legacy_plugin_dir" || -L "$legacy_plugin_dir" ]]; then
    log "Removing legacy Omarchy plugin $legacy_plugin_dir"
    rm -rf "$legacy_plugin_dir"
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

if ((dry_run)); then
  dry "Dry run complete; no changes were made."
elif ((hypr_failed)); then
  printf 'error: default Omarchy shell was restored, but Hyprland reported configuration errors above.\n' >&2
  exit 1
else
  log "RuneShell uninstalled and default Omarchy shell restored."
fi
