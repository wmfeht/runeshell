--!strict
-- runeshell.emojis/init.luau
-- Keyboard-first emoji picker modal with live search, category tabs, recents
-- persistence, clipboard copy, and optional Hyprland auto-paste.

local MODAL_ID = "runeshell.emojis"
local TOPIC_AUTO_PASTE = "emojis.auto_paste"
local AUTO_PASTE_DELAY_MS = 150
local DEFAULT_EMOJIS_PATH = "/usr/share/omarchy/shell/plugins/emojis/emojis.json"
local MAX_VISIBLE_ROWS = 7

export type EmojiEntry = {
	glyph: string,
	name: string,
	keywords: string,
	search_blob: string,
	category: string,
}

export type EmojiConfig = {
	emojis_path: string,
	recents_path: string,
	auto_paste: boolean,
	max_recents: number,
	columns: number,
}

export type EmojiState = {
	config: EmojiConfig,
	emojis: { EmojiEntry },
	by_glyph: { [string]: EmojiEntry },
	filtered: { EmojiEntry },
	categories: { string },
	active_category: string,
	recents: { string },
	query: string,
	selected: number,
	loaded_path: string,
	active_recents_path: string,
	active_auto_paste: boolean,
	opened: boolean,
	paste_timer_id: string?,
}

local M = {}

--------------------------------------------------------------------------------
-- Pure-Luau RFC 8259 JSON Codec (with full UTF-16 surrogate pair decoding)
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
	i += 1 -- skip opening '"'
	local parts: { string } = {}
	local n = #s
	while i <= n do
		local next_special = string.find(s, '[\\"]', i)
		if next_special == nil then
			error("unterminated JSON string")
		end
		if next_special > i then
			table.insert(parts, string.sub(s, i, next_special - 1))
		end
		local ch = string.sub(s, next_special, next_special)
		if ch == '"' then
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
						local combined = 0x10000 + (cp - 0xD800) * 1024 + (low - 0xDC00)
						table.insert(parts, encode_utf8(combined))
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
			error("invalid JSON escape \\" .. esc)
		end
	end
	error("unterminated JSON string")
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
			error("expected ',' or ']' in JSON array")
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
			error("expected string key in JSON object")
		end
		local key
		key, i = parse_json_string(s, i)
		i = skip_ws(s, i)
		if string.sub(s, i, i) ~= ":" then
			error("expected ':' in JSON object")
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
			error("expected ',' or '}' in JSON object")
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
			error("unexpected JSON token")
		end
		local num = tonumber(num_str)
		if num == nil then
			error("invalid JSON number")
		end
		return num, i + #num_str
	end
end

local function json_decode(raw: string?): any
	if type(raw) ~= "string" or raw == "" then
		return nil
	end
	local ok, val = pcall(function()
		local parsed = parse_json_value(raw, 1)
		return parsed
	end)
	if not ok then
		return nil
	end
	return val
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

local function json_encode_string_array(items: { string }): string
	local parts: { string } = {}
	for i, v in ipairs(items) do
		parts[i] = json_escape_string(v)
	end
	return "[" .. table.concat(parts, ",") .. "]"
end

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

local function normalize_config(raw: any, base: EmojiConfig?): EmojiConfig
	local cfg = if type(raw) == "table" then raw else {}
	local b: EmojiConfig = base or {
		emojis_path = DEFAULT_EMOJIS_PATH,
		recents_path = "",
		auto_paste = true,
		max_recents = 32,
		columns = 8,
	}
	local emojis_path = if type(cfg.emojis_path) == "string" and cfg.emojis_path ~= ""
		then cfg.emojis_path
		else b.emojis_path
	local recents_path = if type(cfg.recents_path) == "string" then cfg.recents_path else b.recents_path
	local auto_paste = if type(cfg.auto_paste) == "boolean" then cfg.auto_paste else b.auto_paste
	local max_recents = if type(cfg.max_recents) == "number"
		then math.clamp(math.floor(cfg.max_recents + 0.5), 1, 128)
		else b.max_recents
	local columns = if type(cfg.columns) == "number"
		then math.clamp(math.floor(cfg.columns + 0.5), 4, 12)
		else b.columns
	return {
		emojis_path = emojis_path,
		recents_path = recents_path,
		auto_paste = auto_paste,
		max_recents = max_recents,
		columns = columns,
	}
end

local function infer_category(keywords_lower: string): string
	if
		string.find(keywords_lower, "face", 1, true)
		or string.find(keywords_lower, "smile", 1, true)
		or string.find(keywords_lower, "laugh", 1, true)
		or string.find(keywords_lower, "heart", 1, true)
		or string.find(keywords_lower, "kiss", 1, true)
		or string.find(keywords_lower, "cry", 1, true)
		or string.find(keywords_lower, "angry", 1, true)
	then
		return "Smileys"
	elseif
		string.find(keywords_lower, "hand", 1, true)
		or string.find(keywords_lower, "person", 1, true)
		or string.find(keywords_lower, "man", 1, true)
		or string.find(keywords_lower, "woman", 1, true)
		or string.find(keywords_lower, "thumbs", 1, true)
	then
		return "People"
	elseif
		string.find(keywords_lower, "cat", 1, true)
		or string.find(keywords_lower, "dog", 1, true)
		or string.find(keywords_lower, "animal", 1, true)
		or string.find(keywords_lower, "bird", 1, true)
		or string.find(keywords_lower, "flower", 1, true)
		or string.find(keywords_lower, "tree", 1, true)
	then
		return "Nature"
	elseif
		string.find(keywords_lower, "food", 1, true)
		or string.find(keywords_lower, "pizza", 1, true)
		or string.find(keywords_lower, "coffee", 1, true)
		or string.find(keywords_lower, "fruit", 1, true)
		or string.find(keywords_lower, "cake", 1, true)
		or string.find(keywords_lower, "drink", 1, true)
	then
		return "Food"
	elseif
		string.find(keywords_lower, "car", 1, true)
		or string.find(keywords_lower, "plane", 1, true)
		or string.find(keywords_lower, "rocket", 1, true)
		or string.find(keywords_lower, "house", 1, true)
		or string.find(keywords_lower, "travel", 1, true)
	then
		return "Travel"
	elseif
		string.find(keywords_lower, "flag", 1, true)
	then
		return "Flags"
	elseif
		string.find(keywords_lower, "arrow", 1, true)
		or string.find(keywords_lower, "symbol", 1, true)
		or string.find(keywords_lower, "check", 1, true)
		or string.find(keywords_lower, "star", 1, true)
	then
		return "Symbols"
	end
	return "Objects"
end

local function normalize_keywords(raw: any): string
	if type(raw) == "string" then
		return trim(raw)
	elseif type(raw) == "table" then
		local parts: { string } = {}
		for _, kw in ipairs(raw) do
			if type(kw) == "string" and kw ~= "" then
				table.insert(parts, kw)
			end
		end
		return table.concat(parts, " ")
	end
	return ""
end

local function derive_name(name_raw: any, keywords: string): string
	if type(name_raw) == "string" and trim(name_raw) ~= "" then
		return trim(name_raw)
	end
	if keywords == "" then
		return "Emoji"
	end
	local words: { string } = {}
	for w in string.gmatch(keywords, "%S+") do
		table.insert(words, (string.gsub(w, "_", " ")))
		if #words >= 3 then
			break
		end
	end
	return table.concat(words, " ")
end

local function parse_emoji_items(decoded: any): ({ EmojiEntry }, { [string]: EmojiEntry })
	local out: { EmojiEntry } = {}
	local by_glyph: { [string]: EmojiEntry } = {}
	if type(decoded) ~= "table" then
		return out, by_glyph
	end

	local list = decoded
	if type(decoded.emojis) == "table" then
		list = decoded.emojis
	end

	for _, item in ipairs(list) do
		if type(item) == "table" then
			local glyph_raw = item.glyph or item.e or item.emoji or item.char
			if type(glyph_raw) == "string" and glyph_raw ~= "" then
				local keywords = normalize_keywords(item.keywords or item.k)
				local name = derive_name(item.name or item.label, keywords)
				local kw_lower = string.lower(name .. " " .. keywords)
				local cat_raw = item.category or item.group
				local category = if type(cat_raw) == "string" and trim(cat_raw) ~= ""
					then trim(cat_raw)
					else infer_category(kw_lower)
				local entry: EmojiEntry = {
					glyph = glyph_raw,
					name = name,
					keywords = keywords,
					search_blob = string.lower(name .. " " .. keywords .. " " .. category .. " " .. glyph_raw),
					category = category,
				}
				table.insert(out, entry)
				if by_glyph[glyph_raw] == nil then
					by_glyph[glyph_raw] = entry
				end
			end
		end
	end

	return out, by_glyph
end

local function resolve_recents_paths(explicit_path: string): (string, string)
	if explicit_path ~= "" then
		return explicit_path, explicit_path
	end
	local ok, paths = pcall(shell.fs.xdg_paths)
	if ok and type(paths) == "table" then
		local state_home = ""
		if type(paths.state_home) == "string" and paths.state_home ~= "" then
			state_home = paths.state_home
		elseif type(paths.home) == "string" and paths.home ~= "" then
			state_home = paths.home .. "/.local/state"
		end
		if state_home ~= "" then
			return state_home .. "/omarchy/emoji-recents.json", state_home .. "/runeshell/emoji-recents.json"
		end
	end
	return "", ""
end

local function load_recents(explicit_path: string, max_recents: number): ({ string }, string)
	local primary, fallback = resolve_recents_paths(explicit_path)
	if primary == "" then
		return {}, ""
	end

	local chosen_path = primary
	local raw: string? = nil
	local ok_p, content_p = pcall(shell.fs.read, primary)
	if ok_p and type(content_p) == "string" and content_p ~= "" then
		raw = content_p
		chosen_path = primary
	elseif fallback ~= "" and fallback ~= primary then
		local ok_f, content_f = pcall(shell.fs.read, fallback)
		if ok_f and type(content_f) == "string" and content_f ~= "" then
			raw = content_f
			chosen_path = fallback
		end
	end

	local recents: { string } = {}
	if raw ~= nil then
		local decoded = json_decode(raw)
		if type(decoded) == "table" then
			local seen: { [string]: boolean } = {}
			for _, item in ipairs(decoded) do
				local g: string? = nil
				if type(item) == "string" and item ~= "" then
					g = item
				elseif type(item) == "table" then
					local candidate = item.glyph or item.e or item.emoji
					if type(candidate) == "string" and candidate ~= "" then
						g = candidate
					end
				end
				if g ~= nil and not seen[g] then
					seen[g] = true
					table.insert(recents, g)
					if #recents >= max_recents then
						break
					end
				end
			end
		end
	end
	return recents, chosen_path
end

local function save_recents(state: EmojiState)
	local primary, fallback = resolve_recents_paths(state.active_recents_path)
	if primary == "" then
		return
	end
	local encoded = json_encode_string_array(state.recents)
	local ok = pcall(shell.fs.write_atomic, primary, encoded)
	if not ok and fallback ~= "" and fallback ~= primary then
		pcall(shell.fs.write_atomic, fallback, encoded)
	end
end

local function record_recent(state: EmojiState, glyph: string)
	local next_recents: { string } = { glyph }
	local limit = state.config.max_recents
	for _, existing in ipairs(state.recents) do
		if existing ~= glyph then
			table.insert(next_recents, existing)
			if #next_recents >= limit then
				break
			end
		end
	end
	state.recents = next_recents
	save_recents(state)
end

local function rebuild_categories(state: EmojiState)
	local cats: { string } = { "All" }
	if #state.recents > 0 then
		table.insert(cats, "Recent")
	end
	local seen: { [string]: boolean } = { All = true, Recent = true }
	for _, entry in ipairs(state.emojis) do
		if entry.category ~= "" and not seen[entry.category] then
			seen[entry.category] = true
			table.insert(cats, entry.category)
		end
	end
	state.categories = cats

	local still_valid = false
	for _, c in ipairs(cats) do
		if c == state.active_category then
			still_valid = true
			break
		end
	end
	if not still_valid then
		state.active_category = "All"
	end
end

local function matches_query(entry: EmojiEntry, tokens: { string }): boolean
	for _, tok in ipairs(tokens) do
		if string.find(entry.search_blob, tok, 1, true) == nil then
			return false
		end
	end
	return true
end

local function rebuild_filtered(state: EmojiState)
	local q = string.lower(trim(state.query))
	local tokens: { string } = {}
	if q ~= "" then
		for tok in string.gmatch(q, "%S+") do
			table.insert(tokens, tok)
		end
	end

	local out: { EmojiEntry } = {}
	if state.active_category == "Recent" then
		for _, glyph in ipairs(state.recents) do
			local entry = state.by_glyph[glyph]
			if entry == nil then
				entry = {
					glyph = glyph,
					name = glyph,
					keywords = "",
					search_blob = string.lower(glyph),
					category = "Recent",
				}
			end
			if #tokens == 0 or matches_query(entry, tokens) then
				table.insert(out, entry)
			end
		end
	else
		for _, entry in ipairs(state.emojis) do
			if state.active_category == "All" or entry.category == state.active_category then
				if #tokens == 0 or matches_query(entry, tokens) then
					table.insert(out, entry)
				end
			end
		end
	end

	state.filtered = out
	if #out == 0 then
		state.selected = 0
	elseif state.selected < 1 then
		state.selected = 1
	elseif state.selected > #out then
		state.selected = #out
	end
end

local function load_catalog(state: EmojiState, path: string, inline_emojis: any)
	if type(inline_emojis) == "table" then
		local items, by_glyph = parse_emoji_items(inline_emojis)
		state.emojis = items
		state.by_glyph = by_glyph
		state.loaded_path = "<inline>"
		return
	end

	if state.loaded_path == path and #state.emojis > 0 then
		return
	end

	local ok, raw = pcall(shell.fs.read, path)
	if ok and type(raw) == "string" and raw ~= "" then
		local decoded = json_decode(raw)
		local items, by_glyph = parse_emoji_items(decoded)
		state.emojis = items
		state.by_glyph = by_glyph
		state.loaded_path = path
	else
		state.emojis = {}
		state.by_glyph = {}
		state.loaded_path = ""
	end
end

local function cancel_pending_paste(state: EmojiState)
	if state.paste_timer_id ~= nil then
		pcall(shell.timer.cancel, state.paste_timer_id)
		state.paste_timer_id = nil
	end
end

local function select_and_copy(state: EmojiState, index: number)
	if index < 1 or index > #state.filtered then
		return
	end
	local item = state.filtered[index]
	if item == nil then
		return
	end

	cancel_pending_paste(state)

	pcall(shell.clipboard.copy, item.glyph)
	record_recent(state, item.glyph)
	rebuild_categories(state)

	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, "apply")

	if state.active_auto_paste then
		local ok_timer, tid = pcall(shell.timer.after_ms, AUTO_PASTE_DELAY_MS, TOPIC_AUTO_PASTE)
		if ok_timer and type(tid) == "string" and tid ~= "" then
			state.paste_timer_id = tid
		else
			pcall(shell.process.spawn_detached, "hyprctl", { "dispatch", "o.universal_paste" })
		end
	end
end

local function cycle_category(state: EmojiState, delta: number)
	local count = #state.categories
	if count <= 1 then
		return
	end
	local cur_idx = 1
	for i, cat in ipairs(state.categories) do
		if cat == state.active_category then
			cur_idx = i
			break
		end
	end
	local next_idx = ((cur_idx - 1 + delta) % count) + 1
	state.active_category = state.categories[next_idx]
	state.selected = 1
	rebuild_filtered(state)
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(ctx: any): EmojiState
	pcall(shell.on, TOPIC_AUTO_PASTE)
	pcall(shell.ipc.register, "emojis")
	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil, nil)
	return {
		config = cfg,
		emojis = {},
		by_glyph = {},
		filtered = {},
		categories = { "All" },
		active_category = "All",
		recents = {},
		query = "",
		selected = 0,
		loaded_path = "",
		active_recents_path = cfg.recents_path,
		active_auto_paste = cfg.auto_paste,
		opened = false,
		paste_timer_id = nil,
	}
end

function M.destroy(state: EmojiState)
	cancel_pending_paste(state)
end

function M.on_event(state: EmojiState, topic: string, payload: any): boolean
	if topic == TOPIC_AUTO_PASTE then
		if
			type(payload) == "table"
			and type(payload.timer_id) == "string"
			and state.paste_timer_id ~= nil
			and payload.timer_id ~= state.paste_timer_id
		then
			return false
		end
		state.paste_timer_id = nil
		if not state.opened then
			pcall(shell.process.spawn_detached, "hyprctl", { "dispatch", "o.universal_paste" })
		end
		return false
	end
	return false
end

function M.on_config_changed(state: EmojiState, new_config: any)
	local prev_path = state.config.emojis_path
	state.config = normalize_config(new_config, state.config)
	state.active_auto_paste = state.config.auto_paste
	if state.config.emojis_path ~= prev_path then
		state.loaded_path = ""
	end
end

function M.on_open(state: EmojiState, args: any, _modal_ctx: any): any
	cancel_pending_paste(state)
	local tbl = if type(args) == "table" then args else {}
	local emojis_path = if type(tbl.emojis_path) == "string" and tbl.emojis_path ~= ""
		then tbl.emojis_path
		else state.config.emojis_path
	local recents_override = if type(tbl.recents_path) == "string" and tbl.recents_path ~= ""
		then tbl.recents_path
		else state.config.recents_path

	state.active_recents_path = recents_override
	state.active_auto_paste = if type(tbl.auto_paste) == "boolean" then tbl.auto_paste else state.config.auto_paste
	state.query = if type(tbl.query) == "string" then tbl.query else ""
	state.active_category = if type(tbl.category) == "string" and tbl.category ~= "" then tbl.category else "All"
	state.selected = 1
	state.opened = true

	load_catalog(state, emojis_path, tbl.emojis)
	local recents, _resolved_recents_path = load_recents(recents_override, state.config.max_recents)
	state.recents = recents
	rebuild_categories(state)
	rebuild_filtered(state)

	return { cancel = false }
end

function M.on_close(state: EmojiState, _reason: string)
	state.opened = false
end

function M.on_key(state: EmojiState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end
	local key = if type(ev.key) == "string" then ev.key else ""
	local text = if type(ev.text) == "string" then ev.text else nil
	local shift = ev.shift == true
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	if key == "Escape" or key == "Esc" then
		if state.query ~= "" then
			state.query = ""
			state.selected = 1
			rebuild_filtered(state)
			return true
		end
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return true
	end

	local count = #state.filtered
	local cols = state.config.columns

	if key == "Left" or key == "ArrowLeft" then
		if count > 0 then
			state.selected = if state.selected > 1 then state.selected - 1 else count
		end
		return true
	elseif key == "Right" or key == "ArrowRight" then
		if count > 0 then
			state.selected = if state.selected < count then state.selected + 1 else 1
		end
		return true
	elseif key == "Up" or key == "ArrowUp" then
		if count > 0 then
			state.selected = math.max(1, state.selected - cols)
		end
		return true
	elseif key == "Down" or key == "ArrowDown" then
		if count > 0 then
			state.selected = math.min(count, state.selected + cols)
		end
		return true
	elseif key == "PageUp" then
		if count > 0 then
			state.selected = math.max(1, state.selected - cols * MAX_VISIBLE_ROWS)
		end
		return true
	elseif key == "PageDown" then
		if count > 0 then
			state.selected = math.min(count, state.selected + cols * MAX_VISIBLE_ROWS)
		end
		return true
	elseif key == "Home" then
		if count > 0 then
			state.selected = 1
		end
		return true
	elseif key == "End" then
		if count > 0 then
			state.selected = count
		end
		return true
	elseif key == "Tab" then
		cycle_category(state, if shift then -1 else 1)
		return true
	elseif key == "Enter" or key == "Return" then
		if count > 0 then
			select_and_copy(state, state.selected)
		end
		return true
	elseif key == "Backspace" then
		if state.query ~= "" then
			state.query = pop_utf8_char(state.query)
			state.selected = 1
			rebuild_filtered(state)
		end
		return true
	elseif ctrl and (key == "u" or key == "U") then
		if state.query ~= "" then
			state.query = ""
			state.selected = 1
			rebuild_filtered(state)
		end
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		state.query = state.query .. text
		state.selected = 1
		rebuild_filtered(state)
		return true
	end

	return false
end

function M.on_action(state: EmojiState, action_id: string, payload: any)
	if action_id == "select_emoji" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			state.selected = math.clamp(idx, 1, math.max(1, #state.filtered))
			select_and_copy(state, idx)
		end
	elseif action_id == "select_category" then
		if type(payload) == "table" and type(payload.category) == "string" then
			state.active_category = payload.category
			state.selected = 1
			rebuild_filtered(state)
		end
	elseif action_id == "clear_query" then
		state.query = ""
		state.selected = 1
		rebuild_filtered(state)
	elseif action_id == "close" then
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
	elseif action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID)
	elseif action_id == "grid_wheel" then
		local count = #state.filtered
		if count > 0 and type(payload) == "table" then
			local delta = 0
			if type(payload.step_y) == "number" and payload.step_y ~= 0 then
				delta = payload.step_y
			elseif type(payload.steps) == "number" and payload.steps ~= 0 then
				delta = payload.steps
			elseif payload.direction == "down" then
				delta = 1
			elseif payload.direction == "up" then
				delta = -1
			end
			if delta > 0 then
				state.selected = math.min(count, state.selected + state.config.columns)
			elseif delta < 0 then
				state.selected = math.max(1, state.selected - state.config.columns)
			end
		end
	end
end

function M.render_bar(state: EmojiState, _monitor_ctx: any): any
	return ui.row({
		key = "emojis-bar-widget",
		align = "center",
		padding = { h = 6 },
		tooltip = "Emoji Picker",
		on_press = ui.action("toggle_modal"),
	}, {
		ui.icon({
			key = "emojis-bar-icon",
			glyph = "󰞅",
			size = 14,
			color = if state.opened then "accent" else "bar.fg",
		}),
	})
end

function M.on_ipc(state: EmojiState, action: string, args: any): any
	if action == "ping" then
		return "ok"
	elseif action == "state" then
		local selected_glyph = if state.selected >= 1 and state.selected <= #state.filtered
			then state.filtered[state.selected].glyph
			else nil
		return {
			opened = state.opened,
			count = #state.emojis,
			filtered = #state.filtered,
			query = state.query,
			category = state.active_category,
			selected = state.selected,
			selected_glyph = selected_glyph,
			recents = state.recents,
		}
	elseif action == "open" then
		local open_args = if type(args) == "table" and type(args[1]) == "table" then args[1] else nil
		pcall(shell.ui.open_modal, MODAL_ID, open_args)
		return "ok"
	end
	return "error: unknown action '" .. action .. "'"
end

function M.render_modal(state: EmojiState, modal_ctx: any): any
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local cell_radius = math.min(radius, 8)
	local cols = state.config.columns
	-- Outer LuauModalSurface card (width = 480, padding = 14 each side, ~1px border) yields ~450px inner width.
	local inner_w = 450
	local grid_gap = 6
	local cell_size = math.clamp(math.floor((inner_w - (cols - 1) * grid_gap) / cols), 30, 54)
	local grid_w = cols * cell_size + (cols - 1) * grid_gap

	-- Search header
	local has_query = state.query ~= ""
	local search_bar = ui.row({
		key = "emoji-search-bar",
		width = inner_w,
		bg = "surface.raised",
		border_color = if has_query then "accent" else "border",
		border_width = 1,
		radius = cell_radius,
		padding = { v = 8, h = 12 },
		gap = 8,
		align = "center",
	}, {
		ui.text("", {
			key = "emoji-search-icon",
			color = if has_query then "accent" else "text.muted",
			font_size = 13,
		}),
		ui.text(if has_query then state.query else "Search emojis...", {
			key = "emoji-search-query",
			flex = 1,
			color = if has_query then "text.strong" else "text.muted",
			font_size = 14,
			ellipsize = true,
		}),
		ui.text(tostring(#state.filtered), {
			key = "emoji-match-count",
			color = "text.muted",
			font_size = 11,
		}),
	})

	-- Category tabs (bottom gutter keeps horizontal scrollbar clear of pill borders)
	local tab_nodes: { any } = {}
	for i, cat in ipairs(state.categories) do
		local is_active = cat == state.active_category
		table.insert(
			tab_nodes,
			ui.button({
				key = "emoji-tab:" .. tostring(i) .. ":" .. cat,
				label = cat,
				variant = if is_active then "pill" else "ghost",
				active = is_active,
				padding = { v = 4, h = 10 },
				font_size = 11,
				on_press = ui.action("select_category", { category = cat }),
			})
		)
	end
	local tab_bar = ui.scroll({
		key = "emoji-category-tabs",
		width = inner_w,
		axis = "horizontal",
		clip = true,
		padding = { bottom = 12 },
		gap = 4,
	}, {
		ui.row({
			key = "emoji-category-row",
			gap = 4,
			align = "center",
		}, tab_nodes),
	})

	-- Windowed emoji grid (renders up to MAX_VISIBLE_ROWS rows around cursor)
	local grid_content: any
	local total = #state.filtered
	if total == 0 then
		grid_content = ui.col({
			key = "emoji-empty",
			width = inner_w,
			height = 220,
			align = "center",
			justify = "center",
			gap = 8,
		}, {
			ui.text("󰈉", {
				key = "emoji-empty-icon",
				color = "text.muted",
				font_size = 28,
			}),
			ui.text(
				if has_query then string.format('No emojis matching "%s"', state.query) else "No emojis available",
				{
					key = "emoji-empty-label",
					color = "text.muted",
					font_size = 13,
				}
			),
		})
	else
		local sel = math.clamp(state.selected, 1, total)
		local sel_row = math.floor((sel - 1) / cols)
		local total_rows = math.ceil(total / cols)
		local start_row = math.max(0, math.min(sel_row - math.floor(MAX_VISIBLE_ROWS / 2), total_rows - MAX_VISIBLE_ROWS))
		local start_idx = start_row * cols + 1
		local end_idx = math.min(total, (start_row + MAX_VISIBLE_ROWS) * cols)

		local cells: { any } = {}
		for idx = start_idx, end_idx do
			local item = state.filtered[idx]
			local is_sel = idx == sel
			table.insert(
				cells,
				ui.box({
					key = "emoji-cell:" .. tostring(idx),
					width = cell_size,
					height = cell_size,
					radius = cell_radius,
					align = "center",
					justify = "center",
					bg = if is_sel then "accent" else "surface.raised",
					border_color = if is_sel then "accent" else "border",
					border_width = if is_sel then 2 else 0,
					hover_bg = if is_sel then "accent" else "hover",
					tooltip = item.name,
					on_press = ui.action("select_emoji", { index = idx }),
				}, {
					ui.text(item.glyph, {
						key = "emoji-glyph:" .. tostring(idx),
						font_size = 24,
						align = "center",
					}),
				})
			)
		end

		grid_content = ui.box({
			key = "emoji-grid-scroll",
			width = inner_w,
			align = "center",
			justify = "center",
			on_wheel = ui.action("grid_wheel"),
		}, {
			ui.grid({
				key = "emoji-grid",
				width = grid_w,
				columns = cols,
				row_gap = grid_gap,
				col_gap = grid_gap,
			}, cells),
		})
	end

	-- Footer showing highlighted emoji details
	local cur = if state.selected >= 1 and state.selected <= total then state.filtered[state.selected] else nil
	local footer = ui.row({
		key = "emoji-footer",
		width = inner_w,
		align = "center",
		justify = "space-between",
		padding = { top = 4 },
		gap = 8,
	}, {
		ui.row({
			key = "emoji-footer-preview",
			align = "center",
			gap = 8,
			flex = 1,
			min_width = 0,
		}, {
			ui.text(if cur ~= nil then cur.glyph else "", {
				key = "emoji-footer-glyph",
				font_size = 18,
			}),
			ui.text(if cur ~= nil then cur.name else "Select an emoji", {
				key = "emoji-footer-name",
				color = "text.strong",
				font_size = 12,
				font_weight = "medium",
				flex = 1,
				min_width = 0,
				ellipsize = true,
			}),
		}),
		ui.text(
			if state.active_auto_paste
				then "Enter insert · Tab category · Esc close"
				else "Enter copy · Tab category · Esc close",
			{
				key = "emoji-footer-hint",
				color = "text.muted",
				font_size = 11,
			}
		),
	})

	return ui.col({
		key = "runeshell-emojis-modal",
		width = inner_w,
		gap = 10,
	}, {
		search_bar,
		tab_bar,
		grid_content,
		ui.separator({ key = "emoji-footer-sep", width = inner_w }),
		footer,
	})
end

return M
