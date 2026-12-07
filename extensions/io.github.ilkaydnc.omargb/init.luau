--!strict
-- RuneGB extension entry point: bar dot indicator, pure-Luau OpenRGB SDK client,
-- live themeSync with 350ms debounce, smart blackout stealth mode, and 11 IPC commands.

local model = require("model")
local panel = require("panel")
local protocol = require("protocol")

type DeviceInfo = model.DeviceInfo
type HsvColor = model.HsvColor
type Client = protocol.Client

export type OffSnapshot = {
	mode: number?,
	color: string?,
}

export type Config = {
	themeSync: boolean,
	vividAccent: boolean,
	autoStartServer: boolean,
	host: string,
	port: number,
	off: { [string]: OffSnapshot },
}

export type State = {
	config: Config,
	client: Client,
	off_map: { [string]: OffSnapshot },
	accent_hex: string,
	fg_hex: string,
	has_openrgb: boolean,
	action_error: string,
	cursor_active: boolean,
	selected_index: number,
	expanded_device: number,
	edit_hsv: HsvColor,
	poll_timer: string?,
	theme_timer: string?,
	flush_timer: string?,
	get_device_accent: () -> string,
}

local TOPIC_POLL = "omargb.poll"
local TOPIC_THEME_APPLY = "omargb.theme_sync_apply"
local TOPIC_FLUSH_COLORS = "omargb.flush_colors"
local TOPIC_THEME_CHANGED = "theme.changed"

local M = {}

local function copyOffMap(src: { [string]: OffSnapshot }?): { [string]: OffSnapshot }
	local out: { [string]: OffSnapshot } = {}
	if type(src) == "table" then
		for k, v in pairs(src) do
			if type(k) == "string" and type(v) == "table" then
				local snap: OffSnapshot = {}
				if type(v.mode) == "number" then
					snap.mode = v.mode
				end
				if type(v.color) == "string" then
					snap.color = model.hexOf(v.color)
				end
				out[k] = snap
			end
		end
	end
	return out
end

local function normalizeConfig(raw: any): Config
	local cfg = if type(raw) == "table" then raw else {}
	local host = if type(cfg.host) == "string" and cfg.host ~= "" then cfg.host else "127.0.0.1"
	local portNum = tonumber(cfg.port) or 6742
	local port = model.clamp(model.round(portNum), 1, 65535)
	return {
		themeSync = cfg.themeSync == true,
		vividAccent = cfg.vividAccent ~= false,
		autoStartServer = cfg.autoStartServer ~= false,
		host = host,
		port = port,
		off = copyOffMap(cfg.off),
	}
end

local function readThemeColors(): (string, string)
	local ok, tokens = pcall(shell.theme.tokens)
	if not ok or type(tokens) ~= "table" then
		return "", "#ffffff"
	end
	local accent = model.hexOf(tokens["accent"])
	local fg = model.hexOf(tokens["bar.fg"] or tokens["foreground"])
	if fg == "" then
		fg = "#ffffff"
	end
	return accent, fg
end

local function detectOpenRgbBinary(): boolean
	local ok, out = pcall(shell.process.run, "which", { "openrgb" }, { timeout_ms = 500 })
	if ok and type(out) == "table" and out.exit_code == 0 and type(out.stdout) == "string" and out.stdout ~= "" then
		return true
	end
	return false
end

local function deviceAccentFor(state: State): string
	if state.accent_hex == "" then
		return ""
	end
	if state.config.vividAccent then
		return model.ledAccent(state.accent_hex)
	end
	return state.accent_hex
end

local function persistConfig(state: State, patch: { [string]: any })
	for k, v in pairs(patch) do
		if k == "themeSync" then
			state.config.themeSync = v == true
		elseif k == "vividAccent" then
			state.config.vividAccent = v ~= false
		elseif k == "autoStartServer" then
			state.config.autoStartServer = v ~= false
		elseif k == "host" and type(v) == "string" and v ~= "" then
			state.config.host = v
		elseif k == "port" and type(v) == "number" then
			state.config.port = model.clamp(model.round(v), 1, 65535)
		elseif k == "off" and type(v) == "table" then
			state.off_map = copyOffMap(v)
			state.config.off = state.off_map
		end
	end
	pcall(shell.config.update_self, patch)
end

local function syncEditColor(state: State)
	if state.expanded_device < 1 or state.expanded_device > #state.client.devices then
		return
	end
	local dev = state.client.devices[state.expanded_device]
	local current = model.hexOf(dev.color)
	if current == "" then
		return
	end
	local editHex = model.hsvToHex(state.edit_hsv.h, state.edit_hsv.s, state.edit_hsv.v)
	if current ~= editHex then
		state.edit_hsv = model.rgbToHsv(current)
	end
end

local function isStealth(state: State): boolean
	local devices = state.client.devices
	if #devices == 0 then
		return false
	end
	for _, dev in ipairs(devices) do
		if state.off_map[dev.name] == nil then
			return false
		end
	end
	return true
end

local function blackoutDevice(state: State, dev: DeviceInfo): OffSnapshot
	local snap: OffSnapshot = {
		mode = dev.activeMode,
	}
	local currentColor = model.hexOf(dev.color)
	if currentColor ~= "" then
		snap.color = currentColor
	end
	if model.hasColorMode(dev) then
		local ok, err = protocol.setColor(state.client, dev.index, "#000000", nil, false)
		if not ok and err ~= nil then
			state.action_error = err
		end
	else
		local offIdx = model.offModeIndex(dev)
		if offIdx >= 0 then
			local ok, err = protocol.setMode(state.client, dev.index, offIdx, nil)
			if not ok and err ~= nil then
				state.action_error = err
			end
		end
	end
	return snap
end

local function restoreDevice(state: State, dev: DeviceInfo, snap: OffSnapshot?)
	local modeIdx = if snap ~= nil and type(snap.mode) == "number" then snap.mode else -1
	local color = if snap ~= nil then model.hexOf(snap.color) else ""
	if modeIdx >= 0 and modeIdx < #dev.modes then
		local ok, err = protocol.setMode(state.client, dev.index, modeIdx, if color ~= "" then color else nil)
		if not ok and err ~= nil then
			state.action_error = err
		end
	elseif color ~= "" then
		local ok, err = protocol.setColor(state.client, dev.index, color, nil, false)
		if not ok and err ~= nil then
			state.action_error = err
		end
	else
		local fallback = deviceAccentFor(state)
		if fallback == "" then
			fallback = "#ffffff"
		end
		local ok, err = protocol.setColor(state.client, dev.index, fallback, nil, false)
		if not ok and err ~= nil then
			state.action_error = err
		end
	end
end

local function toggleDevicePower(state: State, rowIndex: number)
	local dev = state.client.devices[rowIndex]
	if dev == nil or not state.client.connected then
		return
	end
	local nextOff = copyOffMap(state.off_map)
	if nextOff[dev.name] ~= nil then
		local snap = nextOff[dev.name]
		nextOff[dev.name] = nil
		restoreDevice(state, dev, snap)
	else
		nextOff[dev.name] = blackoutDevice(state, dev)
	end
	persistConfig(state, { off = nextOff })
end

local function setStealth(state: State, on: boolean)
	if not state.client.connected or #state.client.devices == 0 then
		return
	end
	local nextOff = copyOffMap(state.off_map)
	for _, dev in ipairs(state.client.devices) do
		if on and nextOff[dev.name] == nil then
			nextOff[dev.name] = blackoutDevice(state, dev)
		elseif not on and nextOff[dev.name] ~= nil then
			restoreDevice(state, dev, nextOff[dev.name])
			nextOff[dev.name] = nil
		end
	end
	persistConfig(state, { off = nextOff })
end

local function toggleStealth(state: State)
	setStealth(state, not isStealth(state))
end

local function noteManualColor(state: State, dev: DeviceInfo, hex: string)
	local patch: { [string]: any } = {}
	local dirty = false
	if state.off_map[dev.name] ~= nil then
		local nextOff = copyOffMap(state.off_map)
		nextOff[dev.name] = nil
		patch.off = nextOff
		dirty = true
	end
	if state.config.themeSync and model.hexOf(hex) ~= deviceAccentFor(state) then
		patch.themeSync = false
		dirty = true
	end
	if dirty then
		persistConfig(state, patch)
	end
end

local function setAll(state: State, hex: string)
	local color = model.hexOf(hex)
	if color == "" or not state.client.connected then
		return
	end
	local ok, err = protocol.setAll(state.client, color, nil)
	if not ok and err ~= nil then
		state.action_error = err
	else
		state.action_error = ""
	end
	local patch: { [string]: any } = {}
	local dirty = false
	if next(state.off_map) ~= nil then
		patch.off = {}
		dirty = true
	end
	if state.config.themeSync and color ~= deviceAccentFor(state) then
		patch.themeSync = false
		dirty = true
	end
	if dirty then
		persistConfig(state, patch)
	end
	syncEditColor(state)
end

local function applyAccent(state: State)
	local accent = deviceAccentFor(state)
	if accent ~= "" then
		setAll(state, accent)
	end
end

local function applyThemeSync(state: State)
	if not state.config.themeSync or not state.client.connected then
		return
	end
	local accent = deviceAccentFor(state)
	if accent == "" then
		return
	end
	local ok, err = protocol.setAll(state.client, accent, state.off_map)
	if not ok and err ~= nil then
		state.action_error = err
	else
		state.action_error = ""
	end
	syncEditColor(state)
end

local function scheduleThemeSync(state: State)
	if not state.config.themeSync then
		return
	end
	if state.theme_timer ~= nil then
		pcall(shell.timer.cancel, state.theme_timer)
		state.theme_timer = nil
	end
	local ok, timerId = pcall(shell.timer.after_ms, 350, TOPIC_THEME_APPLY)
	if ok and type(timerId) == "string" then
		state.theme_timer = timerId
	end
end

local function setThemeSync(state: State, enabled: boolean)
	persistConfig(state, { themeSync = enabled })
	if enabled then
		scheduleThemeSync(state)
	end
end

local function setDeviceMode(state: State, rowIndex: number, modeIdx: number)
	local dev = state.client.devices[rowIndex]
	if dev == nil or not state.client.connected then
		return
	end
	if modeIdx < 0 or modeIdx >= #dev.modes then
		return
	end
	local ok, err = protocol.setMode(state.client, dev.index, modeIdx, nil)
	if not ok and err ~= nil then
		state.action_error = err
	else
		state.action_error = ""
	end
	local patch: { [string]: any } = {}
	local dirty = false
	if state.off_map[dev.name] ~= nil then
		local nextOff = copyOffMap(state.off_map)
		nextOff[dev.name] = nil
		patch.off = nextOff
		dirty = true
	end
	local newMode = dev.modes[modeIdx + 1]
	if state.config.themeSync and newMode ~= nil and not newMode.acceptsColor then
		patch.themeSync = false
		dirty = true
	end
	if dirty then
		persistConfig(state, patch)
	end
	syncEditColor(state)
end

local function stepMode(state: State, rowIndex: number, delta: number)
	local dev = state.client.devices[rowIndex]
	if dev == nil or #dev.modes == 0 then
		return
	end
	local nextIdx = (dev.activeMode + delta) % #dev.modes
	setDeviceMode(state, rowIndex, nextIdx)
end

local function toggleExpand(state: State, rowIndex: number)
	if state.expanded_device == rowIndex then
		state.expanded_device = -1
	else
		state.expanded_device = rowIndex
		state.selected_index = rowIndex
		syncEditColor(state)
	end
end

local function refreshDevices(state: State)
	if not state.client.connected then
		local ok = protocol.connect(state.client, state.config.autoStartServer)
		if ok and state.config.themeSync then
			scheduleThemeSync(state)
		end
	else
		local ok, err = protocol.refreshAll(state.client)
		if not ok and err ~= nil then
			protocol.drop(state.client, err)
		end
	end
	if state.expanded_device > #state.client.devices then
		state.expanded_device = -1
	end
	if state.selected_index > #state.client.devices then
		state.selected_index = math.max(1, #state.client.devices)
	end
	syncEditColor(state)
end

local function scheduleColorFlush(state: State)
	if state.flush_timer ~= nil then
		return
	end
	local ok, timerId = pcall(shell.timer.after_ms, protocol.COLOR_FLUSH_MS, TOPIC_FLUSH_COLORS)
	if ok and type(timerId) == "string" then
		state.flush_timer = timerId
	end
end

local function extractNumber(payload: any, key: string?): number?
	if type(payload) == "number" then
		return payload
	elseif type(payload) == "string" then
		return tonumber(payload)
	elseif type(payload) == "table" then
		if key ~= nil and payload[key] ~= nil then
			return tonumber(payload[key])
		end
		if payload.value ~= nil then
			return tonumber(payload.value)
		end
	end
	return nil
end

local function extractString(payload: any, key: string?): string?
	if type(payload) == "string" then
		return payload
	elseif type(payload) == "table" then
		if key ~= nil and type(payload[key]) == "string" then
			return payload[key]
		end
		if type(payload.value) == "string" then
			return payload.value
		end
	end
	return nil
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(ctx: InitCtx): State
	local cfg = normalizeConfig(ctx.config)
	local accent, fg = readThemeColors()
	local client = protocol.newClient(cfg.host, cfg.port)

	local state: State = {
		config = cfg,
		client = client,
		off_map = copyOffMap(cfg.off),
		accent_hex = accent,
		fg_hex = fg,
		has_openrgb = detectOpenRgbBinary(),
		action_error = "",
		cursor_active = false,
		selected_index = 1,
		expanded_device = -1,
		edit_hsv = { h = 0, s = 0, v = 100 },
		poll_timer = nil,
		theme_timer = nil,
		flush_timer = nil,
		get_device_accent = function(): string
			return ""
		end,
	}
	state.get_device_accent = function(): string
		return deviceAccentFor(state)
	end

	pcall(shell.theme.on_change)
	pcall(shell.ipc.register, "omargb")

	-- Initial connection attempt
	local okConn = protocol.connect(state.client, state.config.autoStartServer)
	if okConn and state.config.themeSync then
		scheduleThemeSync(state)
	end

	-- 2.0s diff-poll & reconnect loop
	local okPoll, pollId = pcall(shell.timer.every_ms, protocol.POLL_INTERVAL_MS, TOPIC_POLL)
	if okPoll and type(pollId) == "string" then
		state.poll_timer = pollId
	end

	return state
end

function M.render_bar(state: State, monitorCtx: MonitorCtx): ViewNode
	local connected = state.client.connected == true
	local devices = state.client.devices
	local summary = if connected then model.summaryColor(devices) else ""
	local fill = if connected and summary ~= "" then summary else "transparent"
	local borderAlpha = if connected then 0.85 else 0.4
	local borderColor = model.withAlpha(state.fg_hex, borderAlpha)

	local tip: string
	if connected then
		tip = "RuneGB · " .. model.plural(#devices, "device")
	elseif state.client.serverStarting then
		tip = "RuneGB · starting server"
	else
		tip = "RuneGB · not connected"
	end

	local scale = if monitorCtx.font_scale > 0 then monitorCtx.font_scale else 1.0
	local dotSize = math.max(10, model.round(13 * scale))
	local slotSize = model.round(27 * scale)

	return ui.box({
		key = "omargb-bar-slot",
		width = slotSize,
		height = monitorCtx.bar_thickness,
		align = "center",
		justify = "center",
		tooltip = tip,
		on_press = "toggle_panel",
		on_secondary_press = "apply_accent",
		on_middle_press = "toggle_theme_sync",
	}, {
		ui.dot({
			key = "omargb-bar-dot",
			diameter = dotSize,
			fill = fill,
			border_color = borderColor,
			border_width = 1.5,
			tooltip = tip,
		}),
	})
end

function M.render_panel(state: State, panelCtx: PanelCtx): ViewNode
	return panel.render(state, panelCtx)
end

function M.on_action(state: State, actionId: string, payload: JsonValue)
	if actionId == "toggle_panel" then
		pcall(shell.ui.toggle_panel, "omargb")
	elseif actionId == "apply_accent" then
		applyAccent(state)
	elseif actionId == "toggle_theme_sync" then
		setThemeSync(state, not state.config.themeSync)
	elseif actionId == "toggle_stealth" then
		toggleStealth(state)
	elseif actionId == "refresh" then
		refreshDevices(state)
	elseif actionId == "start_server" then
		local ok, err = protocol.startServer(state.client)
		if not ok and err ~= nil then
			state.action_error = err
		end
	elseif actionId == "install_openrgb" then
		pcall(shell.process.spawn_detached, "omarchy-launch-floating-terminal-with-presentation", {
			"sudo pacman -S openrgb",
		})
	elseif actionId == "set_all" then
		local color = extractString(payload, "color")
		if color ~= nil then
			setAll(state, color)
		end
	elseif actionId == "toggle_expand" then
		local idx = extractNumber(payload, "index")
		if idx ~= nil then
			toggleExpand(state, idx)
		end
	elseif actionId == "toggle_device_power" then
		local idx = extractNumber(payload, "index")
		if idx ~= nil then
			toggleDevicePower(state, idx)
		end
	elseif actionId == "step_mode" then
		local idx = extractNumber(payload, "index")
		local delta = extractNumber(payload, "delta") or 1
		if idx ~= nil then
			stepMode(state, idx, delta)
		end
	elseif actionId == "set_mode" then
		local idx = extractNumber(payload, "device_index") or state.expanded_device
		local modeVal = extractNumber(payload, "mode") or extractNumber(payload, "value")
		if idx ~= nil and modeVal ~= nil then
			setDeviceMode(state, idx, modeVal)
		end
	elseif actionId == "pick_device_color" then
		local idx = extractNumber(payload, "index") or state.expanded_device
		local color = extractString(payload, "color")
		local dev = if idx ~= nil then state.client.devices[idx] else nil
		if dev ~= nil and color ~= nil then
			state.edit_hsv = model.rgbToHsv(color)
			local ok, err = protocol.setColor(state.client, dev.index, color, nil, false)
			if not ok and err ~= nil then
				state.action_error = err
			else
				state.action_error = ""
			end
			noteManualColor(state, dev, color)
		end
	elseif actionId == "preview_hsv" then
		local field = extractString(payload, "field")
		local val = extractNumber(payload, "value")
		local idx = extractNumber(payload, "index") or state.expanded_device
		local dev = if idx ~= nil then state.client.devices[idx] else nil
		if field ~= nil and val ~= nil then
			if field == "h" then
				state.edit_hsv.h = model.clamp(model.round(val), 0, 359)
			elseif field == "s" then
				state.edit_hsv.s = model.clamp(model.round(val), 0, 100)
			elseif field == "v" then
				state.edit_hsv.v = model.clamp(model.round(val), 0, 100)
			end
			if dev ~= nil and state.client.connected then
				local hex = model.hsvToHex(state.edit_hsv.h, state.edit_hsv.s, state.edit_hsv.v)
				if protocol.queuePreviewColor(state.client, dev.index, hex) then
					scheduleColorFlush(state)
				end
			end
		end
	elseif actionId == "commit_hsv" then
		local idx = extractNumber(payload, "index") or state.expanded_device
		local dev = if idx ~= nil then state.client.devices[idx] else nil
		if dev ~= nil and state.client.connected then
			local hex = model.hsvToHex(state.edit_hsv.h, state.edit_hsv.s, state.edit_hsv.v)
			local ok, err = protocol.setColor(state.client, dev.index, hex, nil, false)
			if not ok and err ~= nil then
				state.action_error = err
			else
				state.action_error = ""
			end
			noteManualColor(state, dev, hex)
		end
	elseif actionId == "set_brightness" then
		local idx = extractNumber(payload, "index") or state.expanded_device
		local pct = extractNumber(payload, "value")
		local dev = if idx ~= nil then state.client.devices[idx] else nil
		local mode = model.activeMode(dev)
		if dev ~= nil and mode ~= nil and pct ~= nil and state.client.connected then
			local raw = model.rangeValue(pct / 100, mode.brightnessMin, mode.brightnessMax)
			local ok, err = protocol.setBrightness(state.client, dev.index, raw)
			if not ok and err ~= nil then
				state.action_error = err
			end
		end
	elseif actionId == "set_speed" then
		local idx = extractNumber(payload, "index") or state.expanded_device
		local pct = extractNumber(payload, "value")
		local dev = if idx ~= nil then state.client.devices[idx] else nil
		local mode = model.activeMode(dev)
		if dev ~= nil and mode ~= nil and pct ~= nil and state.client.connected then
			local raw = model.rangeValue(pct / 100, mode.speedMin, mode.speedMax)
			local ok, err = protocol.setSpeed(state.client, dev.index, raw)
			if not ok and err ~= nil then
				state.action_error = err
			end
		end
	elseif actionId == "save_device" then
		local idx = extractNumber(payload, "index") or state.expanded_device
		local dev = if idx ~= nil then state.client.devices[idx] else nil
		if dev ~= nil and state.client.connected then
			local ok, err = protocol.saveDevice(state.client, dev.index)
			if not ok and err ~= nil then
				state.action_error = err
			end
		end
	elseif actionId == "panel_key" or actionId == "key" then
		local key = extractString(payload, "key") or extractString(payload, "text")
		if key == nil then
			return
		end
		local lower = string.lower(key)
		local n = #state.client.devices
		if lower == "escape" or lower == "esc" then
			pcall(shell.ui.close_panel, "omargb")
		elseif lower == "j" or lower == "down" then
			if n > 0 then
				if not state.cursor_active then
					state.cursor_active = true
				else
					state.selected_index = model.clamp(state.selected_index + 1, 1, n)
				end
			end
		elseif lower == "k" or lower == "up" then
			if n > 0 then
				if not state.cursor_active then
					state.cursor_active = true
				else
					state.selected_index = model.clamp(state.selected_index - 1, 1, n)
				end
			end
		elseif lower == "h" or lower == "left" then
			if n > 0 then
				state.cursor_active = true
				stepMode(state, state.selected_index, -1)
			end
		elseif lower == "l" or lower == "right" then
			if n > 0 then
				state.cursor_active = true
				stepMode(state, state.selected_index, 1)
			end
		elseif lower == "enter" or lower == "return" or lower == "space" or key == " " then
			if n > 0 then
				state.cursor_active = true
				toggleExpand(state, model.clamp(state.selected_index, 1, n))
			end
		elseif lower == "a" then
			applyAccent(state)
		elseif lower == "t" then
			setThemeSync(state, not state.config.themeSync)
		elseif lower == "o" then
			toggleStealth(state)
		elseif lower == "r" then
			refreshDevices(state)
		elseif lower == "s" then
			local dev = state.client.devices[state.selected_index]
			if dev ~= nil and state.client.connected then
				local mode = model.activeMode(dev)
				if mode ~= nil and mode.canSave then
					protocol.saveDevice(state.client, dev.index)
				end
			end
		end
	end
end

function M.on_event(state: State, topic: string, payload: JsonValue)
	if topic == TOPIC_THEME_CHANGED then
		local accent: string = ""
		local fg: string = state.fg_hex
		if type(payload) == "table" then
			accent = model.hexOf((payload :: any).accent)
			local pfg = model.hexOf((payload :: any)["bar.fg"] or (payload :: any).foreground)
			if pfg ~= "" then
				fg = pfg
			end
		end
		if accent == "" then
			local tokAccent, tokFg = readThemeColors()
			accent = tokAccent
			if tokFg ~= "" then
				fg = tokFg
			end
		end
		state.accent_hex = accent
		state.fg_hex = fg
		if state.config.themeSync then
			scheduleThemeSync(state)
		end
	elseif topic == TOPIC_THEME_APPLY then
		state.theme_timer = nil
		applyThemeSync(state)
	elseif topic == TOPIC_FLUSH_COLORS then
		state.flush_timer = nil
		if state.client.connected then
			protocol.flushPendingColors(state.client)
		end
	elseif topic == TOPIC_POLL then
		if not state.client.connected then
			local wasStarting = state.client.serverStarting
			local okConn = protocol.connect(state.client, state.config.autoStartServer)
			if okConn and state.config.themeSync then
				scheduleThemeSync(state)
			end
			if not okConn and state.client.serverStarting == wasStarting then
				return false
			end
		else
			local nowSec: number? = if type(payload) == "table" and type((payload :: any).now_s) == "number"
				then (payload :: any).now_s
				else nil
			local changed = protocol.pollDevices(state.client, nowSec)
			if changed then
				syncEditColor(state)
			else
				return false
			end
		end
	end
end

function M.on_ipc(state: State, action: string, args: { JsonValue }): JsonValue
	if action == "open" or action == "show" then
		pcall(shell.ui.open_panel, "omargb")
		return "ok"
	elseif action == "close" or action == "hide" then
		pcall(shell.ui.close_panel, "omargb")
		return "ok"
	elseif action == "toggle" then
		pcall(shell.ui.toggle_panel, "omargb")
		return "ok"
	elseif action == "refresh" then
		refreshDevices(state)
		return "ok"
	elseif action == "setAll" then
		local color = if type(args) == "table" and type(args[1]) == "string" then args[1] else ""
		if color ~= "" then
			setAll(state, color)
			return "ok"
		end
		return "error: color required"
	elseif action == "applyAccent" then
		applyAccent(state)
		return "ok"
	elseif action == "themeSync" then
		local raw = if type(args) == "table" then args[1] else nil
		local enabled = raw == true or raw == "true" or raw == "1"
		setThemeSync(state, enabled)
		return if enabled then "true" else "false"
	elseif action == "stealth" then
		local raw = if type(args) == "table" then args[1] else nil
		local enabled = raw == true or raw == "true" or raw == "1"
		setStealth(state, enabled)
		return if isStealth(state) then "true" else "false"
	elseif action == "toggleStealth" then
		toggleStealth(state)
		return if isStealth(state) then "true" else "false"
	end
	return "error: unknown action '" .. action .. "'"
end

function M.on_config_changed(state: State, newConfig: JsonValue)
	local prevHost = state.config.host
	local prevPort = state.config.port
	local prevThemeSync = state.config.themeSync
	local nextCfg = normalizeConfig(newConfig)
	state.config = nextCfg
	state.off_map = copyOffMap(nextCfg.off)
	if nextCfg.host ~= prevHost or nextCfg.port ~= prevPort then
		state.client.host = nextCfg.host
		state.client.port = nextCfg.port
		state.client.autoStartAttempted = false
		state.client.refusals = 0
		protocol.connect(state.client, state.config.autoStartServer)
	end
	if nextCfg.themeSync and not prevThemeSync then
		scheduleThemeSync(state)
	end
end

function M.destroy(state: State)
	if state.poll_timer ~= nil then
		pcall(shell.timer.cancel, state.poll_timer)
	end
	if state.theme_timer ~= nil then
		pcall(shell.timer.cancel, state.theme_timer)
	end
	if state.flush_timer ~= nil then
		pcall(shell.timer.cancel, state.flush_timer)
	end
	protocol.close(state.client)
end

return M
