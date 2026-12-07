--!strict
-- omarchy.background-picker/init.luau
-- Standalone modal Background Picker with pure widescreen 16:9 Rune-spring coverflow carousel.

local Card = require("card")
local Carousel = require("carousel")

type BackgroundEntry = Card.BackgroundEntry
type BackgroundPickerState = Card.BackgroundPickerState

local MODAL_ID = "omarchy.background-picker"
local PREFETCH_RADIUS = 4
local PREFETCH_MAX_PX = 960
local LARGE_IMAGE_BYTES = 1048576
local THUMB_FALLBACK_TOPIC = "thumb_fallback"
local THUMB_FALLBACK_DELAY_MS = 600

local M = {}

local function cancel_fallback_timer(state: BackgroundPickerState)
	if state.fallback_timer_id ~= nil then
		pcall(shell.timer.cancel, state.fallback_timer_id)
		state.fallback_timer_id = nil
	end
end

local function schedule_fallback_timer(state: BackgroundPickerState)
	if state.fallback_timer_id ~= nil then
		return
	end
	local ok, tid = pcall(shell.timer.after_ms, THUMB_FALLBACK_DELAY_MS, THUMB_FALLBACK_TOPIC)
	if ok and type(tid) == "string" and tid ~= "" then
		state.fallback_timer_id = tid
	end
end

local function mark_visible_direct_fallback(state: BackgroundPickerState)
	local total = #state.backgrounds
	if total == 0 or state.selected < 1 or state.selected > total then
		return
	end
	local first_idx = math.max(1, state.selected - PREFETCH_RADIUS)
	local last_idx = math.min(total, state.selected + PREFETCH_RADIUS)
	for idx = first_idx, last_idx do
		local entry = state.backgrounds[idx]
		if
			entry.is_video ~= true
			and (entry.thumbnail_path == nil or entry.thumbnail_path == "")
			and entry.file_size ~= nil
			and entry.file_size > LARGE_IMAGE_BYTES
		then
			state.allow_direct_fallback[entry.path] = true
		end
	end
end

local function resolve_diffuse_backdrop(cfg: any): boolean
	if type(cfg) == "table" and type(cfg.diffuse_backdrop) == "boolean" then
		return cfg.diffuse_backdrop
	end
	return true
end

local function normalize_backgrounds(raw: any): { BackgroundEntry }
	local out: { BackgroundEntry } = {}
	if type(raw) ~= "table" then
		return out
	end
	for _, item in ipairs(raw) do
		if type(item) == "table" and type(item.path) == "string" and item.path ~= "" then
			table.insert(out, {
				path = item.path,
				filename = if type(item.filename) == "string" then item.filename else "",
				label = if type(item.label) == "string" then item.label else "",
				theme_slug = if type(item.theme_slug) == "string" then item.theme_slug else "",
				is_user = item.is_user == true,
				is_video = item.is_video == true,
				is_active = item.is_active == true,
				thumbnail_path = if type(item.thumbnail_path) == "string" and item.thumbnail_path ~= ""
					then item.thumbnail_path
					else nil,
				width = if type(item.width) == "number" then item.width else nil,
				height = if type(item.height) == "number" then item.height else nil,
				file_size = if type(item.file_size) == "number" then item.file_size else nil,
			})
		end
	end
	return out
end

local function fetch_backgrounds(opts: { [string]: any }): { BackgroundEntry }
	local ok, result = pcall(shell.theme.backgrounds, opts)
	if ok then
		return normalize_backgrounds(result)
	end
	return {}
end

local function find_index_by_path(list: { BackgroundEntry }, path: string?): number?
	if path == nil or path == "" then
		return nil
	end
	for i, entry in ipairs(list) do
		if entry.path == path then
			return i
		end
	end
	return nil
end

local function find_active_index(list: { BackgroundEntry }): number
	for i, entry in ipairs(list) do
		if entry.is_active == true then
			return i
		end
	end
	return if #list > 0 then 1 else 0
end

local function current_entry(state: BackgroundPickerState): BackgroundEntry?
	if state.selected >= 1 and state.selected <= #state.backgrounds then
		return state.backgrounds[state.selected]
	end
	return nil
end

local function prefetch_window(state: BackgroundPickerState)
	local total = #state.backgrounds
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
		local entry = state.backgrounds[idx]
		local path = entry.path
		if path ~= "" and not seen[path] then
			seen[path] = true
			table.insert(paths, path)
			if
				entry.is_video ~= true
				and (entry.thumbnail_path == nil or entry.thumbnail_path == "")
				and entry.file_size ~= nil
				and entry.file_size > LARGE_IMAGE_BYTES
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

local function step_selection(state: BackgroundPickerState, delta: number)
	local total = #state.backgrounds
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

local function apply_selected(state: BackgroundPickerState, keep_open: boolean)
	local entry = current_entry(state)
	if entry == nil then
		return
	end
	pcall(shell.theme.set_background, entry.path)
	if not keep_open then
		pcall(shell.ui.close_modal, MODAL_ID, "apply")
	end
end

function M.init(ctx: any): BackgroundPickerState
	shell.on("background.changed")
	shell.on("theme.changed")
	shell.on("theme.catalog_changed")
	shell.on("theme.thumbnail_ready")
	shell.on(THUMB_FALLBACK_TOPIC)

	local opts: { [string]: any } = {}
	local backgrounds = fetch_backgrounds(opts)
	return {
		backgrounds = backgrounds,
		selected = find_active_index(backgrounds),
		query_opts = opts,
		drag_start_index = nil,
		last_hero_w = 640,
		diffuse_backdrop = resolve_diffuse_backdrop(if type(ctx) == "table" then ctx.config else nil),
		allow_direct_fallback = {},
		fallback_timer_id = nil,
	}
end

function M.on_config_changed(state: BackgroundPickerState, new_config: any)
	state.diffuse_backdrop = resolve_diffuse_backdrop(new_config)
end

function M.on_open(state: BackgroundPickerState, args: any, _modal_ctx: any): any
	local opts: { [string]: any } = {}
	if type(args) == "table" then
		if type(args.theme) == "string" and args.theme ~= "" then
			opts.theme = args.theme
		end
		if args.all_themes == true then
			opts.all_themes = true
		end
	end
	cancel_fallback_timer(state)
	state.allow_direct_fallback = {}
	state.query_opts = opts
	state.backgrounds = fetch_backgrounds(opts)
	state.selected = find_active_index(state.backgrounds)
	state.drag_start_index = nil

	prefetch_window(state)
	return { cancel = false }
end

function M.on_close(state: BackgroundPickerState, _reason: string)
	cancel_fallback_timer(state)
	state.allow_direct_fallback = {}
	state.drag_start_index = nil
end

function M.destroy(state: BackgroundPickerState)
	cancel_fallback_timer(state)
end

function M.render_modal(state: BackgroundPickerState, modal_ctx: any): any
	return Carousel.render(state, modal_ctx)
end

function M.on_key(state: BackgroundPickerState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end

	local key = if type(ev.key) == "string" then ev.key else ""
	local shift = ev.shift == true

	if key == "Escape" or key == "Esc" then
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return true
	elseif key == "ArrowLeft" or key == "Left" then
		step_selection(state, -1)
		return true
	elseif key == "ArrowRight" or key == "Right" then
		step_selection(state, 1)
		return true
	elseif key == "Tab" then
		step_selection(state, if shift then -1 else 1)
		return true
	elseif key == "Home" then
		if #state.backgrounds > 0 and state.selected ~= 1 then
			state.selected = 1
			prefetch_window(state)
		end
		return true
	elseif key == "End" then
		if #state.backgrounds > 0 and state.selected ~= #state.backgrounds then
			state.selected = #state.backgrounds
			prefetch_window(state)
		end
		return true
	elseif key == "Enter" or key == "Return" then
		apply_selected(state, shift)
		return true
	end

	return false
end

function M.on_action(state: BackgroundPickerState, action_id: string, payload: any)
	if action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID)
		return
	elseif action_id == "close_picker" then
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return
	elseif action_id == "select_card" then
		if type(payload) ~= "table" or type(payload.index) ~= "number" then
			return
		end
		local idx = math.floor(payload.index)
		if idx < 1 or idx > #state.backgrounds then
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
			local idx = math.clamp(math.floor(payload.index), 1, math.max(1, #state.backgrounds))
			if #state.backgrounds > 0 and idx ~= state.selected then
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
			if start_idx ~= nil and type(payload.dx) == "number" and #state.backgrounds > 0 then
				local threshold = math.max(72, math.floor(state.last_hero_w * 0.22))
				local ratio = payload.dx / threshold
				local offset = if ratio >= 0 then math.floor(ratio + 0.5) else math.ceil(ratio - 0.5)
				local target = math.clamp(start_idx - offset, 1, #state.backgrounds)
				if target ~= state.selected then
					state.selected = target
					prefetch_window(state)
				end
			end
		elseif phase == "up" then
			local start_idx = state.drag_start_index
			if payload.cancelled == true and start_idx ~= nil and #state.backgrounds > 0 then
				local reverted = math.clamp(start_idx, 1, #state.backgrounds)
				if reverted ~= state.selected then
					state.selected = reverted
					prefetch_window(state)
				end
			end
			state.drag_start_index = nil
		end
	end
end

function M.on_event(state: BackgroundPickerState, topic: string, payload: any)
	if topic == "background.changed" or topic == "theme.changed" or topic == "theme.catalog_changed" then
		local cur = current_entry(state)
		state.backgrounds = fetch_backgrounds(state.query_opts)
		local kept = find_index_by_path(state.backgrounds, if cur then cur.path else nil)
		if kept ~= nil then
			state.selected = kept
		else
			state.selected = find_active_index(state.backgrounds)
		end
		prefetch_window(state)
	elseif topic == "theme.thumbnail_ready" then
		if
			type(payload) == "table"
			and type(payload.source_path) == "string"
			and type(payload.thumbnail_path) == "string"
		then
			for _, entry in ipairs(state.backgrounds) do
				if entry.path == payload.source_path then
					entry.thumbnail_path = payload.thumbnail_path
				end
			end
		else
			local cur = current_entry(state)
			state.backgrounds = fetch_backgrounds(state.query_opts)
			local kept = find_index_by_path(state.backgrounds, if cur then cur.path else nil)
			state.selected = if kept ~= nil then kept else find_active_index(state.backgrounds)
		end
	elseif topic == THUMB_FALLBACK_TOPIC then
		state.fallback_timer_id = nil
		mark_visible_direct_fallback(state)
	end
end

function M.render_bar(_state: BackgroundPickerState, _monitor_ctx: any): any
	return ui.row({
		key = "background-picker-bar-widget",
		align = "center",
		padding = { h = 6 },
		tooltip = "Background Picker",
		on_press = ui.action("toggle_modal"),
	}, {
		ui.icon({
			key = "background-picker-bar-icon",
			glyph = "󰸉",
			size = 14,
			color = "bar.fg",
		}),
	})
end

return M
