--!strict
-- runeshell.reminders/init.luau
-- Two-step desktop reminder modal matching Omarchy ReminderFlow and /usr/bin/omarchy-reminder:
-- Step 1: Quick duration presets (5m, 10m, 15m, 30m, 1h, 2h) or custom duration text
--         normalized to positive integer minutes.
-- Step 2: Optional reminder message text entry, then explicit-argv spawn of
--         `omarchy-reminder <minutes> [message]`.

local MODAL_ID = "runeshell.reminders"
local PRESETS: { string } = { "5m", "10m", "15m", "30m", "1h", "2h" }

export type ReminderConfig = {
	command: string,
	state_file: string,
}

export type ReminderState = {
	config: ReminderConfig,
	opened: boolean,
	step: string, -- "when" | "message"
	preset_index: number,
	when_input: string,
	when: string,
	minutes: number,
	message_input: string,
	error_text: string,
	active_command: string,
	active_state_file: string,
}

local M = {}

--------------------------------------------------------------------------------
-- Helpers
--------------------------------------------------------------------------------

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function pop_utf8_char(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local i = len
	while i > 1 do
		local b = string.byte(s, i)
		if b ~= nil and b >= 0x80 and b <= 0xBF then
			i -= 1
		else
			break
		end
	end
	return string.sub(s, 1, i - 1)
end

local function is_printable_text(text: string): boolean
	if #text == 0 then
		return false
	end
	local b = string.byte(text, 1)
	if b == nil or b < 0x20 or b == 0x7F then
		return false
	end
	return true
end

local function json_escape_string(s: string): string
	local escaped = string.gsub(s, '[\\"\b\f\n\r\t%z\1-\31]', function(c: string): string
		if c == "\\" then
			return "\\\\"
		elseif c == '"' then
			return '\\"'
		elseif c == "\b" then
			return "\\b"
		elseif c == "\f" then
			return "\\f"
		elseif c == "\n" then
			return "\\n"
		elseif c == "\r" then
			return "\\r"
		elseif c == "\t" then
			return "\\t"
		end
		return string.format("\\u%04x", string.byte(c) or 0)
	end)
	return '"' .. escaped .. '"'
end

local function normalize_config(raw: any, base: ReminderConfig?): ReminderConfig
	local cfg = if type(raw) == "table" then raw else {}
	local b: ReminderConfig = base or {
		command = "omarchy-reminder",
		state_file = "",
	}
	local command = if type(cfg.command) == "string" and trim(cfg.command) ~= ""
		then trim(cfg.command)
		else b.command
	local state_file = if type(cfg.state_file) == "string" then trim(cfg.state_file) else b.state_file
	return {
		command = command,
		state_file = state_file,
	}
end

local function parse_duration_minutes(raw: string): number?
	local s = string.lower(trim(raw))
	if s == "" then
		return nil
	end

	-- Allow optional leading "in " (e.g. "in 20 minutes", "in 1h30m")
	local without_in = string.match(s, "^in%s+(.+)$")
	if without_in ~= nil then
		s = trim(without_in)
	end

	-- Plain positive integer minutes: "15"
	local plain = string.match(s, "^(%d+)$")
	if plain ~= nil then
		local n = tonumber(plain)
		if n ~= nil and n > 0 and n == math.floor(n) then
			return n
		end
		return nil
	end

	-- Combined hours + minutes: "1h30m", "1h 30m", "2h15min", "1 hour 30 minutes"
	local h_str: string?, m_str: string? = string.match(s, "^(%d+)%s*h%s*(%d+)%s*m$")
	if h_str == nil then
		h_str, m_str = string.match(s, "^(%d+)%s*h%s*(%d+)%s*mins?$")
	end
	if h_str == nil then
		h_str, m_str = string.match(s, "^(%d+)%s*hrs?%s*(%d+)%s*mins?$")
	end
	if h_str == nil then
		h_str, m_str = string.match(s, "^(%d+)%s*hours?%s+(%d+)%s*minutes?$")
	end
	if h_str == nil then
		h_str, m_str = string.match(s, "^(%d+)%s*hours?%s+(%d+)%s*m$")
	end
	if h_str ~= nil and m_str ~= nil then
		local h = tonumber(h_str)
		local m = tonumber(m_str)
		if h ~= nil and m ~= nil then
			local total = h * 60 + m
			if total > 0 and total == math.floor(total) then
				return total
			end
		end
		return nil
	end

	-- Hours only: "1h", "2h", "2 hr", "2 hours"
	local hours_only = string.match(s, "^(%d+)%s*h$")
		or string.match(s, "^(%d+)%s*hrs?$")
		or string.match(s, "^(%d+)%s*hours?$")
	if hours_only ~= nil then
		local h = tonumber(hours_only)
		if h ~= nil and h > 0 and h == math.floor(h) then
			return h * 60
		end
		return nil
	end

	-- Minutes only: "5m", "45m", "20 min", "20 minutes"
	local mins_only = string.match(s, "^(%d+)%s*m$")
		or string.match(s, "^(%d+)%s*mins?$")
		or string.match(s, "^(%d+)%s*minutes?$")
	if mins_only ~= nil then
		local m = tonumber(mins_only)
		if m ~= nil and m > 0 and m == math.floor(m) then
			return m
		end
		return nil
	end

	return nil
end

local function find_preset_index(value: string): number?
	local lower = string.lower(trim(value))
	for i, preset in ipairs(PRESETS) do
		if preset == lower then
			return i
		end
	end
	return nil
end

local function resolve_when(state: ReminderState): string
	local custom = trim(state.when_input)
	if custom ~= "" then
		return custom
	end
	local idx = math.clamp(state.preset_index, 1, #PRESETS)
	return PRESETS[idx]
end

local function advance_to_message(state: ReminderState)
	local when_val = resolve_when(state)
	local mins = parse_duration_minutes(when_val)
	if mins == nil then
		state.error_text = "Enter positive minutes (e.g. 15, 45m, 1h, 1h30m)"
		return
	end
	state.when = when_val
	state.minutes = mins
	state.error_text = ""
	state.step = "message"
end

local function submit_reminder(state: ReminderState)
	local mins = state.minutes
	local when_val = trim(state.when)
	if mins <= 0 then
		if when_val == "" then
			when_val = resolve_when(state)
		end
		local parsed = parse_duration_minutes(when_val)
		if parsed == nil then
			state.step = "when"
			state.error_text = "Enter positive minutes (e.g. 15, 45m, 1h, 1h30m)"
			return
		end
		mins = parsed
		state.when = when_val
		state.minutes = mins
	end

	local minutes_str = tostring(mins)
	local msg = trim(state.message_input)
	local argv: { string } = { minutes_str }
	if msg ~= "" then
		table.insert(argv, msg)
	end

	pcall(shell.process.spawn_detached, state.active_command, argv)

	if state.active_state_file ~= "" then
		local payload = '{"minutes":'
			.. minutes_str
			.. ',"when":'
			.. json_escape_string(when_val)
			.. ',"message":'
			.. json_escape_string(msg)
			.. "}\n"
		pcall(shell.fs.write_atomic, state.active_state_file, payload)
	end

	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, "apply")
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(ctx: any): ReminderState
	pcall(shell.ipc.register, "reminders")
	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil, nil)
	return {
		config = cfg,
		opened = false,
		step = "when",
		preset_index = 1,
		when_input = "",
		when = "",
		minutes = 0,
		message_input = "",
		error_text = "",
		active_command = cfg.command,
		active_state_file = cfg.state_file,
	}
end

function M.on_config_changed(state: ReminderState, new_config: any)
	state.config = normalize_config(new_config, state.config)
	state.active_command = state.config.command
	state.active_state_file = state.config.state_file
end

function M.on_open(state: ReminderState, args: any, _modal_ctx: any): any
	local tbl = if type(args) == "table" then args else {}
	state.opened = true
	state.step = "when"
	state.preset_index = 1
	state.when_input = ""
	state.when = ""
	state.minutes = 0
	state.message_input = ""
	state.error_text = ""
	state.active_command = if type(tbl.command) == "string" and trim(tbl.command) ~= ""
		then trim(tbl.command)
		else state.config.command
	state.active_state_file = if type(tbl.state_file) == "string"
		then trim(tbl.state_file)
		else state.config.state_file

	if type(tbl.when) == "string" and trim(tbl.when) ~= "" then
		local pre_when = trim(tbl.when)
		state.when_input = pre_when
		local matched_idx = find_preset_index(pre_when)
		if matched_idx ~= nil then
			state.preset_index = matched_idx
		end
		local parsed_mins = parse_duration_minutes(pre_when)
		if parsed_mins ~= nil then
			state.when = pre_when
			state.minutes = parsed_mins
		end
	elseif type(tbl.minutes) == "number" and tbl.minutes > 0 and tbl.minutes == math.floor(tbl.minutes) then
		local mins_str = tostring(tbl.minutes)
		state.when_input = mins_str
		state.when = mins_str
		state.minutes = tbl.minutes
	end

	if type(tbl.message) == "string" then
		state.message_input = tbl.message
	end

	if tbl.step == "message" and state.minutes > 0 then
		state.step = "message"
	end

	return { cancel = false }
end

function M.on_close(state: ReminderState, _reason: string)
	state.opened = false
end

function M.on_key(state: ReminderState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end
	local key = if type(ev.key) == "string" then ev.key else ""
	local text = if type(ev.text) == "string" then ev.text else nil
	local shift = ev.shift == true
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	if state.step == "when" then
		if key == "Escape" or key == "Esc" then
			state.opened = false
			pcall(shell.ui.close_modal, MODAL_ID, "escape")
			return true
		elseif key == "Left" or key == "ArrowLeft" then
			if state.when_input == "" then
				state.preset_index = if state.preset_index > 1 then state.preset_index - 1 else #PRESETS
				state.error_text = ""
			end
			return true
		elseif key == "Right" or key == "ArrowRight" then
			if state.when_input == "" then
				state.preset_index = if state.preset_index < #PRESETS then state.preset_index + 1 else 1
				state.error_text = ""
			end
			return true
		elseif key == "Tab" then
			state.when_input = ""
			if shift then
				state.preset_index = if state.preset_index > 1 then state.preset_index - 1 else #PRESETS
			else
				state.preset_index = if state.preset_index < #PRESETS then state.preset_index + 1 else 1
			end
			state.error_text = ""
			return true
		elseif key == "Backspace" then
			if state.when_input ~= "" then
				state.when_input = pop_utf8_char(state.when_input)
				state.error_text = ""
			end
			return true
		elseif ctrl and (key == "u" or key == "U") then
			state.when_input = ""
			state.error_text = ""
			return true
		elseif key == "Enter" or key == "Return" then
			advance_to_message(state)
			return true
		end

		if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
			state.when_input = state.when_input .. text
			state.error_text = ""
			return true
		end
		return false
	end

	-- Step 2: message
	if key == "Escape" or key == "Esc" then
		state.step = "when"
		state.error_text = ""
		return true
	elseif (key == "Left" or key == "ArrowLeft") and state.message_input == "" then
		state.step = "when"
		state.error_text = ""
		return true
	elseif key == "Backspace" then
		if state.message_input ~= "" then
			state.message_input = pop_utf8_char(state.message_input)
		end
		return true
	elseif ctrl and (key == "u" or key == "U") then
		state.message_input = ""
		return true
	elseif key == "Enter" or key == "Return" then
		submit_reminder(state)
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		state.message_input = state.message_input .. text
		return true
	end

	return false
end

function M.on_action(state: ReminderState, action_id: string, payload: any)
	if action_id == "pick_preset" then
		if type(payload) == "table" then
			if type(payload.index) == "number" then
				state.preset_index = math.clamp(math.floor(payload.index), 1, #PRESETS)
			end
			if type(payload.preset) == "string" and payload.preset ~= "" then
				local mins = parse_duration_minutes(payload.preset)
				if mins ~= nil then
					state.when_input = ""
					state.when = payload.preset
					state.minutes = mins
					state.error_text = ""
					state.step = "message"
				end
			end
		end
	elseif action_id == "next_step" then
		advance_to_message(state)
	elseif action_id == "prev_step" then
		state.step = "when"
		state.error_text = ""
	elseif action_id == "submit" then
		submit_reminder(state)
	elseif action_id == "cancel" then
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
	elseif action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID)
	end
end

function M.render_bar(state: ReminderState, _monitor_ctx: any): any
	return ui.row({
		key = "reminders-bar-widget",
		align = "center",
		padding = { h = 6 },
		tooltip = "Reminders",
		on_press = ui.action("toggle_modal"),
	}, {
		ui.icon({
			key = "reminders-bar-icon",
			glyph = "󰃰",
			size = 14,
			color = if state.opened then "accent" else "bar.fg",
		}),
	})
end

function M.on_ipc(state: ReminderState, action: string, args: any): any
	if action == "ping" then
		return "ok"
	elseif action == "state" then
		return {
			opened = state.opened,
			step = state.step,
			preset = PRESETS[state.preset_index],
			preset_index = state.preset_index,
			when_input = state.when_input,
			when = state.when,
			minutes = state.minutes,
			error_text = state.error_text,
			message_input = state.message_input,
		}
	elseif action == "open" then
		local open_args = if type(args) == "table" and type(args[1]) == "table" then args[1] else nil
		pcall(shell.ui.open_modal, MODAL_ID, open_args)
		return "ok"
	end
	return "error: unknown action '" .. action .. "'"
end

function M.render_modal(state: ReminderState, modal_ctx: any): any
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local radius = math.min(math.max(0, corner_radius), 10)
	local step_label = if state.step == "when" then "Step 1 of 2" else "Step 2 of 2"

	local header = ui.row({
		key = "reminder-header",
		align = "center",
		justify = "space-between",
		gap = 8,
	}, {
		ui.row({
			key = "reminder-title-group",
			align = "center",
			gap = 8,
		}, {
			ui.text("󰢌", {
				key = "reminder-icon",
				color = "accent",
				font_size = 18,
			}),
			ui.text("Set Reminder", {
				key = "reminder-title",
				color = "text.strong",
				font_size = 15,
				font_weight = "semibold",
			}),
		}),
		ui.text(step_label, {
			key = "reminder-step-indicator",
			color = "text.muted",
			font_size = 11,
		}),
	})

	local body_nodes: { any } = { header }

	if state.step == "when" then
		local preset_buttons: { any } = {}
		local using_custom = trim(state.when_input) ~= ""
		for i, preset in ipairs(PRESETS) do
			local is_active = (not using_custom) and (i == state.preset_index)
			table.insert(
				preset_buttons,
				ui.button({
					key = "reminder-preset:" .. preset,
					label = preset,
					variant = if is_active then "primary" else "pill",
					active = is_active,
					flex = 1,
					padding = { v = 6, h = 8 },
					on_press = ui.action("pick_preset", { preset = preset, index = i }),
				})
			)
		end

		table.insert(
			body_nodes,
			ui.text("When should we remind you?", {
				key = "reminder-when-prompt",
				color = "text.muted",
				font_size = 12,
			})
		)
		table.insert(
			body_nodes,
			ui.row({
				key = "reminder-presets-row",
				gap = 6,
				align = "center",
			}, preset_buttons)
		)
		table.insert(
			body_nodes,
			ui.box({
				key = "reminder-when-input-box",
				bg = "surface.raised",
				border_color = if using_custom then "accent" else "border",
				border_width = 1,
				radius = radius,
				padding = { v = 10, h = 12 },
			}, {
				ui.text(
					if state.when_input ~= "" then state.when_input else "Custom minutes (e.g. 15, 45m, 1h30m)",
					{
						key = "reminder-when-input-text",
						color = if state.when_input ~= "" then "text.strong" else "text.muted",
						font_size = 13,
						ellipsize = true,
					}
				),
			})
		)

		if state.error_text ~= "" then
			table.insert(
				body_nodes,
				ui.text(state.error_text, {
					key = "reminder-error",
					color = "urgent",
					font_size = 12,
				})
			)
		end

		table.insert(
			body_nodes,
			ui.row({
				key = "reminder-step1-actions",
				align = "center",
				justify = "space-between",
				padding = { top = 4 },
			}, {
				ui.text("←/→ preset · Type custom · Enter next", {
					key = "reminder-step1-hint",
					color = "text.muted",
					font_size = 11,
				}),
				ui.row({
					key = "reminder-step1-buttons",
					gap = 8,
				}, {
					ui.button({
						key = "reminder-cancel-btn",
						label = "Cancel",
						variant = "ghost",
						on_press = "cancel",
					}),
					ui.button({
						key = "reminder-next-btn",
						label = "Next",
						variant = "primary",
						on_press = "next_step",
					}),
				}),
			})
		)
	else
		table.insert(
			body_nodes,
			ui.row({
				key = "reminder-when-summary",
				align = "center",
				gap = 8,
			}, {
				ui.text("Scheduled for:", {
					key = "reminder-when-summary-label",
					color = "text.muted",
					font_size = 12,
				}),
				ui.box({
					key = "reminder-when-badge",
					bg = "surface.raised",
					border_color = "accent",
					border_width = 1,
					radius = 6,
					padding = { v = 3, h = 8 },
				}, {
					ui.text(state.when, {
						key = "reminder-when-badge-text",
						color = "accent",
						font_size = 12,
						font_weight = "semibold",
					}),
				}),
			})
		)
		table.insert(
			body_nodes,
			ui.box({
				key = "reminder-message-input-box",
				bg = "surface.raised",
				border_color = "accent",
				border_width = 1,
				radius = radius,
				padding = { v = 10, h = 12 },
			}, {
				ui.text(
					if state.message_input ~= "" then state.message_input else "Reminder message (optional)...",
					{
						key = "reminder-message-input-text",
						color = if state.message_input ~= "" then "text.strong" else "text.muted",
						font_size = 13,
						ellipsize = true,
					}
				),
			})
		)
		table.insert(
			body_nodes,
			ui.row({
				key = "reminder-step2-actions",
				align = "center",
				justify = "space-between",
				padding = { top = 4 },
			}, {
				ui.text("Esc back · Enter save", {
					key = "reminder-step2-hint",
					color = "text.muted",
					font_size = 11,
				}),
				ui.row({
					key = "reminder-step2-buttons",
					gap = 8,
				}, {
					ui.button({
						key = "reminder-back-btn",
						label = "Back",
						variant = "ghost",
						on_press = "prev_step",
					}),
					ui.button({
						key = "reminder-submit-btn",
						label = "Set Reminder",
						variant = "primary",
						on_press = "submit",
					}),
				}),
			})
		)
	end

	return ui.col({
		key = "runeshell-reminders-modal",
		width = 412,
		padding = 16,
		gap = 12,
	}, body_nodes)
end

return M
