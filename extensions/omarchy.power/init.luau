--!strict
-- omarchy.power extension entrypoint (WI-20A)

local Panel = require("panel")

type PowerState = Panel.PowerState
type HourlyBucket = Panel.HourlyBucket

local M = {}

local PROFILE_ORDER = { "power-saver", "balanced", "performance" }

-- Compact RFC 8259 JSON parser for reading ~/.local/state/omarchy/battery/usage.json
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

local function aggregate_samples_to_hourly(samples: { any }): { HourlyBucket }
	local grouped: { [number]: { sum: number, min_p: number, max_p: number, charge_votes: number, count: number } } = {}
	local hours: { number } = {}

	for _, s in ipairs(samples) do
		if type(s) == "table" then
			local ts = tonumber(s.timestamp_secs) or tonumber(s.ts) or 0
			local pct = math.clamp(tonumber(s.percentage) or tonumber(s.pct) or 0, 0, 100)
			local charging = s.charging == true
			local hr = math.floor(ts / 3600) * 3600
			local g = grouped[hr]
			if g == nil then
				g = { sum = 0, min_p = pct, max_p = pct, charge_votes = 0, count = 0 }
				grouped[hr] = g
				table.insert(hours, hr)
			end
			g.sum += pct
			if pct < g.min_p then
				g.min_p = pct
			end
			if pct > g.max_p then
				g.max_p = pct
			end
			if charging then
				g.charge_votes += 1
			end
			g.count += 1
		end
	end

	table.sort(hours)
	local start_idx = if #hours > 24 then (#hours - 23) else 1
	local buckets: { HourlyBucket } = {}
	for i = start_idx, #hours do
		local hr = hours[i]
		local g = grouped[hr]
		table.insert(buckets, {
			hour_epoch = hr,
			avg_percentage = if g.count > 0 then g.sum / g.count else 0,
			min_percentage = g.min_p,
			max_percentage = g.max_p,
			charging = (g.charge_votes * 2) >= g.count,
			sample_count = g.count,
		})
	end
	return buckets
end

local function load_usage_json(state: PowerState)
	local ok_xdg, xdg = pcall(shell.fs.xdg_paths)
	if not ok_xdg or type(xdg) ~= "table" or type(xdg.state_home) ~= "string" or xdg.state_home == "" then
		return
	end
	local path = xdg.state_home .. "/omarchy/battery/usage.json"
	local ok_exists, exists = pcall(shell.fs.exists, path)
	if not ok_exists or not exists then
		return
	end
	local ok_read, raw = pcall(shell.fs.read, path)
	if not ok_read or type(raw) ~= "string" or raw == "" then
		return
	end
	local parsed = decode_json(raw)
	if type(parsed) ~= "table" then
		return
	end

	if type(parsed.hourly) == "table" and #parsed.hourly > 0 then
		state.usage_24h = parsed.hourly
	elseif type(parsed.buckets) == "table" and #parsed.buckets > 0 then
		state.usage_24h = parsed.buckets
	elseif type(parsed.samples) == "table" and #parsed.samples > 0 then
		state.usage_24h = aggregate_samples_to_hourly(parsed.samples)
	end

	if type(parsed.last_sleep) == "table" then
		state.last_sleep = {
			drain_pct = tonumber(parsed.last_sleep.drain_pct) or 0,
			duration_secs = tonumber(parsed.last_sleep.duration_secs) or 0,
			s0ix_residency_pct = tonumber(parsed.last_sleep.s0ix_residency_pct),
		}
	end
end

local function apply_upower_snapshot(state: PowerState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if snap.on_battery ~= nil then
		state.on_battery = snap.on_battery == true
	end

	local b = if type(snap.battery) == "table" then snap.battery else snap
	if b.is_present ~= nil then
		state.battery.is_present = b.is_present == true
	end
	if type(b.percentage) == "number" then
		state.battery.percentage = b.percentage
	end
	if type(b.state) == "string" then
		state.battery.state = string.lower(b.state)
		if
			state.battery.state == "fully-charged"
			or state.battery.state == "discharging"
			or state.battery.state == "pending-discharge"
			or state.battery.state == "empty"
		then
			state.top_up_once = false
		end
	end
	if type(b.time_to_empty) == "number" then
		state.battery.time_to_empty = b.time_to_empty
	end
	if type(b.time_to_full) == "number" then
		state.battery.time_to_full = b.time_to_full
	end
	if type(b.energy) == "number" then
		state.battery.energy = b.energy
	end
	if type(b.energy_rate) == "number" then
		state.battery.energy_rate = b.energy_rate
	end
	if type(b.energy_full) == "number" then
		state.battery.energy_full = b.energy_full
	end
	if type(b.energy_full_design) == "number" then
		state.battery.energy_full_design = b.energy_full_design
	end
	if type(b.capacity) == "number" then
		state.battery.capacity = b.capacity
	end

	if snap.charge_limit_enabled ~= nil then
		state.charge_limit_enabled = snap.charge_limit_enabled == true
	end
	if type(snap.charge_limit_percent) == "number" and snap.charge_limit_percent > 0 then
		state.charge_limit_percent = snap.charge_limit_percent
	end
	if type(snap.usage_24h) == "table" and #snap.usage_24h > 0 then
		state.usage_24h = snap.usage_24h
	end
	if type(snap.last_sleep) == "table" then
		state.last_sleep = {
			drain_pct = tonumber(snap.last_sleep.drain_pct) or 0,
			duration_secs = tonumber(snap.last_sleep.duration_secs) or 0,
			s0ix_residency_pct = tonumber(snap.last_sleep.s0ix_residency_pct),
		}
	end
	if type(snap.power_profiles) == "table" then
		if type(snap.power_profiles.active_profile) == "string" and snap.power_profiles.active_profile ~= "" then
			state.active_profile = snap.power_profiles.active_profile
		end
		if type(snap.power_profiles.profiles) == "table" and #snap.power_profiles.profiles > 0 then
			state.profiles = snap.power_profiles.profiles
		end
	end
end

local function refresh_power(state: PowerState)
	local ok_up, snap = pcall(shell.upower.state)
	if ok_up and type(snap) == "table" then
		apply_upower_snapshot(state, snap)
	end

	local ok_act, active = pcall(shell.power_profiles.active)
	if ok_act and type(active) == "string" and active ~= "" then
		state.active_profile = active
	end

	local ok_list, list = pcall(shell.power_profiles.list)
	if ok_list and type(list) == "table" and #list > 0 then
		state.profiles = list
	end

	if #state.usage_24h == 0 or state.last_sleep == nil then
		load_usage_json(state)
	end
end

local function set_profile(state: PowerState, profile: string)
	if profile == "" then
		return
	end
	state.active_profile = profile
	pcall(shell.power_profiles.set, profile)
end

function M.init(ctx: any): PowerState
	local cfg = ctx.config or {}
	local state: PowerState = {
		config = cfg,
		show_percentage = cfg.showPercentage == true,
		on_battery = false,
		battery = {
			is_present = false,
			percentage = 0,
			state = "unknown",
			time_to_empty = 0,
			time_to_full = 0,
			energy = 0,
			energy_rate = 0,
			energy_full = 0,
			energy_full_design = 0,
			capacity = 100,
		},
		active_profile = "balanced",
		profiles = { "power-saver", "balanced", "performance" },
		charge_limit_enabled = false,
		charge_limit_percent = 80,
		top_up_once = false,
		usage_24h = {},
		last_sleep = nil,
		hovered_bucket_idx = nil,
		panel_open = false,
		low_battery_notified = false,
	}

	shell.upower.on_change()
	shell.power_profiles.on_change()
	shell.ipc.register("omarchy.power")

	refresh_power(state)
	return state
end

function M.render_bar(state: PowerState, monitor_ctx: any): any
	-- Auto-hide cleanly on desktops without a battery
	if not state.battery.is_present then
		return nil
	end

	state.panel_open = monitor_ctx.panel_open == true
	local pct = math.clamp(state.battery.percentage or 0, 0, 100)
	local rounded = math.floor(pct + 0.5)
	local low = (state.battery.state == "discharging" and pct <= 10)
	local label: string? = if state.show_percentage then string.format("%d%%", rounded) else nil

	return ui.bar_icon_button({
		key = "power_bar_btn",
		glyph = Panel.battery_glyph(state.battery),
		label = label,
		slot = "icon",
		active = state.panel_open,
		color = if low then "urgent" else nil,
		tooltip = Panel.bar_tooltip(state),
		on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_middle_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_secondary_press = "toggle_show_percentage",
	})
end

function M.render_panel(state: PowerState, panel_ctx: any): any
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: PowerState, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		local monitor = if type(payload) == "table" then payload.monitor else nil
		state.panel_open = not state.panel_open
		shell.ui.toggle_panel("omarchy.power", monitor)
		if state.panel_open then
			refresh_power(state)
			load_usage_json(state)
		end
	elseif action_id == "toggle_show_percentage" then
		state.show_percentage = not state.show_percentage
		local ok, updated = pcall(shell.config.update_self, { showPercentage = state.show_percentage })
		if ok and type(updated) == "table" then
			state.config = updated
		end
	elseif action_id == "toggle_charge_limit" then
		local next_enabled = not state.charge_limit_enabled
		if type(payload) == "boolean" then
			next_enabled = payload
		elseif type(payload) == "table" and type(payload.checked) == "boolean" then
			next_enabled = payload.checked
		end
		state.charge_limit_enabled = next_enabled
		if not next_enabled then
			state.top_up_once = false
		end
		pcall(shell.upower.set_charge_limit, next_enabled, state.charge_limit_percent)
	elseif action_id == "top_up_once" then
		local desired = true
		if type(payload) == "boolean" then
			desired = payload
		elseif type(payload) == "table" and type(payload.checked) == "boolean" then
			desired = payload.checked
		end
		if desired then
			state.top_up_once = true
			pcall(shell.upower.top_up_once)
		else
			state.top_up_once = false
			if state.charge_limit_enabled then
				pcall(shell.upower.set_charge_limit, true, state.charge_limit_percent)
			end
		end
	elseif action_id == "set_power_profile" then
		local prof = if type(payload) == "table" then (payload.value or payload.selected or payload.profile) else payload
		if type(prof) == "string" and prof ~= "" then
			set_profile(state, prof)
		end
	elseif action_id == "chart_hover" then
		if type(payload) == "table" and type(payload.index) == "number" then
			state.hovered_bucket_idx = payload.index
		else
			state.hovered_bucket_idx = nil
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then (payload.key or "") else tostring(payload or "")
		local list = if #state.profiles > 0 then state.profiles else PROFILE_ORDER
		if key == "h" or key == "Left" then
			local idx = 1
			for i, p in ipairs(list) do
				if p == state.active_profile then
					idx = i
					break
				end
			end
			local prev_idx = if idx <= 1 then #list else idx - 1
			set_profile(state, list[prev_idx])
		elseif key == "l" or key == "Right" then
			local idx = 1
			for i, p in ipairs(list) do
				if p == state.active_profile then
					idx = i
					break
				end
			end
			local next_idx = if idx >= #list then 1 else idx + 1
			set_profile(state, list[next_idx])
		elseif key == "1" then
			set_profile(state, "power-saver")
		elseif key == "2" then
			set_profile(state, "balanced")
		elseif key == "3" then
			set_profile(state, "performance")
		elseif key == "p" then
			state.show_percentage = not state.show_percentage
			pcall(shell.config.update_self, { showPercentage = state.show_percentage })
		elseif key == "Escape" then
			state.panel_open = false
			shell.ui.close_panel("omarchy.power")
		end
	end
end

function M.on_event(state: PowerState, topic: string, payload: any)
	if topic == "upower.changed" then
		if type(payload) == "table" then
			apply_upower_snapshot(state, payload)
		else
			refresh_power(state)
		end
	elseif topic == "power_profiles.changed" then
		if type(payload) == "string" and payload ~= "" then
			state.active_profile = payload
		elseif type(payload) == "table" and type(payload.active_profile) == "string" then
			state.active_profile = payload.active_profile
			if type(payload.profiles) == "table" and #payload.profiles > 0 then
				state.profiles = payload.profiles
			end
		else
			refresh_power(state)
		end
	end
end

function M.on_ipc(state: PowerState, action: string, args: { any }): any
	if action == "status" then
		return {
			is_present = state.battery.is_present,
			percentage = state.battery.percentage,
			state = state.battery.state,
			on_battery = state.on_battery,
			active_profile = state.active_profile,
			charge_limit_enabled = state.charge_limit_enabled,
			charge_limit_percent = state.charge_limit_percent,
			showPercentage = state.show_percentage,
		}
	elseif action == "toggle" then
		if not state.battery.is_present then
			return { is_present = false, open = false }
		end
		state.panel_open = not state.panel_open
		shell.ui.toggle_panel("omarchy.power")
		if state.panel_open then
			refresh_power(state)
			load_usage_json(state)
		end
		return { open = state.panel_open }
	elseif action == "profile" and args and type(args[1]) == "string" then
		set_profile(state, args[1])
		return { active_profile = state.active_profile }
	elseif action == "charge_limit" then
		local enabled = if args and type(args[1]) == "boolean" then args[1] else not state.charge_limit_enabled
		local pct = if args and type(args[2]) == "number" then args[2] else state.charge_limit_percent
		state.charge_limit_enabled = enabled
		state.charge_limit_percent = pct
		pcall(shell.upower.set_charge_limit, enabled, pct)
		return { charge_limit_enabled = state.charge_limit_enabled, charge_limit_percent = state.charge_limit_percent }
	elseif action == "top_up" then
		state.top_up_once = true
		pcall(shell.upower.top_up_once)
		return { top_up_once = true }
	elseif action == "show_percentage" then
		local next_val = if args and type(args[1]) == "boolean" then args[1] else not state.show_percentage
		state.show_percentage = next_val
		pcall(shell.config.update_self, { showPercentage = next_val })
		return { showPercentage = state.show_percentage }
	end
	return { error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: PowerState, new_config: { [string]: any })
	state.config = new_config or {}
	state.show_percentage = state.config.showPercentage == true
end

function M.destroy(_state: PowerState) end

return M
