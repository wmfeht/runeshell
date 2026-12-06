--!strict
-- Keyboard Layout & Fcitx5 Input Method bar extension (`omarchy.keyboard-layout`, `WI-15`).

type HyprlandKeyboard = {
	address: string?,
	name: string,
	rules: string?,
	model: string?,
	layout: string?,
	variant: string?,
	options: string?,
	active_keymap: string?,
	main: boolean?,
}

type Fcitx5InputMethod = {
	name: string,
	layout: string?,
	short_label: string?,
	is_keyboard: boolean?,
}

type Fcitx5Group = {
	name: string?,
	default_layout: string?,
	default_im: string?,
	items: { Fcitx5InputMethod }?,
}

type Fcitx5Snapshot = {
	available: boolean?,
	active_im: string?,
	short_label: string?,
	is_ime_active: boolean?,
	groups: { Fcitx5Group }?,
	input_methods: { Fcitx5InputMethod }?,
}

type KeyboardState = {
	keyboards: { HyprlandKeyboard },
	active_keymap_override: string?,
	fcitx5: Fcitx5Snapshot?,
	xkbcli_loaded: boolean,
	xkb_map: { [string]: string },
}

local BUILTIN_XKB_CODES: { { prefix: string, code: string } } = {
	{ prefix = "english", code = "EN" },
	{ prefix = "german", code = "DE" },
	{ prefix = "french", code = "FR" },
	{ prefix = "spanish", code = "ES" },
	{ prefix = "italian", code = "IT" },
	{ prefix = "portuguese", code = "PT" },
	{ prefix = "russian", code = "RU" },
	{ prefix = "ukrainian", code = "UA" },
	{ prefix = "polish", code = "PL" },
	{ prefix = "dutch", code = "NL" },
	{ prefix = "swedish", code = "SE" },
	{ prefix = "norwegian", code = "NO" },
	{ prefix = "danish", code = "DK" },
	{ prefix = "finnish", code = "FI" },
	{ prefix = "czech", code = "CZ" },
	{ prefix = "slovak", code = "SK" },
	{ prefix = "hungarian", code = "HU" },
	{ prefix = "romanian", code = "RO" },
	{ prefix = "turkish", code = "TR" },
	{ prefix = "greek", code = "GR" },
	{ prefix = "hebrew", code = "IL" },
	{ prefix = "arabic", code = "AR" },
	{ prefix = "japanese", code = "JP" },
	{ prefix = "korean", code = "KR" },
	{ prefix = "chinese", code = "CN" },
	{ prefix = "vietnamese", code = "VN" },
	{ prefix = "thai", code = "TH" },
	{ prefix = "persian", code = "IR" },
	{ prefix = "icelandic", code = "IS" },
	{ prefix = "estonian", code = "EE" },
	{ prefix = "latvian", code = "LV" },
	{ prefix = "lithuanian", code = "LT" },
	{ prefix = "croatian", code = "HR" },
	{ prefix = "serbian", code = "RS" },
	{ prefix = "slovenian", code = "SI" },
	{ prefix = "bulgarian", code = "BG" },
	{ prefix = "swiss", code = "CH" },
	{ prefix = "belgian", code = "BE" },
	{ prefix = "austrian", code = "AT" },
	{ prefix = "canadian", code = "CA" },
	{ prefix = "brazilian", code = "BR" },
	{ prefix = "latin american", code = "LA" },
}

local IME_GLYPHS: { [string]: string } = {
	mozc = "あ",
	anthy = "あ",
	kkc = "あ",
	skk = "あ",
	hangul = "한",
	pinyin = "拼",
	libpinyin = "拼",
	rime = "拼",
	shuangpin = "拼",
	wubi = "拼",
	wbx = "拼",
	chewing = "注",
	bopomofo = "注",
	cangjie5 = "倉",
	cangjie = "倉",
	cangjie3 = "倉",
	quick5 = "倉",
	quick3 = "倉",
}

local IME_DISPLAY_NAMES: { [string]: string } = {
	mozc = "Mozc",
	anthy = "Anthy",
	kkc = "KKC",
	skk = "SKK",
	hangul = "Hangul",
	pinyin = "Pinyin",
	libpinyin = "LibPinyin",
	rime = "Rime",
	shuangpin = "Shuangpin",
	wubi = "Wubi",
	wbx = "Wubi",
	chewing = "Chewing",
	bopomofo = "Bopomofo",
	cangjie5 = "Cangjie5",
	cangjie = "Cangjie",
	cangjie3 = "Cangjie3",
	quick5 = "Quick5",
	quick3 = "Quick3",
}

local function trim(value: string?): string
	if type(value) ~= "string" then
		return ""
	end
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

local function is_ignored_keyboard(name: string?): boolean
	local cleaned = string.lower(trim(name))
	if cleaned == "" then
		return true
	end
	if cleaned == "hl-virtual-keyboard" or string.find(cleaned, "hl%-virtual%-keyboard", 1, false) ~= nil then
		return true
	end
	if string.find(cleaned, "power%-button", 1, false) ~= nil then
		return true
	end
	if string.find(cleaned, "%-wmi%-hotkeys$", 1, false) ~= nil or string.find(cleaned, "wmi%-hotkeys", 1, false) ~= nil then
		return true
	end
	if string.find(cleaned, "video%-bus", 1, false) ~= nil then
		return true
	end
	if string.find(cleaned, "sleep%-button", 1, false) ~= nil then
		return true
	end
	return false
end

local function split_layouts(raw: string?): { string }
	local out: { string } = {}
	local cleaned = trim(raw)
	if cleaned == "" then
		return out
	end
	for part in string.gmatch(cleaned, "[^,]+") do
		local entry = trim(part)
		if entry ~= "" then
			table.insert(out, entry)
		end
	end
	return out
end

local function filter_real_keyboards(raw_list: any): { HyprlandKeyboard }
	local out: { HyprlandKeyboard } = {}
	if type(raw_list) ~= "table" then
		return out
	end
	for _, kbd in ipairs(raw_list) do
		if type(kbd) == "table" and not is_ignored_keyboard((kbd :: any).name) then
			table.insert(out, kbd :: HyprlandKeyboard)
		end
	end
	return out
end

local function select_primary_keyboard(keyboards: { HyprlandKeyboard }): HyprlandKeyboard?
	for _, kbd in ipairs(keyboards) do
		if kbd.main == true then
			return kbd
		end
	end
	return keyboards[1]
end

local function refresh_devices(state: KeyboardState)
	local ok, devices = pcall(shell.hyprland.devices)
	if ok and type(devices) == "table" then
		local raw_kbds = (devices :: any).keyboards
		state.keyboards = filter_real_keyboards(raw_kbds)
	else
		state.keyboards = {}
	end
end

local function refresh_fcitx5(state: KeyboardState)
	local ok, snap = pcall(shell.fcitx5.state)
	if ok and type(snap) == "table" then
		state.fcitx5 = snap :: Fcitx5Snapshot
		return
	end
	local ok2, snap2 = pcall(shell.fcitx5.call, "status")
	if ok2 and type(snap2) == "table" then
		state.fcitx5 = snap2 :: Fcitx5Snapshot
		return
	end
	state.fcitx5 = nil
end

local function parse_xkbcli_output(stdout: string, target_map: { [string]: string })
	local in_layouts = false
	local current_layout: string? = nil
	for line in string.gmatch(stdout, "[^\r\n]+") do
		local top_section = string.match(line, "^(%a[%w_%-]*):")
		if top_section ~= nil then
			in_layouts = (top_section == "layouts")
			current_layout = nil
		elseif in_layouts then
			local layout_code = string.match(line, "^%s*%-%s*layout:%s*['\"]?([^'\"%s]+)['\"]?")
			if layout_code ~= nil and layout_code ~= "" then
				current_layout = string.upper(string.sub(layout_code, 1, 3))
			else
				local desc = string.match(line, "^%s*description:%s*'([^']+)'")
					or string.match(line, '^%s*description:%s*"([^"]+)"')
					or string.match(line, "^%s*description:%s*(.+)%s*$")
				if desc ~= nil and current_layout ~= nil then
					local key = string.lower(trim(desc))
					if key ~= "" and target_map[key] == nil then
						target_map[key] = current_layout
					end
				end
			end
		end
	end
end

local function ensure_xkbcli_loaded(state: KeyboardState)
	if state.xkbcli_loaded then
		return
	end
	state.xkbcli_loaded = true
	local ok, out = pcall(shell.process.run, "xkbcli", { "list", "--load-exotic" }, { timeout_ms = 2000 })
	if ok and type(out) == "table" and (out :: any).exit_code == 0 and type((out :: any).stdout) == "string" then
		parse_xkbcli_output((out :: any).stdout, state.xkb_map)
	end
end

local function map_xkb_code(state: KeyboardState, keymap_name: string): string
	local cleaned = trim(keymap_name)
	if cleaned == "" then
		return "KB"
	end

	local lower = string.lower(cleaned)
	for _, entry in ipairs(BUILTIN_XKB_CODES) do
		local prefix_len = #entry.prefix
		if string.sub(lower, 1, prefix_len) == entry.prefix then
			return entry.code
		end
	end

	if state.xkb_map[lower] ~= nil then
		return state.xkb_map[lower]
	end

	ensure_xkbcli_loaded(state)
	if state.xkb_map[lower] ~= nil then
		return state.xkb_map[lower]
	end

	-- Fallback: first 2-3 uppercase ASCII letters from the keymap name.
	local letters = string.gsub(cleaned, "[^%a]", "")
	if #letters >= 2 then
		return string.upper(string.sub(letters, 1, math.min(3, #letters)))
	end
	return string.upper(string.sub(cleaned, 1, math.min(3, #cleaned)))
end

local function fcitx5_im_list(snap: Fcitx5Snapshot?): { Fcitx5InputMethod }
	if snap == nil then
		return {}
	end
	if type(snap.input_methods) == "table" and #snap.input_methods > 0 then
		return snap.input_methods
	end
	if type(snap.groups) == "table" and #snap.groups > 0 and type(snap.groups[1].items) == "table" then
		return snap.groups[1].items :: { Fcitx5InputMethod }
	end
	return {}
end

local function is_fcitx5_multi_im(snap: Fcitx5Snapshot?): boolean
	if snap == nil then
		return false
	end
	local items = fcitx5_im_list(snap)
	if #items > 1 then
		return snap.available ~= false
	end
	return false
end

local function is_non_keyboard_im(im_name: string): boolean
	local lower = string.lower(trim(im_name))
	return lower ~= "" and string.sub(lower, 1, 9) ~= "keyboard-"
end

local function map_ime_glyph(im_name: string, fallback_short: string?): string
	local lower = string.lower(trim(im_name))
	if IME_GLYPHS[lower] ~= nil then
		return IME_GLYPHS[lower]
	end
	local short = trim(fallback_short)
	if short ~= "" then
		return short
	end
	if string.sub(lower, 1, 9) == "keyboard-" then
		local rest = string.sub(lower, 10)
		local primary = string.match(rest, "^([^-]+)") or rest
		return string.upper(string.sub(primary, 1, math.min(3, #primary)))
	end
	local alnum = string.gsub(im_name, "[^%w]", "")
	return string.upper(string.sub(alnum, 1, math.min(3, #alnum)))
end

local function format_im_full_name(im_name: string): string
	local lower = string.lower(trim(im_name))
	if IME_DISPLAY_NAMES[lower] ~= nil then
		return IME_DISPLAY_NAMES[lower]
	end
	if #im_name > 0 then
		return string.upper(string.sub(im_name, 1, 1)) .. string.sub(im_name, 2)
	end
	return im_name
end

local function xkb_layout_count(state: KeyboardState): number
	local primary = select_primary_keyboard(state.keyboards)
	if primary ~= nil then
		local primary_count = #split_layouts(primary.layout)
		if primary_count > 0 then
			return primary_count
		end
	end
	local max_count = 0
	for _, kbd in ipairs(state.keyboards) do
		local count = #split_layouts(kbd.layout)
		if count > max_count then
			max_count = count
		end
	end
	return max_count
end

local function cycle_xkb_layouts(state: KeyboardState)
	if #state.keyboards == 0 then
		refresh_devices(state)
	end
	local primary = select_primary_keyboard(state.keyboards)
	local target_layout = if primary ~= nil then trim(primary.layout) else ""

	local targets: { HyprlandKeyboard } = {}
	for _, kbd in ipairs(state.keyboards) do
		local kbd_layout = trim(kbd.layout)
		local layouts = split_layouts(kbd_layout)
		if #layouts > 1 and (target_layout == "" or kbd_layout == target_layout) then
			table.insert(targets, kbd)
		end
	end

	if #targets == 0 then
		for _, kbd in ipairs(state.keyboards) do
			if #split_layouts(kbd.layout) > 1 then
				table.insert(targets, kbd)
			end
		end
	end

	if #targets == 0 and primary ~= nil then
		table.insert(targets, primary)
	end

	for _, kbd in ipairs(targets) do
		pcall(shell.hyprland.switch_xkb_layout, kbd.name, "next")
	end

	state.active_keymap_override = nil
	refresh_devices(state)
end

local M = {}

function M.init(_ctx: InitCtx): KeyboardState
	local state: KeyboardState = {
		keyboards = {},
		active_keymap_override = nil,
		fcitx5 = nil,
		xkbcli_loaded = false,
		xkb_map = {},
	}

	shell.hyprland.on_event("activelayout")
	shell.hyprland.on_event("configreloaded")
	shell.on("fcitx5.*")

	refresh_devices(state)
	refresh_fcitx5(state)
	return state
end

function M.on_event(state: KeyboardState, topic: string, payload: JsonValue)
	if topic == "hyprland.activelayout" then
		local event_keyboard: string? = nil
		local event_layout: string? = nil

		if type(payload) == "table" then
			local p = payload :: any
			event_keyboard = p.keyboard or p.device or p.name
			event_layout = p.layout or p.active_keymap or p.keymap
		elseif type(payload) == "string" then
			local k, l = string.match(payload, "^([^,]+),(.+)$")
			if k ~= nil and l ~= nil then
				event_keyboard = trim(k)
				event_layout = trim(l)
			elseif trim(payload) ~= "" then
				event_layout = trim(payload)
			end
		end

		if event_keyboard ~= nil and is_ignored_keyboard(event_keyboard) then
			return
		end

		refresh_devices(state)

		if type(event_layout) == "string" and trim(event_layout) ~= "" then
			local trimmed_layout = trim(event_layout)
			state.active_keymap_override = trimmed_layout
			for _, kbd in ipairs(state.keyboards) do
				if event_keyboard == nil or kbd.name == event_keyboard then
					kbd.active_keymap = trimmed_layout
				end
			end
		else
			state.active_keymap_override = nil
		end
	elseif topic == "hyprland.configreloaded" then
		state.active_keymap_override = nil
		refresh_devices(state)
	elseif string.sub(topic, 1, 6) == "fcitx5" then
		if type(payload) == "table" then
			local p = payload :: any
			if type(p.input_methods) == "table" or type(p.groups) == "table" then
				state.fcitx5 = p :: Fcitx5Snapshot
			elseif
				state.fcitx5 ~= nil
				and (
					p.available ~= nil
					or p.active_im ~= nil
					or p.short_label ~= nil
					or p.is_ime_active ~= nil
				)
			then
				if p.available ~= nil then
					state.fcitx5.available = p.available == true
				end
				if p.active_im ~= nil then
					local next_im = tostring(p.active_im)
					state.fcitx5.active_im = next_im
					if p.is_ime_active == nil then
						state.fcitx5.is_ime_active = is_non_keyboard_im(next_im)
					end
				end
				if p.short_label ~= nil then
					state.fcitx5.short_label = tostring(p.short_label)
				end
				if p.is_ime_active ~= nil then
					state.fcitx5.is_ime_active = p.is_ime_active == true
				end
			else
				refresh_fcitx5(state)
			end
		else
			refresh_fcitx5(state)
		end
	end
end

function M.render_bar(state: KeyboardState, _monitor_ctx: MonitorCtx): ViewNode?
	local multi_layout = xkb_layout_count(state) > 1
	local multi_im = is_fcitx5_multi_im(state.fcitx5)

	if not multi_layout and not multi_im then
		return nil
	end

	local primary = select_primary_keyboard(state.keyboards)
	local active_keymap = trim(state.active_keymap_override)
	if active_keymap == "" and primary ~= nil then
		active_keymap = trim(primary.active_keymap)
	end

	local display_code = ""
	local full_name = ""

	local fcitx = state.fcitx5
	local active_im = if fcitx ~= nil then trim(fcitx.active_im) else ""
	local ime_active = (fcitx ~= nil)
		and ((fcitx.is_ime_active == true) or is_non_keyboard_im(active_im))

	if multi_im and ime_active and active_im ~= "" then
		display_code = map_ime_glyph(active_im, if fcitx ~= nil then fcitx.short_label else nil)
		full_name = format_im_full_name(active_im)
	elseif active_keymap ~= "" then
		display_code = map_xkb_code(state, active_keymap)
		full_name = active_keymap
	elseif active_im ~= "" then
		display_code = map_ime_glyph(active_im, if fcitx ~= nil then fcitx.short_label else nil)
		full_name = format_im_full_name(active_im)
	else
		return nil
	end

	return ui.bar_icon_button({
		key = "keyboard-layout-chip",
		slot = "status",
		label = display_code,
		font_size = 11,
		font_weight = "semibold",
		color = "bar.fg",
		tooltip = full_name .. " · Super + I",
		on_press = ui.action("cycle_primary"),
		on_secondary_press = ui.action("cycle_xkb"),
		on_middle_press = ui.action("cycle_xkb"),
	})
end

function M.on_action(state: KeyboardState, action_id: string, _payload: JsonValue)
	if action_id == "cycle_primary" then
		if is_fcitx5_multi_im(state.fcitx5) then
			local ok, next_snap = pcall(shell.fcitx5.cycle)
			if ok and type(next_snap) == "table" then
				state.fcitx5 = next_snap :: Fcitx5Snapshot
			else
				refresh_fcitx5(state)
			end
		else
			cycle_xkb_layouts(state)
		end
	elseif action_id == "cycle_xkb" then
		cycle_xkb_layouts(state)
	end
end

return M
