--!strict
-- DBusMenu & Manage Tray PopupCard builders for `omarchy.tray` (`WI-11`).

export type TrayItem = {
	service_key: string?,
	bus_name: string?,
	object_path: string?,
	id: string,
	title: string?,
	status: string?,
	icon_name: string?,
	icon_theme_path: string?,
	icon_path: string?,
	is_symbolic: boolean?,
	tooltip_title: string?,
	tooltip_description: string?,
	item_is_menu: boolean?,
	only_menu: boolean?,
	menu_path: string?,
	has_menu: boolean?,
}

export type TrayMenuItem = {
	id: number,
	label: string?,
	enabled: boolean?,
	visible: boolean?,
	icon_name: string?,
	toggle_type: string?,
	toggle_state: number?,
	is_separator: boolean?,
	children: { TrayMenuItem }?,
}

export type MenuStackFrame = {
	menu_id: number,
	label: string,
	children: { TrayMenuItem },
}

local Menu = {}

local DEFAULT_DBUSMENU_INNER_WIDTH = 202
local DEFAULT_MANAGE_INNER_WIDTH = 270
local DEFAULT_PANEL_MAX_HEIGHT = 390

local function trim(raw: string?): string
	if type(raw) ~= "string" then
		return ""
	end
	return (string.gsub(raw, "^%s*(.-)%s*$", "%1"))
end

local function resolve_panel_width(panel_ctx: PanelCtx?, fallback: number): number
	if type(panel_ctx) == "table" and type(panel_ctx.width) == "number" and panel_ctx.width > 0 then
		return panel_ctx.width
	end
	return fallback
end

local function resolve_panel_max_height(panel_ctx: PanelCtx?, fallback: number): number
	if type(panel_ctx) == "table" and type(panel_ctx.max_height) == "number" and panel_ctx.max_height > 0 then
		return math.min(panel_ctx.max_height, fallback)
	end
	return fallback
end

local function strip_status_icon_suffix(raw: string): (string, boolean)
	local lower = string.lower(raw)
	local start_idx = string.find(lower, "_status_icon_%d+$")
	if start_idx == nil then
		start_idx = string.find(lower, "_status_icon$")
	end
	if start_idx == nil or start_idx <= 1 then
		return raw, false
	end
	local prefix = trim(string.sub(raw, 1, start_idx - 1))
	if prefix == "" then
		return raw, false
	end
	return prefix, true
end

--- Returns true when `raw` matches a raw Chromium/Electron `*_status_icon(_N)` identifier.
function Menu.is_raw_status_icon_id(raw: string): boolean
	local _, stripped = strip_status_icon_suffix(raw)
	return stripped
end

local function clean_fallback_name(raw: string): string
	local prefix, stripped = strip_status_icon_suffix(raw)
	if not stripped then
		return raw
	end
	local cleaned = trim((string.gsub(prefix, "[_%-]+", " ")))
	if cleaned == "" then
		return raw
	end
	if cleaned == string.lower(cleaned) then
		return string.upper(string.sub(cleaned, 1, 1)) .. string.sub(cleaned, 2)
	end
	return cleaned
end

--- Chooses a human-readable display name for a tray item.
--- Prefers non-empty human-readable `title` or `tooltip_title` over raw `*_status_icon_*` IDs,
--- and cleans fallback `*_status_icon_*` identifiers when no human-readable title is provided.
function Menu.display_name(item: TrayItem): string
	local title = trim(item.title)
	if title ~= "" and not Menu.is_raw_status_icon_id(title) then
		return title
	end

	local tooltip = trim(item.tooltip_title)
	if tooltip ~= "" and not Menu.is_raw_status_icon_id(tooltip) then
		return tooltip
	end

	if title ~= "" then
		return clean_fallback_name(title)
	end

	local id = trim(item.id)
	if id ~= "" then
		return clean_fallback_name(id)
	end

	return item.id
end

--- Strips DBusMenu mnemonic underscores (`_Quit` -> `Quit`, `__` -> `_`).
function Menu.clean_label(raw: string?): string
	if type(raw) ~= "string" then
		return ""
	end
	local placeholder = "\0"
	local escaped = string.gsub(raw, "__", placeholder)
	local stripped = string.gsub(escaped, "_", "")
	return (string.gsub(stripped, placeholder, "_"))
end

--- Normalizes the response from `shell.tray.open_dbusmenu` into a top-level list of menu items.
function Menu.extract_children(tree: any): { TrayMenuItem }
	if type(tree) ~= "table" then
		return {}
	end
	if type(tree.children) == "table" then
		return tree.children :: { TrayMenuItem }
	end
	if #tree > 0 then
		return tree :: { TrayMenuItem }
	end
	return {}
end

--- Returns the active submenu's children list given the root tree and drill-down stack.
function Menu.current_children(root: any, stack: { MenuStackFrame }): { TrayMenuItem }
	if #stack > 0 then
		return stack[#stack].children
	end
	return Menu.extract_children(root)
end

--- Finds a submenu entry by `menu_id` inside `entries` and returns its label and children.
function Menu.find_submenu(entries: { TrayMenuItem }, menu_id: number): (string?, { TrayMenuItem }?)
	for _, entry in ipairs(entries) do
		if entry.id == menu_id and type(entry.children) == "table" and #entry.children > 0 then
			return Menu.clean_label(entry.label), entry.children
		end
	end
	return nil, nil
end

local function is_visible_entry(entry: TrayMenuItem): boolean
	if entry.visible == false then
		return false
	end
	if entry.is_separator == true then
		return true
	end
	local label = Menu.clean_label(entry.label)
	return label ~= "" or (type(entry.children) == "table" and #entry.children > 0)
end

--- Renders the DBusMenu body directly inside `panel_card_frame` (`panel_ctx.width`, fallback `202px`)
--- with submenu drill-down.
function Menu.render_dbusmenu(
	item_title: string?,
	root: any,
	stack: { MenuStackFrame },
	panel_ctx: PanelCtx?,
	item_config_id: string?,
	is_pinned: boolean?
): ViewNode
	local inner_width = resolve_panel_width(panel_ctx, DEFAULT_DBUSMENU_INNER_WIDTH)
	local inner_max_height = resolve_panel_max_height(panel_ctx, DEFAULT_PANEL_MAX_HEIGHT)
	local entries = Menu.current_children(root, stack)
	local rows: { ViewNode } = {}

	if #stack > 0 then
		local top_frame = stack[#stack]
		table.insert(
			rows,
			ui.menu_row({
				key = "tray-menu-back",
				label = "‹ Back",
				trailing_text = if top_frame.label ~= "" then top_frame.label else nil,
				on_press = ui.action("menu_back"),
			})
		)
		table.insert(rows, ui.separator({ key = "tray-menu-back-sep" }))
	elseif type(item_title) == "string" and item_title ~= "" then
		table.insert(
			rows,
			ui.section_header({
				key = "tray-menu-title",
				title = item_title,
			})
		)
		table.insert(rows, ui.separator({ key = "tray-menu-title-sep" }))
	end

	local visible_entries: { TrayMenuItem } = {}
	for _, entry in ipairs(entries) do
		if is_visible_entry(entry) then
			table.insert(visible_entries, entry)
		end
	end

	local prev_was_separator = true
	local item_rows: { ViewNode } = {}
	for idx, entry in ipairs(visible_entries) do
		if entry.is_separator == true then
			if not prev_was_separator then
				table.insert(item_rows, ui.separator({ key = "tray-menu-sep:" .. tostring(idx) }))
				prev_was_separator = true
			end
		else
			prev_was_separator = false
			local label = Menu.clean_label(entry.label)
			local disabled = entry.enabled == false
			local has_submenu = type(entry.children) == "table" and #entry.children > 0
			local checked = entry.toggle_state == 1
			local icon_str: string? = nil
			if checked then
				icon_str = "✓"
			elseif type(entry.icon_name) == "string" and entry.icon_name ~= "" then
				icon_str = entry.icon_name
			end

			local press_action: ActionRef? = nil
			if not disabled then
				if has_submenu then
					press_action = ui.action("menu_push_submenu", {
						menu_id = entry.id,
						label = label,
					})
				else
					press_action = ui.action("menu_click_item", {
						menu_id = entry.id,
					})
				end
			end

			table.insert(
				item_rows,
				ui.menu_row({
					key = "tray-menu-item:" .. tostring(entry.id),
					label = label,
					icon = icon_str,
					checked = checked,
					has_submenu = has_submenu,
					disabled = disabled,
					opacity = if disabled then 0.45 else 1.0,
					on_press = press_action,
				})
			)
		end
	end

	-- Drop trailing separator if present.
	while #item_rows > 0 and item_rows[#item_rows].__node == "separator" do
		table.remove(item_rows)
	end

	if #item_rows == 0 then
		table.insert(
			rows,
			ui.text("No menu actions", {
				key = "tray-menu-empty",
				opacity = 0.6,
				padding = { v = 8, h = 10 },
			})
		)
	else
		for _, r in ipairs(item_rows) do
			table.insert(rows, r)
		end
	end

	if #stack == 0 and type(item_config_id) == "string" and item_config_id ~= "" then
		table.insert(rows, ui.separator({ key = "tray-menu-pin-sep" }))
		table.insert(
			rows,
			ui.menu_row({
				key = "tray-menu-toggle-pin",
				label = if is_pinned == true then "Unpin from bar" else "Pin to bar",
				icon = "󰐃",
				on_press = ui.action("menu_toggle_pin", { id = item_config_id }),
			})
		)
	end

	return ui.col({
		key = "tray-dbusmenu-popup",
		width = inner_width,
		max_height = inner_max_height,
		gap = 2,
	}, {
		ui.scroll({
			key = "tray-dbusmenu-scroll",
			width = inner_width,
			axis = "vertical",
			max_height = inner_max_height,
			clip = true,
			gap = 2,
		}, rows),
	})
end

local function list_contains(list: { string }, target: string): boolean
	local needle = string.lower(target)
	for _, entry in ipairs(list) do
		if string.lower(entry) == needle then
			return true
		end
	end
	return false
end

local function render_item_icon(item: TrayItem, size: number): ViewNode
	if type(item.icon_path) == "string" and item.icon_path ~= "" then
		return ui.image({
			source = item.icon_path,
			width = size,
			height = size,
			symbolic_tint = item.is_symbolic == true,
			fit = "contain",
		})
	end
	if type(item.icon_name) == "string" and item.icon_name ~= "" then
		return ui.icon({
			name = item.icon_name,
			size = size,
			width = size,
			height = size,
			color = if item.is_symbolic == true then "bar.fg" else nil,
		})
	end
	return ui.icon({
		glyph = "\u{f059}",
		size = size,
		width = size,
		height = size,
		color = "bar.fg",
	})
end

--- Renders the Manage Tray body directly inside `panel_card_frame` (`panel_ctx.width`, fallback `270px`).
function Menu.render_manage(
	items: { TrayItem },
	pinned: { string },
	hidden: { string },
	panel_ctx: PanelCtx?
): ViewNode
	local inner_width = resolve_panel_width(panel_ctx, DEFAULT_MANAGE_INNER_WIDTH)
	local inner_max_height = resolve_panel_max_height(panel_ctx, DEFAULT_PANEL_MAX_HEIGHT)
	local rows: { ViewNode } = {}

	if #items == 0 then
		table.insert(
			rows,
			ui.text("No tray applications running", {
				key = "tray-manage-empty",
				opacity = 0.6,
				padding = { v = 10, h = 4 },
			})
		)
	else
		for _, item in ipairs(items) do
			local is_pinned = list_contains(pinned, item.id)
			local is_hidden = list_contains(hidden, item.id)
			local display_name = Menu.display_name(item)

			table.insert(
				rows,
				ui.row({
					key = "tray-manage-row:" .. item.id,
					width = inner_width,
					align = "center",
					gap = 8,
					padding = { v = 4, h = 2 },
					opacity = if is_hidden then 0.5 else 1.0,
				}, {
					render_item_icon(item, 18),
					ui.text(display_name, {
						key = "tray-manage-label:" .. item.id,
						flex = 1,
						min_width = 0,
						ellipsize = true,
					}),
					ui.button({
						key = "tray-manage-hide:" .. item.id,
						label = "",
						icon = "\u{f06e}",
						width = 28,
						height = 28,
						padding = { h = 2, v = 2 },
						gap = 0,
						justify = "center",
						align = "center",
						variant = if is_hidden then "ghost" else "default",
						active = not is_hidden,
						opacity = if is_hidden then 0.45 else 1.0,
						tooltip = if is_hidden then "Show in tray" else "Hide from tray",
						on_press = ui.action("manage_toggle_hide", { id = item.id }),
					}),
					ui.button({
						key = "tray-manage-pin:" .. item.id,
						label = "",
						icon = "\u{f08d}",
						width = 28,
						height = 28,
						padding = { h = 2, v = 2 },
						gap = 0,
						justify = "center",
						align = "center",
						variant = if is_pinned then "primary" else "ghost",
						active = is_pinned,
						tooltip = if is_pinned then "Unpin from bar" else "Pin to bar",
						on_press = ui.action("manage_toggle_pin", { id = item.id }),
					}),
				})
			)
		end
	end

	return ui.col({
		key = "tray-manage-popup",
		width = inner_width,
		max_height = inner_max_height,
		gap = 6,
	}, {
		ui.section_header({
			key = "tray-manage-header",
			title = "Manage Tray",
		}),
		ui.separator({ key = "tray-manage-sep" }),
		ui.scroll({
			key = "tray-manage-scroll",
			width = inner_width,
			axis = "vertical",
			max_height = math.max(40, inner_max_height - 44),
			clip = true,
			gap = 2,
		}, rows),
	})
end

return Menu
