--!strict
-- runeshell.clipboard/init.luau
-- Keyboard-first searchable clipboard history modal with text & bounded image
-- previews, per-entry deletion, 2-click Clear All confirmation, and auto-paste.

local MODAL_ID = "runeshell.clipboard"
local TOPIC_AUTO_PASTE = "clipboard.auto_paste"
local AUTO_PASTE_DELAY_MS = 150
local THUMB_DECODE_PX = 64
local MAX_THUMB_WINDOW_RADIUS = 28
local PAGE_STEP = 6
local MAX_PREVIEW_CHARS = 110
local MAX_PREVIEW_SCAN_BYTES = 1024
local MAX_DETAIL_CHARS = 1200
local MAX_SEARCH_BLOB_BYTES = 4096
local MAX_FUZZY_SCAN_BYTES = 1024

export type ClipboardItem = {
	id: string,
	entry_type: "text" | "image",
	text: string,
	path: string,
	mime: string,
	captured_at: string,
	width: number?,
	height: number?,
	size_bytes: number?,
	char_count: number,
	preview: string,
	meta_label: string,
	search_blob: string,
}

export type ClipboardConfig = {
	auto_paste: boolean,
	max_visible: number,
	decode_max_px: number,
}

export type ClipboardState = {
	config: ClipboardConfig,
	entries: { ClipboardItem },
	filtered: { ClipboardItem },
	query: string,
	selected: number,
	clear_confirm: boolean,
	active_auto_paste: boolean,
	opened: boolean,
	paste_timer_id: string?,
}

local M = {}

--------------------------------------------------------------------------------
-- UTF-8, Formatting & Fuzzy Search Helpers
--------------------------------------------------------------------------------

local function trim(s: string): string
	-- Avoid quadratic `^%s*(.-)%s*$` backtracking on multi-kilobyte clipboard entries.
	local leading = string.gsub(s, "^%s+", "")
	return (string.gsub(leading, "%s+$", ""))
end

local function is_blank(s: string): boolean
	return string.find(s, "%S") == nil
end

local function utf8_char_len(s: string): number
	local n = utf8.len(s)
	if n ~= nil then
		return n
	end
	return #s
end

local function utf8_truncate(s: string, max_chars: number): string
	if max_chars <= 0 then
		return ""
	end
	if #s <= max_chars then
		return s
	end
	local count = 0
	local n = math.min(#s, max_chars * 4 + 4)
	local i = 1
	while i <= n do
		local b = string.byte(s, i)
		if b ~= nil and (b < 0x80 or b >= 0xC0) then
			if count == max_chars then
				return string.sub(s, 1, i - 1) .. "…"
			end
			count += 1
		end
		i += 1
	end
	if #s > n then
		return string.sub(s, 1, n) .. "…"
	end
	return s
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
	local n = #text
	if n == 0 then
		return false
	end
	for i = 1, n do
		local b = string.byte(text, i)
		if b == nil or b < 0x20 or b == 0x7F then
			return false
		end
	end
	return true
end

local function format_bytes(bytes: number?): string
	if bytes == nil or bytes <= 0 then
		return ""
	end
	if bytes < 1024 then
		return string.format("%d B", math.floor(bytes))
	elseif bytes < 1024 * 1024 then
		return string.format("%.1f KB", bytes / 1024)
	else
		return string.format("%.1f MB", bytes / (1024 * 1024))
	end
end

local function format_relative_timestamp(raw: any): string
	if type(raw) == "number" then
		local secs = if raw > 1e12 then math.floor(raw / 1000) else math.floor(raw)
		local diff = math.max(0, os.time() - secs)
		if diff < 60 then
			return "just now"
		elseif diff < 3600 then
			return string.format("%dm ago", math.floor(diff / 60))
		elseif diff < 86400 then
			return string.format("%dh ago", math.floor(diff / 3600))
		else
			return string.format("%dd ago", math.floor(diff / 86400))
		end
	elseif type(raw) == "string" then
		return trim(raw)
	end
	return ""
end

local function basename(path: string): string
	local name = string.match(path, "([^/]+)$")
	return if name ~= nil and name ~= "" then name else path
end

local function mime_short_label(mime: string): string
	local lower = string.lower(trim(mime))
	if lower == "image/png" then
		return "PNG"
	elseif lower == "image/jpeg" or lower == "image/jpg" then
		return "JPEG"
	elseif lower == "image/webp" then
		return "WEBP"
	elseif lower == "image/gif" then
		return "GIF"
	elseif lower == "image/bmp" then
		return "BMP"
	elseif lower == "image/tiff" then
		return "TIFF"
	end
	local sub = string.match(lower, "^image/([%w%+%.%-]+)$")
	if sub ~= nil and sub ~= "" then
		return string.upper(sub)
	end
	return "Image"
end

local function build_text_preview(raw_text: string): string
	-- Slice before regex normalization so 60KB+ clipboard blobs stay O(1) to preview.
	local head = if #raw_text > MAX_PREVIEW_SCAN_BYTES
		then string.sub(raw_text, 1, MAX_PREVIEW_SCAN_BYTES)
		else raw_text
	local normalized = string.gsub(head, "\r\n", "\n")
	normalized = string.gsub(normalized, "\r", "\n")
	local lines: { string } = {}
	for line in string.gmatch(normalized, "[^\n]+") do
		local cleaned = trim(string.gsub(line, "%s+", " "))
		if cleaned ~= "" then
			table.insert(lines, cleaned)
			if #lines >= 2 then
				break
			end
		end
	end
	if #lines == 0 then
		return utf8_truncate(trim(normalized), MAX_PREVIEW_CHARS)
	end
	local joined = table.concat(lines, " ↵ ")
	return utf8_truncate(joined, MAX_PREVIEW_CHARS)
end

local function normalize_config(raw: any, base: ClipboardConfig?): ClipboardConfig
	local cfg = if type(raw) == "table" then raw else {}
	local b: ClipboardConfig = base or {
		auto_paste = true,
		max_visible = 50,
		decode_max_px = 320,
	}
	local auto_paste = if type(cfg.auto_paste) == "boolean" then cfg.auto_paste else b.auto_paste
	local max_visible = if type(cfg.max_visible) == "number"
		then math.clamp(math.floor(cfg.max_visible + 0.5), 10, 200)
		else b.max_visible
	local decode_max_px = if type(cfg.decode_max_px) == "number"
		then math.clamp(math.floor(cfg.decode_max_px + 0.5), 64, 512)
		else b.decode_max_px
	return {
		auto_paste = auto_paste,
		max_visible = max_visible,
		decode_max_px = decode_max_px,
	}
end

local function normalize_entry(item: any, fallback_idx: number): ClipboardItem?
	if type(item) == "string" then
		local t = item
		if is_blank(t) then
			return nil
		end
		local char_count = utf8_char_len(t)
		local count_lbl = if char_count == 1 then "1 char" else (tostring(char_count) .. " chars")
		local search_src = if #t > MAX_SEARCH_BLOB_BYTES then string.sub(t, 1, MAX_SEARCH_BLOB_BYTES) else t
		return {
			id = "text-" .. tostring(fallback_idx),
			entry_type = "text",
			text = t,
			path = "",
			mime = "text/plain",
			captured_at = "",
			width = nil,
			height = nil,
			size_bytes = nil,
			char_count = char_count,
			preview = build_text_preview(t),
			meta_label = count_lbl,
			search_blob = string.lower(search_src),
		}
	end

	if type(item) ~= "table" then
		return nil
	end

	local raw_kind = item.type or item.kind
	local raw_path = if type(item.path) == "string" then item.path else ""
	local raw_text = if type(item.text) == "string" then item.text else ""
	local kind: "text" | "image" = if raw_kind == "image" or (raw_kind == nil and raw_path ~= "" and raw_text == "")
		then "image"
		else "text"

	local id = if type(item.id) == "string" and item.id ~= ""
		then item.id
		else (kind .. "-" .. tostring(fallback_idx))
	local captured_at = format_relative_timestamp(item.capturedAt or item.captured_at or item.timestamp)

	if kind == "image" then
		if trim(raw_path) == "" then
			return nil
		end
		local mime = if type(item.mime) == "string" and trim(item.mime) ~= ""
			then trim(item.mime)
			else "image/png"
		local width = if type(item.width) == "number" and item.width > 0 then math.floor(item.width) else nil
		local height = if type(item.height) == "number" and item.height > 0 then math.floor(item.height) else nil
		local size_raw = item.size_bytes or item.file_size or item.bytes
		local size_bytes = if type(size_raw) == "number" and size_raw > 0 then size_raw else nil

		local fmt = mime_short_label(mime)
		local fname = basename(raw_path)
		local meta_parts: { string } = {}
		if width ~= nil and height ~= nil then
			table.insert(meta_parts, string.format("%d×%d", width, height))
		else
			table.insert(meta_parts, fmt)
		end
		local size_str = format_bytes(size_bytes)
		if size_str ~= "" then
			table.insert(meta_parts, size_str)
		end
		if captured_at ~= "" then
			table.insert(meta_parts, captured_at)
		end

		local preview_label = fmt .. " image · " .. fname
		return {
			id = id,
			entry_type = "image",
			text = "",
			path = raw_path,
			mime = mime,
			captured_at = captured_at,
			width = width,
			height = height,
			size_bytes = size_bytes,
			char_count = 0,
			preview = preview_label,
			meta_label = table.concat(meta_parts, " · "),
			search_blob = string.lower("image " .. fmt .. " " .. mime .. " " .. fname),
		}
	end

	-- Text entry
	if is_blank(raw_text) then
		return nil
	end
	local char_count = utf8_char_len(raw_text)
	local count_lbl = if char_count == 1 then "1 char" else (tostring(char_count) .. " chars")
	local meta = if captured_at ~= "" then (count_lbl .. " · " .. captured_at) else count_lbl
	local search_src = if #raw_text > MAX_SEARCH_BLOB_BYTES
		then string.sub(raw_text, 1, MAX_SEARCH_BLOB_BYTES)
		else raw_text
	return {
		id = id,
		entry_type = "text",
		text = raw_text,
		path = "",
		mime = "text/plain",
		captured_at = captured_at,
		width = nil,
		height = nil,
		size_bytes = nil,
		char_count = char_count,
		preview = build_text_preview(raw_text),
		meta_label = meta,
		search_blob = string.lower(search_src),
	}
end

local function normalize_entry_list(raw: any): { ClipboardItem }
	local out: { ClipboardItem } = {}
	if type(raw) ~= "table" then
		return out
	end
	local list = if type(raw.entries) == "table" then raw.entries else raw
	for i, item in ipairs(list) do
		local entry = normalize_entry(item, i)
		if entry ~= nil then
			table.insert(out, entry)
		end
	end
	return out
end

local function fuzzy_token_score(haystack: string, token: string): number?
	-- Direct substring match gets highest priority
	local pos = string.find(haystack, token, 1, true)
	if pos ~= nil then
		local bonus = 100
		if pos == 1 then
			bonus += 50
		else
			local prev = string.byte(haystack, pos - 1)
			if prev == 32 or prev == 10 or prev == 9 or prev == 47 or prev == 45 or prev == 95 then
				bonus += 30
			end
		end
		return bonus - math.min(pos, 50)
	end

	-- Subsequence fuzzy match (ordered characters with gap penalty, bounded scan length)
	local t_len = #token
	local h_len = math.min(#haystack, MAX_FUZZY_SCAN_BYTES)
	if t_len == 0 or t_len > h_len then
		return nil
	end
	local h_idx = 1
	local first_pos = 0
	local last_pos = 0
	for t_idx = 1, t_len do
		local tb = string.byte(token, t_idx)
		local found = false
		while h_idx <= h_len do
			if string.byte(haystack, h_idx) == tb then
				if first_pos == 0 then
					first_pos = h_idx
				end
				last_pos = h_idx
				h_idx += 1
				found = true
				break
			end
			h_idx += 1
		end
		if not found then
			return nil
		end
	end
	local span = math.max(t_len, last_pos - first_pos + 1)
	local gaps = span - t_len
	return math.max(1, 40 - math.min(gaps, 39))
end

local function fuzzy_score(haystack: string, tokens: { string }): number?
	local total = 0
	for _, tok in ipairs(tokens) do
		local s = fuzzy_token_score(haystack, tok)
		if s == nil then
			return nil
		end
		total += s
	end
	return total
end

local function rebuild_filtered(state: ClipboardState)
	local q = string.lower(trim(state.query))
	local tokens: { string } = {}
	if q ~= "" then
		for tok in string.gmatch(q, "%S+") do
			table.insert(tokens, tok)
		end
	end

	local out: { ClipboardItem } = {}
	if #tokens == 0 then
		for _, entry in ipairs(state.entries) do
			table.insert(out, entry)
		end
	else
		local scored: { { entry: ClipboardItem, score: number, order: number } } = {}
		for idx, entry in ipairs(state.entries) do
			local sc = fuzzy_score(entry.search_blob, tokens)
			if sc ~= nil then
				table.insert(scored, { entry = entry, score = sc, order = idx })
			end
		end
		table.sort(scored, function(a, b): boolean
			if a.score ~= b.score then
				return a.score > b.score
			end
			return a.order < b.order
		end)
		for _, item in ipairs(scored) do
			table.insert(out, item.entry)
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

local function refresh_entries(state: ClipboardState)
	local ok, raw = pcall(shell.clipboard.list)
	if ok then
		state.entries = normalize_entry_list(raw)
	else
		state.entries = {}
	end
	if #state.entries == 0 then
		state.clear_confirm = false
	end
	rebuild_filtered(state)
end

local function cancel_pending_paste(state: ClipboardState)
	if state.paste_timer_id ~= nil then
		pcall(shell.timer.cancel, state.paste_timer_id)
		state.paste_timer_id = nil
	end
end

local function activate_entry(state: ClipboardState, index: number, allow_auto_paste: boolean)
	if index < 1 or index > #state.filtered then
		return
	end
	local entry = state.filtered[index]
	if entry == nil then
		return
	end

	cancel_pending_paste(state)

	local ok_copy, copy_res = pcall(shell.clipboard.copy_entry, entry.id)
	local copy_succeeded = ok_copy and copy_res ~= false

	state.clear_confirm = false
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, "apply")

	if copy_succeeded and allow_auto_paste and state.active_auto_paste then
		-- Wait 150ms (matching Omarchy's clipboard paste helper) so the exclusive-keyboard
		-- modal finishes unmapping and Hyprland restores keyboard focus to the target window.
		local ok_timer, tid = pcall(shell.timer.after_ms, AUTO_PASTE_DELAY_MS, TOPIC_AUTO_PASTE)
		if ok_timer and type(tid) == "string" and tid ~= "" then
			state.paste_timer_id = tid
		else
			pcall(shell.process.spawn_detached, "hyprctl", { "dispatch", "o.universal_paste" })
		end
	end
end

local function delete_entry_by_id(state: ClipboardState, id: string)
	if id == "" then
		return
	end
	pcall(shell.clipboard.delete, id)

	local next_entries: { ClipboardItem } = {}
	for _, entry in ipairs(state.entries) do
		if entry.id ~= id then
			table.insert(next_entries, entry)
		end
	end
	state.entries = next_entries
	state.clear_confirm = false
	rebuild_filtered(state)
end

local function confirm_clear_all(state: ClipboardState)
	pcall(shell.clipboard.clear)
	state.entries = {}
	state.filtered = {}
	state.selected = 0
	state.clear_confirm = false
end

local function trigger_clear_all(state: ClipboardState)
	if #state.entries == 0 then
		state.clear_confirm = false
		return
	end
	if state.clear_confirm then
		confirm_clear_all(state)
	else
		state.clear_confirm = true
	end
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(ctx: any): ClipboardState
	pcall(shell.clipboard.on_change)
	pcall(shell.on, TOPIC_AUTO_PASTE)
	pcall(shell.ipc.register, "clipboard")
	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil, nil)
	return {
		config = cfg,
		entries = {},
		filtered = {},
		query = "",
		selected = 0,
		clear_confirm = false,
		active_auto_paste = cfg.auto_paste,
		opened = false,
		paste_timer_id = nil,
	}
end

function M.destroy(state: ClipboardState)
	cancel_pending_paste(state)
end

function M.on_config_changed(state: ClipboardState, new_config: any)
	state.config = normalize_config(new_config, state.config)
	state.active_auto_paste = state.config.auto_paste
end

function M.on_open(state: ClipboardState, args: any, _modal_ctx: any): any
	cancel_pending_paste(state)
	local tbl = if type(args) == "table" then args else {}
	state.active_auto_paste = if type(tbl.auto_paste) == "boolean"
		then tbl.auto_paste
		else state.config.auto_paste
	state.query = if type(tbl.query) == "string" then tbl.query else ""
	state.selected = 1
	state.clear_confirm = false
	state.opened = true

	refresh_entries(state)
	return { cancel = false }
end

function M.on_close(state: ClipboardState, _reason: string)
	state.opened = false
	state.clear_confirm = false
end

function M.on_event(state: ClipboardState, topic: string, payload: any): boolean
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
	if topic ~= "clipboard.changed" then
		return false
	end
	-- Zero background redraws while modal is closed
	if not state.opened then
		return false
	end

	if type(payload) == "table" then
		state.entries = normalize_entry_list(payload)
	else
		local ok, raw = pcall(shell.clipboard.list)
		if ok then
			state.entries = normalize_entry_list(raw)
		end
	end
	if #state.entries == 0 then
		state.clear_confirm = false
	end
	rebuild_filtered(state)
	return true
end

function M.on_key(state: ClipboardState, ev: any): boolean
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
		if state.clear_confirm then
			state.clear_confirm = false
			return true
		end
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

	if key == "Up" or key == "ArrowUp" or (ctrl and (key == "p" or key == "P")) then
		state.clear_confirm = false
		if count > 0 then
			state.selected = math.max(1, state.selected - 1)
		end
		return true
	elseif key == "Down" or key == "ArrowDown" or (ctrl and (key == "n" or key == "N")) then
		state.clear_confirm = false
		if count > 0 then
			state.selected = math.min(count, state.selected + 1)
		end
		return true
	elseif key == "PageUp" then
		state.clear_confirm = false
		if count > 0 then
			state.selected = math.max(1, state.selected - PAGE_STEP)
		end
		return true
	elseif key == "PageDown" then
		state.clear_confirm = false
		if count > 0 then
			state.selected = math.min(count, state.selected + PAGE_STEP)
		end
		return true
	elseif key == "Home" then
		state.clear_confirm = false
		if count > 0 then
			state.selected = 1
		end
		return true
	elseif key == "End" then
		state.clear_confirm = false
		if count > 0 then
			state.selected = count
		end
		return true
	elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
		if state.clear_confirm then
			confirm_clear_all(state)
		elseif count > 0 then
			activate_entry(state, state.selected, not shift)
		end
		return true
	elseif key == "Delete" or key == "KP_Delete" or (ctrl and (key == "d" or key == "D")) then
		if shift and (key == "Delete" or key == "KP_Delete") then
			trigger_clear_all(state)
		elseif count > 0 and state.selected >= 1 and state.selected <= count then
			delete_entry_by_id(state, state.filtered[state.selected].id)
		end
		return true
	elseif key == "Backspace" then
		state.clear_confirm = false
		if state.query ~= "" then
			state.query = pop_utf8_char(state.query)
			state.selected = 1
			rebuild_filtered(state)
		end
		return true
	elseif ctrl and (key == "u" or key == "U") then
		state.clear_confirm = false
		if state.query ~= "" then
			state.query = ""
			state.selected = 1
			rebuild_filtered(state)
		end
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		state.clear_confirm = false
		state.query = state.query .. text
		state.selected = 1
		rebuild_filtered(state)
		return true
	end

	return false
end

function M.on_action(state: ClipboardState, action_id: string, payload: any)
	if action_id == "select_entry" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			state.selected = math.clamp(idx, 1, math.max(1, #state.filtered))
			activate_entry(state, idx, true)
		end
	elseif action_id == "copy_only" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			activate_entry(state, idx, false)
		elseif state.selected >= 1 and state.selected <= #state.filtered then
			activate_entry(state, state.selected, false)
		end
	elseif action_id == "delete_entry" then
		if type(payload) == "table" then
			if type(payload.id) == "string" and payload.id ~= "" then
				delete_entry_by_id(state, payload.id)
			elseif type(payload.index) == "number" then
				local idx = math.floor(payload.index)
				if idx >= 1 and idx <= #state.filtered then
					delete_entry_by_id(state, state.filtered[idx].id)
				end
			end
		end
	elseif action_id == "clear_all" then
		trigger_clear_all(state)
	elseif action_id == "cancel_clear" then
		state.clear_confirm = false
	elseif action_id == "clear_query" then
		state.query = ""
		state.selected = 1
		rebuild_filtered(state)
	elseif action_id == "close" then
		state.opened = false
		state.clear_confirm = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
	elseif action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID)
	end
end

function M.render_bar(state: ClipboardState, _monitor_ctx: any): any
	return ui.row({
		key = "clipboard-bar-widget",
		align = "center",
		padding = { h = 6 },
		tooltip = "Clipboard History",
		on_press = ui.action("toggle_modal"),
	}, {
		ui.icon({
			key = "clipboard-bar-icon",
			glyph = "󰅌",
			size = 14,
			color = if state.opened then "accent" else "bar.fg",
		}),
	})
end

function M.on_ipc(state: ClipboardState, action: string, args: any): any
	if action == "ping" then
		return "ok"
	elseif action == "state" then
		local cur = if state.selected >= 1 and state.selected <= #state.filtered
			then state.filtered[state.selected]
			else nil
		return {
			opened = state.opened,
			count = #state.entries,
			filtered = #state.filtered,
			query = state.query,
			selected = state.selected,
			selected_id = if cur ~= nil then cur.id else nil,
			selected_type = if cur ~= nil then cur.entry_type else nil,
			clear_confirm = state.clear_confirm,
			auto_paste = state.active_auto_paste,
		}
	elseif action == "open" then
		local open_args = if type(args) == "table" and type(args[1]) == "table" then args[1] else nil
		pcall(shell.ui.open_modal, MODAL_ID, open_args)
		return "ok"
	elseif action == "toggle" then
		local open_args = if type(args) == "table" and type(args[1]) == "table" then args[1] else nil
		pcall(shell.ui.toggle_modal, MODAL_ID, open_args)
		return "ok"
	end
	return "error: unknown action '" .. action .. "'"
end

--------------------------------------------------------------------------------
-- Declarative Modal Renderer
--------------------------------------------------------------------------------

function M.render_modal(state: ClipboardState, modal_ctx: any): any
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local item_radius = math.min(radius, 8)
	local decode_px = state.config.decode_max_px
	local has_query = state.query ~= ""
	local total = #state.filtered

	-- Top search bar + 2-click Clear All button
	local header_children: { any } = {
		ui.row({
			key = "clipboard-search-bar",
			flex = 1,
			min_width = 0,
			bg = "surface.raised",
			border_color = if has_query then "accent" else "border",
			border_width = 1,
			radius = item_radius,
			padding = { v = 8, h = 12 },
			gap = 8,
			align = "center",
		}, {
			ui.text("", {
				key = "clipboard-search-icon",
				color = if has_query then "accent" else "text.muted",
				font_size = 13,
			}),
			ui.text(if has_query then state.query else "Search clipboard history...", {
				key = "clipboard-search-query",
				flex = 1,
				color = if has_query then "text.strong" else "text.muted",
				font_size = 14,
				ellipsize = true,
			}),
			ui.text(tostring(total), {
				key = "clipboard-match-count",
				color = "text.muted",
				font_size = 11,
			}),
		}),
	}

	if #state.entries > 0 then
		if state.clear_confirm then
			table.insert(
				header_children,
				ui.button({
					key = "clipboard-clear-cancel-btn",
					label = "Cancel",
					variant = "ghost",
					padding = { v = 7, h = 10 },
					font_size = 12,
					on_press = ui.action("cancel_clear"),
				})
			)
		end
		table.insert(
			header_children,
			ui.button({
				key = "clipboard-clear-all-btn",
				label = if state.clear_confirm then "Confirm clear?" else "Clear all",
				variant = if state.clear_confirm then "danger" else "ghost",
				padding = { v = 7, h = 12 },
				font_size = 12,
				on_press = ui.action("clear_all"),
			})
		)
	end

	local header = ui.row({
		key = "clipboard-header",
		width = 650,
		align = "center",
		gap = 8,
	}, header_children)

	-- Body: either empty state or list + preview split
	local body: any
	if total == 0 then
		body = ui.col({
			key = "clipboard-empty",
			height = 300,
			align = "center",
			justify = "center",
			gap = 8,
		}, {
			ui.text("󰅌", {
				key = "clipboard-empty-icon",
				color = "text.muted",
				font_size = 30,
			}),
			ui.text(
				if has_query
					then string.format('No clipboard entries matching "%s"', state.query)
					else "Clipboard history is empty",
				{
					key = "clipboard-empty-label",
					color = "text.muted",
					font_size = 13,
				}
			),
		})
	else
		local sel = math.clamp(state.selected, 1, total)
		local max_vis = state.config.max_visible
		local start_idx = 1
		local end_idx = total
		if total > max_vis then
			start_idx = math.max(1, math.min(sel - math.floor(max_vis / 2), total - max_vis + 1))
			end_idx = math.min(total, start_idx + max_vis - 1)
		end

		local row_nodes: { any } = {}
		for idx = start_idx, end_idx do
			local entry = state.filtered[idx]
			local is_sel = idx == sel
			local row_children: { any } = {}

			if entry.entry_type == "image" then
				if math.abs(idx - sel) <= MAX_THUMB_WINDOW_RADIUS then
					table.insert(
						row_children,
						ui.image({
							key = "clipboard-thumb:" .. entry.id,
							source = entry.path,
							width = 48,
							height = 48,
							fit = "cover",
							decode_width = THUMB_DECODE_PX,
							decode_height = THUMB_DECODE_PX,
							placeholder_bg = "surface.opaque",
							radius = math.min(item_radius, 6),
						})
					)
				else
					table.insert(
						row_children,
						ui.box({
							key = "clipboard-thumb-placeholder:" .. entry.id,
							width = 48,
							height = 48,
							align = "center",
							justify = "center",
							bg = "surface.opaque",
							radius = math.min(item_radius, 6),
						}, {
							ui.icon({
								glyph = "image",
								size = 18,
								color = "text.muted",
							}),
						})
					)
				end
			end

			table.insert(
				row_children,
				ui.col({
					key = "clipboard-row-text:" .. entry.id,
					flex = 1,
					min_width = 0,
					gap = 2,
				}, {
					ui.text(entry.preview, {
						key = "clipboard-row-preview:" .. entry.id,
						color = "text.strong",
						font_size = 13,
						font_weight = if is_sel then "semibold" else "normal",
						ellipsize = true,
					}),
					ui.text(entry.meta_label, {
						key = "clipboard-row-meta:" .. entry.id,
						color = "text.muted",
						font_size = 11,
						ellipsize = true,
					}),
				})
			)

			table.insert(
				row_children,
				ui.button({
					key = "clipboard-row-delete:" .. entry.id,
					label = "✕",
					variant = "ghost",
					padding = { v = 4, h = 7 },
					font_size = 11,
					tooltip = "Delete entry",
					on_press = ui.action("delete_entry", { id = entry.id, index = idx }),
				})
			)

			table.insert(
				row_nodes,
				ui.row({
					key = "clipboard-row:" .. tostring(idx) .. ":" .. entry.id,
					width = 358,
					align = "center",
					gap = 10,
					padding = { v = 8, h = 10 },
					radius = item_radius,
					bg = if is_sel then "accent.bg" else "surface.raised",
					border_color = if is_sel then "accent" else "border",
					border_width = if is_sel then 1.5 else 0,
					hover_bg = if is_sel then "accent.bg" else "hover",
					on_press = ui.action("select_entry", { index = idx }),
				}, row_children)
			)
		end

		local list_pane = ui.scroll({
			key = "clipboard-list-scroll",
			width = 374,
			axis = "vertical",
			max_height = 380,
			clip = true,
			padding = { right = 16, bottom = 4 },
			gap = 6,
		}, row_nodes)

		-- Right preview pane for the selected entry
		local active = state.filtered[sel]
		local preview_children: { any } = {}
		if active.entry_type == "image" then
			table.insert(
				preview_children,
				ui.image({
					key = "clipboard-preview-image:" .. active.id,
					source = active.path,
					width = 240,
					height = 200,
					fit = "cover",
					decode_width = decode_px,
					decode_height = decode_px,
					placeholder_bg = "surface.opaque",
					radius = item_radius,
				})
			)
			table.insert(
				preview_children,
				ui.text(active.preview, {
					key = "clipboard-preview-img-title",
					color = "text.strong",
					font_size = 12,
					font_weight = "medium",
					ellipsize = true,
				})
			)
			table.insert(
				preview_children,
				ui.text(active.meta_label, {
					key = "clipboard-preview-img-meta",
					color = "text.muted",
					font_size = 11,
					ellipsize = true,
				})
			)
		else
			local detail_text = utf8_truncate(active.text, MAX_DETAIL_CHARS)
			table.insert(
				preview_children,
				ui.scroll({
					key = "clipboard-preview-text-scroll",
					width = 238,
					axis = "vertical",
					max_height = 310,
					clip = true,
					padding = { right = 14, bottom = 4 },
				}, {
					ui.text(detail_text, {
						key = "clipboard-preview-text-body",
						color = "text.strong",
						font_size = 12,
						wrap = true,
					}),
				})
			)
			table.insert(
				preview_children,
				ui.text(active.meta_label, {
					key = "clipboard-preview-text-meta",
					color = "text.muted",
					font_size = 11,
				})
			)
		end

		local preview_pane = ui.col({
			key = "clipboard-preview-pane",
			width = 264,
			max_height = 380,
			padding = 12,
			radius = item_radius,
			bg = "surface.raised",
			border_color = "border",
			border_width = 1,
			gap = 8,
		}, preview_children)

		body = ui.row({
			key = "clipboard-split",
			width = 650,
			gap = 12,
			align = "stretch",
		}, {
			list_pane,
			preview_pane,
		})
	end

	-- Footer
	local footer_hint = if state.clear_confirm
		then "Click Confirm clear? again or press Enter to clear all · Esc cancel"
		else "Enter paste · Shift+Enter copy · Del remove · Esc close"

	local footer = ui.row({
		key = "clipboard-footer",
		width = 650,
		align = "center",
		justify = "space-between",
		padding = { top = 4 },
		gap = 8,
	}, {
		ui.text(footer_hint, {
			key = "clipboard-footer-hint",
			color = if state.clear_confirm then "danger" else "text.muted",
			font_size = 11,
			flex = 1,
			min_width = 0,
			ellipsize = true,
		}),
		ui.text(
			if #state.entries == 1 then "1 item" else (tostring(#state.entries) .. " items"),
			{
				key = "clipboard-footer-total",
				color = "text.muted",
				font_size = 11,
			}
		),
	})

	return ui.col({
		key = "runeshell-clipboard-modal",
		width = 650,
		gap = 10,
	}, {
		header,
		body,
		ui.separator({ key = "clipboard-footer-sep", width = 650 }),
		footer,
	})
end

return M
