--!strict
-- System Tray bar extension (`omarchy.tray`, `WI-11`).

local Menu = require("menu")

type TrayItem = Menu.TrayItem
type MenuStackFrame = Menu.MenuStackFrame

type TrayState = {
	items: { TrayItem },
	pinned: { string },
	hidden: { string },
	hide_omarchy_owned: boolean,
	hovered: boolean,
	popup_mode: ("manage" | "dbusmenu")?,
	saw_host_panel_open: boolean,
	menu_item_id: string?,
	menu_config_id: string?,
	menu_item_title: string?,
	menu_root: any,
	menu_stack: { MenuStackFrame },
}

local ALWAYS_OMARCHY_OWNED: { [string]: boolean } = {
	localsend = true,
}

local OPTIONAL_OMARCHY_OWNED: { [string]: boolean } = {
	dropbox = true,
	superwhisper = true,
	["nm-applet"] = true,
	blueman = true,
	["blueman-tray"] = true,
}

local function copy_string_list(raw: any, fallback: { string }): { string }
	if type(raw) ~= "table" then
		local out: { string } = {}
		for _, v in ipairs(fallback) do
			table.insert(out, v)
		end
		return out
	end
	local out: { string } = {}
	for _, v in ipairs(raw) do
		if type(v) == "string" and v ~= "" then
			table.insert(out, v)
		end
	end
	return out
end

local function list_contains(list: { string }, value: string): boolean
	local needle = string.lower(value)
	for _, entry in ipairs(list) do
		if string.lower(entry) == needle then
			return true
		end
	end
	return false
end

local function list_add_unique(list: { string }, value: string): { string }
	local out: { string } = {}
	for _, entry in ipairs(list) do
		table.insert(out, entry)
	end
	if not list_contains(out, value) then
		table.insert(out, value)
	end
	return out
end

local function list_remove(list: { string }, value: string): { string }
	local needle = string.lower(value)
	local out: { string } = {}
	for _, entry in ipairs(list) do
		if string.lower(entry) ~= needle then
			table.insert(out, entry)
		end
	end
	return out
end

local function is_passive(item: TrayItem): boolean
	return string.lower(tostring(item.status or "active")) == "passive"
end

local function is_omarchy_owned(item_id: string, hide_omarchy_owned: boolean): boolean
	local lower = string.lower(item_id)
	if ALWAYS_OMARCHY_OWNED[lower] then
		return true
	end
	if string.find(lower, "localsend", 1, true) ~= nil then
		return true
	end
	if hide_omarchy_owned then
		if OPTIONAL_OMARCHY_OWNED[lower] then
			return true
		end
		if string.find(lower, "dropbox", 1, true) ~= nil or string.find(lower, "superwhisper", 1, true) ~= nil then
			return true
		end
	end
	return false
end

local function is_wine_item(item_id: string): boolean
	return string.sub(string.lower(item_id), 1, 5) == "wine-"
end

local function item_target_id(item: TrayItem): string
	if type(item.service_key) == "string" and item.service_key ~= "" then
		return item.service_key
	end
	return item.id
end

local function item_tooltip(item: TrayItem): string
	if type(item.tooltip_title) == "string" then
		local trimmed = (string.gsub(item.tooltip_title, "^%s*(.-)%s*$", "%1"))
		if trimmed ~= "" and not Menu.is_raw_status_icon_id(trimmed) then
			return trimmed
		end
	end
	return Menu.display_name(item)
end

local function item_has_menu(item: TrayItem): boolean
	if item.has_menu ~= nil then
		return item.has_menu == true
	end
	return type(item.menu_path) == "string" and item.menu_path ~= "" and item.menu_path ~= "/"
end

local function item_only_menu(item: TrayItem): boolean
	return (item.item_is_menu == true) or (item.only_menu == true)
end

local function filter_managed_items(items: { TrayItem }, hide_omarchy_owned: boolean): { TrayItem }
	local out: { TrayItem } = {}
	for _, item in ipairs(items) do
		if type(item.id) == "string" and item.id ~= "" then
			if not is_passive(item) and not is_omarchy_owned(item.id, hide_omarchy_owned) then
				table.insert(out, item)
			end
		end
	end
	return out
end

local function refresh_items(state: TrayState)
	local ok, raw = pcall(shell.tray.items)
	if ok and type(raw) == "table" then
		state.items = raw :: { TrayItem }
	else
		state.items = {}
	end
end

local function apply_config(state: TrayState, cfg: JsonObject?)
	if type(cfg) ~= "table" then
		return
	end
	if cfg.pinned ~= nil then
		state.pinned = copy_string_list(cfg.pinned, { "hokum" })
	end
	if cfg.hidden ~= nil then
		state.hidden = copy_string_list(cfg.hidden, {})
	end
	if cfg.hideOmarchyOwned ~= nil then
		state.hide_omarchy_owned = cfg.hideOmarchyOwned == true
	end
end

local function tray_icon_size(bar_thickness: number): number
	return math.max(18, math.floor(bar_thickness * 0.65))
end

local function render_tray_icon(item: TrayItem, icon_size: number): ViewNode
	if type(item.icon_path) == "string" and item.icon_path ~= "" then
		return ui.image({
			source = item.icon_path,
			width = icon_size,
			height = icon_size,
			symbolic_tint = item.is_symbolic == true,
			fit = "contain",
		})
	end
	if type(item.icon_name) == "string" and item.icon_name ~= "" then
		return ui.icon({
			name = item.icon_name,
			size = icon_size,
			color = if item.is_symbolic == true then "bar.fg" else nil,
		})
	end
	return ui.icon({
		glyph = "\u{f059}",
		size = icon_size,
		color = "bar.fg",
	})
end

local function render_tray_item_slot(item: TrayItem, bar_thickness: number, is_vertical: boolean): ViewNode
	local target_id = item_target_id(item)
	local has_menu = item_has_menu(item)
	local only_menu = item_only_menu(item)
	local display_title = Menu.display_name(item)
	local icon_size = tray_icon_size(bar_thickness)
	local slot_extent = math.max(27, icon_size + 8)
	local slot_w = if is_vertical then bar_thickness else slot_extent
	local slot_h = if is_vertical then slot_extent else bar_thickness

	return ui.box({
		key = "tray-item:" .. item.id,
		width = slot_w,
		height = slot_h,
		align = "center",
		justify = "center",
		tooltip = item_tooltip(item),
		on_press = ui.action("item_activate", {
			id = target_id,
			item_id = item.id,
			title = display_title,
			only_menu = only_menu,
			has_menu = has_menu,
		}),
		on_secondary_press = ui.action("item_context_menu", {
			id = target_id,
			item_id = item.id,
			title = display_title,
			has_menu = has_menu,
		}),
		on_middle_press = ui.action("item_secondary_activate", {
			id = target_id,
			item_id = item.id,
		}),
		on_double_press = if is_wine_item(item.id)
			then ui.action("item_double_activate", {
				id = target_id,
				item_id = item.id,
			})
			else nil,
		on_wheel = ui.action("item_scroll", {
			id = target_id,
			item_id = item.id,
		}),
	}, {
		render_tray_icon(item, icon_size),
	})
end

local function resolve_config_id(state: TrayState, target_id: string, explicit_item_id: any): string?
	if type(explicit_item_id) == "string" and explicit_item_id ~= "" then
		return explicit_item_id
	end
	for _, item in ipairs(state.items) do
		if item_target_id(item) == target_id or item.id == target_id then
			return item.id
		end
	end
	return nil
end

local function open_item_menu(
	state: TrayState,
	target_id: string,
	item_config_id: string?,
	title: string?,
	has_menu: boolean
)
	if not has_menu then
		state.popup_mode = nil
		state.saw_host_panel_open = false
		state.menu_item_id = nil
		state.menu_config_id = nil
		state.menu_root = nil
		state.menu_stack = {}
		pcall(shell.tray.context_menu_fallback, target_id, 0, 0)
		return
	end

	if state.popup_mode == "dbusmenu" and state.menu_item_id == target_id then
		state.popup_mode = nil
		state.saw_host_panel_open = false
		state.menu_item_id = nil
		state.menu_config_id = nil
		state.menu_root = nil
		state.menu_stack = {}
		pcall(shell.ui.close_popup, "dbusmenu")
		return
	end

	local ok, tree = pcall(shell.tray.open_dbusmenu, target_id)
	if ok and type(tree) == "table" then
		state.popup_mode = "dbusmenu"
		state.saw_host_panel_open = false
		state.menu_item_id = target_id
		state.menu_config_id = item_config_id
		state.menu_item_title = title
		state.menu_root = tree
		state.menu_stack = {}
		pcall(shell.ui.open_popup, "dbusmenu")
	else
		state.popup_mode = nil
		state.saw_host_panel_open = false
		state.menu_item_id = nil
		state.menu_config_id = nil
		state.menu_root = nil
		state.menu_stack = {}
		pcall(shell.tray.context_menu_fallback, target_id, 0, 0)
	end
end

local M = {}

function M.init(ctx: InitCtx): TrayState
	local state: TrayState = {
		items = {},
		pinned = copy_string_list(ctx.config.pinned, { "hokum" }),
		hidden = copy_string_list(ctx.config.hidden, {}),
		hide_omarchy_owned = if ctx.config.hideOmarchyOwned ~= nil
			then ctx.config.hideOmarchyOwned == true
			else true,
		hovered = false,
		popup_mode = nil,
		saw_host_panel_open = false,
		menu_item_id = nil,
		menu_config_id = nil,
		menu_item_title = nil,
		menu_root = nil,
		menu_stack = {},
	}

	shell.on("tray.*")
	refresh_items(state)
	return state
end

function M.on_event(state: TrayState, topic: string, payload: JsonValue)
	if string.sub(topic, 1, 4) == "tray" then
		if type(payload) == "table" and type((payload :: any).items) == "table" then
			state.items = (payload :: any).items :: { TrayItem }
		else
			refresh_items(state)
		end

		if state.popup_mode == "dbusmenu" and type(state.menu_item_id) == "string" then
			local still_exists = false
			for _, item in ipairs(state.items) do
				if item_target_id(item) == state.menu_item_id or item.id == state.menu_item_id then
					still_exists = true
					break
				end
			end
			if not still_exists then
				state.popup_mode = nil
				state.saw_host_panel_open = false
				state.menu_item_id = nil
				state.menu_config_id = nil
				state.menu_item_title = nil
				state.menu_root = nil
				state.menu_stack = {}
				pcall(shell.ui.close_popup, "dbusmenu")
			end
		end
	end
end

function M.on_config_changed(state: TrayState, new_config: JsonObject)
	apply_config(state, new_config)
end

function M.render_bar(state: TrayState, monitor_ctx: MonitorCtx): ViewNode?
	if monitor_ctx.panel_open == true then
		state.saw_host_panel_open = true
	elseif state.saw_host_panel_open then
		state.saw_host_panel_open = false
		state.popup_mode = nil
		state.menu_item_id = nil
		state.menu_config_id = nil
		state.menu_item_title = nil
		state.menu_root = nil
		state.menu_stack = {}
	end

	local managed = filter_managed_items(state.items, state.hide_omarchy_owned)
	local pinned_nodes: { ViewNode } = {}
	local drawer_nodes: { ViewNode } = {}

	local is_vertical = monitor_ctx.vertical == true
	local thickness = monitor_ctx.bar_thickness or 26
	local drawer_open = state.hovered or (state.popup_mode ~= nil) or (monitor_ctx.panel_open == true)

	for _, item in ipairs(managed) do
		if not list_contains(state.hidden, item.id) then
			if list_contains(state.pinned, item.id) then
				table.insert(pinned_nodes, render_tray_item_slot(item, thickness, is_vertical))
			elseif drawer_open then
				table.insert(drawer_nodes, render_tray_item_slot(item, thickness, is_vertical))
			end
		end
	end

	local container_fn = if is_vertical then ui.col else ui.row
	local drawer_slot = container_fn({
		key = "tray-drawer-slot",
		align = "center",
		gap = 2,
		motion = "none",
		transition = {
			opacity = 1.0,
			enter_spring = { duration = 0.22, bounce = 0.0 },
			exit_spring = { duration = 0.18, bounce = 0.0 },
		},
	}, drawer_nodes)

	local drawer_wrapper = container_fn({
		key = "tray-drawer",
		align = "center",
		justify = "end",
		width = if (not drawer_open and not is_vertical) then 0 else nil,
		height = if (not drawer_open and is_vertical) then 0 else nil,
		clip = true,
		motion = { duration = 0.22, bounce = 0.0 },
		opacity = if drawer_open then 1.0 else 0.0,
	}, { drawer_slot })

	local chevron = ui.bar_icon_button({
		key = "tray-chevron",
		glyph = if drawer_open then ">" else "<",
		slot = "status",
		active = state.popup_mode == "manage",
		tooltip = "Manage tray",
		on_press = ui.action("toggle_manage"),
		on_secondary_press = ui.action("toggle_manage"),
	})

	local root_children: { ViewNode } = {
		drawer_wrapper,
		chevron,
	}
	for _, node in ipairs(pinned_nodes) do
		table.insert(root_children, node)
	end

	return container_fn({
		key = "tray-root",
		align = "center",
		gap = 2,
		on_hover_change = ui.action("hover_change"),
	}, root_children)
end

function M.render_panel(state: TrayState, panel_ctx: PanelCtx): ViewNode?
	local mode: string? = state.popup_mode
	if panel_ctx.panel_id == "manage" or panel_ctx.panel_id == "dbusmenu" then
		mode = panel_ctx.panel_id
	end

	if mode == "manage" then
		local managed = filter_managed_items(state.items, state.hide_omarchy_owned)
		return Menu.render_manage(managed, state.pinned, state.hidden, panel_ctx)
	end

	if mode == "dbusmenu" and state.menu_root ~= nil then
		local is_pinned = type(state.menu_config_id) == "string"
			and state.menu_config_id ~= ""
			and list_contains(state.pinned, state.menu_config_id)
		return Menu.render_dbusmenu(
			state.menu_item_title,
			state.menu_root,
			state.menu_stack,
			panel_ctx,
			state.menu_config_id,
			is_pinned
		)
	end

	return nil
end

function M.on_action(state: TrayState, action_id: string, payload: JsonValue)
	local p: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	if action_id == "hover_change" then
		state.hovered = p.hovered == true
	elseif action_id == "toggle_manage" then
		if state.popup_mode == "manage" then
			state.popup_mode = nil
			state.saw_host_panel_open = false
			pcall(shell.ui.close_popup, "manage")
		else
			state.popup_mode = "manage"
			state.saw_host_panel_open = false
			state.menu_item_id = nil
			state.menu_config_id = nil
			state.menu_root = nil
			state.menu_stack = {}
			pcall(shell.ui.open_popup, "manage")
		end
	elseif action_id == "item_activate" then
		local target_id = tostring(p.id or "")
		if target_id == "" then
			return
		end
		if p.only_menu == true then
			open_item_menu(
				state,
				target_id,
				resolve_config_id(state, target_id, p.item_id),
				p.title,
				p.has_menu == true
			)
		else
			pcall(shell.tray.activate, target_id, 0, 0)
		end
	elseif action_id == "item_double_activate" then
		local target_id = tostring(p.id or "")
		if target_id ~= "" then
			pcall(shell.tray.activate, target_id, 0, 0)
		end
	elseif action_id == "item_context_menu" then
		local target_id = tostring(p.id or "")
		if target_id == "" then
			return
		end
		open_item_menu(
			state,
			target_id,
			resolve_config_id(state, target_id, p.item_id),
			p.title,
			p.has_menu == true
		)
	elseif action_id == "item_secondary_activate" then
		local target_id = tostring(p.id or "")
		if target_id ~= "" then
			pcall(shell.tray.secondary_activate, target_id, 0, 0)
		end
	elseif action_id == "item_scroll" then
		local target_id = tostring(p.id or "")
		if target_id == "" then
			return
		end
		local orientation = "vertical"
		local delta = 0
		if type(p.step_x) == "number" and p.step_x ~= 0 and (type(p.step_y) ~= "number" or p.step_y == 0) then
			orientation = "horizontal"
			delta = p.step_x
		elseif type(p.step_y) == "number" and p.step_y ~= 0 then
			delta = p.step_y
		elseif type(p.steps) == "number" and p.steps ~= 0 then
			delta = p.steps
		elseif type(p.delta) == "number" and p.delta ~= 0 then
			delta = p.delta
		elseif p.direction == "up" then
			delta = -1
		elseif p.direction == "down" then
			delta = 1
		elseif p.direction == "left" then
			orientation = "horizontal"
			delta = -1
		elseif p.direction == "right" then
			orientation = "horizontal"
			delta = 1
		end
		if delta ~= 0 then
			pcall(shell.tray.scroll, target_id, delta, orientation)
		end
	elseif action_id == "menu_push_submenu" then
		local menu_id = p.menu_id
		if type(menu_id) == "number" and state.menu_root ~= nil then
			local current = Menu.current_children(state.menu_root, state.menu_stack)
			local label, children = Menu.find_submenu(current, menu_id)
			if children ~= nil then
				table.insert(state.menu_stack, {
					menu_id = menu_id,
					label = label or tostring(p.label or ""),
					children = children,
				})
			end
		end
	elseif action_id == "menu_back" then
		if #state.menu_stack > 0 then
			table.remove(state.menu_stack)
		end
	elseif action_id == "menu_click_item" then
		local menu_id = p.menu_id
		if type(menu_id) == "number" and type(state.menu_item_id) == "string" then
			pcall(shell.tray.click_menu_item, state.menu_item_id, menu_id)
			state.popup_mode = nil
			state.saw_host_panel_open = false
			state.menu_item_id = nil
			state.menu_config_id = nil
			state.menu_root = nil
			state.menu_stack = {}
			pcall(shell.ui.close_popup, "dbusmenu")
		end
	elseif action_id == "menu_toggle_pin" then
		local item_id = p.id
		if type(item_id) == "string" and item_id ~= "" then
			if list_contains(state.pinned, item_id) then
				state.pinned = list_remove(state.pinned, item_id)
			else
				state.pinned = list_add_unique(state.pinned, item_id)
				state.hidden = list_remove(state.hidden, item_id)
			end
			pcall(shell.config.update_self, {
				pinned = state.pinned,
				hidden = state.hidden,
			})
			state.popup_mode = nil
			state.saw_host_panel_open = false
			state.menu_item_id = nil
			state.menu_config_id = nil
			state.menu_root = nil
			state.menu_stack = {}
			pcall(shell.ui.close_popup, "dbusmenu")
		end
	elseif action_id == "manage_toggle_hide" then
		local item_id = p.id
		if type(item_id) == "string" and item_id ~= "" then
			if list_contains(state.hidden, item_id) then
				state.hidden = list_remove(state.hidden, item_id)
			else
				state.hidden = list_add_unique(state.hidden, item_id)
				state.pinned = list_remove(state.pinned, item_id)
			end
			pcall(shell.config.update_self, {
				pinned = state.pinned,
				hidden = state.hidden,
			})
		end
	elseif action_id == "manage_toggle_pin" then
		local item_id = p.id
		if type(item_id) == "string" and item_id ~= "" then
			if list_contains(state.pinned, item_id) then
				state.pinned = list_remove(state.pinned, item_id)
			else
				state.pinned = list_add_unique(state.pinned, item_id)
				state.hidden = list_remove(state.hidden, item_id)
			end
			pcall(shell.config.update_self, {
				pinned = state.pinned,
				hidden = state.hidden,
			})
		end
	end
end

return M
