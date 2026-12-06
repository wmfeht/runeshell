--!strict
-- omarchy.mv7plus extension entrypoint (WI-20B)

local Panel = require("panel")

type Mv7DspState = Panel.Mv7DspState
type Mv7State = Panel.Mv7State

local M = {}

local HPF_ORDER = { "off", "75", "150" }
local COMP_ORDER = { "off", "light", "medium", "heavy" }

-- Compact RFC 8259 JSON parser for omarchy-audio-mv7plus --json output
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
		pos += 1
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
				elseif esc == "n" then
					table.insert(out, "\n")
				elseif esc == "r" then
					table.insert(out, "\r")
				elseif esc == "t" then
					table.insert(out, "\t")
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
		pos += 1
		local arr: { any } = {}
		skip_ws()
		if pos <= len and string.sub(src, pos, pos) == "]" then
			pos += 1
			return arr
		end
		while pos <= len do
			skip_ws()
			table.insert(arr, parse_value())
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
		pos += 1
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

local function is_mv7_node(node: any): boolean
	if type(node) ~= "table" then
		return false
	end
	if node.is_mv7plus == true then
		return true
	end
	local name = string.lower(tostring(node.name or ""))
	local desc = string.lower(tostring(node.description or ""))
	local function matches(s: string): boolean
		return string.find(s, "shure_mv7", 1, true) ~= nil
			or string.find(s, "mv7+", 1, true) ~= nil
			or string.find(s, "shure mv7", 1, true) ~= nil
			or string.find(s, "mv7plus", 1, true) ~= nil
	end
	return matches(name) or matches(desc)
end

local function check_permission_error(stderr: string): boolean
	local lower = string.lower(stderr)
	return string.find(lower, "permission", 1, true) ~= nil
		or string.find(lower, "udev", 1, true) ~= nil
		or string.find(lower, "hidraw", 1, true) ~= nil
		or string.find(lower, "eacces", 1, true) ~= nil
		or string.find(lower, "not permitted", 1, true) ~= nil
end

local function apply_dsp_json(state: Mv7State, parsed: any)
	if type(parsed) ~= "table" then
		return
	end
	local d = state.dsp
	if parsed.muted ~= nil then
		d.muted = parsed.muted == true
	end
	if type(parsed.mode) == "string" then
		d.mode = string.lower(parsed.mode)
	elseif parsed.auto_level ~= nil then
		d.mode = if parsed.auto_level == true then "auto" else "manual"
	end
	if type(parsed.gain) == "number" then
		d.gain = math.clamp(parsed.gain, 0, 36)
	end
	if type(parsed.tone) == "number" then
		d.tone = math.clamp(parsed.tone, -100, 100)
	end
	if parsed.hpf ~= nil then
		d.hpf = string.lower(tostring(parsed.hpf))
	end
	if parsed.denoiser ~= nil then
		d.denoiser = parsed.denoiser == true
	end
	if parsed.popper_stopper ~= nil then
		d.popper_stopper = parsed.popper_stopper == true
	elseif parsed.popperStopper ~= nil then
		d.popper_stopper = parsed.popperStopper == true
	end
	if parsed.limiter ~= nil then
		d.limiter = parsed.limiter == true
	end
	if type(parsed.compressor) == "string" then
		d.compressor = string.lower(parsed.compressor)
	end
	if type(parsed.reverb) == "table" then
		if parsed.reverb.enabled ~= nil then
			d.reverb_enabled = parsed.reverb.enabled == true
		end
		if type(parsed.reverb.type) == "string" then
			d.reverb_type = string.lower(parsed.reverb.type)
		end
		if type(parsed.reverb.intensity) == "number" then
			d.reverb_intensity = math.clamp(parsed.reverb.intensity, 0, 100)
		end
		if parsed.reverb.monitor ~= nil then
			d.reverb_monitor = parsed.reverb.monitor == true
		end
	else
		if parsed.reverb_enabled ~= nil then
			d.reverb_enabled = parsed.reverb_enabled == true
		end
		if type(parsed.reverb_type) == "string" then
			d.reverb_type = string.lower(parsed.reverb_type)
		end
		if type(parsed.reverb_intensity) == "number" then
			d.reverb_intensity = math.clamp(parsed.reverb_intensity, 0, 100)
		end
		if parsed.reverb_monitor ~= nil then
			d.reverb_monitor = parsed.reverb_monitor == true
		end
	end
	if type(parsed.monitor_mix) == "table" then
		if type(parsed.monitor_mix.mic) == "number" then
			d.monitor_mic_level = math.clamp(parsed.monitor_mix.mic, 0, 100)
		end
		if type(parsed.monitor_mix.playback) == "number" then
			d.monitor_playback_level = math.clamp(parsed.monitor_mix.playback, 0, 100)
		end
	else
		if type(parsed.monitor_mic_level) == "number" then
			d.monitor_mic_level = math.clamp(parsed.monitor_mic_level, 0, 100)
		end
		if type(parsed.monitor_playback_level) == "number" then
			d.monitor_playback_level = math.clamp(parsed.monitor_playback_level, 0, 100)
		end
	end
end

local function run_mv7_cmd(state: Mv7State, args: { string }): boolean
	if not state.connected then
		return false
	end
	local full_args: { string } = { "--json" }
	for _, a in ipairs(args) do
		table.insert(full_args, a)
	end
	local ok, res = pcall(shell.process.run, "omarchy-audio-mv7plus", full_args)
	if not ok or type(res) ~= "table" then
		return false
	end
	if res.exit_code ~= 0 then
		local stderr = tostring(res.stderr or "")
		if check_permission_error(stderr) then
			state.permission_error = true
			state.error_message = if stderr ~= "" then stderr else "USB HID permission denied"
		end
		return false
	end
	state.permission_error = false
	state.error_message = nil
	if type(res.stdout) == "string" and res.stdout ~= "" then
		local parsed = decode_json(res.stdout)
		if type(parsed) == "table" then
			apply_dsp_json(state, parsed)
		end
	end
	return true
end

local function drain_queue(state: Mv7State)
	if state.queue_busy or not state.connected then
		return
	end
	state.queue_busy = true
	while #state.pending_queue > 0 do
		local item = table.remove(state.pending_queue, 1)
		if item ~= nil then
			run_mv7_cmd(state, item.args)
		end
	end
	state.queue_busy = false
end

local function enqueue_mv7(state: Mv7State, key: string, args: { string })
	if not state.connected then
		return
	end
	for i, existing in ipairs(state.pending_queue) do
		if existing.key == key then
			state.pending_queue[i] = { key = key, args = args }
			drain_queue(state)
			return
		end
	end
	table.insert(state.pending_queue, { key = key, args = args })
	drain_queue(state)
end

local function cancel_all_slider_timers(state: Mv7State)
	for key, tid in pairs(state.slider_timers) do
		pcall(shell.timer.cancel, tid)
		state.slider_timers[key] = nil
	end
	state.slider_pending = {}
end

local function flush_slider_write(state: Mv7State, key: string)
	local tid = state.slider_timers[key]
	if tid ~= nil then
		pcall(shell.timer.cancel, tid)
		state.slider_timers[key] = nil
	end
	local pending = state.slider_pending[key]
	state.slider_pending[key] = nil
	if pending == nil or not state.connected then
		return
	end
	if state.last_written_slider[key] == pending.sig then
		return
	end
	state.last_written_slider[key] = pending.sig
	enqueue_mv7(state, key, pending.args)
end

local function schedule_slider_write(
	state: Mv7State,
	key: string,
	args: { string },
	sig: string,
	immediate: boolean
)
	if not state.connected then
		return
	end
	state.slider_pending[key] = { args = args, sig = sig }
	if immediate then
		flush_slider_write(state, key)
		return
	end
	local prev_tid = state.slider_timers[key]
	if prev_tid ~= nil then
		pcall(shell.timer.cancel, prev_tid)
		state.slider_timers[key] = nil
	end
	local ok, tid = pcall(shell.timer.after_ms, 80, "mv7.slider_flush:" .. key)
	if ok and type(tid) == "string" then
		state.slider_timers[key] = tid
	end
end

local function detect_pipewire_presence(state: Mv7State, nodes_opt: any)
	local nodes = nodes_opt
	if type(nodes) ~= "table" then
		local ok, fetched = pcall(shell.pipewire.nodes)
		if ok and type(fetched) == "table" then
			nodes = fetched
		else
			nodes = {}
		end
	end

	-- Support either an array of nodes or a PipeWireSnapshot table with .nodes
	if type(nodes.nodes) == "table" then
		nodes = nodes.nodes
	end

	local found_node: any = nil
	for _, node in ipairs(nodes) do
		if is_mv7_node(node) then
			found_node = node
			break
		end
	end

	local was_connected = state.connected
	if found_node ~= nil then
		state.connected = true
		state.node_id = tonumber(found_node.id)
		if type(found_node.description) == "string" and found_node.description ~= "" then
			state.device_name = found_node.description
		end
		-- Only fetch hardware DSP state when newly connected (zero polling when absent)
		if not was_connected then
			run_mv7_cmd(state, { "status" })
		end
	else
		state.connected = false
		state.node_id = nil
		state.pending_queue = {}
		cancel_all_slider_timers(state)
		state.last_written_slider = {}
		if state.panel_open then
			state.panel_open = false
			pcall(shell.ui.close_panel, "omarchy.mv7plus")
		end
	end
end

local function set_muted_optimistic(state: Mv7State, muted: boolean)
	if not state.connected then
		return
	end
	state.dsp.muted = muted
	enqueue_mv7(state, "mute", { "mute", if muted then "on" else "off" })
end

local function cycle_in_list(list: { string }, current: string, delta: number): string
	local idx = 1
	for i, item in ipairs(list) do
		if item == current then
			idx = i
			break
		end
	end
	local next_idx = idx + delta
	if next_idx < 1 then
		next_idx = #list
	elseif next_idx > #list then
		next_idx = 1
	end
	return list[next_idx]
end

local function adjust_focused_control(state: Mv7State, delta: number)
	local ctrl = Panel.FOCUS_CONTROLS[state.focused_control_idx]
	local d = state.dsp
	if ctrl == "gain" and d.mode == "manual" then
		d.gain = math.clamp(math.floor((d.gain + delta * 0.5) * 2 + 0.5) / 2, 0, 36)
		enqueue_mv7(state, "gain", { "gain", tostring(d.gain) })
	elseif ctrl == "tone" then
		d.tone = math.clamp(d.tone + delta * 5, -100, 100)
		enqueue_mv7(state, "tone", { "tone", tostring(d.tone) })
	elseif ctrl == "hpf" then
		d.hpf = cycle_in_list(HPF_ORDER, d.hpf, delta)
		enqueue_mv7(state, "hpf", { "hpf", d.hpf })
	elseif ctrl == "denoiser" then
		d.denoiser = not d.denoiser
		enqueue_mv7(state, "denoiser", { "denoiser", if d.denoiser then "on" else "off" })
	elseif ctrl == "popper_stopper" then
		d.popper_stopper = not d.popper_stopper
		enqueue_mv7(state, "popper_stopper", { "popper-stopper", if d.popper_stopper then "on" else "off" })
	elseif ctrl == "limiter" then
		d.limiter = not d.limiter
		enqueue_mv7(state, "limiter", { "limiter", if d.limiter then "on" else "off" })
	elseif ctrl == "compressor" then
		d.compressor = cycle_in_list(COMP_ORDER, d.compressor, delta)
		enqueue_mv7(state, "compressor", { "compressor", d.compressor })
	elseif ctrl == "reverb" then
		d.reverb_enabled = not d.reverb_enabled
		enqueue_mv7(state, "reverb", { "reverb", if d.reverb_enabled then "on" else "off" })
	elseif ctrl == "reverb_intensity" and d.reverb_enabled then
		d.reverb_intensity = math.clamp(d.reverb_intensity + delta * 5, 0, 100)
		enqueue_mv7(state, "reverb_intensity", { "reverb-intensity", tostring(d.reverb_intensity) })
	elseif ctrl == "monitor_mic" then
		d.monitor_mic_level = math.clamp(d.monitor_mic_level + delta * 5, 0, 100)
		enqueue_mv7(state, "monitor_mic", { "monitor-mic", tostring(d.monitor_mic_level) })
	elseif ctrl == "monitor_playback" then
		d.monitor_playback_level = math.clamp(d.monitor_playback_level + delta * 5, 0, 100)
		enqueue_mv7(state, "monitor_playback", { "monitor-playback", tostring(d.monitor_playback_level) })
	end
end

function M.init(ctx: any): Mv7State
	local state: Mv7State = {
		config = ctx.config or {},
		connected = false,
		node_id = nil,
		device_name = "Shure MV7+",
		dsp = {
			muted = false,
			mode = "auto",
			gain = 18.0,
			tone = 0,
			hpf = "off",
			denoiser = true,
			popper_stopper = true,
			limiter = true,
			compressor = "light",
			reverb_enabled = false,
			reverb_type = "plate",
			reverb_intensity = 25,
			reverb_monitor = false,
			monitor_mic_level = 50,
			monitor_playback_level = 50,
		},
		permission_error = false,
		error_message = nil,
		panel_open = false,
		focused_control_idx = 1,
		queue_busy = false,
		pending_queue = {},
		slider_timers = {},
		slider_pending = {},
		last_written_slider = {},
	}

	shell.pipewire.on_change()
	shell.ipc.register("omarchy.mv7plus")
	detect_pipewire_presence(state, nil)
	return state
end

function M.render_bar(state: Mv7State, monitor_ctx: any): any
	-- Auto-hide cleanly when Shure MV7+ is absent (zero polling)
	if not state.connected then
		return nil
	end

	state.panel_open = monitor_ctx.panel_open == true
	local glyph = if state.dsp.muted then Panel.GLYPH_MUTED else Panel.GLYPH_LIVE
	return ui.bar_icon_button({
		key = "mv7_bar_btn",
		glyph = glyph,
		slot = "icon",
		active = state.panel_open,
		color = if state.dsp.muted then "urgent" else nil,
		tooltip = Panel.status_summary(state.dsp),
		on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_secondary_press = "toggle_mute",
		on_middle_press = "toggle_mute",
	})
end

function M.render_panel(state: Mv7State, panel_ctx: any): any
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: Mv7State, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		if not state.connected then
			return
		end
		local monitor = if type(payload) == "table" then payload.monitor else nil
		state.panel_open = not state.panel_open
		shell.ui.toggle_panel("omarchy.mv7plus", monitor)
		if state.panel_open then
			run_mv7_cmd(state, { "status" })
		end
	elseif action_id == "refresh" then
		detect_pipewire_presence(state, nil)
		if state.connected then
			run_mv7_cmd(state, { "status" })
		end
	elseif action_id == "toggle_mute" then
		local next_muted = not state.dsp.muted
		if type(payload) == "table" and type(payload.checked) == "boolean" then
			-- Hero toggle displays "Live" when checked == true
			next_muted = not payload.checked
		end
		set_muted_optimistic(state, next_muted)
	elseif action_id == "set_mode" then
		local mode = if type(payload) == "table" then (payload.value or payload.selected) else payload
		if mode == "auto" or mode == "manual" then
			state.dsp.mode = mode
			enqueue_mv7(state, "mode", { "mode", mode })
		end
	elseif action_id == "gain_change" or action_id == "gain_commit" then
		local val = if type(payload) == "table" then tonumber(payload.value) else tonumber(payload)
		if val ~= nil then
			local snapped = math.clamp(math.floor(val * 2 + 0.5) / 2, 0, 36)
			state.dsp.gain = snapped
			schedule_slider_write(
				state,
				"gain",
				{ "gain", tostring(snapped) },
				tostring(snapped),
				action_id == "gain_commit"
			)
		end
	elseif action_id == "tone_change" or action_id == "tone_commit" then
		local val = if type(payload) == "table" then tonumber(payload.value) else tonumber(payload)
		if val ~= nil then
			local clamped = math.clamp(math.floor(val + 0.5), -100, 100)
			state.dsp.tone = clamped
			schedule_slider_write(
				state,
				"tone",
				{ "tone", tostring(clamped) },
				tostring(clamped),
				action_id == "tone_commit"
			)
		end
	elseif action_id == "set_hpf" then
		local hpf = if type(payload) == "table" then (payload.value or payload.selected) else payload
		if hpf == "off" or hpf == "75" or hpf == "150" then
			state.dsp.hpf = hpf
			enqueue_mv7(state, "hpf", { "hpf", hpf })
		end
	elseif action_id == "toggle_denoiser" then
		local checked = if type(payload) == "boolean"
			then payload
			elseif type(payload) == "table" and type(payload.checked) == "boolean" then payload.checked
			else not state.dsp.denoiser
		state.dsp.denoiser = checked
		enqueue_mv7(state, "denoiser", { "denoiser", if checked then "on" else "off" })
	elseif action_id == "toggle_popper_stopper" then
		local checked = if type(payload) == "boolean"
			then payload
			elseif type(payload) == "table" and type(payload.checked) == "boolean" then payload.checked
			else not state.dsp.popper_stopper
		state.dsp.popper_stopper = checked
		enqueue_mv7(state, "popper_stopper", { "popper-stopper", if checked then "on" else "off" })
	elseif action_id == "toggle_limiter" then
		local checked = if type(payload) == "boolean"
			then payload
			elseif type(payload) == "table" and type(payload.checked) == "boolean" then payload.checked
			else not state.dsp.limiter
		state.dsp.limiter = checked
		enqueue_mv7(state, "limiter", { "limiter", if checked then "on" else "off" })
	elseif action_id == "set_compressor" then
		local comp = if type(payload) == "table" then (payload.value or payload.selected) else payload
		if comp == "off" or comp == "light" or comp == "medium" or comp == "heavy" then
			state.dsp.compressor = comp
			enqueue_mv7(state, "compressor", { "compressor", comp })
		end
	elseif action_id == "toggle_reverb" then
		local checked = if type(payload) == "boolean"
			then payload
			elseif type(payload) == "table" and type(payload.checked) == "boolean" then payload.checked
			else not state.dsp.reverb_enabled
		state.dsp.reverb_enabled = checked
		enqueue_mv7(state, "reverb", { "reverb", if checked then "on" else "off" })
	elseif action_id == "set_reverb_type" then
		local rt = if type(payload) == "table" then (payload.value or payload.selected) else payload
		if rt == "plate" or rt == "hall" or rt == "studio" then
			state.dsp.reverb_type = rt
			enqueue_mv7(state, "reverb_type", { "reverb-type", rt })
		end
	elseif action_id == "reverb_intensity_change" or action_id == "reverb_intensity_commit" then
		local val = if type(payload) == "table" then tonumber(payload.value) else tonumber(payload)
		if val ~= nil then
			local clamped = math.clamp(math.floor(val + 0.5), 0, 100)
			state.dsp.reverb_intensity = clamped
			schedule_slider_write(
				state,
				"reverb_intensity",
				{ "reverb-intensity", tostring(clamped) },
				tostring(clamped),
				action_id == "reverb_intensity_commit"
			)
		end
	elseif action_id == "toggle_reverb_monitor" then
		local checked = if type(payload) == "boolean"
			then payload
			elseif type(payload) == "table" and type(payload.checked) == "boolean" then payload.checked
			else not state.dsp.reverb_monitor
		state.dsp.reverb_monitor = checked
		enqueue_mv7(state, "reverb_monitor", { "reverb-monitor", if checked then "on" else "off" })
	elseif action_id == "monitor_mic_change" or action_id == "monitor_mic_commit" then
		local val = if type(payload) == "table" then tonumber(payload.value) else tonumber(payload)
		if val ~= nil then
			local clamped = math.clamp(math.floor(val + 0.5), 0, 100)
			state.dsp.monitor_mic_level = clamped
			schedule_slider_write(
				state,
				"monitor_mic",
				{ "monitor-mic", tostring(clamped) },
				tostring(clamped),
				action_id == "monitor_mic_commit"
			)
		end
	elseif action_id == "monitor_playback_change" or action_id == "monitor_playback_commit" then
		local val = if type(payload) == "table" then tonumber(payload.value) else tonumber(payload)
		if val ~= nil then
			local clamped = math.clamp(math.floor(val + 0.5), 0, 100)
			state.dsp.monitor_playback_level = clamped
			schedule_slider_write(
				state,
				"monitor_playback",
				{ "monitor-playback", tostring(clamped) },
				tostring(clamped),
				action_id == "monitor_playback_commit"
			)
		end
	elseif action_id == "apply_preset" then
		local preset = if type(payload) == "table" then payload.preset else payload
		if preset == "neutral" then
			cancel_all_slider_timers(state)
			state.last_written_slider = {}
			state.dsp.mode = "manual"
			state.dsp.gain = 18.0
			state.dsp.tone = 0
			state.dsp.hpf = "off"
			state.dsp.denoiser = false
			state.dsp.popper_stopper = false
			state.dsp.limiter = true
			state.dsp.compressor = "off"
			state.dsp.reverb_enabled = false
			enqueue_mv7(state, "preset", { "preset", "neutral" })
		elseif preset == "factory" then
			cancel_all_slider_timers(state)
			state.last_written_slider = {}
			state.dsp.mode = "auto"
			state.dsp.gain = 18.0
			state.dsp.tone = 0
			state.dsp.hpf = "75"
			state.dsp.denoiser = true
			state.dsp.popper_stopper = true
			state.dsp.limiter = true
			state.dsp.compressor = "light"
			state.dsp.reverb_enabled = false
			enqueue_mv7(state, "preset", { "preset", "factory" })
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then (payload.key or "") else tostring(payload or "")
		if key == "j" or key == "Down" then
			state.focused_control_idx = math.min(#Panel.FOCUS_CONTROLS, state.focused_control_idx + 1)
		elseif key == "k" or key == "Up" then
			state.focused_control_idx = math.max(1, state.focused_control_idx - 1)
		elseif key == "h" or key == "Left" then
			adjust_focused_control(state, -1)
		elseif key == "l" or key == "Right" then
			adjust_focused_control(state, 1)
		elseif key == "m" then
			set_muted_optimistic(state, not state.dsp.muted)
		elseif key == "r" then
			if state.connected then
				run_mv7_cmd(state, { "status" })
			end
		elseif key == "Escape" then
			state.panel_open = false
			shell.ui.close_panel("omarchy.mv7plus")
		end
	end
end

function M.on_event(state: Mv7State, topic: string, payload: any)
	if topic == "pipewire.changed" then
		detect_pipewire_presence(state, payload)
	elseif string.sub(topic, 1, 17) == "mv7.slider_flush:" then
		local key = string.sub(topic, 18)
		flush_slider_write(state, key)
	end
end

function M.on_ipc(state: Mv7State, action: string, args: { any }): any
	if action == "status" then
		return {
			connected = state.connected,
			node_id = state.node_id,
			device_name = state.device_name,
			summary = Panel.status_summary(state.dsp),
			dsp = state.dsp,
		}
	elseif action == "toggle" then
		if not state.connected then
			return { connected = false, open = false }
		end
		state.panel_open = not state.panel_open
		shell.ui.toggle_panel("omarchy.mv7plus")
		return { open = state.panel_open }
	elseif action == "mute" then
		local target = not state.dsp.muted
		if args and args[1] == "on" then
			target = true
		elseif args and args[1] == "off" then
			target = false
		elseif args and type(args[1]) == "boolean" then
			target = args[1]
		end
		set_muted_optimistic(state, target)
		return { muted = state.dsp.muted }
	elseif action == "refresh" then
		detect_pipewire_presence(state, nil)
		if state.connected then
			run_mv7_cmd(state, { "status" })
		end
		return { connected = state.connected }
	elseif action == "preset" and args and type(args[1]) == "string" then
		M.on_action(state, "apply_preset", { preset = args[1] })
		return { preset = args[1], dsp = state.dsp }
	end
	return { error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: Mv7State, new_config: { [string]: any })
	state.config = new_config or {}
end

function M.destroy(state: Mv7State)
	cancel_all_slider_timers(state)
end

return M
