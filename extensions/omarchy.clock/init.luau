--!strict
-- omarchy.clock (WI-10)
-- Wall-clock bar widget with ISO-8601 week formatting, format ring cycling,
-- timezone menu trigger, and 560px Calendar + Memento Mori KeyboardPanel.

local Panel = require("panel")

type DateParts = Panel.DateParts
type ClockConfig = Panel.ClockConfig
type ClockState = Panel.ClockState
type DateHelpers = Panel.DateHelpers

local TICK_TOPIC = "clock.tick"

local DEFAULT_FORMAT = "dddd HH:mm"
local DEFAULT_FORMAT_ALT = "d MMMM 'W'ww yyyy"
local DEFAULT_VERTICAL_FORMAT = "HH\nmm"
local DEFAULT_VERTICAL_FORMAT_ALT = "dd\nMM"

local HORIZONTAL_PRESETS: { string } = {
	"dddd HH:mm",
	"d MMMM 'W'ww yyyy",
	"HH:mm",
	"HH:mm:ss",
	"h:mm AP",
	"ddd d MMM HH:mm",
	"dddd, MMMM d, HH:mm",
	"yyyy-MM-dd HH:mm",
	"d MMM HH:mm",
	"HH:mm 'W'ww",
}

local VERTICAL_PRESETS: { string } = {
	"HH\nmm",
	"dd\nMM",
	"hh\nmm\nAP",
	"HH\nmm\nss",
}

local WEEKDAY_FULL = { "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday" }
local WEEKDAY_SHORT = { "Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat" }
local MONTH_FULL = {
	"January",
	"February",
	"March",
	"April",
	"May",
	"June",
	"July",
	"August",
	"September",
	"October",
	"November",
	"December",
}
local MONTH_SHORT = { "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec" }

local M = {}

local function is_leap_year(year: number): boolean
	return (year % 4 == 0 and year % 100 ~= 0) or (year % 400 == 0)
end

local function days_in_year(year: number): number
	return if is_leap_year(year) then 366 else 365
end

local function days_from_civil(y: number, m: number, d: number): number
	local yr = if m <= 2 then y - 1 else y
	local era = math.floor(yr / 400)
	local yoe = yr - era * 400
	local mp = if m > 2 then m - 3 else m + 9
	local doy = math.floor((153 * mp + 2) / 5) + d - 1
	local doe = yoe * 365 + math.floor(yoe / 4) - math.floor(yoe / 100) + doy
	return era * 146097 + doe - 719468
end

local function civil_from_days(z: number): (number, number, number)
	local z2 = z + 719468
	local era = math.floor(z2 / 146097)
	local doe = z2 - era * 146097
	local yoe = math.floor(
		(doe - math.floor(doe / 1460) + math.floor(doe / 36524) - math.floor(doe / 146096)) / 365
	)
	local y = yoe + era * 400
	local doy = doe - (365 * yoe + math.floor(yoe / 4) - math.floor(yoe / 100))
	local mp = math.floor((5 * doy + 2) / 153)
	local d = doy - math.floor((153 * mp + 2) / 5) + 1
	local m = if mp < 10 then mp + 3 else mp - 9
	if m <= 2 then
		y += 1
	end
	return y, m, d
end

local function iso_week_number(y: number, m: number, d: number): number
	local z = days_from_civil(y, m, d)
	local mon_dow = (z + 3) % 7 -- Monday=0 .. Sunday=6
	local thu_z = z + (3 - mon_dow)
	local thu_y = civil_from_days(thu_z)
	local thu_doy = thu_z - days_from_civil(thu_y, 1, 1) + 1
	return math.floor((thu_doy - 1) / 7) + 1
end

local DATE_HELPERS: DateHelpers = {
	is_leap_year = is_leap_year,
	days_in_year = days_in_year,
	days_from_civil = days_from_civil,
	civil_from_days = civil_from_days,
	iso_week_number = iso_week_number,
	month_name = function(m: number): string
		return MONTH_FULL[m] or ""
	end,
	weekday_name = function(sun0_dow: number): string
		return WEEKDAY_FULL[sun0_dow + 1] or ""
	end,
}

local function date_parts_from_timestamp(ts: number): DateParts
	local dt = os.date("*t", ts) :: any
	return {
		year = dt.year,
		month = dt.month,
		day = dt.day,
		hour = dt.hour,
		min = dt.min,
		sec = dt.sec,
		wday = dt.wday,
		yday = dt.yday,
	}
end

local function has_unquoted_seconds(fmt: string): boolean
	local i = 1
	local n = #fmt
	local in_quote = false
	while i <= n do
		local ch = string.sub(fmt, i, i)
		if ch == "'" then
			in_quote = not in_quote
		elseif not in_quote and ch == "s" then
			return true
		end
		i += 1
	end
	return false
end

local function format_datetime(fmt: string, parts: DateParts): string
	local out: { string } = {}
	local i = 1
	local n = #fmt

	local z = days_from_civil(parts.year, parts.month, parts.day)
	local sun0 = (z + 4) % 7
	local iso_w = iso_week_number(parts.year, parts.month, parts.day)
	local hour12 = parts.hour % 12
	if hour12 == 0 then
		hour12 = 12
	end
	local is_pm = parts.hour >= 12

	while i <= n do
		local ch = string.sub(fmt, i, i)
		if ch == "'" then
			if i < n and string.sub(fmt, i + 1, i + 1) == "'" then
				table.insert(out, "'")
				i += 2
			else
				i += 1
				while i <= n do
					local c = string.sub(fmt, i, i)
					if c == "'" then
						if i < n and string.sub(fmt, i + 1, i + 1) == "'" then
							table.insert(out, "'")
							i += 2
						else
							i += 1
							break
						end
					else
						table.insert(out, c)
						i += 1
					end
				end
			end
		elseif string.sub(fmt, i, i + 3) == "dddd" then
			table.insert(out, WEEKDAY_FULL[sun0 + 1] or "")
			i += 4
		elseif string.sub(fmt, i, i + 2) == "ddd" then
			table.insert(out, WEEKDAY_SHORT[sun0 + 1] or "")
			i += 3
		elseif string.sub(fmt, i, i + 1) == "dd" then
			table.insert(out, string.format("%02d", parts.day))
			i += 2
		elseif ch == "d" then
			table.insert(out, tostring(parts.day))
			i += 1
		elseif string.sub(fmt, i, i + 3) == "MMMM" then
			table.insert(out, MONTH_FULL[parts.month] or "")
			i += 4
		elseif string.sub(fmt, i, i + 2) == "MMM" then
			table.insert(out, MONTH_SHORT[parts.month] or "")
			i += 3
		elseif string.sub(fmt, i, i + 1) == "MM" then
			table.insert(out, string.format("%02d", parts.month))
			i += 2
		elseif ch == "M" then
			table.insert(out, tostring(parts.month))
			i += 1
		elseif string.sub(fmt, i, i + 3) == "yyyy" then
			table.insert(out, string.format("%04d", parts.year))
			i += 4
		elseif string.sub(fmt, i, i + 1) == "yy" then
			table.insert(out, string.format("%02d", parts.year % 100))
			i += 2
		elseif string.sub(fmt, i, i + 1) == "HH" then
			table.insert(out, string.format("%02d", parts.hour))
			i += 2
		elseif ch == "H" then
			table.insert(out, tostring(parts.hour))
			i += 1
		elseif string.sub(fmt, i, i + 1) == "hh" then
			table.insert(out, string.format("%02d", hour12))
			i += 2
		elseif ch == "h" then
			table.insert(out, tostring(hour12))
			i += 1
		elseif string.sub(fmt, i, i + 1) == "mm" then
			table.insert(out, string.format("%02d", parts.min))
			i += 2
		elseif ch == "m" then
			table.insert(out, tostring(parts.min))
			i += 1
		elseif string.sub(fmt, i, i + 1) == "ss" then
			table.insert(out, string.format("%02d", parts.sec))
			i += 2
		elseif ch == "s" then
			table.insert(out, tostring(parts.sec))
			i += 1
		elseif string.sub(fmt, i, i + 1) == "ww" then
			table.insert(out, string.format("%02d", iso_w))
			i += 2
		elseif ch == "w" then
			table.insert(out, tostring(iso_w))
			i += 1
		elseif string.sub(fmt, i, i + 1) == "AP" then
			table.insert(out, if is_pm then "PM" else "AM")
			i += 2
		elseif string.sub(fmt, i, i + 1) == "ap" then
			table.insert(out, if is_pm then "pm" else "am")
			i += 2
		elseif ch == "A" then
			table.insert(out, if is_pm then "PM" else "AM")
			i += 1
		elseif ch == "a" then
			table.insert(out, if is_pm then "pm" else "am")
			i += 1
		else
			table.insert(out, ch)
			i += 1
		end
	end

	return table.concat(out)
end

local function normalize_config(raw: any): ClockConfig
	local cfg = if type(raw) == "table" then raw else {}
	local week_start = if cfg.weekStartDay == "sunday" then "sunday" else "monday"
	local birth_year = if type(cfg.birthYear) == "number"
		then math.max(0, math.min(2100, math.floor(cfg.birthYear)))
		else 0
	local life_exp = if type(cfg.lifeExpectancy) == "number"
		then math.max(1, math.min(150, math.floor(cfg.lifeExpectancy)))
		else 90

	return {
		format = if type(cfg.format) == "string" and cfg.format ~= "" then cfg.format else DEFAULT_FORMAT,
		formatAlt = if type(cfg.formatAlt) == "string" and cfg.formatAlt ~= ""
			then cfg.formatAlt
			else DEFAULT_FORMAT_ALT,
		verticalFormat = if type(cfg.verticalFormat) == "string" and cfg.verticalFormat ~= ""
			then cfg.verticalFormat
			else DEFAULT_VERTICAL_FORMAT,
		verticalFormatAlt = if type(cfg.verticalFormatAlt) == "string" and cfg.verticalFormatAlt ~= ""
			then cfg.verticalFormatAlt
			else DEFAULT_VERTICAL_FORMAT_ALT,
		weekStartDay = week_start,
		birthYear = birth_year,
		lifeExpectancy = life_exp,
	}
end

local function required_step_ms(state: ClockState): number
	local active_fmt = if state.last_vertical then state.config.verticalFormat else state.config.format
	if has_unquoted_seconds(active_fmt) then
		return 1000
	end
	return 60000
end

local function sync_timer(state: ClockState, force: boolean)
	local step_ms = required_step_ms(state)
	if not force and state.timer_id ~= nil and state.timer_step_ms == step_ms then
		return
	end
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
	local ok, tid = pcall(shell.timer.wall_clock, step_ms, TICK_TOPIC)
	if ok and type(tid) == "string" then
		state.timer_id = tid
		state.timer_step_ms = step_ms
	end
end

local function build_format_ring(primary: string, alt: string, presets: { string }): { string }
	local ring: { string } = {}
	local seen: { [string]: boolean } = {}
	local function add(f: string)
		if f ~= "" and not seen[f] then
			seen[f] = true
			table.insert(ring, f)
		end
	end

	add(primary)
	add(alt)
	for _, p in ipairs(presets) do
		add(p)
	end
	return ring
end

local function ensure_in_ring(ring: { string }, fmt: string)
	if fmt == "" then
		return
	end
	for _, existing in ipairs(ring) do
		if existing == fmt then
			return
		end
	end
	table.insert(ring, 1, fmt)
end

local function cycle_format(state: ClockState): string
	if state.last_vertical then
		local ring = state.ring_vertical
		ensure_in_ring(ring, state.config.verticalFormat)
		local idx = 1
		for i, f in ipairs(ring) do
			if f == state.config.verticalFormat then
				idx = i
				break
			end
		end
		local next_fmt = ring[(idx % #ring) + 1]
		state.config.verticalFormat = next_fmt
		pcall(shell.config.update_self, { verticalFormat = next_fmt })
		sync_timer(state, false)
		return next_fmt
	else
		local ring = state.ring_horizontal
		ensure_in_ring(ring, state.config.format)
		local idx = 1
		for i, f in ipairs(ring) do
			if f == state.config.format then
				idx = i
				break
			end
		end
		local next_fmt = ring[(idx % #ring) + 1]
		state.config.format = next_fmt
		pcall(shell.config.update_self, { format = next_fmt })
		sync_timer(state, false)
		return next_fmt
	end
end

local function toggle_week_start(state: ClockState): string
	local next_day = if state.config.weekStartDay == "monday" then "sunday" else "monday"
	state.config.weekStartDay = next_day
	pcall(shell.config.update_self, { weekStartDay = next_day })
	return next_day
end

local function step_month(state: ClockState, delta: number)
	local total = (state.view_year * 12 + (state.view_month - 1)) + delta
	state.view_year = math.floor(total / 12)
	state.view_month = (total % 12) + 1
end

local function jump_today(state: ClockState)
	state.view_year = state.now_parts.year
	state.view_month = state.now_parts.month
end

local function refresh_now(state: ClockState, override_ts: number?)
	local ts = if type(override_ts) == "number" then override_ts else os.time()
	state.now_ts = ts
	state.now_parts = date_parts_from_timestamp(ts)
end

local function extract_number_value(payload: any): number?
	if type(payload) == "number" then
		return payload
	end
	if type(payload) == "table" and type(payload.value) == "number" then
		return payload.value
	end
	if type(payload) == "string" then
		return tonumber(payload)
	end
	return nil
end

local function extract_wheel_delta(payload: any): number
	if type(payload) == "number" then
		return payload
	end
	if type(payload) == "table" then
		if type(payload.delta_y) == "number" then
			return payload.delta_y
		end
		if type(payload.delta) == "number" then
			return payload.delta
		end
		if type(payload.y) == "number" then
			return payload.y
		end
		if type(payload.steps) == "number" then
			return payload.steps
		end
	end
	return 0
end

local function extract_key(payload: any): string?
	if type(payload) == "string" then
		return payload
	end
	if type(payload) == "table" then
		if type(payload.key) == "string" then
			return payload.key
		end
		if type(payload.text) == "string" then
			return payload.text
		end
	end
	return nil
end

function M.init(ctx: any): ClockState
	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil)
	local now_ts = os.time()
	local parts = date_parts_from_timestamp(now_ts)

	local state: ClockState = {
		config = cfg,
		now_ts = now_ts,
		now_parts = parts,
		view_year = parts.year,
		view_month = parts.month,
		memento_editing = false,
		draft_birth_year = cfg.birthYear,
		draft_life_expectancy = cfg.lifeExpectancy,
		timer_id = nil,
		timer_step_ms = 0,
		last_vertical = false,
		ring_horizontal = build_format_ring(cfg.format, cfg.formatAlt, HORIZONTAL_PRESETS),
		ring_vertical = build_format_ring(cfg.verticalFormat, cfg.verticalFormatAlt, VERTICAL_PRESETS),
	}

	sync_timer(state, true)
	pcall(shell.ipc.register, "omarchy.clock")
	return state
end

function M.render_bar(state: ClockState, monitor_ctx: any): any
	local vertical = type(monitor_ctx) == "table" and monitor_ctx.vertical == true
	if vertical ~= state.last_vertical then
		state.last_vertical = vertical
		sync_timer(state, false)
	end

	local active_fmt = if vertical then state.config.verticalFormat else state.config.format
	local label = format_datetime(active_fmt, state.now_parts)

	return ui.box({
		key = "omarchy.clock.bar",
		padding = { v = 0, h = 6 },
		align = "center",
		justify = "center",
		tooltip = "Toggle clock format",
		on_press = "toggle_panel",
		on_secondary_press = "cycle_format",
		on_middle_press = "open_timezone",
	}, {
		ui.text(label, {
			key = "omarchy.clock.text",
			align = "center",
			font_weight = "medium",
		}),
	})
end

function M.render_panel(state: ClockState, panel_ctx: any): any
	return Panel.render(state, panel_ctx, DATE_HELPERS)
end

function M.on_action(state: ClockState, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		pcall(shell.ui.toggle_panel, "omarchy.clock")
	elseif action_id == "cycle_format" then
		cycle_format(state)
	elseif action_id == "open_timezone" then
		pcall(shell.process.spawn_detached, { "omarchy-menu-timezone" })
	elseif action_id == "jump_today" then
		jump_today(state)
	elseif action_id == "prev_month" then
		step_month(state, -1)
	elseif action_id == "next_month" then
		step_month(state, 1)
	elseif action_id == "prev_year" then
		step_month(state, -12)
	elseif action_id == "next_year" then
		step_month(state, 12)
	elseif action_id == "toggle_week_start" then
		toggle_week_start(state)
	elseif action_id == "toggle_memento_editor" then
		state.memento_editing = not state.memento_editing
		if state.memento_editing then
			state.draft_birth_year = state.config.birthYear
			state.draft_life_expectancy = state.config.lifeExpectancy
		end
	elseif action_id == "memento_born_change" then
		local v = extract_number_value(payload)
		if v ~= nil then
			state.draft_birth_year = math.max(0, math.min(2100, math.floor(v)))
		end
	elseif action_id == "memento_live_to_change" then
		local v = extract_number_value(payload)
		if v ~= nil then
			state.draft_life_expectancy = math.max(1, math.min(150, math.floor(v)))
		end
	elseif action_id == "memento_commit" then
		state.config.birthYear = state.draft_birth_year
		state.config.lifeExpectancy = state.draft_life_expectancy
		state.memento_editing = false
		pcall(shell.config.update_self, {
			birthYear = state.config.birthYear,
			lifeExpectancy = state.config.lifeExpectancy,
		})
	elseif action_id == "panel_wheel" then
		local delta = extract_wheel_delta(payload)
		if delta > 0 then
			step_month(state, 1)
		elseif delta < 0 then
			step_month(state, -1)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = extract_key(payload)
		if key == nil then
			return
		end
		if state.memento_editing then
			if key == "Enter" or key == "Return" then
				state.config.birthYear = state.draft_birth_year
				state.config.lifeExpectancy = state.draft_life_expectancy
				state.memento_editing = false
				pcall(shell.config.update_self, {
					birthYear = state.config.birthYear,
					lifeExpectancy = state.config.lifeExpectancy,
				})
				return
			elseif key == "Escape" or key == "Esc" then
				state.draft_birth_year = state.config.birthYear
				state.draft_life_expectancy = state.config.lifeExpectancy
				state.memento_editing = false
				return
			end
		end
		if key == "h" or key == "[" or key == "ArrowLeft" or key == "Left" then
			step_month(state, -1)
		elseif key == "l" or key == "]" or key == "ArrowRight" or key == "Right" then
			step_month(state, 1)
		elseif key == "k" or key == "{" or key == "ArrowUp" or key == "Up" then
			step_month(state, -12)
		elseif key == "j" or key == "}" or key == "ArrowDown" or key == "Down" then
			step_month(state, 12)
		elseif key == "t" or key == "Enter" or key == "Return" then
			jump_today(state)
		elseif key == "w" then
			toggle_week_start(state)
		elseif key == "Escape" or key == "Esc" then
			pcall(shell.ui.close_panel, "omarchy.clock")
		end
	end
end

function M.on_event(state: ClockState, topic: string, payload: any)
	if topic == TICK_TOPIC or topic == "timer.wall_clock" then
		local override_ts: number? = nil
		if type(payload) == "number" then
			override_ts = payload
		elseif type(payload) == "table" then
			if type(payload.timestamp) == "number" then
				override_ts = payload.timestamp
			elseif type(payload.now) == "number" then
				override_ts = payload.now
			end
		end
		local prev_year = state.now_parts.year
		local prev_month = state.now_parts.month
		refresh_now(state, override_ts)
		-- Keep view synchronized to today if user was viewing today's month
		if state.view_year == prev_year and state.view_month == prev_month then
			state.view_year = state.now_parts.year
			state.view_month = state.now_parts.month
		end
	end
end

function M.on_config_changed(state: ClockState, new_config: any)
	state.config = normalize_config(new_config)
	ensure_in_ring(state.ring_horizontal, state.config.format)
	ensure_in_ring(state.ring_horizontal, state.config.formatAlt)
	ensure_in_ring(state.ring_vertical, state.config.verticalFormat)
	ensure_in_ring(state.ring_vertical, state.config.verticalFormatAlt)
	if not state.memento_editing then
		state.draft_birth_year = state.config.birthYear
		state.draft_life_expectancy = state.config.lifeExpectancy
	end
	sync_timer(state, false)
end

function M.on_ipc(state: ClockState, action: string, _args: { any }): any
	if action == "refresh" then
		refresh_now(state, nil)
		return {
			ok = true,
			text = format_datetime(state.config.format, state.now_parts),
		}
	elseif action == "resync" then
		refresh_now(state, nil)
		sync_timer(state, true)
		return {
			ok = true,
			step_ms = state.timer_step_ms,
		}
	elseif action == "cycleFormat" then
		local fmt = cycle_format(state)
		return {
			ok = true,
			format = fmt,
			step_ms = state.timer_step_ms,
		}
	elseif action == "toggleWeekStart" then
		local day = toggle_week_start(state)
		return {
			ok = true,
			weekStartDay = day,
		}
	elseif action == "open" or action == "show" then
		pcall(shell.ui.open_panel, "omarchy.clock")
		return { ok = true, panel = "open" }
	elseif action == "close" or action == "hide" then
		pcall(shell.ui.close_panel, "omarchy.clock")
		return { ok = true, panel = "closed" }
	elseif action == "toggle" then
		pcall(shell.ui.toggle_panel, "omarchy.clock")
		return { ok = true, panel = "toggled" }
	end
	return { error = "unknown action: " .. tostring(action) }
end

function M.destroy(state: ClockState)
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
end

return M
