-- Isolated nested Hyprland development configuration for runeshell (Hyprland Lua API).
-- Launched via `./scripts/hyprland-dev.sh` or `mise run hypr-dev`.
--
-- Uses ALT as the modifier so keybindings inside the nested Hyprland window do not collide with
-- host SUPER keybindings.

local mod = "ALT"

local function env_or(name, fallback)
    local value = os.getenv(name)
    if value == nil or value == "" then
        return fallback
    end
    return value
end

local function shell_quote(value)
    return "'" .. tostring(value):gsub("'", "'\\''") .. "'"
end

local dev_res = env_or("RUNESHELL_DEV_RES", "1440x900@60")
local runeshell_bin = env_or("RUNESHELL_BIN", "runeshell")
local runeshell_socket = env_or("RUNESHELL_SOCKET", "/tmp/runeshell-dev.sock")
local runeshell_floating = os.getenv("RUNESHELL_FLOATING") == "1"
local runeshell_theme = os.getenv("RUNESHELL_THEME") or ""
local runeshell_flags = os.getenv("RUNESHELL_FLAGS") or ""
local hokum_bin = os.getenv("RUNESHELL_HOKUM_BIN") or ""
local hokum_config_home = os.getenv("RUNESHELL_HOKUM_CONFIG_HOME") or ""
local terminal_bin = env_or("RUNESHELL_TERMINAL", "foot")

local function runeshell_ipc(args)
    return string.format(
        "%s ipc --socket %s %s",
        shell_quote(runeshell_bin),
        shell_quote(runeshell_socket),
        args
    )
end

-- Windowed Aquamarine Wayland output (`WAYLAND-1` on Aquamarine 0.16+, `WL-1` on older builds).
-- Bar space reservation is handled natively by runeshell via zwlr_layer_shell_v1 exclusive_zone.
hl.monitor({
    output = "WAYLAND-1",
    mode = dev_res,
    position = "0x0",
    scale = 1,
})
hl.monitor({
    output = "WL-1",
    mode = dev_res,
    position = "0x0",
    scale = 1,
})
hl.monitor({
    output = "",
    mode = "preferred",
    position = "auto",
    scale = 1,
})

-- Exit the nested Hyprland session cleanly if the user closes its host window instead of leaving
-- a headless FALLBACK output running in the background.
hl.on("monitor.removed", function(monitor)
    local name = monitor and monitor.name or ""
    if name == "WAYLAND-1" or name == "WL-1" then
        hl.dispatch(hl.dsp.exit())
    end
end)

hl.config({
    general = {
        gaps_in = 8,
        gaps_out = 12,
        border_size = 2,
        col = {
            active_border = { colors = { "rgba(3ee0e8ee)", "rgba(f2751aee)" }, angle = 45 },
            inactive_border = "rgba(46676da8)",
        },
        layout = "dwindle",
    },

    decoration = {
        rounding = 8,
        active_opacity = 1.0,
        inactive_opacity = 0.96,
        blur = {
            enabled = true,
            size = 6,
            passes = 2,
        },
    },

    animations = {
        enabled = true,
    },

    input = {
        kb_layout = "us",
        follow_mouse = 1,
    },

    misc = {
        disable_hyprland_logo = true,
        disable_splash_rendering = true,
        background_color = "rgb(0b1014)",
    },
})

hl.curve("snappy", { type = "bezier", points = { { 0.16, 1.0 }, { 0.3, 1.0 } } })
hl.animation({ leaf = "windows",    enabled = true, speed = 3, bezier = "snappy" })
hl.animation({ leaf = "workspaces", enabled = true, speed = 3, bezier = "snappy", style = "slide" })
hl.animation({ leaf = "layers",     enabled = true, speed = 2, bezier = "snappy", style = "fade" })

-- Start Anomalyco's Hokum notification/sound/Bluetooth service (with `--replace` so dev config
-- wins even if D-Bus auto-activation triggers first) and the single unified runeshell daemon
-- (multi-monitor Luau bar, panels, HUD, embedded Start Menu, and Unified Settings).
hl.on("hyprland.start", function()
    if hokum_bin ~= "" then
        local hokum_cmd = string.format("exec %s service --replace", shell_quote(hokum_bin))
        if hokum_config_home ~= "" then
            hokum_cmd = string.format("XDG_CONFIG_HOME=%s %s", shell_quote(hokum_config_home), hokum_cmd)
        end
        hl.exec_cmd(hokum_cmd)
    end

    local daemon_cmd = string.format(
        "exec %s daemon --socket %s",
        shell_quote(runeshell_bin),
        shell_quote(runeshell_socket)
    )
    if runeshell_floating then
        daemon_cmd = daemon_cmd .. " --floating"
    end
    if runeshell_theme ~= "" then
        daemon_cmd = daemon_cmd .. " --theme " .. shell_quote(runeshell_theme)
    end
    if runeshell_flags ~= "" then
        daemon_cmd = daemon_cmd .. " " .. runeshell_flags
    end
    hl.exec_cmd(daemon_cmd)
end)

-- Core nested Hyprland navigation
hl.bind(mod .. " + Return", hl.dsp.exec_cmd(string.format("exec %s", shell_quote(terminal_bin))))
hl.bind(mod .. " + Q", hl.dsp.window.close())
hl.bind(mod .. " + SHIFT + E", hl.dsp.exit())

-- Workspace switching (updates runeshell Luau workspaces widget live via .socket2.sock)
for i = 1, 5 do
    hl.bind(mod .. " + " .. i, hl.dsp.focus({ workspace = i }))
    hl.bind(mod .. " + SHIFT + " .. i, hl.dsp.window.move({ workspace = i }))
end

-- Unified RuneShell (in-process Start Menu, Unified Settings, QuickPanel, and Luau bar) controls
hl.bind(mod .. " + space", hl.dsp.exec_cmd(runeshell_ipc("call shell toggle-launcher")))
hl.bind(mod .. " + SHIFT + space", hl.dsp.exec_cmd(runeshell_ipc("call shell toggle-launcher apps")))
hl.bind(
    mod .. " + S",
    hl.dsp.exec_cmd(string.format("%s settings --socket %s", shell_quote(runeshell_bin), shell_quote(runeshell_socket)))
)
hl.bind(mod .. " + D", hl.dsp.exec_cmd(runeshell_ipc("toggle quick-panel")))
hl.bind(mod .. " + T", hl.dsp.exec_cmd(runeshell_ipc("call shell cycle-theme")))
hl.bind(mod .. " + F", hl.dsp.exec_cmd(runeshell_ipc("call status-bar toggle-floating")))
hl.bind(mod .. " + R", hl.dsp.exec_cmd(runeshell_ipc("reload")))

-- Hokum notifications & control center (Omarchy-style comma binds + quick section launchers)
hl.bind(mod .. " + comma", hl.dsp.exec_cmd(runeshell_ipc("call shell dismiss-notification")))
hl.bind(mod .. " + SHIFT + comma", hl.dsp.exec_cmd(runeshell_ipc("call shell dismiss-notification all")))
hl.bind(mod .. " + CTRL + comma", hl.dsp.exec_cmd(runeshell_ipc("call shell toggle-dnd")))
hl.bind(mod .. " + N", hl.dsp.exec_cmd(runeshell_ipc("call shell open-hokum notifications")))
hl.bind(mod .. " + SHIFT + N", hl.dsp.exec_cmd(runeshell_ipc("call shell test-notification")))
hl.bind(mod .. " + V", hl.dsp.exec_cmd(runeshell_ipc("call shell open-hokum sound")))
hl.bind(mod .. " + B", hl.dsp.exec_cmd(runeshell_ipc("call shell open-hokum bt")))

-- Mouse move/resize
hl.bind(mod .. " + mouse:272", hl.dsp.window.drag(), { mouse = true })
hl.bind(mod .. " + mouse:273", hl.dsp.window.resize(), { mouse = true })
