--!strict
-- omarchy.workspaces (WI-09)
-- Per-monitor Hyprland workspaces with block-of-10 slots, guest separator,
-- active layout glyph caching, and clamped wheel stepping.

type WorkspaceEntry = {
	id: number,
	name: string,
	windows: number,
	monitor: string,
}

type DisplaySlot = {
	id: number,
	label: string,
	occupied: boolean,
	active: boolean,
	guest: boolean,
}

type State = {
	map_path: string,
	monitor_blocks: { [string]: number },
	workspaces_by_id: { [number]: WorkspaceEntry },
	workspaces_list: { WorkspaceEntry },
	active_by_monitor: { [string]: number },
	layout_cache: { [number]: string },
}

local MAP_TOPIC = "workspaces.map_changed"

local LAYOUT_GLYPHS: { [string]: string } = {
	master = "󰯌",
	dwindle = "󱓻",
	scrolling = "󰝥",
	floating = "󰔶",
}

local NEXT_LAYOUT: { [string]: string } = {
	master = "dwindle",
	dwindle = "scrolling",
	scrolling = "floating",
	floating = "master",
}

local DEFAULT_LAYOUT = "dwindle"

local M = {}

local function trim(s: string): string
	local matched = string.match(s, "^%s*(.-)%s*$")
	return matched or ""
end

local function resolve_state_dir(): string
	local ok, xdg = pcall(shell.fs.xdg_paths)
	if ok and type(xdg) == "table" then
		if type(xdg.state_home) == "string" and xdg.state_home ~= "" then
			return xdg.state_home
		end
		if type(xdg.home) == "string" and xdg.home ~= "" then
			return xdg.home .. "/.local/state"
		end
	end
	return ".local/state"
end

local function resolve_map_path(): string
	return resolve_state_dir() .. "/omarchy/monitors/workspaces"
end

local function resolve_layout_file(ws_id: number): string
	return resolve_state_dir() .. "/omarchy/workspace-layouts/" .. tostring(math.floor(ws_id)) .. ".lua"
end

local function eval_succeeded(ok: boolean, res: any): boolean
	if not ok or res == nil or res == false then
		return false
	end
	if type(res) == "table" then
		if res.ok == false or res.error ~= nil then
			return false
		end
		return true
	end
	if type(res) == "string" then
		local lower = string.lower(trim(res))
		if lower == "" or lower == "ok" or lower == "nil" or lower == "true" then
			return true
		end
		if
			string.find(lower, "error", 1, true) ~= nil
			or string.find(lower, "err:", 1, true) ~= nil
			or string.find(lower, "unknown request", 1, true) ~= nil
			or string.find(lower, "invalid", 1, true) ~= nil
			or string.find(lower, "failed", 1, true) ~= nil
			or string.find(lower, "attempt to", 1, true) ~= nil
			or string.sub(lower, 1, 8) == "[string "
		then
			return false
		end
		return true
	end
	return true
end

local function parse_monitor_blocks(raw: string): { [string]: number }
	local blocks: { [string]: number } = {}
	for line in string.gmatch(raw, "[^\r\n]+") do
		local cleaned = trim(line)
		if cleaned ~= "" and string.sub(cleaned, 1, 1) ~= "#" then
			local block_str, connector = string.match(cleaned, "^([^\t]+)\t([^\t]+)")
			if block_str ~= nil and connector ~= nil then
				local block_num = tonumber(trim(block_str))
				local conn = trim(connector)
				if block_num ~= nil and conn ~= "" then
					blocks[conn] = math.max(0, math.floor(block_num))
				end
			end
		end
	end
	return blocks
end

local function load_monitor_blocks(state: State)
	local ok_exists, exists = pcall(shell.fs.exists, state.map_path)
	if ok_exists and not exists then
		state.monitor_blocks = {}
		return
	end
	local ok_read, content = pcall(shell.fs.read, state.map_path)
	if ok_read and type(content) == "string" then
		state.monitor_blocks = parse_monitor_blocks(content)
	else
		state.monitor_blocks = {}
	end
end

local function refresh_hyprland(state: State)
	local by_id: { [number]: WorkspaceEntry } = {}
	local list: { WorkspaceEntry } = {}
	local ok_ws, ws_data = pcall(shell.hyprland.workspaces)
	if ok_ws and type(ws_data) == "table" then
		for _, item in ipairs(ws_data) do
			if type(item) == "table" and type(item.id) == "number" then
				local entry: WorkspaceEntry = {
					id = item.id,
					name = if type(item.name) == "string" then item.name else tostring(item.id),
					windows = if type(item.windows) == "number" then item.windows else 0,
					monitor = if type(item.monitor) == "string" then item.monitor else "",
				}
				by_id[entry.id] = entry
				table.insert(list, entry)
			end
		end
	end
	state.workspaces_by_id = by_id
	state.workspaces_list = list

	local active_map: { [string]: number } = {}
	local ok_mon, mon_data = pcall(shell.hyprland.monitors)
	if ok_mon and type(mon_data) == "table" then
		for _, mon in ipairs(mon_data) do
			if type(mon) == "table" and type(mon.name) == "string" then
				local active_id: number? = nil
				if type(mon.active_workspace_id) == "number" then
					active_id = mon.active_workspace_id
				elseif type(mon.activeWorkspace) == "table" and type(mon.activeWorkspace.id) == "number" then
					active_id = mon.activeWorkspace.id
				end
				if active_id ~= nil then
					active_map[mon.name] = active_id
				end
			end
		end
	end
	state.active_by_monitor = active_map
end

local function query_layout(state: State, ws_id: number): string
	local cached = state.layout_cache[ws_id]
	if cached ~= nil then
		return cached
	end

	local layout = DEFAULT_LAYOUT
	local ok, out = pcall(shell.process.run, "omarchy-hyprland-workspace-layout-current", { tostring(ws_id) })
	if ok and type(out) == "table" and out.exit_code == 0 and type(out.stdout) == "string" then
		local raw = string.lower(trim(out.stdout))
		if LAYOUT_GLYPHS[raw] ~= nil then
			layout = raw
		end
	end

	state.layout_cache[ws_id] = layout
	return layout
end

local function invalidate_layout_cache(state: State, ws_id: number?)
	if ws_id ~= nil then
		state.layout_cache[ws_id] = nil
	else
		state.layout_cache = {}
	end
end

local function compute_display_slots(state: State, monitor_name: string): ({ DisplaySlot }, { DisplaySlot })
	local block = state.monitor_blocks[monitor_name] or 0
	local base = block * 10
	local active_id = state.active_by_monitor[monitor_name]

	local native: { DisplaySlot } = {}
	for slot = 1, 10 do
		local ws_id = base + slot
		local ws = state.workspaces_by_id[ws_id]
		local occupied = ws ~= nil and ws.windows > 0
		local is_active = active_id == ws_id
		if slot <= 5 or occupied or is_active then
			local label = if slot == 10 then "0" else tostring(slot)
			table.insert(native, {
				id = ws_id,
				label = label,
				occupied = occupied,
				active = is_active,
				guest = false,
			})
		end
	end

	local guests: { DisplaySlot } = {}
	for _, ws in ipairs(state.workspaces_list) do
		if ws.monitor == monitor_name and ws.id > 0 and (ws.id < base + 1 or ws.id > base + 10) then
			table.insert(guests, {
				id = ws.id,
				label = tostring(ws.id),
				occupied = ws.windows > 0,
				active = active_id == ws.id,
				guest = true,
			})
		end
	end
	table.sort(guests, function(a: DisplaySlot, b: DisplaySlot): boolean
		return a.id < b.id
	end)

	return native, guests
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

function M.init(_ctx: any): State
	local map_path = resolve_map_path()
	local state: State = {
		map_path = map_path,
		monitor_blocks = {},
		workspaces_by_id = {},
		workspaces_list = {},
		active_by_monitor = {},
		layout_cache = {},
	}

	pcall(shell.fs.watch, map_path, MAP_TOPIC)

	for _, ev in ipairs({
		"workspacev2",
		"moveworkspacev2",
		"changeworkspaceid",
		"configreloaded",
		"monitoradded",
		"monitorremoved",
		"focusedmon",
		"openwindow",
		"closewindow",
	}) do
		pcall(shell.hyprland.on_event, ev)
	end
	pcall(shell.hyprland.on_change)
	pcall(shell.ipc.register, "omarchy.workspaces")

	load_monitor_blocks(state)
	refresh_hyprland(state)
	return state
end

local function render_slot(state: State, slot: DisplaySlot, monitor_name: string, vertical: boolean, bar_thickness: number): any
	local w = if vertical then bar_thickness else 20
	local h = if vertical then 20 else bar_thickness

	if slot.active then
		local layout = query_layout(state, slot.id)
		local glyph = LAYOUT_GLYPHS[layout] or LAYOUT_GLYPHS[DEFAULT_LAYOUT]
		return ui.bar_icon_button({
			key = "ws-" .. tostring(slot.id),
			glyph = glyph,
			slot = "status",
			active = true,
			opacity = 1.0,
			width = w,
			height = h,
			tooltip = "Workspace " .. tostring(slot.id) .. " (" .. layout .. ")",
			on_press = ui.action("toggle_layout", { id = slot.id, monitor = monitor_name }),
		})
	end

	local opacity = if slot.occupied then 1.0 else 0.5
	return ui.bar_icon_button({
		key = "ws-" .. tostring(slot.id),
		label = slot.label,
		slot = "status",
		active = false,
		opacity = opacity,
		width = w,
		height = h,
		tooltip = "Workspace " .. tostring(slot.id),
		on_press = ui.action("focus_workspace", { id = slot.id, monitor = monitor_name }),
	})
end

function M.render_bar(state: State, monitor_ctx: any): any
	local monitor_name = if type(monitor_ctx) == "table" and type(monitor_ctx.monitor_name) == "string"
		then monitor_ctx.monitor_name
		else "primary"
	local vertical = type(monitor_ctx) == "table" and monitor_ctx.vertical == true
	local bar_thickness = if type(monitor_ctx) == "table" and type(monitor_ctx.bar_thickness) == "number"
		then monitor_ctx.bar_thickness
		else 26

	local native, guests = compute_display_slots(state, monitor_name)
	local children: { any } = {}

	for _, slot in ipairs(native) do
		table.insert(children, render_slot(state, slot, monitor_name, vertical, bar_thickness))
	end

	if #guests > 0 then
		table.insert(
			children,
			ui.box({
				key = "ws-guest-separator",
				width = if vertical then bar_thickness else 6,
				height = if vertical then 6 else bar_thickness,
			})
		)
		for _, slot in ipairs(guests) do
			table.insert(children, render_slot(state, slot, monitor_name, vertical, bar_thickness))
		end
	end

	local container_props = {
		key = "omarchy.workspaces." .. monitor_name,
		gap = 1,
		align = "center",
		on_wheel = ui.action("wheel_step", { monitor = monitor_name }),
	}

	if vertical then
		return ui.col(container_props, children)
	end
	return ui.row(container_props, children)
end

function M.on_action(state: State, action_id: string, payload: any)
	if action_id == "focus_workspace" then
		local ws_id = if type(payload) == "table" and type(payload.id) == "number" then payload.id else nil
		if ws_id ~= nil then
			pcall(shell.hyprland.dispatch, "workspace", tostring(ws_id))
			refresh_hyprland(state)
			if type(payload) == "table" and type(payload.monitor) == "string" then
				state.active_by_monitor[payload.monitor] = ws_id
			end
		end
	elseif action_id == "toggle_layout" then
		local ws_id: number? = if type(payload) == "table" and type(payload.id) == "number" then payload.id else nil
		local ws_num: number? = nil
		if ws_id ~= nil then
			if not (ws_id == ws_id and ws_id >= 1 and ws_id < math.huge) then
				return
			end
			local normalized = math.floor(ws_id)
			ws_num = normalized
			local current = query_layout(state, normalized)
			local next_layout = NEXT_LAYOUT[current] or "master"
			local apply_expr = 'o.workspace_mode({ workspace = "'
				.. tostring(normalized)
				.. '", mode = "'
				.. next_layout
				.. '" })'
			local ok, res = pcall(shell.hyprland.eval, apply_expr)
			if eval_succeeded(ok, res) then
				pcall(shell.fs.write_atomic, resolve_layout_file(normalized), apply_expr .. "\n")
				state.layout_cache[normalized] = next_layout
				return
			end
		end
		pcall(shell.process.run, "omarchy-hyprland-workspace-layout-toggle", {})
		invalidate_layout_cache(state, nil)
		if ws_num ~= nil then
			query_layout(state, ws_num)
		end
	elseif action_id == "wheel_step" then
		local monitor_name = if type(payload) == "table" and type(payload.monitor) == "string"
			then payload.monitor
			else "primary"
		local delta = extract_wheel_delta(payload)
		if delta == 0 then
			return
		end

		local native, guests = compute_display_slots(state, monitor_name)
		local displayed: { DisplaySlot } = {}
		for _, s in ipairs(native) do
			table.insert(displayed, s)
		end
		for _, s in ipairs(guests) do
			table.insert(displayed, s)
		end
		if #displayed == 0 then
			return
		end

		local active_id = state.active_by_monitor[monitor_name]
		local current_idx = 1
		for i, s in ipairs(displayed) do
			if s.id == active_id then
				current_idx = i
				break
			end
		end

		local step = if delta > 0 then 1 else -1
		local target_idx = math.max(1, math.min(#displayed, current_idx + step))
		local target = displayed[target_idx]
		if target ~= nil and target.id ~= active_id then
			pcall(shell.hyprland.dispatch, "workspace", tostring(target.id))
			refresh_hyprland(state)
			state.active_by_monitor[monitor_name] = target.id
		end
	end
end

function M.on_event(state: State, topic: string, _payload: any)
	if topic == MAP_TOPIC then
		load_monitor_blocks(state)
		return
	end

	if topic == "hyprland.configreloaded" then
		invalidate_layout_cache(state, nil)
		load_monitor_blocks(state)
		refresh_hyprland(state)
	elseif
		topic == "hyprland.workspacev2"
		or topic == "hyprland.moveworkspacev2"
		or topic == "hyprland.changeworkspaceid"
	then
		invalidate_layout_cache(state, nil)
		refresh_hyprland(state)
	elseif
		topic == "hyprland.monitoradded"
		or topic == "hyprland.monitorremoved"
		or topic == "hyprland.focusedmon"
		or topic == "hyprland.openwindow"
		or topic == "hyprland.closewindow"
		or topic == "hyprland.changed"
	then
		if topic == "hyprland.monitoradded" or topic == "hyprland.monitorremoved" then
			load_monitor_blocks(state)
		end
		refresh_hyprland(state)
	end
end

function M.on_ipc(state: State, action: string, _args: { any }): any
	if action == "refresh" then
		invalidate_layout_cache(state, nil)
		load_monitor_blocks(state)
		refresh_hyprland(state)
		return {
			ok = true,
			workspace_count = #state.workspaces_list,
		}
	end
	return { error = "unknown action: " .. tostring(action) }
end

return M
