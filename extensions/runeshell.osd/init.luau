--!strict
-- runeshell.osd/init.luau
-- Lightweight, non-focus-stealing bottom-center floating OSD pill overlay.
-- Returns `nil` from `render_overlay` when inactive for zero idle HUD overhead.

local TOPIC_SHOW = "osd.show"
local TOPIC_CLOSE = "osd.close"
local TOPIC_HIDE = "osd.hide"

export type OsdConfig = {
	timeout_ms: number,
	bottom_margin: number,
}

export type OsdState = {
	config: OsdConfig,
	visible: boolean,
	icon_key: string,
	glyph: string,
	label: string,
	has_progress: boolean,
	percent: number,
	progress_text: string,
	muted: boolean,
	timeout_ms: number,
	timer_id: string?,
}

local M = {}

--------------------------------------------------------------------------------
-- Minimal Pure-Luau JSON Decoder (for string payloads from `omarchy-osd` IPC)
--------------------------------------------------------------------------------

local function skip_ws(s: string, i: number): number
	local n = #s
	while i <= n do
		local b = string.byte(s, i)
		if b == 32 or b == 9 or b == 10 or b == 13 then
			i += 1
		else
			break
		end
	end
	return i
end

local function encode_utf8(cp: number): string
	if cp < 0x80 then
		return string.char(cp)
	elseif cp < 0x800 then
		return string.char(0xC0 + math.floor(cp / 64), 0x80 + (cp % 64))
	elseif cp < 0x10000 then
		return string.char(
			0xE0 + math.floor(cp / 4096),
			0x80 + (math.floor(cp / 64) % 64),
			0x80 + (cp % 64)
		)
	end
	return string.char(
		0xF0 + math.floor(cp / 262144),
		0x80 + (math.floor(cp / 4096) % 64),
		0x80 + (math.floor(cp / 64) % 64),
		0x80 + (cp % 64)
	)
end

local parse_json_value: (s: string, i: number) -> (any, number)

local function parse_json_string(s: string, i: number): (string, number)
	i += 1
	local parts: { string } = {}
	local n = #s
	while i <= n do
		local next_special = string.find(s, '[\\"]', i)
		if next_special == nil then
			error("unterminated string")
		end
		if next_special > i then
			table.insert(parts, string.sub(s, i, next_special - 1))
		end
		if string.sub(s, next_special, next_special) == '"' then
			return table.concat(parts), next_special + 1
		end
		local esc = string.sub(s, next_special + 1, next_special + 1)
		if esc == '"' or esc == "\\" or esc == "/" then
			table.insert(parts, esc)
			i = next_special + 2
		elseif esc == "b" then
			table.insert(parts, "\b")
			i = next_special + 2
		elseif esc == "f" then
			table.insert(parts, "\f")
			i = next_special + 2
		elseif esc == "n" then
			table.insert(parts, "\n")
			i = next_special + 2
		elseif esc == "r" then
			table.insert(parts, "\r")
			i = next_special + 2
		elseif esc == "t" then
			table.insert(parts, "\t")
			i = next_special + 2
		elseif esc == "u" then
			local hex = string.sub(s, next_special + 2, next_special + 5)
			if #hex ~= 4 or string.match(hex, "^%x%x%x%x$") == nil then
				error("invalid unicode escape")
			end
			local cp = tonumber(hex, 16)
			if cp == nil then
				error("invalid unicode escape")
			end
			if cp >= 0xD800 and cp <= 0xDBFF then
				if string.sub(s, next_special + 6, next_special + 7) == "\\u" then
					local low_hex = string.sub(s, next_special + 8, next_special + 11)
					if #low_hex ~= 4 or string.match(low_hex, "^%x%x%x%x$") == nil then
						error("invalid unicode escape")
					end
					local low = tonumber(low_hex, 16)
					if low ~= nil and low >= 0xDC00 and low <= 0xDFFF then
						table.insert(parts, encode_utf8(0x10000 + (cp - 0xD800) * 1024 + (low - 0xDC00)))
						i = next_special + 12
					else
						table.insert(parts, "\xEF\xBF\xBD")
						i = next_special + 6
					end
				else
					table.insert(parts, "\xEF\xBF\xBD")
					i = next_special + 6
				end
			elseif cp >= 0xDC00 and cp <= 0xDFFF then
				table.insert(parts, "\xEF\xBF\xBD")
				i = next_special + 6
			else
				table.insert(parts, encode_utf8(cp))
				i = next_special + 6
			end
		else
			error("invalid escape")
		end
	end
	error("unterminated string")
end

local function parse_json_array(s: string, i: number): ({ any }, number)
	i = skip_ws(s, i + 1)
	local out: { any } = {}
	if string.sub(s, i, i) == "]" then
		return out, i + 1
	end
	while true do
		local val
		val, i = parse_json_value(s, i)
		table.insert(out, val)
		i = skip_ws(s, i)
		local ch = string.sub(s, i, i)
		if ch == "]" then
			return out, i + 1
		elseif ch == "," then
			i = skip_ws(s, i + 1)
		else
			error("expected ',' or ']'")
		end
	end
end

local function parse_json_object(s: string, i: number): ({ [string]: any }, number)
	i = skip_ws(s, i + 1)
	local out: { [string]: any } = {}
	if string.sub(s, i, i) == "}" then
		return out, i + 1
	end
	while true do
		if string.sub(s, i, i) ~= '"' then
			error("expected key")
		end
		local key
		key, i = parse_json_string(s, i)
		i = skip_ws(s, i)
		if string.sub(s, i, i) ~= ":" then
			error("expected ':'")
		end
		i = skip_ws(s, i + 1)
		local val
		val, i = parse_json_value(s, i)
		out[key] = val
		i = skip_ws(s, i)
		local ch = string.sub(s, i, i)
		if ch == "}" then
			return out, i + 1
		elseif ch == "," then
			i = skip_ws(s, i + 1)
		else
			error("expected ',' or '}'")
		end
	end
end

parse_json_value = function(s: string, i: number): (any, number)
	i = skip_ws(s, i)
	local ch = string.sub(s, i, i)
	if ch == '"' then
		return parse_json_string(s, i)
	elseif ch == "[" then
		return parse_json_array(s, i)
	elseif ch == "{" then
		return parse_json_object(s, i)
	elseif string.sub(s, i, i + 3) == "true" then
		return true, i + 4
	elseif string.sub(s, i, i + 4) == "false" then
		return false, i + 5
	elseif string.sub(s, i, i + 3) == "null" then
		return nil, i + 4
	else
		local num_str = string.match(s, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", i)
		if num_str == nil or num_str == "" then
			error("unexpected token")
		end
		local num = tonumber(num_str)
		if num == nil then
			error("invalid number")
		end
		return num, i + #num_str
	end
end

local function json_decode(raw: string): any
	local ok, val = pcall(function()
		local parsed = parse_json_value(raw, 1)
		return parsed
	end)
	if not ok then
		return nil
	end
	return val
end

--------------------------------------------------------------------------------
-- Icon Mapping & State Helpers
--------------------------------------------------------------------------------

local ICON_MAP: { [string]: string } = {
	["volume-muted"] = "",
	["volume-mute"] = "",
	["muted"] = "",
	["mute"] = "",
	["volume-low"] = "",
	["volume-medium"] = "",
	["volume-high"] = "",
	["volume"] = "",
	["mic"] = "󰍬",
	["microphone"] = "󰍬",
	["mic-muted"] = "󰍭",
	["mic-off"] = "󰍭",
	["microphone-muted"] = "󰍭",
	["microphone-off"] = "󰍭",
	["brightness"] = "󰃠",
	["display"] = "󰍹",
	["keyboard-brightness"] = "󰌌",
	["kbd-brightness"] = "󰌌",
	["keyboard"] = "󰌌",
	["touchpad"] = "󰟸",
	["touch"] = "󰝁",
	["touchscreen"] = "󰝁",
	["audio-output"] = "󰓃",
	["sink"] = "󰓃",
	["headphones"] = "󰋋",
	["speaker"] = "󰓃",
	["download"] = "󰇚",
	["media"] = "󰝚",
	["player"] = "󰝚",
	["media-source"] = "󰝚",
	["player-source"] = "󰝚",
	["media-play"] = "󰐊",
	["player-play"] = "󰐊",
	["media-pause"] = "󰏤",
	["player-pause"] = "󰏤",
	["media-next"] = "󰒭",
	["player-next"] = "󰒭",
	["media-previous"] = "󰒮",
	["player-previous"] = "󰒮",
	["reboot"] = "󰜉",
	["restart"] = "󰜉",
	["shutdown"] = "󰐥",
	["power"] = "󰐥",
	["poweroff"] = "󰐥",
	["logout"] = "󰍃",
	["sign-out"] = "󰍃",
	["leave"] = "󰍃",
}

local function is_muted_icon_key(key: string): boolean
	return key == "volume-muted"
		or key == "volume-mute"
		or key == "muted"
		or key == "mute"
		or key == "mic-muted"
		or key == "mic-off"
		or key == "microphone-muted"
		or key == "microphone-off"
end

local function resolve_glyph(icon_name: string, explicit_glyph: string, has_progress: boolean, percent: number, muted: boolean): string
	if explicit_glyph ~= "" then
		return explicit_glyph
	end
	local lower = string.lower(icon_name)
	if lower == "volume" then
		if muted or (has_progress and percent <= 0) then
			return ""
		elseif has_progress and percent <= 33 then
			return ""
		elseif has_progress and percent <= 66 then
			return ""
		end
		return ""
	end
	if lower == "mic" or lower == "microphone" then
		return if muted then "󰍭" else "󰍬"
	end
	local mapped = ICON_MAP[lower]
	if mapped ~= nil then
		return mapped
	end
	if icon_name ~= "" then
		return icon_name
	end
	if muted or (has_progress and percent <= 0) then
		return ""
	elseif has_progress and percent <= 33 then
		return ""
	elseif has_progress and percent <= 66 then
		return ""
	end
	return ""
end

local function parse_number(v: any): number?
	if type(v) == "number" then
		if v ~= v or v == math.huge or v == -math.huge then
			return nil
		end
		return v
	elseif type(v) == "string" and v ~= "" then
		local n = tonumber(v)
		if n ~= nil and n == n and n ~= math.huge and n ~= -math.huge then
			return n
		end
	end
	return nil
end

local function normalize_config(raw: any, base: OsdConfig?): OsdConfig
	local cfg = if type(raw) == "table" then raw else {}
	local b: OsdConfig = base or {
		timeout_ms = 1500,
		bottom_margin = 67,
	}
	local timeout_ms = parse_number(cfg.timeout_ms)
	local bottom_margin = parse_number(cfg.bottom_margin)
	return {
		timeout_ms = if timeout_ms ~= nil then math.clamp(math.floor(timeout_ms + 0.5), 0, 30000) else b.timeout_ms,
		bottom_margin = if bottom_margin ~= nil
			then math.clamp(math.floor(bottom_margin + 0.5), 0, 400)
			else b.bottom_margin,
	}
end

local function cancel_dismiss_timer(state: OsdState)
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
end

local function hide_osd(state: OsdState)
	cancel_dismiss_timer(state)
	local was_visible = state.visible
	state.visible = false
	if was_visible then
		pcall(shell.ui.set_overlay, false)
	end
end

local function show_osd(state: OsdState, raw_payload: any)
	local payload: { [string]: any } = {}
	if type(raw_payload) == "table" then
		payload = raw_payload
	elseif type(raw_payload) == "string" and raw_payload ~= "" then
		local decoded = json_decode(raw_payload)
		if type(decoded) == "table" then
			payload = decoded
		else
			payload = { label = raw_payload }
		end
	end

	local icon_name = if type(payload.icon) == "string" then payload.icon else ""
	local explicit_glyph = if type(payload.glyph) == "string" then payload.glyph else ""
	local label_raw = payload.title or payload.label or payload.message
	local label = if type(label_raw) == "string" then label_raw else ""
	local progress_text_raw = payload.progressText or payload.progress_text
	local progress_text = if type(progress_text_raw) == "string" then progress_text_raw else ""

	local pct_num = parse_number(payload.percent)
	local has_progress = false
	local percent = 0

	if pct_num ~= nil then
		has_progress = true
		percent = math.clamp(math.floor(pct_num + 0.5), 0, 100)
	else
		local val_num = parse_number(payload.value)
		if val_num ~= nil then
			local max_num = parse_number(payload.max) or 100
			if max_num <= 0 then
				max_num = 100
			end
			has_progress = true
			percent = math.clamp(math.floor((val_num * 100 / max_num) + 0.5), 0, 100)
		end
	end

	local icon_key = string.lower(icon_name)
	local muted = if type(payload.muted) == "boolean" then payload.muted else is_muted_icon_key(icon_key)
	local glyph = resolve_glyph(icon_name, explicit_glyph, has_progress, percent, muted)

	local timeout_raw = parse_number(payload.timeout_ms)
	if timeout_raw == nil then
		timeout_raw = parse_number(payload.duration)
	end
	local timeout_ms = if timeout_raw ~= nil
		then math.max(0, math.floor(timeout_raw + 0.5))
		else state.config.timeout_ms

	-- Always cancel any prior timer before scheduling a fresh one so rapid
	-- volume/brightness updates extend visibility smoothly without flicker.
	cancel_dismiss_timer(state)

	local was_visible = state.visible
	state.icon_key = icon_key
	state.glyph = glyph
	state.label = label
	state.has_progress = has_progress
	state.percent = percent
	state.progress_text = progress_text
	state.muted = muted
	state.timeout_ms = timeout_ms
	state.visible = true

	if not was_visible then
		pcall(shell.ui.set_input_mode, "none")
		pcall(shell.ui.set_overlay, true)
	end

	if timeout_ms > 0 then
		local ok, tid = pcall(shell.timer.after_ms, timeout_ms, TOPIC_HIDE)
		if ok and type(tid) == "string" and tid ~= "" then
			state.timer_id = tid
		end
	end
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(ctx: any): OsdState
	shell.on(TOPIC_SHOW)
	shell.on(TOPIC_CLOSE)
	shell.on(TOPIC_HIDE)
	pcall(shell.ipc.register, "osd")
	pcall(shell.ui.set_input_mode, "none")

	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil, nil)
	return {
		config = cfg,
		visible = false,
		icon_key = "",
		glyph = "",
		label = "",
		has_progress = false,
		percent = 0,
		progress_text = "",
		muted = false,
		timeout_ms = cfg.timeout_ms,
		timer_id = nil,
	}
end

function M.on_config_changed(state: OsdState, new_config: any)
	state.config = normalize_config(new_config, state.config)
end

function M.on_event(state: OsdState, topic: string, payload: any): boolean?
	if topic == TOPIC_SHOW then
		show_osd(state, payload)
	elseif topic == TOPIC_CLOSE then
		hide_osd(state)
	elseif topic == TOPIC_HIDE then
		if type(payload) == "table" and type(payload.timer_id) == "string" then
			if payload.timer_id ~= state.timer_id then
				return false
			end
			state.timer_id = nil
		end
		hide_osd(state)
	end
	return nil
end

function M.on_ipc(state: OsdState, action: string, args: any): any
	if action == "ping" then
		return "ok"
	elseif action == "show" then
		local first = if type(args) == "table" then args[1] else nil
		show_osd(state, first)
		return "ok"
	elseif action == "close" or action == "hide" then
		hide_osd(state)
		return "ok"
	elseif action == "state" then
		return {
			visible = state.visible,
			state = if state.visible then "open" else "closed",
			icon = state.icon_key,
			glyph = state.glyph,
			label = state.label,
			has_progress = state.has_progress,
			percent = state.percent,
			progress_text = state.progress_text,
			muted = state.muted,
			timeout_ms = state.timeout_ms,
		}
	end
	return "error: unknown action '" .. action .. "'"
end

function M.destroy(state: OsdState)
	cancel_dismiss_timer(state)
end

function M.render_overlay(state: OsdState, overlay_ctx: any): any
	if not state.visible then
		return nil
	end

	local screen_w: number = if type(overlay_ctx) == "table" and type(overlay_ctx.width) == "number" and overlay_ctx.width > 0
		then overlay_ctx.width
		else 1920
	local screen_h: number = if type(overlay_ctx) == "table" and type(overlay_ctx.height) == "number" and overlay_ctx.height > 0
		then overlay_ctx.height
		else 1080
	local reduce_motion: boolean = type(overlay_ctx) == "table" and overlay_ctx.reduce_motion == true

	local accent_or_muted = if state.muted then "muted" else "accent"
	local pill_children: { any } = {
		ui.text(state.glyph, {
			key = "osd-icon",
			color = if state.muted then "muted" else "popup.fg",
			font_size = 20,
		}),
	}

	if state.label ~= "" then
		table.insert(
			pill_children,
			ui.text(state.label, {
				key = "osd-label",
				color = if state.muted then "muted" else "popup.fg",
				font_size = 14,
				font_weight = "semibold",
				max_width = 240,
				ellipsize = true,
			})
		)
	end

	if state.has_progress then
		table.insert(
			pill_children,
			ui.progress({
				key = "osd-progress",
				fraction = math.clamp(state.percent / 100, 0, 1),
				width = 148,
				height = 6,
				color = accent_or_muted,
				track_color = "border",
				radius = 3,
			})
		)
		local readout = if state.progress_text ~= "" then state.progress_text else string.format("%d%%", state.percent)
		table.insert(
			pill_children,
			ui.text(readout, {
				key = "osd-percent",
				color = if state.muted then "muted" else "popup.fg",
				font_size = 13,
				font_weight = "semibold",
				min_width = 40,
				align = "right",
			})
		)
	end

	local pill_props: { [string]: any } = {
		key = "osd-pill",
		bg = "popup.bg",
		border_color = if state.muted then "popup.border" else "accent",
		border_width = 2,
		radius = 16,
		padding = { v = 12, h = 18 },
		gap = 12,
		align = "center",
		surface_effects = "panel",
		motion = if reduce_motion then "none" else "snap",
	}

	if not reduce_motion then
		pill_props.transition = {
			opacity = 0.0,
			offset_y = 12,
			enter_spring = "snap",
			exit_spring = "snap",
		}
	end

	return ui.col({
		key = "osd-overlay-root",
		width = screen_w,
		height = screen_h,
		align = "center",
		justify = "end",
		padding = {
			bottom = state.config.bottom_margin,
			left = 16,
			right = 16,
		},
	}, {
		ui.spacer(),
		ui.row(pill_props, pill_children),
	})
end

return M
