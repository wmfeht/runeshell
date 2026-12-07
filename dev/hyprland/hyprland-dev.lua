-- Isolated nested Hyprland development configuration for runeshell.
-- Launched via `./scripts/hyprland-dev.sh` or `mise run hypr-dev`.
--
-- Uses ALT as the modifier so keybindings inside the nested Hyprland window do not collide with
-- host SUPER keybindings.

local mod = "ALT"

local resolution = os.getenv("RUNESHELL_DEV_RES")
if not resolution or resolution == "" then
    resolution = "1440x900@60"
end

-- Windowed Aquamarine Wayland output (`WL-1`).
-- Bar space reservation is handled natively by runeshell via zwlr_layer_shell_v1 exclusive_zone.
hl.monitor({
    output = "WL-1",
    mode = resolution,
    position = "0x0",
    scale = 1,
})
hl.monitor({
    output = "",
    mode = "preferred",
    position = "auto",
    scale = 1,
})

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
hl.animation({ leaf = "windows", enabled = true, speed = 3, bezier = "snappy" })
hl.animation({ leaf = "workspaces", enabled = true, speed = 3, bezier = "snappy", style = "slide" })
hl.animation({ leaf = "layers", enabled = true, speed = 2, bezier = "snappy", style = "fade" })

-- Start runeshell daemon, the warm startmenu-concept launcher daemon, and Anomalyco's Hokum
-- notification + sound + Bluetooth service inside the nested Hyprland compositor.
hl.on("hyprland.start", function()
    hl.exec_cmd('sh -c \'exec "${RUNESHELL_BIN:-runeshell}" daemon --socket "${RUNESHELL_SOCKET:-/tmp/runeshell-dev.sock}" ${RUNESHELL_FLAGS:-}\'')
    hl.exec_cmd('sh -c \'if [ -n "${RUNESHELL_LAUNCHER_BIN:-}" ] && [ -x "${RUNESHELL_LAUNCHER_BIN}" ]; then exec "${RUNESHELL_LAUNCHER_BIN}" daemon --socket "${RUNESHELL_LAUNCHER_SOCKET:-/tmp/runeshell-startmenu-dev.sock}"; fi\'')
    hl.exec_cmd('sh -c \'if [ -n "${RUNESHELL_HOKUM_BIN:-}" ] && [ -x "${RUNESHELL_HOKUM_BIN}" ]; then XDG_CONFIG_HOME="${RUNESHELL_HOKUM_CONFIG_HOME:-${XDG_CONFIG_HOME:-$HOME/.config}}" exec "${RUNESHELL_HOKUM_BIN}" service; fi\'')
end)

local function ipc_cmd(args)
    return 'sh -c \'"${RUNESHELL_BIN:-runeshell}" ipc --socket "${RUNESHELL_SOCKET:-/tmp/runeshell-dev.sock}" ' .. args .. '\''
end

-- Core nested Hyprland navigation
hl.bind(mod .. " + Return", hl.dsp.exec_cmd('sh -c \'exec "${RUNESHELL_TERMINAL:-foot}"\''))
hl.bind(mod .. " + Q", hl.dsp.window.close())
hl.bind(mod .. " + SHIFT + E", hl.dsp.exit())

-- Workspace switching (updates runeshell StatusBar live via .socket2.sock)
for i = 1, 5 do
    hl.bind(mod .. " + " .. i, hl.dsp.focus({ workspace = i }))
    hl.bind(mod .. " + SHIFT + " .. i, hl.dsp.window.move({ workspace = i }))
end

-- RuneShell, startmenu-concept launcher, and Hokum controls
hl.bind(mod .. " + space", hl.dsp.exec_cmd(ipc_cmd("call shell toggle-launcher")))
hl.bind(mod .. " + SHIFT + space", hl.dsp.exec_cmd(ipc_cmd("call shell toggle-launcher apps")))
hl.bind(mod .. " + D", hl.dsp.exec_cmd(ipc_cmd("toggle quick-panel")))
hl.bind(mod .. " + T", hl.dsp.exec_cmd(ipc_cmd("call shell cycle-theme")))
hl.bind(mod .. " + F", hl.dsp.exec_cmd(ipc_cmd("call status-bar toggle-floating")))
hl.bind(mod .. " + R", hl.dsp.exec_cmd(ipc_cmd("reload")))

-- Hokum notifications & control center (Omarchy-style comma binds + quick section launchers)
hl.bind(mod .. " + comma", hl.dsp.exec_cmd(ipc_cmd("call shell dismiss-notification")))
hl.bind(mod .. " + SHIFT + comma", hl.dsp.exec_cmd(ipc_cmd("call shell dismiss-notification all")))
hl.bind(mod .. " + CTRL + comma", hl.dsp.exec_cmd(ipc_cmd("call shell toggle-dnd")))
hl.bind(mod .. " + N", hl.dsp.exec_cmd(ipc_cmd("call shell open-hokum notifications")))
hl.bind(mod .. " + SHIFT + N", hl.dsp.exec_cmd(ipc_cmd("call shell test-notification")))
hl.bind(mod .. " + V", hl.dsp.exec_cmd(ipc_cmd("call shell open-hokum sound")))
hl.bind(mod .. " + B", hl.dsp.exec_cmd(ipc_cmd("call shell open-hokum bt")))

-- Mouse move/resize
hl.bind(mod .. " + mouse:272", hl.dsp.window.drag(), { mouse = true })
hl.bind(mod .. " + mouse:273", hl.dsp.window.resize(), { mouse = true })
