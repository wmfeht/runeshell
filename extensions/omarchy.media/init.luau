--!strict
-- Media Player bar extension (`omarchy.media`, `WI-12`).

local Panel = require("panel")

type MprisPlayer = Panel.MprisPlayer

type MediaState = {
	players: { MprisPlayer },
	active: MprisPlayer?,
	marquee_enabled: boolean,
	max_label_width: number,
	panel_open: boolean,
	saw_host_panel_open: boolean,
	bar_hidden: boolean,
	hovered: boolean,
}

local function trim(value: string?): string
	if type(value) ~= "string" then
		return ""
	end
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

local function clamp_width(raw: any): number
	if type(raw) ~= "number" then
		return 180
	end
	if raw < 80 then
		return 80
	end
	if raw > 360 then
		return 360
	end
	return math.floor(raw + 0.5)
end

local function has_metadata(player: MprisPlayer?): boolean
	if player == nil then
		return false
	end
	return trim(player.title) ~= "" or trim(player.artist) ~= ""
end

local function is_playing(player: MprisPlayer?): boolean
	if player == nil then
		return false
	end
	return string.lower(tostring(player.playback_status or "")) == "playing"
end

local function resolve_active(state: MediaState): MprisPlayer?
	if has_metadata(state.active) then
		return state.active
	end
	for _, player in ipairs(state.players) do
		if has_metadata(player) then
			return player
		end
	end
	return nil
end

local function format_bar_label(player: MprisPlayer): string
	local title = trim(player.title)
	local artist = trim(player.artist)
	if title ~= "" and artist ~= "" then
		return title .. "  ·  " .. artist
	elseif title ~= "" then
		return title
	else
		return artist
	end
end

local function format_tooltip(player: MprisPlayer): string
	local title = trim(player.title)
	local artist = trim(player.artist)
	if title ~= "" and artist ~= "" then
		return title .. " — " .. artist
	elseif title ~= "" then
		return title
	else
		return artist
	end
end

local function refresh_mpris(state: MediaState)
	local ok_players, players = pcall(shell.mpris.players)
	if ok_players and type(players) == "table" then
		state.players = players :: { MprisPlayer }
	else
		state.players = {}
	end

	local ok_active, active = pcall(shell.mpris.active)
	if ok_active and type(active) == "table" then
		state.active = active :: MprisPlayer
	elseif #state.players > 0 then
		state.active = state.players[1]
	else
		state.active = nil
	end
end

local function apply_config(state: MediaState, cfg: JsonObject?)
	if type(cfg) ~= "table" then
		return
	end
	if cfg.marqueeEnabled ~= nil then
		state.marquee_enabled = cfg.marqueeEnabled == true
	end
	if cfg.maxLabelWidth ~= nil then
		state.max_label_width = clamp_width(cfg.maxLabelWidth)
	end
end

local function cycle_source(state: MediaState, step: number): MprisPlayer?
	local count = #state.players
	if count == 0 then
		return nil
	end
	if count == 1 then
		return state.players[1]
	end

	local current_idx = 1
	local current_key = if state.active ~= nil then state.active.key else nil
	if current_key ~= nil then
		for i, player in ipairs(state.players) do
			if player.key == current_key then
				current_idx = i
				break
			end
		end
	end

	local next_idx = ((current_idx - 1 + step) % count) + 1
	local target = state.players[next_idx]
	local ok, selected = pcall(shell.mpris.select, target.key)
	if ok and type(selected) == "table" then
		state.active = selected :: MprisPlayer
	else
		state.active = target
	end
	refresh_mpris(state)
	return state.active
end

local function build_status_payload(state: MediaState): JsonObject
	local active = resolve_active(state)
	local keys: { string } = {}
	for _, p in ipairs(state.players) do
		table.insert(keys, p.key)
	end
	return {
		available = active ~= nil,
		active_key = if active ~= nil then active.key else nil,
		identity = if active ~= nil then trim(active.identity) else "",
		title = if active ~= nil then trim(active.title) else "",
		artist = if active ~= nil then trim(active.artist) else "",
		album = if active ~= nil then trim(active.album) else "",
		playback_status = if active ~= nil then tostring(active.playback_status or "stopped") else "stopped",
		playing = is_playing(active),
		player_count = #state.players,
		players = keys,
	}
end

local M = {}

function M.init(ctx: InitCtx): MediaState
	local state: MediaState = {
		players = {},
		active = nil,
		marquee_enabled = if ctx.config.marqueeEnabled ~= nil
			then ctx.config.marqueeEnabled == true
			else true,
		max_label_width = clamp_width(ctx.config.maxLabelWidth),
		panel_open = false,
		saw_host_panel_open = false,
		bar_hidden = false,
		hovered = false,
	}

	shell.on("mpris.*")
	shell.on("bar.visibility")
	shell.ipc.register("media")
	refresh_mpris(state)
	return state
end

function M.on_event(state: MediaState, topic: string, payload: JsonValue)
	if string.sub(topic, 1, 5) == "mpris" then
		if type(payload) == "table" then
			local p = payload :: any
			if type(p.players) == "table" then
				state.players = p.players :: { MprisPlayer }
			end
			if type(p.active) == "table" then
				state.active = p.active :: MprisPlayer
			elseif p.active == nil and type(p.players) == "table" then
				state.active = state.players[1]
			else
				refresh_mpris(state)
			end
		else
			refresh_mpris(state)
		end
	elseif topic == "bar.visibility" and type(payload) == "table" then
		state.bar_hidden = (payload :: any).hidden == true
		if state.bar_hidden then
			state.hovered = false
		end
	end
end

function M.on_config_changed(state: MediaState, new_config: JsonObject)
	apply_config(state, new_config)
end

function M.render_bar(state: MediaState, monitor_ctx: MonitorCtx): ViewNode?
	if monitor_ctx.panel_open == true then
		state.saw_host_panel_open = true
	elseif state.saw_host_panel_open then
		state.saw_host_panel_open = false
		state.panel_open = false
	end

	local player = resolve_active(state)
	if player == nil then
		state.hovered = false
		return nil
	end

	local playing = is_playing(player)
	local is_vertical = monitor_ctx.vertical == true
	local panel_open = (monitor_ctx.panel_open == true) or state.panel_open
	local under_fullscreen = monitor_ctx.fullscreen == true
	local bar_hidden = state.bar_hidden or ((monitor_ctx :: any).bar_hidden == true)
	local reduce_motion = monitor_ctx.reduce_motion == true
	if bar_hidden or under_fullscreen then
		state.hovered = false
	end

	local running = state.marquee_enabled
		and playing
		and (not state.hovered)
		and (not is_vertical)
		and (not panel_open)
		and (not bar_hidden)
		and (not under_fullscreen)
		and (not reduce_motion)

	local label = format_bar_label(player)
	local tooltip = format_tooltip(player)
	local container_fn = if is_vertical then ui.col else ui.row

	return container_fn({
		key = "media-bar",
		align = "center",
		gap = 6,
		padding = { h = 6 },
		tooltip = tooltip,
		on_hover_change = ui.action("hover_change"),
		on_press = ui.action("play_pause"),
		on_secondary_press = ui.action("toggle_panel"),
		on_middle_press = ui.action("next"),
		on_wheel = ui.action("wheel"),
	}, {
		ui.icon({
			key = "media-status-icon",
			glyph = if playing then "󰏤" else "󰐊",
			size = 12,
			color = "bar.fg",
			opacity = if playing then 1.0 else 0.55,
		}),
		ui.marquee({
			key = "media-marquee",
			text = label,
			max_width = state.max_label_width,
			speed_px_per_sec = 28,
			paused = not running,
			gap = 28,
			opacity = if playing then 1.0 else 0.75,
		}),
	})
end

function M.render_panel(state: MediaState, panel_ctx: PanelCtx): ViewNode?
	local player = resolve_active(state)
	return Panel.render(player, state.players, panel_ctx)
end

function M.on_action(state: MediaState, action_id: string, payload: JsonValue)
	local p: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	if action_id == "play_pause" then
		pcall(shell.mpris.play_pause)
		refresh_mpris(state)
	elseif action_id == "play" then
		pcall(shell.mpris.play)
		refresh_mpris(state)
	elseif action_id == "pause" then
		pcall(shell.mpris.pause)
		refresh_mpris(state)
	elseif action_id == "next" then
		pcall(shell.mpris.next)
		refresh_mpris(state)
	elseif action_id == "previous" then
		pcall(shell.mpris.previous)
		refresh_mpris(state)
	elseif action_id == "hover_change" then
		state.hovered = p.hovered == true
	elseif action_id == "toggle_panel" then
		state.panel_open = not state.panel_open
		state.saw_host_panel_open = false
		pcall(shell.ui.toggle_popup, "media")
	elseif action_id == "select_source" then
		local key = p.key
		if type(key) == "string" and key ~= "" then
			pcall(shell.mpris.select, key)
			refresh_mpris(state)
		end
	elseif action_id == "wheel" then
		local go_prev = (p.direction == "up")
			or (type(p.step_y) == "number" and p.step_y < 0)
			or (type(p.steps) == "number" and p.steps < 0)
			or (type(p.delta) == "number" and p.delta < 0)
		local go_next = (p.direction == "down")
			or (type(p.step_y) == "number" and p.step_y > 0)
			or (type(p.steps) == "number" and p.steps > 0)
			or (type(p.delta) == "number" and p.delta > 0)
		if go_prev then
			pcall(shell.mpris.previous)
			refresh_mpris(state)
		elseif go_next then
			pcall(shell.mpris.next)
			refresh_mpris(state)
		end
	end
end

function M.on_ipc(state: MediaState, action: string, args: { JsonValue }): JsonValue
	if action == "ping" then
		return { ok = true, pong = true, target = "media" }
	elseif action == "status" then
		return build_status_payload(state)
	elseif action == "playPause" or action == "play_pause" then
		pcall(shell.mpris.play_pause)
		refresh_mpris(state)
		return { ok = true, status = build_status_payload(state) }
	elseif action == "play" then
		pcall(shell.mpris.play)
		refresh_mpris(state)
		return { ok = true, status = build_status_payload(state) }
	elseif action == "pause" then
		pcall(shell.mpris.pause)
		refresh_mpris(state)
		return { ok = true, status = build_status_payload(state) }
	elseif action == "next" then
		pcall(shell.mpris.next)
		refresh_mpris(state)
		return { ok = true, status = build_status_payload(state) }
	elseif action == "previous" then
		pcall(shell.mpris.previous)
		refresh_mpris(state)
		return { ok = true, status = build_status_payload(state) }
	elseif action == "sourceNext" then
		cycle_source(state, 1)
		return { ok = true, status = build_status_payload(state) }
	elseif action == "sourcePrevious" or action == "sourceSwitchPrevious" then
		cycle_source(state, -1)
		return { ok = true, status = build_status_payload(state) }
	elseif action == "sourceSwitch" then
		local explicit_key = if type(args) == "table" and type(args[1]) == "string" then args[1] :: string else ""
		if explicit_key ~= "" then
			pcall(shell.mpris.select, explicit_key)
			refresh_mpris(state)
		else
			cycle_source(state, 1)
		end
		return { ok = true, status = build_status_payload(state) }
	end

	return { ok = false, error = "unknown media IPC action: " .. tostring(action) }
end

return M
