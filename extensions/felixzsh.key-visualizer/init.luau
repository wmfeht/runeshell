--!strict
-- Key Visualizer extension entry point: watches Hyprland Lua keystroke capture files,
-- manages bar button, 250px settings KeyboardPanel, fullscreen HUD overlay, Combo Mode,
-- SUPER+drag repositioning with Hyprland bind swap, and `key-visualizer` IPC.

local combo = require("combo")
local hud = require("hud")
local panel = require("panel")

type KeyEntry = hud.KeyEntry
type ComboState = combo.ComboState

export type KvConfig = {
	comboMode: boolean,
	mode: string,
	position: string,
	margin: number,
	lingerMs: number,
	historyCount: number,
	offsetX: number,
	offsetY: number,
}

export type State = {
	config: KvConfig,
	paused: boolean,
	opened: boolean,
	entries: { KeyEntry },
	last_state_t: number,
	last_active_ms: number,
	combo: ComboState,
	super_held: boolean,
	over_card: boolean,
	dragging: boolean,
	drag_armed: boolean,
	drag_origin_x: number,
	drag_origin_y: number,
	debug_overlay: boolean,
	state_path: string,
	super_path: string,
	config_path: string,
	pause_path: string,
	history_timer: string?,
	combo_window_timer: string?,
	pop_timer: string?,
	shake_timer: string?,
	jitter_timer: string?,
	hue_timer: string?,
	nudge_release_timer: string?,
}

local TOPIC_STATE_FILE = "kv.state"
local TOPIC_SUPER_FILE = "kv.super"
local TOPIC_CONFIG_FILE = "kv.config"
local TOPIC_PAUSE_FILE = "kv.paused"
local TOPIC_HISTORY_TICK = "kv.history_tick"
local TOPIC_COMBO_WINDOW = "kv.combo_window"
local TOPIC_POP_CLEAR = "kv.pop_clear"
local TOPIC_SHAKE_STEP = "kv.shake_step"
local TOPIC_JITTER_TICK = "kv.jitter_tick"
local TOPIC_HUE_TICK = "kv.hue_tick"
local TOPIC_NUDGE_RELEASE = "kv.nudge_release"

local NUDGE_STEP = 4
local HYPR_UNBIND_SUPER_MOUSE = "hl.unbind('SUPER + mouse:272'); hl.unbind('SUPER + mouse:273')"
local HYPR_REBIND_SUPER_MOUSE =
	"hl.unbind('SUPER + mouse:272'); hl.unbind('SUPER + mouse:273'); hl.bind('SUPER + mouse:272', hl.dsp.window.drag(), {mouse=true}); hl.bind('SUPER + mouse:273', hl.dsp.window.resize(), {mouse=true})"

local M = {}

local function clamp(v: number, lo: number, hi: number): number
	if v < lo then
		return lo
	elseif v > hi then
		return hi
	end
	return v
end

local function round(v: number): number
	if v >= 0 then
		return math.floor(v + 0.5)
	end
	return math.ceil(v - 0.5)
end

local function normalizePosition(raw: any): string
	if type(raw) ~= "string" or raw == "" then
		return "bottom-center"
	end
	if string.sub(raw, 1, 6) == "center" or string.sub(raw, 1, 6) == "middle" then
		local dash = string.find(raw, "-", 1, true)
		if dash ~= nil then
			return "bottom" .. string.sub(raw, dash)
		end
		return "bottom-center"
	end
	return raw
end

local function normalizeConfig(raw: any, base: KvConfig?): KvConfig
	local cfg = if type(raw) == "table" then raw else {}
	local b = base or {
		comboMode = false,
		mode = "all",
		position = "bottom-center",
		margin = 67,
		lingerMs = 1000,
		historyCount = 1,
		offsetX = 0,
		offsetY = 0,
	}
	local mode = if cfg.mode == "bindings"
		then "bindings"
		elseif cfg.mode == "all" then "all"
		else b.mode
	local position = if type(cfg.position) == "string" and cfg.position ~= ""
		then normalizePosition(cfg.position)
		else b.position
	local margin = if type(cfg.margin) == "number" then clamp(round(cfg.margin), 0, 300) else b.margin
	local lingerMs = if type(cfg.lingerMs) == "number" then clamp(round(cfg.lingerMs), 0, 10000) else b.lingerMs
	local historyCount = if type(cfg.historyCount) == "number"
		then clamp(round(cfg.historyCount), 1, 5)
		else b.historyCount
	local comboMode = if type(cfg.comboMode) == "boolean" then cfg.comboMode else b.comboMode
	local offsetX = if type(cfg.offsetX) == "number" then clamp(round(cfg.offsetX), -2000, 2000) else b.offsetX
	local offsetY = if type(cfg.offsetY) == "number" then clamp(round(cfg.offsetY), -2000, 2000) else b.offsetY
	return {
		comboMode = comboMode,
		mode = mode,
		position = position,
		margin = margin,
		lingerMs = lingerMs,
		historyCount = historyCount,
		offsetX = offsetX,
		offsetY = offsetY,
	}
end

local function cancelTimer(id: string?): nil
	if id ~= nil then
		pcall(shell.timer.cancel, id)
	end
	return nil
end

local function stopComboEffectTimers(state: State)
	state.combo_window_timer = cancelTimer(state.combo_window_timer)
	state.shake_timer = cancelTimer(state.shake_timer)
	state.jitter_timer = cancelTimer(state.jitter_timer)
	state.hue_timer = cancelTimer(state.hue_timer)
end

local function syncComboTimers(state: State, outcome: combo.PressOutcome?)
	if outcome == nil then
		return
	end
	if outcome.need_window_timer then
		state.combo_window_timer = cancelTimer(state.combo_window_timer)
		local ok, id = pcall(shell.timer.after_ms, combo.COMBO_WINDOW_MS, TOPIC_COMBO_WINDOW)
		if ok and type(id) == "string" then
			state.combo_window_timer = id
		end
	end
	if outcome.need_pop_timer then
		state.pop_timer = cancelTimer(state.pop_timer)
		local ok, id = pcall(shell.timer.after_ms, combo.POP_DURATION_MS, TOPIC_POP_CLEAR)
		if ok and type(id) == "string" then
			state.pop_timer = id
		end
	end
	if outcome.need_shake then
		state.shake_timer = cancelTimer(state.shake_timer)
		local ok, id = pcall(shell.timer.after_ms, combo.SHAKE_STEP_MS, TOPIC_SHAKE_STEP)
		if ok and type(id) == "string" then
			state.shake_timer = id
		end
	end
	if outcome.need_jitter and state.jitter_timer == nil then
		local ok, id = pcall(shell.timer.every_ms, combo.JITTER_INTERVAL_MS, TOPIC_JITTER_TICK)
		if ok and type(id) == "string" then
			state.jitter_timer = id
		end
	end
	if outcome.need_hue_cycle and state.hue_timer == nil then
		local ok, id = pcall(shell.timer.every_ms, combo.HUE_INTERVAL_MS, TOPIC_HUE_TICK)
		if ok and type(id) == "string" then
			state.hue_timer = id
		end
	end
end

local function ensureHistoryTimer(state: State)
	if state.opened and state.history_timer == nil then
		local ok, id = pcall(shell.timer.every_ms, hud.HISTORY_TICK_MS, TOPIC_HISTORY_TICK)
		if ok and type(id) == "string" then
			state.history_timer = id
		end
	elseif not state.opened and state.history_timer ~= nil then
		state.history_timer = cancelTimer(state.history_timer)
	end
end

local function updateInputMode(state: State)
	if state.dragging then
		pcall(shell.ui.set_input_mode, "all")
	elseif state.super_held and state.opened then
		pcall(shell.ui.set_input_mode, "regions")
	else
		pcall(shell.ui.set_input_mode, "none")
	end
end

local function updateSuperDrag(state: State)
	if state.dragging then
		return
	end
	local shouldArm = state.super_held and state.over_card and state.opened
	if shouldArm and not state.drag_armed then
		state.drag_armed = true
		pcall(shell.hyprland.eval, HYPR_UNBIND_SUPER_MOUSE)
	elseif not shouldArm and state.drag_armed then
		state.drag_armed = false
		pcall(shell.hyprland.eval, HYPR_REBIND_SUPER_MOUSE)
	end
end

local function syncOverlayVisibility(state: State, wasOpened: boolean)
	if state.opened ~= wasOpened then
		pcall(shell.ui.set_overlay, state.opened)
	end
	ensureHistoryTimer(state)
	updateInputMode(state)
	updateSuperDrag(state)
end

local function persistConfigFile(state: State)
	if state.config_path ~= "" then
		local encoded = hud.jsonEncode({
			mode = state.config.mode,
			position = state.config.position,
			margin = state.config.margin,
			lingerMs = state.config.lingerMs,
			historyCount = state.config.historyCount,
			comboMode = state.config.comboMode,
			offsetX = state.config.offsetX,
			offsetY = state.config.offsetY,
		}) .. "\n"
		pcall(shell.fs.write_atomic, state.config_path, encoded)
	end
	pcall(shell.config.update_self, {
		mode = state.config.mode,
		position = state.config.position,
		margin = state.config.margin,
		lingerMs = state.config.lingerMs,
		historyCount = state.config.historyCount,
		comboMode = state.config.comboMode,
		offsetX = state.config.offsetX,
		offsetY = state.config.offsetY,
	})
end

local function setPaused(state: State, paused: boolean)
	state.paused = paused
	if state.pause_path ~= "" then
		pcall(shell.fs.write_atomic, state.pause_path, if paused then "1" else "0")
	end
	if paused then
		local wasOpened = state.opened
		state.entries = {}
		state.opened = false
		syncOverlayVisibility(state, wasOpened)
	end
end

local function readPauseFile(state: State)
	if state.pause_path == "" then
		return
	end
	local ok, text = pcall(shell.fs.read, state.pause_path)
	if not ok or type(text) ~= "string" then
		return
	end
	local trimmed = string.match(text, "^%s*(.-)%s*$") or ""
	local nextPaused = trimmed == "1"
	state.paused = nextPaused
	if nextPaused then
		local wasOpened = state.opened
		state.entries = {}
		state.opened = false
		syncOverlayVisibility(state, wasOpened)
	end
end

local function readSuperFile(state: State)
	if state.super_path == "" then
		return
	end
	local ok, text = pcall(shell.fs.read, state.super_path)
	if not ok or type(text) ~= "string" then
		return
	end
	local trimmed = string.match(text, "^%s*(.-)%s*$") or ""
	state.super_held = trimmed == "1"
	if not state.super_held then
		state.over_card = false
		state.dragging = false
	end
	updateInputMode(state)
	updateSuperDrag(state)
end

local function readConfigFile(state: State)
	if state.config_path == "" then
		return
	end
	local ok, text = pcall(shell.fs.read, state.config_path)
	if not ok or type(text) ~= "string" or text == "" then
		return
	end
	local decoded = hud.jsonDecode(text)
	if type(decoded) == "table" then
		local prevCombo = state.config.comboMode
		state.config = normalizeConfig(decoded, state.config)
		if prevCombo and not state.config.comboMode then
			combo.expireWindow(state.combo)
			stopComboEffectTimers(state)
		end
	end
end

local function readStateFile(state: State, nowMs: number?, nowSec: number?)
	if state.state_path == "" then
		return
	end
	local ok, text = pcall(shell.fs.read, state.state_path)
	if not ok or type(text) ~= "string" or text == "" then
		return
	end
	local decoded = hud.jsonDecode(text)
	local keys: { string }? = nil
	local tSec: number? = nil
	if type(decoded) == "table" then
		if type(decoded.keys) == "table" then
			keys = decoded.keys
		end
		if type(decoded.t) == "number" then
			tSec = decoded.t
		end
	end
	local wasOpened = state.opened
	local outcome = hud.applyKeys(state, keys, tSec, nowMs or (os.clock() * 1000), nowSec or os.time())
	syncComboTimers(state, outcome)
	syncOverlayVisibility(state, wasOpened)
end

local function writeSyntheticArrow(state: State, arrow: string)
	if state.state_path == "" or state.state_path == "/tmp/omarchy-key-visualizer.json" then
		return
	end
	local nowSec = os.time()
	local nowMs = os.clock() * 1000
	local payload = hud.encodeKeyState({ arrow }, nowSec)
	pcall(shell.fs.write_atomic, state.state_path, payload)

	-- Also update HUD immediately (sameKeys deduplicates if watch fires right after)
	local wasOpened = state.opened
	local outcome = hud.applyKeys(state, { arrow }, nowSec, nowMs, nowSec)
	syncComboTimers(state, outcome)
	syncOverlayVisibility(state, wasOpened)

	state.nudge_release_timer = cancelTimer(state.nudge_release_timer)
	local ok, id = pcall(shell.timer.after_ms, 120, TOPIC_NUDGE_RELEASE)
	if ok and type(id) == "string" then
		state.nudge_release_timer = id
	end
end

local function nudge(state: State, dx: number, dy: number)
	state.config.offsetX = clamp(state.config.offsetX + dx * NUDGE_STEP, -2000, 2000)
	state.config.offsetY = clamp(state.config.offsetY + dy * NUDGE_STEP, -2000, 2000)
	persistConfigFile(state)
	local arrow = if dx < 0 then "←" elseif dx > 0 then "→" elseif dy < 0 then "↑" else "↓"
	writeSyntheticArrow(state, arrow)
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

local function extractBool(payload: any, key: string?): boolean?
	if type(payload) == "boolean" then
		return payload
	elseif type(payload) == "table" then
		if key ~= nil and type(payload[key]) == "boolean" then
			return payload[key]
		end
		if type(payload.checked) == "boolean" then
			return payload.checked
		end
		if type(payload.value) == "boolean" then
			return payload.value
		end
	end
	return nil
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(ctx: InitCtx): State
	local okPaths, xdg = pcall(shell.fs.xdg_paths)
	local paths = if okPaths and type(xdg) == "table"
		then xdg
		else { home = "", config_home = "", runtime_dir = nil }

	local runtimeDir = paths.runtime_dir
	local statePath = ""
	local superPath = ""
	if type(runtimeDir) == "string" and runtimeDir ~= "" and runtimeDir ~= "/tmp" then
		statePath = runtimeDir .. "/omarchy-key-visualizer.json"
		superPath = runtimeDir .. "/omarchy-key-visualizer-super"
	end

	local configBase = if type(paths.config_home) == "string" and paths.config_home ~= ""
		then paths.config_home
		elseif type(paths.home) == "string" and paths.home ~= "" then paths.home .. "/.config"
		else ""
	local configPath = if configBase ~= "" then configBase .. "/omarchy/key-visualizer.json" else ""
	local pausePath = if configBase ~= "" then configBase .. "/omarchy/key-visualizer.paused" else ""

	local state: State = {
		config = normalizeConfig(ctx.config, nil),
		paused = false,
		opened = false,
		entries = {},
		last_state_t = 0,
		last_active_ms = 0,
		combo = combo.new(),
		super_held = false,
		over_card = false,
		dragging = false,
		drag_armed = false,
		drag_origin_x = 0,
		drag_origin_y = 0,
		debug_overlay = false,
		state_path = statePath,
		super_path = superPath,
		config_path = configPath,
		pause_path = pausePath,
		history_timer = nil,
		combo_window_timer = nil,
		pop_timer = nil,
		shake_timer = nil,
		jitter_timer = nil,
		hue_timer = nil,
		nudge_release_timer = nil,
	}

	pcall(shell.ipc.register, "key-visualizer")

	if configPath ~= "" then
		pcall(shell.fs.watch, configPath, TOPIC_CONFIG_FILE)
		readConfigFile(state)
	end
	if pausePath ~= "" then
		pcall(shell.fs.watch, pausePath, TOPIC_PAUSE_FILE)
		readPauseFile(state)
	end
	if superPath ~= "" then
		pcall(shell.fs.watch, superPath, TOPIC_SUPER_FILE)
		readSuperFile(state)
	end
	if statePath ~= "" then
		pcall(shell.fs.watch, statePath, TOPIC_STATE_FILE)
		readStateFile(state, nil, nil)
	end

	return state
end

function M.render_bar(_state: State, monitorCtx: MonitorCtx): ViewNode
	return ui.bar_icon_button({
		key = "kv-bar-button",
		glyph = "\u{f030c}",
		slot = "icon",
		active = monitorCtx.panel_open,
		tooltip = "Key Visualizer",
		on_press = "toggle_panel",
		on_middle_press = "toggle_panel",
	})
end

function M.render_panel(state: State, panelCtx: PanelCtx): ViewNode
	return panel.render(state, panelCtx)
end

function M.render_overlay(state: State, overlayCtx: OverlayCtx): ViewNode?
	return hud.renderOverlay(state, overlayCtx)
end

function M.on_action(state: State, actionId: string, payload: JsonValue)
	if actionId == "toggle_panel" then
		pcall(shell.ui.toggle_panel, "key-visualizer")
	elseif actionId == "toggle_show_keys" then
		local checked = extractBool(payload, "checked")
		if checked ~= nil then
			setPaused(state, not checked)
		else
			setPaused(state, not state.paused)
		end
	elseif actionId == "toggle_combo_mode" then
		local checked = extractBool(payload, "checked")
		local nextVal = if checked ~= nil then checked else not state.config.comboMode
		state.config.comboMode = nextVal
		if not nextVal then
			combo.expireWindow(state.combo)
			stopComboEffectTimers(state)
		end
		persistConfigFile(state)
	elseif actionId == "set_mode" then
		local mode = extractString(payload, "mode") or extractString(payload, "value")
		if mode == "bindings" or mode == "all" then
			state.config.mode = mode
			persistConfigFile(state)
		end
	elseif actionId == "set_position" then
		local pos = extractString(payload, "position") or extractString(payload, "value")
		if pos ~= nil and pos ~= "" then
			state.config.position = normalizePosition(pos)
			state.config.offsetX = 0
			state.config.offsetY = 0
			persistConfigFile(state)
		end
	elseif actionId == "nudge" then
		local dx = extractNumber(payload, "dx") or 0
		local dy = extractNumber(payload, "dy") or 0
		if dx ~= 0 or dy ~= 0 then
			nudge(state, dx, dy)
		end
	elseif actionId == "set_linger_secs" then
		local secs = extractNumber(payload, "value")
		if secs ~= nil then
			state.config.lingerMs = clamp(round(secs) * 1000, 0, 10000)
			persistConfigFile(state)
		end
	elseif actionId == "set_history_count" then
		local count = extractNumber(payload, "value")
		if count ~= nil then
			state.config.historyCount = clamp(round(count), 1, 5)
			hud.trimEntries(state.entries, state.config.historyCount)
			persistConfigFile(state)
		end
	elseif actionId == "card_hover" then
		local hovered = extractBool(payload, "hovered")
		if hovered == nil then
			hovered = false
		end
		state.over_card = hovered
		updateSuperDrag(state)
	elseif actionId == "card_drag" then
		if type(payload) ~= "table" then
			return
		end
		local p = payload :: any
		local phase = if type(p.phase) == "string" then p.phase else "move"
		if phase == "down" or phase == "start" then
			state.drag_origin_x = state.config.offsetX
			state.drag_origin_y = state.config.offsetY
			state.over_card = true
			updateSuperDrag(state)
			state.dragging = true
			updateInputMode(state)
		elseif phase == "move" then
			if not state.dragging then
				state.drag_origin_x = state.config.offsetX
				state.drag_origin_y = state.config.offsetY
				if state.super_held then
					state.over_card = true
					updateSuperDrag(state)
					state.dragging = true
					updateInputMode(state)
				end
			end
			local dx = tonumber(p.dx) or tonumber(p.delta_x) or 0
			local dy = tonumber(p.dy) or tonumber(p.delta_y) or 0
			state.config.offsetX = clamp(round(state.drag_origin_x + dx), -2000, 2000)
			state.config.offsetY = clamp(round(state.drag_origin_y + dy), -2000, 2000)
		elseif phase == "up" or phase == "end" or phase == "cancel" then
			local cancelled = phase == "cancel" or p.cancelled == true
			if cancelled then
				state.config.offsetX = state.drag_origin_x
				state.config.offsetY = state.drag_origin_y
			else
				if p.dx ~= nil or p.delta_x ~= nil or p.dy ~= nil or p.delta_y ~= nil then
					local dx = tonumber(p.dx) or tonumber(p.delta_x) or 0
					local dy = tonumber(p.dy) or tonumber(p.delta_y) or 0
					state.config.offsetX = clamp(round(state.drag_origin_x + dx), -2000, 2000)
					state.config.offsetY = clamp(round(state.drag_origin_y + dy), -2000, 2000)
				end
				persistConfigFile(state)
			end
			state.dragging = false
			updateInputMode(state)
			updateSuperDrag(state)
		end
	end
end

function M.on_event(state: State, topic: string, payload: JsonValue)
	local nowMs: number? = if type(payload) == "table" and type((payload :: any).now_ms) == "number"
		then (payload :: any).now_ms
		else nil
	local nowSec: number? = if type(payload) == "table" and type((payload :: any).now_sec) == "number"
		then (payload :: any).now_sec
		else nil

	if topic == TOPIC_STATE_FILE then
		readStateFile(state, nowMs, nowSec)
	elseif topic == TOPIC_SUPER_FILE then
		readSuperFile(state)
	elseif topic == TOPIC_PAUSE_FILE then
		readPauseFile(state)
	elseif topic == TOPIC_CONFIG_FILE then
		readConfigFile(state)
	elseif topic == TOPIC_HISTORY_TICK then
		local wasOpened = state.opened
		local cleared = hud.pruneHistory(state, nowMs or (os.clock() * 1000), nowSec or os.time())
		if cleared then
			stopComboEffectTimers(state)
		end
		syncOverlayVisibility(state, wasOpened)
	elseif topic == TOPIC_COMBO_WINDOW then
		state.combo_window_timer = nil
		combo.expireWindow(state.combo)
		state.jitter_timer = cancelTimer(state.jitter_timer)
		state.hue_timer = cancelTimer(state.hue_timer)
	elseif topic == TOPIC_POP_CLEAR then
		state.pop_timer = nil
		combo.clearPop(state.combo)
	elseif topic == TOPIC_SHAKE_STEP then
		state.shake_timer = nil
		if combo.stepShake(state.combo) then
			local ok, id = pcall(shell.timer.after_ms, combo.SHAKE_STEP_MS, TOPIC_SHAKE_STEP)
			if ok and type(id) == "string" then
				state.shake_timer = id
			end
		end
	elseif topic == TOPIC_JITTER_TICK then
		combo.tickJitter(state.combo)
	elseif topic == TOPIC_HUE_TICK then
		combo.tickHue(state.combo)
	elseif topic == TOPIC_NUDGE_RELEASE then
		state.nudge_release_timer = nil
		if state.state_path ~= "" and state.state_path ~= "/tmp/omarchy-key-visualizer.json" then
			local t = nowSec or os.time()
			pcall(shell.fs.write_atomic, state.state_path, hud.encodeKeyState({}, t))
			local wasOpened = state.opened
			local outcome = hud.applyKeys(state, {}, t, nowMs or (os.clock() * 1000), t)
			syncComboTimers(state, outcome)
			syncOverlayVisibility(state, wasOpened)
		end
	end
end

function M.on_ipc(state: State, action: string, _args: { JsonValue }): JsonValue
	if action == "ping" then
		return "ok"
	elseif action == "state" then
		return if state.opened then "open" else "closed"
	elseif action == "paused" then
		return if state.paused then "true" else "false"
	elseif action == "pause" then
		setPaused(state, true)
		return "ok"
	elseif action == "resume" then
		setPaused(state, false)
		return "ok"
	elseif action == "toggle" then
		setPaused(state, not state.paused)
		return "ok"
	elseif action == "debug" then
		state.debug_overlay = not state.debug_overlay
		return if state.debug_overlay then "on" else "off"
	elseif action == "debugState" then
		return if state.debug_overlay then "on" else "off"
	end
	return "error: unknown action '" .. action .. "'"
end

function M.on_config_changed(state: State, newConfig: JsonValue)
	local prevCombo = state.config.comboMode
	state.config = normalizeConfig(newConfig, state.config)
	if prevCombo and not state.config.comboMode then
		combo.expireWindow(state.combo)
		stopComboEffectTimers(state)
	end
end

function M.destroy(state: State)
	state.history_timer = cancelTimer(state.history_timer)
	state.pop_timer = cancelTimer(state.pop_timer)
	state.nudge_release_timer = cancelTimer(state.nudge_release_timer)
	stopComboEffectTimers(state)
	if state.drag_armed then
		state.drag_armed = false
		pcall(shell.hyprland.eval, HYPR_REBIND_SUPER_MOUSE)
	end
end

return M
