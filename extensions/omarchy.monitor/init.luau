--!strict
-- omarchy.monitor extension entrypoint (WI-19)

local LayoutMap = require("layout_map")
local Panel = require("panel")

type MonitorInfo = LayoutMap.MonitorInfo
type MonitorState = Panel.MonitorState

local M = {}

-- Compact RFC 8259 JSON parser for omarchy-monitor-state stdout
local function decode_json(src: string): any
	local len = #src
	local pos = 1

	local function skip_ws()
		while pos <= len do
			local b = string.byte(src, pos)
			if b == 32 or b == 9 or b == 10 or b == 13 then
				pos += 1
			else
				break
			end
		end
	end

	local parse_value: () -> any

	local function parse_string(): string
		pos += 1 -- skip opening quote
		local out: { string } = {}
		while pos <= len do
			local ch = string.sub(src, pos, pos)
			if ch == '"' then
				pos += 1
				return table.concat(out)
			elseif ch == "\\" then
				pos += 1
				local esc = string.sub(src, pos, pos)
				if esc == '"' or esc == "\\" or esc == "/" then
					table.insert(out, esc)
				elseif esc == "b" then
					table.insert(out, "\b")
				elseif esc == "f" then
					table.insert(out, "\f")
				elseif esc == "n" then
					table.insert(out, "\n")
				elseif esc == "r" then
					table.insert(out, "\r")
				elseif esc == "t" then
					table.insert(out, "\t")
				elseif esc == "u" then
					local hex = string.sub(src, pos + 1, pos + 4)
					local cp = tonumber(hex, 16)
					if cp then
						table.insert(out, utf8.char(cp))
					end
					pos += 4
				end
				pos += 1
			else
				table.insert(out, ch)
				pos += 1
			end
		end
		return table.concat(out)
	end

	local function parse_number(): number
		local start = pos
		local _, finish = string.find(src, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", pos)
		if finish then
			pos = finish + 1
			return tonumber(string.sub(src, start, finish)) or 0
		end
		pos += 1
		return 0
	end

	local function parse_array(): { any }
		pos += 1 -- skip '['
		local arr: { any } = {}
		skip_ws()
		if pos <= len and string.sub(src, pos, pos) == "]" then
			pos += 1
			return arr
		end
		while pos <= len do
			skip_ws()
			local v = parse_value()
			table.insert(arr, v)
			skip_ws()
			local ch = string.sub(src, pos, pos)
			if ch == "," then
				pos += 1
			elseif ch == "]" then
				pos += 1
				break
			else
				break
			end
		end
		return arr
	end

	local function parse_object(): { [string]: any }
		pos += 1 -- skip '{'
		local obj: { [string]: any } = {}
		skip_ws()
		if pos <= len and string.sub(src, pos, pos) == "}" then
			pos += 1
			return obj
		end
		while pos <= len do
			skip_ws()
			if string.sub(src, pos, pos) ~= '"' then
				break
			end
			local k = parse_string()
			skip_ws()
			if string.sub(src, pos, pos) == ":" then
				pos += 1
			end
			skip_ws()
			obj[k] = parse_value()
			skip_ws()
			local ch = string.sub(src, pos, pos)
			if ch == "," then
				pos += 1
			elseif ch == "}" then
				pos += 1
				break
			else
				break
			end
		end
		return obj
	end

	parse_value = function(): any
		skip_ws()
		if pos > len then
			return nil
		end
		local ch = string.sub(src, pos, pos)
		if ch == '"' then
			return parse_string()
		elseif ch == "{" then
			return parse_object()
		elseif ch == "[" then
			return parse_array()
		elseif string.sub(src, pos, pos + 3) == "true" then
			pos += 4
			return true
		elseif string.sub(src, pos, pos + 4) == "false" then
			pos += 5
			return false
		elseif string.sub(src, pos, pos + 3) == "null" then
			pos += 4
			return nil
		else
			return parse_number()
		end
	end

	local ok, val = pcall(parse_value)
	if ok then
		return val
	end
	return nil
end

local function is_internal_name(name: string): boolean
	local lower = string.lower(name)
	return string.sub(lower, 1, 3) == "edp"
		or string.sub(lower, 1, 4) == "lvds"
		or string.sub(lower, 1, 3) == "dsi"
end

-- Serialized action queue with per-key coalescing so rapid edits never race
local function drain_queue(state: MonitorState)
	if state.queue_busy then
		return
	end
	state.queue_busy = true
	while #state.pending_queue > 0 do
		local item = table.remove(state.pending_queue, 1)
		if item ~= nil then
			pcall(shell.process.run, item.program, item.args)
		end
	end
	state.queue_busy = false
end

local function enqueue_command(state: MonitorState, key: string, program: string, args: { string })
	-- Coalesce rapid updates for the same key
	for i, existing in ipairs(state.pending_queue) do
		if existing.key == key then
			state.pending_queue[i] = { key = key, program = program, args = args }
			drain_queue(state)
			return
		end
	end
	table.insert(state.pending_queue, { key = key, program = program, args = args })
	drain_queue(state)
end

local function apply_hyprland_monitors(state: MonitorState, raw_list: any)
	if type(raw_list) ~= "table" then
		return
	end
	local by_name: { [string]: MonitorInfo } = {}
	for _, existing in ipairs(state.monitors) do
		by_name[existing.name] = existing
	end

	local updated: { MonitorInfo } = {}
	local focused_idx: number? = nil
	local next_x = 0

	for idx, raw in ipairs(raw_list) do
		if type(raw) == "table" and type(raw.name) == "string" then
			local prev = by_name[raw.name]
			local w = tonumber(raw.width) or (if prev then prev.width else 1920)
			local h = tonumber(raw.height) or (if prev then prev.height else 1080)
			local sc = tonumber(raw.scale) or (if prev then prev.scale else 1.0)
			local mon: MonitorInfo = {
				id = tonumber(raw.id) or idx,
				name = raw.name,
				description = if type(raw.description) == "string" and raw.description ~= ""
					then raw.description
					elseif prev and prev.description ~= "" then prev.description
					else raw.name,
				model = raw.model or (if prev then prev.model else nil),
				internal = if raw.internal ~= nil then (raw.internal == true) else is_internal_name(raw.name),
				focused = raw.focused == true,
				width = w,
				height = h,
				refresh = tonumber(raw.refresh) or tonumber(raw.refreshRate) or (if prev then prev.refresh else 60),
				scale = sc,
				x = tonumber(raw.x) or (if prev then prev.x else next_x),
				y = tonumber(raw.y) or (if prev then prev.y else 0),
				transform = tonumber(raw.transform) or (if prev then prev.transform else 0),
				brightness = if state.brightness_holdoff and prev
					then prev.brightness
					else (tonumber(raw.brightness) or (if prev then prev.brightness else 100)),
				ppi = tonumber(raw.ppi) or (if prev then prev.ppi else nil),
				width_mm = tonumber(raw.width_mm) or tonumber(raw.physicalWidth) or (if prev then prev.width_mm else nil),
				height_mm = tonumber(raw.height_mm) or tonumber(raw.physicalHeight) or (if prev then prev.height_mm else nil),
				modes = if type(raw.modes) == "table" then raw.modes elseif prev then prev.modes else {},
			}
			next_x += math.floor(w / (if sc > 0 then sc else 1))
			table.insert(updated, mon)
			if mon.focused then
				focused_idx = #updated
			end
		end
	end

	if #updated > 0 then
		state.monitors = updated
		if state.selected_index < 1 or state.selected_index > #state.monitors then
			state.selected_index = focused_idx or 1
		end
	end
end

local function refresh_monitor_state(state: MonitorState, skip_brightness: boolean)
	-- Query Hyprland first for live monitor count and focused state
	local ok_hl, hl_monitors = pcall(shell.hyprland.monitors)
	if ok_hl and type(hl_monitors) == "table" then
		apply_hyprland_monitors(state, hl_monitors)
	end

	-- Enrich with omarchy-monitor-state JSON (preserving brightness during holdoff to avoid bounce-to-zero)
	local ok_proc, res = pcall(shell.process.run, "omarchy-monitor-state", {})
	if ok_proc and type(res) == "table" and res.exit_code == 0 and type(res.stdout) == "string" and res.stdout ~= "" then
		local parsed = decode_json(res.stdout)
		if type(parsed) == "table" then
			if type(parsed.text_size) == "number" then
				state.text_size_px = parsed.text_size
			elseif type(parsed.textSize) == "number" then
				state.text_size_px = parsed.textSize
			end
			if type(parsed.mirror) == "boolean" then
				state.mirror = parsed.mirror
			end
			local list = parsed.monitors or parsed.displays
			if type(list) == "table" then
				local prev_holdoff = state.brightness_holdoff
				if skip_brightness then
					state.brightness_holdoff = true
				end
				apply_hyprland_monitors(state, list)
				state.brightness_holdoff = prev_holdoff
			end
		end
	end
end

local function focused_monitor(state: MonitorState): MonitorInfo?
	for _, m in ipairs(state.monitors) do
		if m.focused then
			return m
		end
	end
	return state.monitors[state.selected_index] or state.monitors[1]
end

local function selected_monitor(state: MonitorState): MonitorInfo?
	return state.monitors[state.selected_index] or state.monitors[1]
end

local function set_brightness_holdoff(state: MonitorState)
	-- Holdoff prevents immediate brightness re-read after write (avoids bounce-to-zero)
	state.brightness_holdoff = true
	if state.brightness_timer_id ~= nil then
		pcall(shell.timer.cancel, state.brightness_timer_id)
	end
	local ok, tid = pcall(shell.timer.after_ms, 1200, "monitor.brightness_settle")
	if ok and type(tid) == "string" then
		state.brightness_timer_id = tid
	end
end

local function flush_slider_write(state: MonitorState, key: string)
	local tid = state.slider_timers[key]
	if tid ~= nil then
		pcall(shell.timer.cancel, tid)
		state.slider_timers[key] = nil
	end
	local pending = state.slider_pending[key]
	state.slider_pending[key] = nil
	if pending == nil then
		return
	end
	if state.last_written_slider[key] == pending.sig then
		return
	end
	state.last_written_slider[key] = pending.sig
	enqueue_command(state, key, pending.program, pending.args)
end

local function schedule_slider_write(
	state: MonitorState,
	key: string,
	program: string,
	args: { string },
	sig: string,
	immediate: boolean
)
	state.slider_pending[key] = { program = program, args = args, sig = sig }
	if immediate then
		flush_slider_write(state, key)
		return
	end
	local prev_tid = state.slider_timers[key]
	if prev_tid ~= nil then
		pcall(shell.timer.cancel, prev_tid)
		state.slider_timers[key] = nil
	end
	local ok, tid = pcall(shell.timer.after_ms, 80, "monitor.slider_flush:" .. key)
	if ok and type(tid) == "string" then
		state.slider_timers[key] = tid
	end
end

local function apply_brightness(state: MonitorState, mon: MonitorInfo, next_val: number, immediate: boolean)
	local clamped = math.clamp(math.floor(next_val + 0.5), 1, 100)
	mon.brightness = clamped
	set_brightness_holdoff(state)
	local key = "brightness:" .. mon.name
	local sig = mon.name .. ":" .. tostring(clamped)
	schedule_slider_write(state, key, "omarchy-brightness-display", { mon.name, tostring(clamped) }, sig, immediate)
end

local function sync_focused_from_hyprland(state: MonitorState)
	local ok_hl, hl_monitors = pcall(shell.hyprland.monitors)
	if not ok_hl or type(hl_monitors) ~= "table" then
		return
	end
	local focused_by_name: { [string]: boolean } = {}
	for _, raw in ipairs(hl_monitors) do
		if type(raw) == "table" and type(raw.name) == "string" then
			focused_by_name[raw.name] = raw.focused == true
		end
	end
	for _, mon in ipairs(state.monitors) do
		if focused_by_name[mon.name] ~= nil then
			mon.focused = focused_by_name[mon.name]
		end
	end
end

local function apply_layout(state: MonitorState)
	local args = LayoutMap.format_layout_args(state.monitors)
	if #args > 0 then
		enqueue_command(state, "layout", "omarchy-hyprland-monitor-layout", args)
	end
end

function M.init(ctx: any): MonitorState
	local state: MonitorState = {
		config = ctx.config or {},
		monitors = {},
		selected_index = 1,
		text_size_px = 12,
		mirror = false,
		rotate_menu_open = false,
		panel_open = false,
		brightness_holdoff = false,
		brightness_timer_id = nil,
		queue_busy = false,
		pending_queue = {},
		canvas_width = 352,
		canvas_height = 148,
		drag_session = nil,
		slider_timers = {},
		slider_pending = {},
		last_written_slider = {},
	}

	shell.hyprland.on_event("monitoradded")
	shell.hyprland.on_event("monitorremoved")
	shell.hyprland.on_event("focusedmon")
	shell.hyprland.on_event("configreloaded")
	shell.ipc.register("omarchy.monitor")

	refresh_monitor_state(state, false)
	return state
end

function M.render_bar(state: MonitorState, monitor_ctx: any): any
	state.panel_open = monitor_ctx.panel_open == true
	local multi = #state.monitors > 1
	local glyph = if multi then "󰍺" else "󰍹"
	local foc = focused_monitor(state)
	local tooltip = if multi
		then string.format("%d displays · Scroll for brightness", #state.monitors)
		elseif foc then string.format("%s · %d%%", foc.name, math.floor((foc.brightness or 100) + 0.5))
		else "Monitor"

	return ui.bar_icon_button({
		key = "monitor_bar_btn",
		glyph = glyph,
		slot = "icon",
		active = state.panel_open,
		tooltip = tooltip,
		on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_wheel = "wheel_brightness",
	})
end

function M.render_panel(state: MonitorState, panel_ctx: any): any
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: MonitorState, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		local monitor = if type(payload) == "table" then payload.monitor else nil
		state.panel_open = not state.panel_open
		shell.ui.toggle_panel("omarchy.monitor", monitor)
		if state.panel_open then
			refresh_monitor_state(state, state.brightness_holdoff)
		else
			state.rotate_menu_open = false
		end
	elseif action_id == "wheel_brightness" then
		local foc = focused_monitor(state)
		if foc == nil then
			return
		end
		local step = tonumber(state.config.brightness_step) or 5
		local dir = 0
		if type(payload) == "number" then
			dir = if payload > 0 then 1 elseif payload < 0 then -1 else 0
		elseif type(payload) == "table" then
			local delta = tonumber(payload.delta) or tonumber(payload.delta_y) or tonumber(payload.y)
			if delta ~= nil then
				dir = if delta > 0 then 1 elseif delta < 0 then -1 else 0
			elseif payload.direction == "up" then
				dir = 1
			elseif payload.direction == "down" then
				dir = -1
			end
		end
		if dir ~= 0 then
			apply_brightness(state, foc, (foc.brightness or 100) + dir * step, true)
		end
	elseif action_id == "select_monitor" then
		if type(payload) == "table" and type(payload.index) == "number" then
			state.selected_index = math.clamp(payload.index, 1, math.max(1, #state.monitors))
			state.rotate_menu_open = false
		end
	elseif action_id == "brightness_change" or action_id == "brightness_commit" then
		local mon = selected_monitor(state)
		local val = if type(payload) == "table" then tonumber(payload.value) else tonumber(payload)
		if mon ~= nil and val ~= nil then
			apply_brightness(state, mon, val, action_id == "brightness_commit")
		end
	elseif action_id == "text_size_change" or action_id == "text_size_commit" then
		local idx = if type(payload) == "table" then tonumber(payload.value) else tonumber(payload)
		if idx ~= nil then
			local stop_idx = math.clamp(math.floor(idx + 0.5), 1, #Panel.TEXT_SIZE_STOPS)
			local px = Panel.TEXT_SIZE_STOPS[stop_idx]
			state.text_size_px = px
			schedule_slider_write(
				state,
				"text_size",
				"omarchy-display-text-size",
				{ tostring(px) },
				tostring(px),
				action_id == "text_size_commit"
			)
		end
	elseif action_id == "set_scale" then
		local mon = selected_monitor(state)
		if type(payload) == "table" and mon ~= nil then
			local scale_str = tostring(payload.scale or "1")
			local scale_num = tonumber(payload.value) or tonumber(scale_str) or 1.0
			mon.scale = scale_num
			enqueue_command(state, "scale:" .. mon.name, "omarchy-hyprland-monitor-scaling", { mon.name, scale_str })
		end
	elseif action_id == "set_resolution" or action_id == "set_refresh" then
		local mon = selected_monitor(state)
		if type(payload) == "table" and mon ~= nil then
			local w = tonumber(payload.width) or mon.width
			local h = tonumber(payload.height) or mon.height
			local hz = tonumber(payload.refresh) or mon.refresh or 60
			mon.width = w
			mon.height = h
			mon.refresh = hz
			local mode_str = string.format("%dx%d@%d", w, h, math.floor(hz + 0.5))
			enqueue_command(state, "resolution:" .. mon.name, "omarchy-hyprland-monitor-resolution", { mon.name, mode_str })
		end
	elseif action_id == "set_mirror_mode" then
		local mode = if type(payload) == "table" then (payload.value or payload.selected) else payload
		local next_mirror = (mode == "mirror")
		state.mirror = next_mirror
		enqueue_command(
			state,
			"mirror",
			"omarchy-hyprland-monitor-internal-mirror",
			{ if next_mirror then "mirror" else "extend" }
		)
	elseif action_id == "layout_press" then
		if type(payload) == "table" and type(payload.x) == "number" and type(payload.y) == "number" then
			local hit = LayoutMap.hit_test(state.monitors, state.canvas_width, state.canvas_height, payload.x, payload.y)
			if hit ~= nil then
				state.selected_index = hit
			end
		end
	elseif action_id == "layout_drag" then
		if type(payload) == "table" then
			local phase = tostring(payload.phase or "")
			if payload.cancelled == true then
				LayoutMap.cancel_drag(state.monitors, state.drag_session)
				state.drag_session = nil
			elseif phase == "down" then
				local sx = tonumber(payload.start_x) or tonumber(payload.x)
				local sy = tonumber(payload.start_y) or tonumber(payload.y)
				local session, hit_idx = LayoutMap.begin_drag(
					state.monitors,
					state.selected_index,
					state.canvas_width,
					state.canvas_height,
					sx,
					sy
				)
				state.drag_session = session
				state.selected_index = hit_idx
			else
				local dx = tonumber(payload.dx) or tonumber(payload.delta_x) or 0
				local dy = tonumber(payload.dy) or tonumber(payload.delta_y) or 0
				local finalize = (
					phase == "up"
					or phase == "end"
					or payload.finished == true
					or payload.commit == true
				)
				if
					LayoutMap.apply_drag_session(
						state.monitors,
						state.drag_session,
						state.selected_index,
						state.canvas_width,
						state.canvas_height,
						dx,
						dy,
						finalize
					)
				then
					if finalize then
						state.drag_session = nil
						apply_layout(state)
					end
				elseif finalize then
					state.drag_session = nil
				end
			end
		end
	elseif action_id == "toggle_rotate_menu" then
		if type(payload) == "table" and type(payload.x) == "number" and type(payload.y) == "number" then
			local hit = LayoutMap.hit_test(state.monitors, state.canvas_width, state.canvas_height, payload.x, payload.y)
			if hit ~= nil then
				state.selected_index = hit
			end
		end
		state.rotate_menu_open = not state.rotate_menu_open
	elseif action_id == "set_rotation" then
		local mon = selected_monitor(state)
		if type(payload) == "table" and mon ~= nil then
			local t = (tonumber(payload.transform) or 0) % 4
			mon.transform = t
			state.rotate_menu_open = false
			enqueue_command(state, "rotate:" .. mon.name, "omarchy-hyprland-monitor-rotate", { mon.name, tostring(t) })
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then (payload.key or "") else tostring(payload or "")
		local ctrl = if type(payload) == "table" then (payload.ctrl == true) else false
		if ctrl and (key == "h" or key == "j" or key == "k" or key == "l") then
			local dir = if key == "h" then "left" elseif key == "l" then "right" elseif key == "k" then "up" else "down"
			if LayoutMap.snap_direction(state.monitors, state.selected_index, dir) then
				apply_layout(state)
			end
		elseif key == "r" then
			state.rotate_menu_open = not state.rotate_menu_open
		elseif key == "j" or key == "Down" then
			if #state.monitors > 1 then
				state.selected_index = (state.selected_index % #state.monitors) + 1
			end
		elseif key == "k" or key == "Up" then
			if #state.monitors > 1 then
				state.selected_index = if state.selected_index <= 1 then #state.monitors else state.selected_index - 1
			end
		elseif key == "h" or key == "Left" then
			local mon = selected_monitor(state)
			if mon ~= nil then
				apply_brightness(state, mon, (mon.brightness or 100) - (tonumber(state.config.brightness_step) or 5), true)
			end
		elseif key == "l" or key == "Right" then
			local mon = selected_monitor(state)
			if mon ~= nil then
				apply_brightness(state, mon, (mon.brightness or 100) + (tonumber(state.config.brightness_step) or 5), true)
			end
		elseif key == "Escape" then
			if state.rotate_menu_open then
				state.rotate_menu_open = false
			else
				state.panel_open = false
				shell.ui.close_panel("omarchy.monitor")
			end
		end
	end
end

function M.on_event(state: MonitorState, topic: string, _payload: any)
	if topic == "monitor.brightness_settle" then
		state.brightness_holdoff = false
		state.brightness_timer_id = nil
	elseif string.sub(topic, 1, 21) == "monitor.slider_flush:" then
		local key = string.sub(topic, 22)
		flush_slider_write(state, key)
	elseif topic == "hyprland.focusedmon" then
		sync_focused_from_hyprland(state)
	elseif
		topic == "hyprland.monitoradded"
		or topic == "hyprland.monitorremoved"
		or topic == "hyprland.configreloaded"
	then
		refresh_monitor_state(state, state.brightness_holdoff)
	end
end

function M.on_ipc(state: MonitorState, action: string, args: { any }): any
	if action == "status" then
		return {
			count = #state.monitors,
			selected_index = state.selected_index,
			text_size_px = state.text_size_px,
			mirror = state.mirror,
			monitors = state.monitors,
		}
	elseif action == "toggle" then
		state.panel_open = not state.panel_open
		shell.ui.toggle_panel("omarchy.monitor")
		return { open = state.panel_open }
	elseif action == "refresh" then
		refresh_monitor_state(state, state.brightness_holdoff)
		return { count = #state.monitors }
	elseif action == "brightness" and args and tonumber(args[1]) ~= nil then
		local mon = selected_monitor(state)
		if mon ~= nil then
			apply_brightness(state, mon, tonumber(args[1]) or 100, true)
			return { monitor = mon.name, brightness = mon.brightness }
		end
	elseif action == "rotate" and args and tonumber(args[1]) ~= nil then
		local mon = selected_monitor(state)
		if mon ~= nil then
			local t = (tonumber(args[1]) or 0) % 4
			mon.transform = t
			enqueue_command(state, "rotate:" .. mon.name, "omarchy-hyprland-monitor-rotate", { mon.name, tostring(t) })
			return { monitor = mon.name, transform = t }
		end
	elseif action == "text_size" and args and tonumber(args[1]) ~= nil then
		local idx = Panel.text_size_to_stop_index(tonumber(args[1]) or 12)
		state.text_size_px = Panel.TEXT_SIZE_STOPS[idx]
		schedule_slider_write(
			state,
			"text_size",
			"omarchy-display-text-size",
			{ tostring(state.text_size_px) },
			tostring(state.text_size_px),
			true
		)
		return { text_size_px = state.text_size_px }
	end
	return { error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: MonitorState, new_config: { [string]: any })
	state.config = new_config or {}
end

function M.destroy(state: MonitorState)
	if state.brightness_timer_id ~= nil then
		pcall(shell.timer.cancel, state.brightness_timer_id)
		state.brightness_timer_id = nil
	end
	for key, tid in pairs(state.slider_timers) do
		pcall(shell.timer.cancel, tid)
		state.slider_timers[key] = nil
	end
	state.slider_pending = {}
end

return M
