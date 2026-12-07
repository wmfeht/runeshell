--!strict
-- runeshell.bluetooth bar widget and popup panel ViewNode builders.

export type BluetoothAdapter = {
	path: string,
	alias: string,
	powered: boolean,
	discovering: boolean,
	discoverable: boolean,
}

export type BluetoothDevice = {
	path: string,
	address: string,
	name: string,
	alias: string,
	icon: string?,
	paired: boolean,
	trusted: boolean,
	connected: boolean,
	blocked: boolean,
	rssi: number?,
	battery_pct: number?,
}

export type BluetoothState = {
	config: { [string]: any },
	auto_scan_on_open: boolean,
	show_badge: boolean,
	available: boolean,
	adapters: { BluetoothAdapter },
	devices: { BluetoothDevice },
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	owns_discovery: boolean,
	discovery_confirmed: boolean,
	status_message: string?,
	fingerprint: string,
	destroyed: boolean,
}

local Panel = {}

function Panel.default_adapter(state: BluetoothState): BluetoothAdapter?
	return state.adapters[1]
end

function Panel.device_display_name(dev: BluetoothDevice): string
	if type(dev.alias) == "string" and dev.alias ~= "" then
		return dev.alias
	end
	if type(dev.name) == "string" and dev.name ~= "" then
		return dev.name
	end
	if type(dev.address) == "string" and dev.address ~= "" then
		return dev.address
	end
	return "Bluetooth Device"
end

function Panel.device_icon(dev: BluetoothDevice): string
	local icon = string.lower(dev.icon or "")
	local label = string.lower((dev.alias or "") .. " " .. (dev.name or ""))

	if
		icon == "audio-headphones"
		or icon == "audio-headset"
		or string.find(icon, "headphone", 1, true) ~= nil
		or string.find(icon, "headset", 1, true) ~= nil
		or string.find(label, "headphone", 1, true) ~= nil
		or string.find(label, "headset", 1, true) ~= nil
		or string.find(label, "airpod", 1, true) ~= nil
		or string.find(label, "earbud", 1, true) ~= nil
		or string.find(label, "buds", 1, true) ~= nil
		or string.find(label, "wh-1000", 1, true) ~= nil
		or string.find(label, "wf-1000", 1, true) ~= nil
	then
		return "󰋋"
	elseif
		icon == "audio-card"
		or icon == "audio-speakers"
		or string.find(icon, "speaker", 1, true) ~= nil
		or string.find(label, "speaker", 1, true) ~= nil
		or string.find(label, "soundbar", 1, true) ~= nil
		or string.find(label, "homepod", 1, true) ~= nil
	then
		return "󰓃"
	elseif
		icon == "input-keyboard"
		or string.find(icon, "keyboard", 1, true) ~= nil
		or string.find(label, "keyboard", 1, true) ~= nil
		or string.find(label, "keychron", 1, true) ~= nil
		or string.find(label, "hhkb", 1, true) ~= nil
	then
		return "󰌌"
	elseif
		icon == "input-mouse"
		or icon == "input-tablet"
		or string.find(icon, "mouse", 1, true) ~= nil
		or string.find(label, "mouse", 1, true) ~= nil
		or string.find(label, "mx master", 1, true) ~= nil
		or string.find(label, "trackpad", 1, true) ~= nil
	then
		return "󰍽"
	elseif
		icon == "input-gaming"
		or string.find(icon, "gaming", 1, true) ~= nil
		or string.find(icon, "joystick", 1, true) ~= nil
		or string.find(label, "controller", 1, true) ~= nil
		or string.find(label, "gamepad", 1, true) ~= nil
		or string.find(label, "xbox", 1, true) ~= nil
		or string.find(label, "dualsense", 1, true) ~= nil
		or string.find(label, "dualshock", 1, true) ~= nil
		or string.find(label, "joy-con", 1, true) ~= nil
		or string.find(label, "8bitdo", 1, true) ~= nil
	then
		return "󰊴"
	elseif
		icon == "phone"
		or string.find(icon, "phone", 1, true) ~= nil
		or string.find(label, "iphone", 1, true) ~= nil
		or string.find(label, "pixel", 1, true) ~= nil
		or string.find(label, "galaxy", 1, true) ~= nil
		or string.find(label, "phone", 1, true) ~= nil
	then
		return "󰏲"
	elseif string.find(icon, "computer", 1, true) ~= nil then
		return "󰟀"
	end

	return if dev.connected then "󰂱" else "󰂯"
end

function Panel.rssi_label(rssi: number?): string?
	if type(rssi) ~= "number" then
		return nil
	end
	local glyph: string
	if rssi >= -55 then
		glyph = "󰤨"
	elseif rssi >= -70 then
		glyph = "󰤥"
	elseif rssi >= -85 then
		glyph = "󰤢"
	else
		glyph = "󰤟"
	end
	return string.format("%s %d dBm", glyph, math.floor(rssi + 0.5))
end

local function compare_by_name(a: BluetoothDevice, b: BluetoothDevice): boolean
	local na = string.lower(Panel.device_display_name(a))
	local nb = string.lower(Panel.device_display_name(b))
	if na ~= nb then
		return na < nb
	end
	return a.address < b.address
end

local function compare_available(a: BluetoothDevice, b: BluetoothDevice): boolean
	if a.rssi ~= nil and b.rssi ~= nil and a.rssi ~= b.rssi then
		return a.rssi > b.rssi
	elseif a.rssi ~= nil and b.rssi == nil then
		return true
	elseif a.rssi == nil and b.rssi ~= nil then
		return false
	end
	return compare_by_name(a, b)
end

local function trim_str(value: string): string
	local s = string.gsub(value, "^%s+", "")
	return (string.gsub(s, "%s+$", ""))
end

local function is_address_like(value: string): boolean
	local s = trim_str(value)
	return string.match(s, "^%x%x[:-]%x%x[:-]%x%x[:-]%x%x[:-]%x%x[:-]%x%x$") ~= nil
end

local function is_uuid_like(value: string): boolean
	local s = trim_str(value)
	if s == "" then
		return false
	end
	if string.match(s, "^%x%x%x%x%x%x%x%x%-%x%x%x%x%-%x%x%x%x%-%x%x%x%x%-%x%x%x%x%x%x%x%x%x%x%x%x$") ~= nil then
		return true
	end
	if #s == 32 and string.match(s, "^%x+$") ~= nil then
		return true
	end
	if string.match(s, "^0[xX]%x+$") ~= nil and #s >= 6 and #s <= 34 then
		return true
	end
	return false
end

function Panel.has_human_name(dev: BluetoothDevice): boolean
	local candidate = ""
	if type(dev.name) == "string" and trim_str(dev.name) ~= "" then
		candidate = trim_str(dev.name)
	elseif type(dev.alias) == "string" and trim_str(dev.alias) ~= "" then
		candidate = trim_str(dev.alias)
	end
	if candidate == "" then
		return false
	end
	return not is_address_like(candidate) and not is_uuid_like(candidate)
end

function Panel.categorize_devices(
	state: BluetoothState
): ({ BluetoothDevice }, { BluetoothDevice }, { BluetoothDevice })
	local connected: { BluetoothDevice } = {}
	local paired: { BluetoothDevice } = {}
	local available: { BluetoothDevice } = {}

	for _, dev in ipairs(state.devices) do
		if dev.connected then
			table.insert(connected, dev)
		elseif dev.paired or dev.trusted then
			table.insert(paired, dev)
		elseif not dev.blocked and Panel.has_human_name(dev) then
			table.insert(available, dev)
		end
	end

	table.sort(connected, compare_by_name)
	table.sort(paired, compare_by_name)
	table.sort(available, compare_available)
	return connected, paired, available
end

function Panel.bar_glyph(state: BluetoothState, connected_count: number): (string, string?, number)
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil or not adapter.powered then
		return "󰂲", nil, 0.55
	end
	if connected_count > 0 then
		return "󰂱", "accent", 1.0
	end
	return "󰂯", nil, 1.0
end

function Panel.bar_tooltip(state: BluetoothState, connected: { BluetoothDevice }): string
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil then
		return "Bluetooth · Unavailable"
	end
	if not adapter.powered then
		return "Bluetooth · Off"
	end
	if #connected == 0 then
		return "Bluetooth · No devices connected"
	end

	local lines: { string } = { "Bluetooth · Connected" }
	for _, dev in ipairs(connected) do
		local name = Panel.device_display_name(dev)
		if type(dev.battery_pct) == "number" then
			table.insert(lines, string.format("%s · %d%%", name, math.clamp(math.floor(dev.battery_pct + 0.5), 0, 100)))
		else
			table.insert(lines, name)
		end
	end
	return table.concat(lines, "\n")
end

function Panel.render_bar(state: BluetoothState, monitor_ctx: any): any
	local connected = Panel.categorize_devices(state)
	local glyph, color, opacity = Panel.bar_glyph(state, #connected)
	local adapter = Panel.default_adapter(state)
	local powered = state.available and adapter ~= nil and adapter.powered
	local label: string? = nil

	if powered and state.show_badge and #connected > 0 then
		if #connected == 1 and type(connected[1].battery_pct) == "number" then
			label = string.format("%d%%", math.clamp(math.floor(connected[1].battery_pct + 0.5), 0, 100))
		elseif #connected > 1 then
			label = tostring(#connected)
		end
	end

	local monitor_name = if type(monitor_ctx) == "table" then monitor_ctx.monitor_name else nil
	local active_on_monitor = type(monitor_ctx) == "table" and monitor_ctx.panel_open == true

	return ui.bar_icon_button({
		key = "bt_bar_btn",
		glyph = glyph,
		label = label,
		slot = "icon",
		active = active_on_monitor,
		color = color,
		opacity = opacity,
		tooltip = Panel.bar_tooltip(state, connected),
		on_press = ui.action("toggle_panel", { monitor = monitor_name }),
		on_middle_press = "toggle_power",
	})
end

local function battery_badge(dev: BluetoothDevice): any?
	if type(dev.battery_pct) ~= "number" then
		return nil
	end
	local pct = math.clamp(math.floor(dev.battery_pct + 0.5), 0, 100)
	local low = pct <= 20
	return ui.box({
		key = "bt_battery:" .. dev.address,
		padding = { h = 6, v = 2 },
		radius = 999,
		bg = if low then "urgent.bg" else "surface",
		border_color = if low then "urgent" else "border.muted",
		border_width = 1,
	}, {
		ui.text(string.format("󰁹 %d%%", pct), {
			font_size = 10,
			font_weight = "semibold",
			color = if low then "urgent" else "text.muted",
		}),
	})
end

local function build_connected_row(dev: BluetoothDevice, row_w: number): any
	local name = Panel.device_display_name(dev)
	local children: { any } = {
		ui.icon({
			key = "bt_icon:" .. dev.address,
			glyph = Panel.device_icon(dev),
			size = 15,
			color = "accent.fg",
		}),
		ui.col({ flex = 1, min_width = 0, gap = 1 }, {
			ui.text(name, {
				font_size = 12,
				font_weight = "semibold",
				color = "accent.fg",
				ellipsize = true,
			}),
			ui.text("Connected", {
				font_size = 10,
				color = "text.muted",
				ellipsize = true,
			}),
		}),
	}

	local batt = battery_badge(dev)
	if batt ~= nil then
		table.insert(children, batt)
	end

	table.insert(
		children,
		ui.button({
			key = "bt_disconnect:" .. dev.address,
			label = "Disconnect",
			variant = "ghost",
			padding = { h = 8 },
			on_press = ui.action("disconnect_device", { address = dev.address }),
		})
	)

	return ui.row({
		key = "bt_dev_connected:" .. dev.address,
		width = row_w,
		align = "center",
		gap = 8,
		padding = { v = 7, h = 10 },
		bg = "accent.bg",
		border_color = "accent",
		border_width = 1,
		radius = 6,
	}, children)
end

local function build_paired_row(dev: BluetoothDevice, row_w: number): any
	local name = Panel.device_display_name(dev)
	local subtitle = if dev.address ~= "" and dev.address ~= name then dev.address else "Paired"
	local children: { any } = {
		ui.icon({
			key = "bt_icon:" .. dev.address,
			glyph = Panel.device_icon(dev),
			size = 15,
		}),
		ui.col({ flex = 1, min_width = 0, gap = 1 }, {
			ui.text(name, {
				font_size = 12,
				font_weight = "normal",
				ellipsize = true,
			}),
			ui.text(subtitle, {
				font_size = 10,
				color = "text.muted",
				ellipsize = true,
			}),
		}),
		ui.button({
			key = "bt_connect:" .. dev.address,
			label = "Connect",
			variant = "ghost",
			padding = { h = 8 },
			on_press = ui.action("connect_device", { address = dev.address }),
		}),
		ui.button({
			key = "bt_remove:" .. dev.address,
			label = "",
			icon = "󰅙",
			variant = "ghost",
			width = 28,
			height = 28,
			tooltip = "Forget " .. name,
			on_press = ui.action("remove_device", { address = dev.address }),
		}),
	}

	return ui.row({
		key = "bt_dev_paired:" .. dev.address,
		width = row_w,
		align = "center",
		gap = 6,
		padding = { v = 7, h = 10 },
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
		hover_bg = "hover",
	}, children)
end

local function build_available_row(dev: BluetoothDevice, row_w: number): any
	local name = Panel.device_display_name(dev)
	local rssi_text = Panel.rssi_label(dev.rssi)
	local meta_parts: { string } = {}
	if dev.address ~= "" and dev.address ~= name then
		table.insert(meta_parts, dev.address)
	end
	if rssi_text ~= nil then
		table.insert(meta_parts, rssi_text)
	end
	local meta = if #meta_parts > 0 then table.concat(meta_parts, " · ") else "Nearby device"

	return ui.row({
		key = "bt_dev_available:" .. dev.address,
		width = row_w,
		align = "center",
		gap = 8,
		padding = { v = 7, h = 10 },
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
		hover_bg = "hover",
	}, {
		ui.icon({
			key = "bt_icon:" .. dev.address,
			glyph = Panel.device_icon(dev),
			size = 15,
			color = "text.muted",
		}),
		ui.col({ flex = 1, min_width = 0, gap = 1 }, {
			ui.text(name, {
				font_size = 12,
				font_weight = "normal",
				ellipsize = true,
			}),
			ui.text(meta, {
				key = "bt_meta:" .. dev.address,
				font_size = 10,
				color = "text.muted",
				ellipsize = true,
			}),
		}),
		ui.button({
			key = "bt_pair:" .. dev.address,
			label = "Pair",
			variant = "primary",
			padding = { h = 8 },
			tooltip = "Pair and connect to " .. name,
			on_press = ui.action("pair_device", { address = dev.address }),
		}),
	})
end

function Panel.render(state: BluetoothState, panel_ctx: any): any
	local raw_width = if panel_ctx and panel_ctx.width and panel_ctx.width > 0 then panel_ctx.width else 322
	local inner_width = math.max(220, raw_width)
	local raw_max_h = if panel_ctx and panel_ctx.max_height and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 520
	local scroll_max_h = math.max(200, raw_max_h - 104)
	local row_width = math.max(160, inner_width - 16)

	local adapter = Panel.default_adapter(state)
	local has_adapter = state.available and adapter ~= nil
	local powered = has_adapter and adapter ~= nil and adapter.powered
	local discovering = powered and adapter ~= nil and adapter.discovering
	local connected, paired, available = Panel.categorize_devices(state)
	local glyph, glyph_color = Panel.bar_glyph(state, #connected)

	local hero_subtitle: string
	if not has_adapter then
		hero_subtitle = "Unavailable"
	elseif not powered then
		hero_subtitle = "Off"
	elseif discovering then
		hero_subtitle = "Scanning for devices..."
	elseif #connected == 1 then
		hero_subtitle = "1 device connected"
	elseif #connected > 1 then
		hero_subtitle = string.format("%d devices connected", #connected)
	else
		hero_subtitle = if adapter ~= nil and adapter.alias ~= "" then adapter.alias else "Ready"
	end

	local trailing_items: { any } = {}
	if powered then
		table.insert(
			trailing_items,
			ui.button({
				key = "bt_scan_btn",
				label = if discovering then "Scanning" else "Scan",
				icon = if discovering then "󰑐" else "󰍉",
				variant = if discovering then "primary" else "ghost",
				active = discovering,
				padding = { h = 8 },
				tooltip = if discovering then "Stop scanning" else "Scan for nearby devices",
				on_press = "toggle_scan",
			})
		)
	end
	if has_adapter then
		table.insert(
			trailing_items,
			ui.toggle({
				key = "bt_power_toggle",
				label = "",
				width = 44,
				padding = { h = 4 },
				gap = 0,
				tooltip = if powered then "Turn Bluetooth off" else "Turn Bluetooth on",
				checked = powered,
				on_change = "toggle_power",
			})
		)
	end

	local root_children: { any } = {
		ui.row({
			key = "bt_hero",
			width = inner_width,
			align = "center",
			gap = 8,
		}, {
			ui.box({
				key = "bt_hero_badge",
				width = 38,
				height = 38,
				align = "center",
				justify = "center",
				radius = 6,
				bg = if powered then "accent.bg" else "surface.raised",
				border_color = if powered then (glyph_color or "accent") else "border.muted",
				border_width = 1,
			}, {
				ui.icon({
					glyph = glyph,
					size = 18,
					color = if powered then "accent.fg" else "text.muted",
				}),
			}),
			ui.col({ flex = 1, min_width = 0, gap = 2 }, {
				ui.text("Bluetooth", {
					key = "bt_hero_title",
					font_size = 14,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
				ui.text(hero_subtitle, {
					key = "bt_hero_subtitle",
					font_size = 11,
					color = "text.muted",
					ellipsize = true,
				}),
			}),
			ui.row({ align = "center", gap = 4 }, trailing_items),
		}),
	}

	if discovering then
		table.insert(
			root_children,
			ui.progress({
				key = "bt_scan_progress",
				width = inner_width,
				fraction = 0.35,
				pulsing = true,
				height = 3,
				color = "accent",
			})
		)
	else
		table.insert(root_children, ui.separator({ width = inner_width }))
	end

	if type(state.status_message) == "string" and state.status_message ~= "" then
		table.insert(
			root_children,
			ui.row({
				key = "bt_status_banner",
				width = inner_width,
				align = "center",
				gap = 6,
				padding = { v = 6, h = 10 },
				bg = "urgent.bg",
				border_color = "urgent",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ glyph = "󰀦", size = 13, color = "urgent" }),
				ui.text(state.status_message, {
					key = "bt_status_message",
					flex = 1,
					min_width = 0,
					font_size = 11,
					color = "text.strong",
					wrap = true,
				}),
			})
		)
	end

	if not has_adapter then
		table.insert(
			root_children,
			ui.col({
				key = "bt_unavailable_state",
				width = inner_width,
				align = "center",
				justify = "center",
				padding = { v = 24, h = 16 },
				gap = 6,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ glyph = "󰂲", size = 24, color = "text.muted" }),
				ui.text("Bluetooth unavailable", {
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
				}),
				ui.text("No Bluetooth adapter or BlueZ service detected.", {
					font_size = 11,
					color = "text.muted",
					wrap = true,
					align = "center",
				}),
			})
		)
		return ui.col({
			key = "bt_panel_root",
			width = inner_width,
			gap = 10,
			on_key = "panel_key",
		}, root_children)
	end

	if not powered then
		table.insert(
			root_children,
			ui.col({
				key = "bt_off_state",
				width = inner_width,
				align = "center",
				justify = "center",
				padding = { v = 24, h = 16 },
				gap = 8,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ glyph = "󰂲", size = 24, color = "text.muted" }),
				ui.text("Bluetooth is off", {
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
				}),
				ui.text("Turn on Bluetooth to connect to paired or nearby devices.", {
					font_size = 11,
					color = "text.muted",
					wrap = true,
					align = "center",
				}),
				ui.button({
					key = "bt_turn_on_btn",
					label = "Turn On",
					variant = "primary",
					padding = { h = 14 },
					on_press = "toggle_power",
				}),
			})
		)
		return ui.col({
			key = "bt_panel_root",
			width = inner_width,
			gap = 10,
			on_key = "panel_key",
		}, root_children)
	end

	local list_children: { any } = {}

	if #connected > 0 then
		local sec: { any } = {
			ui.section_header({
				width = row_width,
				title = "Connected",
				trailing = ui.text(tostring(#connected), { font_size = 11, color = "text.muted" }),
			}),
		}
		for _, dev in ipairs(connected) do
			table.insert(sec, build_connected_row(dev, row_width))
		end
		table.insert(list_children, ui.col({ key = "bt_connected_section", width = row_width, gap = 6 }, sec))
	end

	if #paired > 0 then
		local sec: { any } = {}
		if #connected > 0 then
			table.insert(sec, ui.separator({ width = row_width }))
		end
		table.insert(
			sec,
			ui.section_header({
				width = row_width,
				title = "Paired",
				trailing = ui.text(tostring(#paired), { font_size = 11, color = "text.muted" }),
			})
		)
		for _, dev in ipairs(paired) do
			table.insert(sec, build_paired_row(dev, row_width))
		end
		table.insert(list_children, ui.col({ key = "bt_paired_section", width = row_width, gap = 6 }, sec))
	end

	if discovering or #available > 0 then
		local sec: { any } = {}
		if #connected > 0 or #paired > 0 then
			table.insert(sec, ui.separator({ width = row_width }))
		end
		table.insert(
			sec,
			ui.section_header({
				width = row_width,
				title = "Available",
				trailing = ui.text(if discovering then "Scanning..." else tostring(#available), {
					font_size = 11,
					color = if discovering then "accent" else "text.muted",
				}),
			})
		)
		if #available > 0 then
			for _, dev in ipairs(available) do
				table.insert(sec, build_available_row(dev, row_width))
			end
		else
			table.insert(
				sec,
				ui.text("Searching for nearby Bluetooth devices...", {
					key = "bt_scanning_hint",
					font_size = 11,
					color = "text.muted",
				})
			)
		end
		table.insert(list_children, ui.col({ key = "bt_available_section", width = row_width, gap = 6 }, sec))
	end

	if #list_children == 0 then
		table.insert(
			list_children,
			ui.text("No Bluetooth devices found. Click Scan to search nearby.", {
				key = "bt_empty_devices",
				font_size = 11,
				color = "text.muted",
				wrap = true,
			})
		)
	end

	table.insert(
		root_children,
		ui.scroll({
			key = "bt_device_scroll",
			width = inner_width,
			axis = "vertical",
			max_height = scroll_max_h,
			clip = true,
			padding = { right = 16, bottom = 4 },
			gap = 10,
		}, list_children)
	)

	return ui.col({
		key = "bt_panel_root",
		width = inner_width,
		gap = 10,
		on_key = "panel_key",
	}, root_children)
end

return Panel
