--!strict
-- omarchy.indicators (WI-13)
-- Two-block hover-reveal status indicators container hosting all 8 modular indicators.

local passwordless_sudo = require("passwordless_sudo")
local passwordless_login = require("passwordless_login")
local screen_recording = require("screen_recording")
local remote_session = require("remote_session")
local reminder = require("reminder")
local night_light = require("night_light")
local dnd = require("dnd")
local stay_awake = require("stay_awake")

type IndicatorModule = {
	id: string,
	glyph: string,
	urgent: boolean,
	reveal_when_inactive: boolean,
	clickable: boolean,
	init: () -> any,
	refresh: (sub: any) -> (),
	is_active: (sub: any) -> boolean,
	render: (sub: any, opacity: number) -> any,
	on_click: ((sub: any) -> ())?,
	on_secondary_click: ((sub: any) -> ())?,
	on_event: ((sub: any, topic: string, payload: any) -> ())?,
	on_ipc: ((sub: any, action: string, args: { any }) -> any)?,
}

type IndicatorsConfig = {
	alwaysShow: boolean,
	items: { string },
}

type State = {
	config: IndicatorsConfig,
	subs: { [string]: any },
	hovered: boolean,
	revealed: boolean,
	collapse_timer_id: string?,
}

local COLLAPSE_TOPIC = "indicators.collapse"
local COLLAPSE_DELAY_MS = 120
local INACTIVE_OPACITY = 0.45

local MODULES: { [string]: IndicatorModule } = {
	passwordless_sudo = passwordless_sudo :: any,
	passwordless_login = passwordless_login :: any,
	screen_recording = screen_recording :: any,
	remote_session = remote_session :: any,
	reminder = reminder :: any,
	night_light = night_light :: any,
	dnd = dnd :: any,
	stay_awake = stay_awake :: any,
}

local DEFAULT_ITEMS: { string } = {
	"passwordless_sudo",
	"passwordless_login",
	"screen_recording",
	"remote_session",
	"reminder",
	"night_light",
	"dnd",
	"stay_awake",
}

local ALIAS_MAP: { [string]: string } = {
	passwordless_sudo = "passwordless_sudo",
	passwordlesssudo = "passwordless_sudo",
	passwordless_login = "passwordless_login",
	passwordlesslogin = "passwordless_login",
	screen_recording = "screen_recording",
	screenrecording = "screen_recording",
	remote_session = "remote_session",
	remotesession = "remote_session",
	reminder = "reminder",
	night_light = "night_light",
	nightlight = "night_light",
	dnd = "dnd",
	stay_awake = "stay_awake",
	stayawake = "stay_awake",
}

local M = {}

local function normalize_item_id(raw: string): string?
	local key = string.lower(string.gsub(raw, "[%-%s]", "_"))
	local direct = ALIAS_MAP[key]
	if direct ~= nil then
		return direct
	end
	local compact = string.gsub(key, "_", "")
	return ALIAS_MAP[compact]
end

local function normalize_config(raw: any): IndicatorsConfig
	local cfg = if type(raw) == "table" then raw else {}
	local always_show = cfg.alwaysShow == true
	local items: { string } = {}
	local seen: { [string]: boolean } = {}

	if type(cfg.items) == "table" then
		for _, entry in ipairs(cfg.items) do
			if type(entry) == "string" then
				local canon = normalize_item_id(entry)
				if canon ~= nil and MODULES[canon] ~= nil and not seen[canon] then
					seen[canon] = true
					table.insert(items, canon)
				end
			end
		end
	end

	if #items == 0 and cfg.items == nil then
		for _, id in ipairs(DEFAULT_ITEMS) do
			table.insert(items, id)
		end
	end

	return {
		alwaysShow = always_show,
		items = items,
	}
end

local function refresh_all(state: State): { [string]: boolean }
	local summary: { [string]: boolean } = {}
	for id, mod in pairs(MODULES) do
		local sub = state.subs[id]
		if sub ~= nil then
			mod.refresh(sub)
			summary[id] = mod.is_active(sub)
		end
	end
	return summary
end

local function status_summary(state: State): { [string]: boolean }
	local summary: { [string]: boolean } = {}
	for id, mod in pairs(MODULES) do
		local sub = state.subs[id]
		if sub ~= nil then
			summary[id] = mod.is_active(sub)
		end
	end
	return summary
end

local function extract_hovered(payload: any): boolean?
	if type(payload) == "boolean" then
		return payload
	end
	if type(payload) == "table" then
		if type(payload.hovered) == "boolean" then
			return payload.hovered
		end
		if type(payload.active) == "boolean" then
			return payload.active
		end
	end
	return nil
end

function M.init(ctx: any): State
	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil)
	local subs: { [string]: any } = {}
	for _, id in ipairs(DEFAULT_ITEMS) do
		local mod = MODULES[id]
		subs[id] = mod.init()
	end

	local state: State = {
		config = cfg,
		subs = subs,
		hovered = false,
		revealed = false,
		collapse_timer_id = nil,
	}

	pcall(shell.ipc.register, "omarchy.indicators", function(action: string, _args: { any }, st: State): any
		if action == "refresh" then
			return { ok = true, indicators = refresh_all(st) }
		elseif action == "status" then
			return { ok = true, indicators = status_summary(st) }
		end
		return { error = "unknown indicators action: " .. tostring(action) }
	end)

	pcall(shell.ipc.register, "nightlight", function(action: string, args: { any }, st: State): any
		local mod = MODULES.night_light
		if mod.on_ipc ~= nil then
			return mod.on_ipc(st.subs.night_light, action, args)
		end
		return { error = "night_light ipc unavailable" }
	end)

	pcall(shell.ipc.register, "idle", function(action: string, args: { any }, st: State): any
		local mod = MODULES.stay_awake
		if mod.on_ipc ~= nil then
			return mod.on_ipc(st.subs.stay_awake, action, args)
		end
		return { error = "stay_awake ipc unavailable" }
	end)

	return state
end

function M.render_bar(state: State, monitor_ctx: any): any
	local vertical = type(monitor_ctx) == "table" and monitor_ctx.vertical == true
	local show_inactive = state.config.alwaysShow or state.revealed

	local active_nodes: { any } = {}
	local inactive_nodes: { any } = {}

	for _, id in ipairs(state.config.items) do
		local mod = MODULES[id]
		local sub = state.subs[id]
		if mod ~= nil and sub ~= nil then
			if mod.is_active(sub) then
				table.insert(active_nodes, mod.render(sub, 1.0))
			elseif mod.reveal_when_inactive and show_inactive then
				table.insert(inactive_nodes, mod.render(sub, INACTIVE_OPACITY))
			end
		end
	end

	local blocks: { any } = {}
	local make_container = if vertical then ui.col else ui.row

	if #active_nodes > 0 then
		table.insert(
			blocks,
			make_container({
				key = "indicators.active_block",
				gap = 0,
				align = "center",
			}, active_nodes)
		)
	end

	if #inactive_nodes > 0 then
		table.insert(
			blocks,
			make_container({
				key = "indicators.inactive_block",
				gap = 0,
				align = "center",
			}, inactive_nodes)
		)
	end

	return make_container({
		key = "omarchy.indicators.root",
		gap = 0,
		align = "center",
		on_hover_change = "hover_change",
	}, blocks)
end

function M.on_action(state: State, action_id: string, payload: any)
	if action_id == "hover_change" then
		local hovered = extract_hovered(payload)
		if hovered == nil then
			return
		end
		if hovered then
			state.hovered = true
			state.revealed = true
			if state.collapse_timer_id ~= nil then
				pcall(shell.timer.cancel, state.collapse_timer_id)
				state.collapse_timer_id = nil
			end
		else
			state.hovered = false
			if state.collapse_timer_id ~= nil then
				pcall(shell.timer.cancel, state.collapse_timer_id)
				state.collapse_timer_id = nil
			end
			local ok, tid = pcall(shell.timer.after_ms, COLLAPSE_DELAY_MS, COLLAPSE_TOPIC)
			if ok and type(tid) == "string" then
				state.collapse_timer_id = tid
			else
				state.revealed = false
			end
		end
	elseif action_id == "indicator_click" then
		local id = if type(payload) == "table" and type(payload.id) == "string" then payload.id else nil
		if id ~= nil then
			local mod = MODULES[id]
			local sub = state.subs[id]
			if mod ~= nil and sub ~= nil and mod.clickable and mod.on_click ~= nil then
				mod.on_click(sub)
			end
		end
	elseif action_id == "indicator_secondary_click" then
		local id = if type(payload) == "table" and type(payload.id) == "string" then payload.id else nil
		if id ~= nil then
			local mod = MODULES[id]
			local sub = state.subs[id]
			if mod ~= nil and sub ~= nil and mod.clickable and mod.on_secondary_click ~= nil then
				mod.on_secondary_click(sub)
			end
		end
	end
end

function M.on_event(state: State, topic: string, payload: any)
	if topic == COLLAPSE_TOPIC then
		state.collapse_timer_id = nil
		if not state.hovered then
			state.revealed = false
		end
		return
	end

	for id, mod in pairs(MODULES) do
		local sub = state.subs[id]
		if sub ~= nil and mod.on_event ~= nil then
			mod.on_event(sub, topic, payload)
		end
	end
end

function M.on_config_changed(state: State, new_config: any)
	state.config = normalize_config(new_config)
end

function M.destroy(state: State)
	if state.collapse_timer_id ~= nil then
		pcall(shell.timer.cancel, state.collapse_timer_id)
		state.collapse_timer_id = nil
	end
end

return M
