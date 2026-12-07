#!/usr/bin/env bash
set -euo pipefail
shopt -u patsub_replacement 2>/dev/null || true

usage() {
  cat <<'EOF'
Usage: uninstall-local.sh [OPTIONS]

Remove the local RuneShell installation, managed Omarchy shell shims, managed
D-Bus notification activation, bundled key-visualizer hook, and runeshell.service
/ legacy omarchy-startmenu.service, restore Hokum D-Bus activation and service
state (if previously enabled), revert Hyprland key-visualizer hook and RuneShell
bindings, and restore the full default Omarchy Quickshell bar, menu, and pickers.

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
launch_shell_shim="$bin_dir/omarchy-launch-shell"
restart_shell_shim="$bin_dir/omarchy-restart-shell"
data_dir="$data_home/runeshell"
key_visualizer_hook_dest="$data_dir/hooks/key-visualizer.lua"
state_dir="$state_home/runeshell"
hokum_was_enabled_marker="$state_dir/hokum-was-enabled"
dbus_services_dir="$data_home/dbus-1/services"
runeshell_dbus_service="$dbus_services_dir/org.runeshell.Notifications.service"
hokum_dbus_service="$dbus_services_dir/app.hokum.Notifications.service"
hokum_dbus_backup="$dbus_services_dir/app.hokum.Notifications.service.runeshell-bak"
config_dir="$config_home/runeshell"
unit_dir="$config_home/systemd/user"
runeshell_unit="$unit_dir/runeshell.service"
startmenu_unit="$unit_dir/omarchy-startmenu.service"
hyprland_lua="$config_home/hypr/hyprland.lua"
bindings_file="$config_home/hypr/bindings.lua"
shell_json="$config_home/omarchy/shell.json"
quickshell_bar_id="local.runeshell-bar"
quickshell_bar_dir="$config_home/omarchy/plugins/$quickshell_bar_id"
legacy_plugin_dir="$config_home/omarchy/plugins/local.omarchy-startmenu"
bar_off_toggle="$state_home/omarchy/toggles/bar-off"

SHIM_MARKER="# managed-by: runeshell"
KV_HOOK_START_MARKER="-- runeshell: key-visualizer-hook start"
KV_HOOK_ORIG_PREFIX="-- runeshell: key-visualizer-hook original: "
KV_HOOK_END_MARKER="-- runeshell: key-visualizer-hook end"
PATH_PREC_START_MARKER="-- runeshell: path-precedence start"
PATH_PREC_END_MARKER="-- runeshell: path-precedence end"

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

is_runeshell_managed_shim() {
  local path="$1"
  [[ -f "$path" && ! -L "$path" ]] && grep -Fqx -e "$SHIM_MARKER" "$path"
}

remove_managed_shim() {
  local target="$1"
  if is_runeshell_managed_shim "$target"; then
    log "Removing RuneShell-managed shim $target"
    rm -f "$target"
    hash -r 2>/dev/null || true
  elif [[ -e "$target" || -L "$target" ]]; then
    log "Preserving unmanaged user script $target"
  fi
}

# Pre-flight validation before mutating any files or stopping services.
if ((!dry_run)) && [[ -f "$shell_json" ]] && ! command -v jq >/dev/null 2>&1; then
  printf 'error: `jq` is required to update %s\n' "$shell_json" >&2
  exit 1
fi

# Check prior Hokum enabled marker BEFORE removing $state_dir.
restore_hokum=0
if [[ -f "$hokum_was_enabled_marker" ]]; then
  restore_hokum=1
fi

# 1. Stop, disable, and remove systemd user units, revert D-Bus notification activation,
#    and unmask / restore hokum.service (never touching ~/.config/hokum/).
if ((dry_run)); then
  dry "Would run: systemctl --user disable --now runeshell.service omarchy-startmenu.service"
  dry "Would remove: $runeshell_unit $startmenu_unit"
  dry "Would remove managed D-Bus activation file (only if carrying '$SHIM_MARKER'): $runeshell_dbus_service"
  dry "Would restore Hokum D-Bus activation backup: $hokum_dbus_backup -> $hokum_dbus_service (if present)"
  dry "Would run: systemctl --user unmask hokum.service"
  dry "Would run: systemctl --user daemon-reload"
  if ((restore_hokum)); then
    dry "Would run: systemctl --user enable --now hokum.service (prior enabled state recorded in $hokum_was_enabled_marker)"
  else
    dry "Would run: systemctl --user enable --now hokum.service (only if $hokum_was_enabled_marker exists)"
  fi
else
  log "Stopping and disabling runeshell.service and omarchy-startmenu.service"
  systemctl --user disable --now runeshell.service omarchy-startmenu.service 2>/dev/null || true
  rm -f "$runeshell_unit" "$startmenu_unit"

  if is_runeshell_managed_shim "$runeshell_dbus_service"; then
    log "Removing RuneShell-managed D-Bus activation file $runeshell_dbus_service"
    rm -f "$runeshell_dbus_service"
  elif [[ -e "$runeshell_dbus_service" || -L "$runeshell_dbus_service" ]]; then
    log "Preserving unmanaged D-Bus activation file $runeshell_dbus_service"
  fi

  if [[ -e "$hokum_dbus_backup" || -L "$hokum_dbus_backup" ]]; then
    log "Restoring Hokum D-Bus activation file $hokum_dbus_service"
    mv "$hokum_dbus_backup" "$hokum_dbus_service"
  fi

  log "Unmasking hokum.service (if masked)"
  systemctl --user unmask hokum.service 2>/dev/null || true
  systemctl --user daemon-reload 2>/dev/null || true
  if ((restore_hokum)); then
    log "Re-enabling and starting hokum.service (previously enabled)"
    systemctl --user enable --now hokum.service 2>/dev/null || true
  fi
fi

# 2. Remove binaries, RuneShell-managed shims (BEFORE restarting stock Omarchy shell),
#    bundled hooks/data, state (and user config only when --purge-config is given).
if ((dry_run)); then
  dry "Would remove: $bin_path $startmenu_link"
  dry "Would remove managed shims (only if carrying '$SHIM_MARKER'): $launch_shell_shim $restart_shell_shim"
  dry "Would remove bundled hook and data directory: $key_visualizer_hook_dest ($data_dir)"
  dry "Would remove directory: $state_dir"
  if ((purge_config)); then
    dry "Would purge user config directory: $config_dir"
  else
    dry "Would preserve user config directory: $config_dir (pass --purge-config to remove)"
  fi
else
  log "Removing binaries, managed shims, and RuneShell data/state directories"
  rm -f "$bin_path" "$startmenu_link"
  remove_managed_shim "$launch_shell_shim"
  remove_managed_shim "$restart_shell_shim"
  rm -f "$key_visualizer_hook_dest"
  rm -rf "$data_dir" "$state_dir"
  if ((purge_config)); then
    log "Purging user config directory $config_dir"
    rm -rf "$config_dir"
  elif [[ -e "$config_dir" || -L "$config_dir" ]]; then
    log "Preserving user config directory $config_dir (pass --purge-config to remove)"
  fi
fi

# 3. Revert Hyprland key-visualizer hook in hyprland.lua and managed bindings in bindings.lua.
#    Record any Hyprland config errors and defer failing until after Omarchy's default bar &
#    shell have been restored so the user is never stranded without a bar.
runeshell_start_marker="-- runeshell: bindings start"
runeshell_end_marker="-- runeshell: bindings end"
legacy_start_marker="-- omarchy-startmenu: super-space start"
legacy_end_marker="-- omarchy-startmenu: super-space end"
hypr_failed=0

if ((dry_run)); then
  dry "Would restore original key-visualizer hook and strip RuneShell PATH-precedence block in $hyprland_lua (if modified by RuneShell)"
  dry "Would strip runeshell and omarchy-startmenu blocks from $bindings_file (if present)"
  if [[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
    dry "Would run: hyprctl reload && hyprctl configerrors"
  fi
else
  if [[ -f "$hyprland_lua" ]] && grep -Fqx -e "$KV_HOOK_START_MARKER" -e "$PATH_PREC_START_MARKER" "$hyprland_lua"; then
    log "Reverting RuneShell hook and PATH-precedence edits in $hyprland_lua"
    tmp_hypr="$(mktemp "$hyprland_lua.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_hypr")

    awk \
      -v s="$KV_HOOK_START_MARKER" \
      -v p="$KV_HOOK_ORIG_PREFIX" \
      -v e="$KV_HOOK_END_MARKER" \
      -v ps="$PATH_PREC_START_MARKER" \
      -v pe="$PATH_PREC_END_MARKER" '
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
        in_block = 1
        next
      }
      in_block {
        if ($0 == e) {
          in_block = 0
          next
        }
        if (index($0, p) == 1) {
          lines[++n] = substr($0, length(p) + 1)
        }
        next
      }
      { lines[++n] = $0 }
      END {
        while (n > 0 && lines[n] == "") n--
        for (i = 1; i <= n; i++) print lines[i]
      }
    ' "$hyprland_lua" > "$tmp_hypr"

    set_temp_mode "$hyprland_lua" "$tmp_hypr"
    if ! cmp -s "$hyprland_lua" "$tmp_hypr"; then
      mv "$tmp_hypr" "$hyprland_lua"
    fi
  fi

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
#    legacy plugin, and bar-off toggle, and re-launch stock Omarchy shell.
if ((dry_run)); then
  dry "Would clear .bar.id = \"$quickshell_bar_id\", restore .runeshellOwnedPlugins out of .disabledPlugins, remove any legacy \"omarchy.bar\" from .disabledPlugins, replace \"local.omarchy-startmenu\" -> \"omarchy.menu\", and restore runeshell.agents/audio/bluetooth/notifications -> omarchy.* in $shell_json (if present)"
  dry "Would remove Quickshell bar placeholder directory: $quickshell_bar_dir"
  dry "Would remove legacy plugin directory: $legacy_plugin_dir"
  dry "Would remove bar-off toggle: $bar_off_toggle"
  dry "Would restart stock Omarchy shell (omarchy-restart-shell, or fallback to omarchy-shell shell rescanPlugins / omarchy-launch-shell)"
else
  if [[ -f "$shell_json" ]]; then
    log "Restoring default Omarchy bar and menu in $shell_json"
    tmp_shell="$(mktemp "$shell_json.tmp.XXXXXX")"
    CLEANUP_PATHS+=("$tmp_shell")

    jq --arg bar_id "$quickshell_bar_id" '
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
        (layout_has("omarchy.agents")) as $has_om_agents
        | (layout_has("omarchy.audio")) as $has_om_audio
        | (layout_has("omarchy.bluetooth")) as $has_om_bt
        | (layout_has("omarchy.notifications")) as $has_om_notif
        | .bar.layout |= with_entries(
            if (.value | type) == "array" then
              .value |= map(
                rename_entry("local.omarchy-startmenu"; "omarchy.menu")
                | (if $has_om_agents then . else rename_entry("runeshell.agents"; "omarchy.agents") end)
                | (if $has_om_audio then . else rename_entry("runeshell.audio"; "omarchy.audio") end)
                | (if $has_om_bt then . else rename_entry("runeshell.bluetooth"; "omarchy.bluetooth") end)
                | (if $has_om_notif then . else rename_entry("runeshell.notifications"; "omarchy.notifications") end)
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
    log "Restarting stock Omarchy shell"
    omarchy-restart-shell >/dev/null 2>&1 || true
  elif command -v omarchy-shell >/dev/null 2>&1 && omarchy-shell shell rescanPlugins >/dev/null 2>&1; then
    log "Rescanned Omarchy shell plugins"
  elif command -v omarchy-launch-shell >/dev/null 2>&1; then
    log "Launching stock Omarchy shell"
    omarchy-launch-shell </dev/null >/dev/null 2>&1 &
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
