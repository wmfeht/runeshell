--!strict
-- omarchy.theme-picker/init.luau
-- Standalone modal Theme Picker with Rune-spring coverflow carousel, on-demand
-- type-to-filter, Space live color preview, and inline user-theme delete confirmation.

local Card = require("card")
local Carousel = require("carousel")

type ThemeEntry = Card.ThemeEntry
type ThemePickerState = Card.ThemePickerState

local MODAL_ID = "omarchy.theme-picker"
local PREFETCH_RADIUS = 4
local PREFETCH_MAX_PX = 960
local LARGE_IMAGE_BYTES = 1048576
local THUMB_FALLBACK_TOPIC = "thumb_fallback"
local THUMB_FALLBACK_DELAY_MS = 600

local M = {}

local function cancel_fallback_timer(state: ThemePickerState)
	if state.fallback_timer_id ~= nil then
		pcall(shell.timer.cancel, state.fallback_timer_id)
		state.fallback_timer_id = nil
	end
end

local function schedule_fallback_timer(state: ThemePickerState)
	if state.fallback_timer_id ~= nil then
		return
	end
	local ok, tid = pcall(shell.timer.after_ms, THUMB_FALLBACK_DELAY_MS, THUMB_FALLBACK_TOPIC)
	if ok and type(tid) == "string" and tid ~= "" then
		state.fallback_timer_id = tid
	end
end

local function mark_visible_direct_fallback(state: ThemePickerState)
	local total = #state.filtered
	if total == 0 or state.selected < 1 or state.selected > total then
		return
	end
	local first_idx = math.max(1, state.selected - PREFETCH_RADIUS)
	local last_idx = math.min(total, state.selected + PREFETCH_RADIUS)
	for idx = first_idx, last_idx do
		local entry = state.filtered[idx]
		local path = entry.preview_path
		if
			type(path) == "string"
			and path ~= ""
			and (entry.thumbnail_path == nil or entry.thumbnail_path == "")
			and entry.preview_file_size ~= nil
			and entry.preview_file_size > LARGE_IMAGE_BYTES
		then
			state.allow_direct_fallback[path] = true
		end
	end
end

local function resolve_diffuse_backdrop(cfg: any): boolean
	if type(cfg) == "table" and type(cfg.diffuse_backdrop) == "boolean" then
		return cfg.diffuse_backdrop
	end
	return true
end

local function normalize_theme_list(raw: any): { ThemeEntry }
	local out: { ThemeEntry } = {}
	if type(raw) ~= "table" then
		return out
	end
	for _, item in ipairs(raw) do
		if type(item) == "table" and type(item.slug) == "string" and item.slug ~= "" then
			local palette = if type(item.palette) == "table" then item.palette else {}
			table.insert(out, {
				slug = item.slug,
				name = if type(item.name) == "string" and item.name ~= "" then item.name else item.slug,
				dir = if type(item.dir) == "string" then item.dir else "",
				is_user = item.is_user == true,
				is_stock = item.is_stock == true,
				deletable = item.deletable == true,
				is_active = item.is_active == true,
				is_light = item.is_light == true,
				preview_path = if type(item.preview_path) == "string" and item.preview_path ~= ""
					then item.preview_path
					else nil,
				preview_file_size = if type(item.preview_file_size) == "number"
					then item.preview_file_size
					else nil,
				thumbnail_path = if type(item.thumbnail_path) == "string" and item.thumbnail_path ~= ""
					then item.thumbnail_path
					else nil,
				background_count = if type(item.background_count) == "number" then item.background_count else 0,
				palette = palette,
			})
		end
	end
	return out
end

local function fetch_themes(): { ThemeEntry }
	local ok, result = pcall(shell.theme.list)
	if ok then
		return normalize_theme_list(result)
	end
	return {}
end

local function find_index_by_slug(list: { ThemeEntry }, slug: string?): number?
	if slug == nil or slug == "" then
		return nil
	end
	for i, entry in ipairs(list) do
		if entry.slug == slug then
			return i
		end
	end
	return nil
end

local function find_active_index(list: { ThemeEntry }): number
	for i, entry in ipairs(list) do
		if entry.is_active == true then
			return i
		end
	end
	return if #list > 0 then 1 else 0
end

local function rebuild_filtered(state: ThemePickerState, preferred_slug: string?, prefer_active: boolean)
	local query = string.lower(state.filter)
	local filtered: { ThemeEntry } = {}

	if query == "" then
		for _, entry in ipairs(state.themes) do
			table.insert(filtered, entry)
		end
	else
		for _, entry in ipairs(state.themes) do
			local name_l = string.lower(entry.name)
			local slug_l = string.lower(entry.slug)
			if string.find(name_l, query, 1, true) ~= nil or string.find(slug_l, query, 1, true) ~= nil then
				table.insert(filtered, entry)
			end
		end
	end

	state.filtered = filtered
	if #filtered == 0 then
		state.selected = 0
		return
	end

	local kept = find_index_by_slug(filtered, preferred_slug)
	if kept ~= nil then
		state.selected = kept
	elseif prefer_active then
		state.selected = find_active_index(filtered)
	else
		state.selected = math.clamp(if state.selected > 0 then state.selected else 1, 1, #filtered)
	end
end

local function current_entry(state: ThemePickerState): ThemeEntry?
	if state.selected >= 1 and state.selected <= #state.filtered then
		return state.filtered[state.selected]
	end
	return nil
end

local function prefetch_window(state: ThemePickerState)
	local total = #state.filtered
	if total == 0 or state.selected < 1 or state.selected > total then
		return
	end

	local paths: { string } = {}
	local seen: { [string]: boolean } = {}
	local needs_fallback = false
	local function push_idx(idx: number)
		if idx < 1 or idx > total then
			return
		end
		local entry = state.filtered[idx]
		local path = entry.preview_path
		if type(path) == "string" and path ~= "" and not seen[path] then
			seen[path] = true
			table.insert(paths, path)
			if
				(entry.thumbnail_path == nil or entry.thumbnail_path == "")
				and entry.preview_file_size ~= nil
				and entry.preview_file_size > LARGE_IMAGE_BYTES
				and state.allow_direct_fallback[path] ~= true
			then
				needs_fallback = true
			end
		end
	end

	-- Prioritize [active, active+1, active-1, active+2, active-2, ...]
	push_idx(state.selected)
	for offset = 1, PREFETCH_RADIUS do
		push_idx(state.selected + offset)
		push_idx(state.selected - offset)
	end

	if #paths > 0 then
		pcall(shell.theme.prefetch_thumbnails, paths, PREFETCH_MAX_PX)
	end
	if needs_fallback then
		schedule_fallback_timer(state)
	end
end

local function revert_preview(state: ThemePickerState)
	if state.preview_active then
		pcall(shell.theme.preview_colors, nil)
		state.preview_active = false
		state.preview_slug = nil
	end
end

local function step_selection(state: ThemePickerState, delta: number)
	local total = #state.filtered
	if total == 0 then
		state.selected = 0
		return
	end
	local next_idx = math.clamp(state.selected + delta, 1, total)
	if next_idx ~= state.selected then
		state.selected = next_idx
		prefetch_window(state)
	end
end

local function apply_selected(state: ThemePickerState, keep_open: boolean)
	local entry = current_entry(state)
	if entry == nil then
		return
	end
	-- Committing the theme supersedes any transient preview
	state.preview_active = false
	state.preview_slug = nil
	pcall(shell.theme.apply, entry.slug)
	if not keep_open then
		pcall(shell.ui.close_modal, MODAL_ID, "apply")
	end
end

local function confirm_delete_now(state: ThemePickerState)
	local target = state.confirm_delete
	if target == nil then
		return
	end
	local slug = target.slug
	state.confirm_delete = nil
	state.confirm_choice = "cancel"
	if state.preview_active and state.preview_slug == slug then
		revert_preview(state)
	end
	pcall(shell.theme.remove, slug)

	-- Refresh catalog immediately so the removed theme disappears even before fs_watch fires
	local prev_idx = state.selected
	state.themes = fetch_themes()
	-- Remove locally if mock/host still returns stale list synchronously
	local filtered_themes: { ThemeEntry } = {}
	for _, entry in ipairs(state.themes) do
		if entry.slug ~= slug then
			table.insert(filtered_themes, entry)
		end
	end
	state.themes = filtered_themes
	rebuild_filtered(state, nil, false)
	if #state.filtered > 0 then
		state.selected = math.clamp(prev_idx, 1, #state.filtered)
		prefetch_window(state)
	end
end

local function pop_utf8_char(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local i = len
	while i > 1 do
		local b = string.byte(s, i)
		-- UTF-8 continuation bytes are 10xxxxxx (0x80..0xBF)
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

function M.init(ctx: any): ThemePickerState
	shell.on("theme.changed")
	shell.on("theme.catalog_changed")
	shell.on("theme.thumbnail_ready")
	shell.on(THUMB_FALLBACK_TOPIC)

	local themes = fetch_themes()
	local state: ThemePickerState = {
		themes = themes,
		filtered = {},
		selected = 0,
		filter = "",
		preview_active = false,
		preview_slug = nil,
		confirm_delete = nil,
		confirm_choice = "cancel",
		drag_start_index = nil,
		last_hero_w = 520,
		diffuse_backdrop = resolve_diffuse_backdrop(if type(ctx) == "table" then ctx.config else nil),
		allow_direct_fallback = {},
		fallback_timer_id = nil,
	}
	rebuild_filtered(state, nil, true)
	return state
end

function M.on_config_changed(state: ThemePickerState, new_config: any)
	state.diffuse_backdrop = resolve_diffuse_backdrop(new_config)
end

function M.on_open(state: ThemePickerState, args: any, _modal_ctx: any): any
	cancel_fallback_timer(state)
	state.allow_direct_fallback = {}
	state.themes = fetch_themes()
	state.filter = if type(args) == "table" and type(args.filter) == "string" then args.filter else ""
	state.confirm_delete = nil
	state.confirm_choice = "cancel"
	state.preview_active = false
	state.preview_slug = nil
	state.drag_start_index = nil

	rebuild_filtered(state, nil, true)
	prefetch_window(state)
	return { cancel = false }
end

function M.on_close(state: ThemePickerState, _reason: string)
	cancel_fallback_timer(state)
	state.allow_direct_fallback = {}
	revert_preview(state)
	state.confirm_delete = nil
	state.confirm_choice = "cancel"
	state.drag_start_index = nil
end

function M.destroy(state: ThemePickerState)
	cancel_fallback_timer(state)
end

function M.render_modal(state: ThemePickerState, modal_ctx: any): any
	return Carousel.render(state, modal_ctx)
end

function M.on_key(state: ThemePickerState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end

	local key = if type(ev.key) == "string" then ev.key else ""
	local text = if type(ev.text) == "string" then ev.text else nil
	local shift = ev.shift == true
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	-- Inline delete confirmation captures all keys while open
	if state.confirm_delete ~= nil then
		if key == "Escape" or key == "Esc" then
			state.confirm_delete = nil
			state.confirm_choice = "cancel"
			return true
		elseif
			key == "ArrowLeft"
			or key == "Left"
			or key == "ArrowRight"
			or key == "Right"
			or key == "Tab"
		then
			state.confirm_choice = if state.confirm_choice == "cancel" then "delete" else "cancel"
			return true
		elseif key == "Enter" or key == "Return" or key == "Space" or key == " " then
			if state.confirm_choice == "delete" then
				confirm_delete_now(state)
			else
				state.confirm_delete = nil
				state.confirm_choice = "cancel"
			end
			return true
		end
		return true
	end

	if key == "Escape" or key == "Esc" then
		if state.filter ~= "" then
			local cur = current_entry(state)
			state.filter = ""
			rebuild_filtered(state, if cur then cur.slug else nil, cur == nil)
			prefetch_window(state)
			return true
		end
		revert_preview(state)
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return true
	end

	if key == "ArrowLeft" or key == "Left" then
		step_selection(state, -1)
		return true
	elseif key == "ArrowRight" or key == "Right" then
		step_selection(state, 1)
		return true
	elseif key == "Tab" then
		step_selection(state, if shift then -1 else 1)
		return true
	elseif key == "Home" then
		if #state.filtered > 0 and state.selected ~= 1 then
			state.selected = 1
			prefetch_window(state)
		end
		return true
	elseif key == "End" then
		if #state.filtered > 0 and state.selected ~= #state.filtered then
			state.selected = #state.filtered
			prefetch_window(state)
		end
		return true
	elseif key == "Enter" or key == "Return" then
		apply_selected(state, shift)
		return true
	elseif key == "Backspace" then
		if state.filter ~= "" then
			local cur = current_entry(state)
			state.filter = pop_utf8_char(state.filter)
			rebuild_filtered(state, if cur then cur.slug else nil, false)
			prefetch_window(state)
		end
		return true
	elseif key == "Delete" then
		local cur = current_entry(state)
		if cur ~= nil and cur.deletable == true then
			state.confirm_delete = cur
			state.confirm_choice = "cancel"
		end
		return true
	end

	-- Space toggles live color preview when filter is empty; inside an active filter it types a space
	local is_space = (key == "Space" or key == " " or text == " ")
	if is_space and not ctrl and not alt and not super_mod and state.filter == "" then
		local cur = current_entry(state)
		if cur ~= nil then
			if state.preview_active and state.preview_slug == cur.slug then
				revert_preview(state)
			else
				pcall(shell.theme.preview_colors, cur.slug)
				state.preview_active = true
				state.preview_slug = cur.slug
			end
		end
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		local cur = current_entry(state)
		state.filter = state.filter .. text
		rebuild_filtered(state, if cur then cur.slug else nil, false)
		prefetch_window(state)
		return true
	end

	return false
end

function M.on_action(state: ThemePickerState, action_id: string, payload: any)
	if action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID)
		return
	elseif action_id == "confirm_delete_cancel" then
		state.confirm_delete = nil
		state.confirm_choice = "cancel"
		return
	elseif action_id == "confirm_delete_apply" then
		confirm_delete_now(state)
		return
	end

	-- Ignore carousel pointer actions while delete confirmation is open
	if state.confirm_delete ~= nil then
		return
	end

	if action_id == "select_card" then
		if type(payload) ~= "table" or type(payload.index) ~= "number" then
			return
		end
		local idx = math.floor(payload.index)
		if idx < 1 or idx > #state.filtered then
			return
		end
		if idx == state.selected then
			apply_selected(state, false)
		else
			state.selected = idx
			prefetch_window(state)
		end
	elseif action_id == "select_dot" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.clamp(math.floor(payload.index), 1, math.max(1, #state.filtered))
			if #state.filtered > 0 and idx ~= state.selected then
				state.selected = idx
				prefetch_window(state)
			end
		end
	elseif action_id == "carousel_wheel" then
		if type(payload) ~= "table" then
			return
		end
		local delta = 0
		if type(payload.step_x) == "number" and payload.step_x ~= 0 then
			delta = payload.step_x
		elseif type(payload.step_y) == "number" and payload.step_y ~= 0 then
			delta = payload.step_y
		elseif type(payload.steps) == "number" and payload.steps ~= 0 then
			delta = payload.steps
		end
		if delta > 0 then
			step_selection(state, 1)
		elseif delta < 0 then
			step_selection(state, -1)
		end
	elseif action_id == "carousel_drag" then
		if type(payload) ~= "table" then
			return
		end
		local phase = payload.phase
		if phase == "down" then
			state.drag_start_index = state.selected
		elseif phase == "move" then
			local start_idx = state.drag_start_index
			if start_idx ~= nil and type(payload.dx) == "number" and #state.filtered > 0 then
				local threshold = math.max(64, math.floor(state.last_hero_w * 0.22))
				local ratio = payload.dx / threshold
				local offset = if ratio >= 0 then math.floor(ratio + 0.5) else math.ceil(ratio - 0.5)
				local target = math.clamp(start_idx - offset, 1, #state.filtered)
				if target ~= state.selected then
					state.selected = target
					prefetch_window(state)
				end
			end
		elseif phase == "up" then
			local start_idx = state.drag_start_index
			if payload.cancelled == true and start_idx ~= nil and #state.filtered > 0 then
				local reverted = math.clamp(start_idx, 1, #state.filtered)
				if reverted ~= state.selected then
					state.selected = reverted
					prefetch_window(state)
				end
			end
			state.drag_start_index = nil
		end
	end
end

function M.on_event(state: ThemePickerState, topic: string, payload: any)
	if topic == "theme.changed" or topic == "theme.catalog_changed" then
		local cur = current_entry(state)
		state.themes = fetch_themes()
		rebuild_filtered(state, if cur then cur.slug else nil, cur == nil)
		prefetch_window(state)
	elseif topic == "theme.thumbnail_ready" then
		if
			type(payload) == "table"
			and type(payload.source_path) == "string"
			and type(payload.thumbnail_path) == "string"
		then
			for _, entry in ipairs(state.themes) do
				if entry.preview_path == payload.source_path then
					entry.thumbnail_path = payload.thumbnail_path
				end
			end
		else
			local cur = current_entry(state)
			state.themes = fetch_themes()
			rebuild_filtered(state, if cur then cur.slug else nil, cur == nil)
		end
	elseif topic == THUMB_FALLBACK_TOPIC then
		state.fallback_timer_id = nil
		mark_visible_direct_fallback(state)
	end
end

function M.render_bar(_state: ThemePickerState, _monitor_ctx: any): any
	return ui.row({
		key = "theme-picker-bar-widget",
		align = "center",
		padding = { h = 6 },
		tooltip = "Theme Picker",
		on_press = ui.action("toggle_modal"),
	}, {
		ui.icon({
			key = "theme-picker-bar-icon",
			glyph = "󰏘",
			size = 14,
			color = "bar.fg",
		}),
	})
end

return M
