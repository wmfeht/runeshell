--!strict
-- Declarative KeyboardPanel view for RuneGB hardware lighting control.

local model = require("model")

type DeviceInfo = model.DeviceInfo
type HsvColor = model.HsvColor
type SwatchEntry = model.SwatchEntry

local M = {}

local DEVICE_CONTROLS_INDENT = 26

local function swatchRow(
	swatches: { SwatchEntry },
	selectedHex: string,
	actionHandler: string,
	deviceIndex: number?,
	keyPrefix: string,
	availableWidth: number
): ViewNode
	local count = #swatches
	local gap = 4
	local diameter = 22
	if count > 1 then
		local maxDiameterAt4 = math.floor((availableWidth - (count - 1) * 4) / count)
		if maxDiameterAt4 >= 12 then
			diameter = model.clamp(maxDiameterAt4, 12, 22)
		else
			gap = 2
			local maxDiameterAt2 = math.floor((availableWidth - (count - 1) * 2) / count)
			diameter = model.clamp(maxDiameterAt2, 8, 22)
			if count * diameter + (count - 1) * gap > availableWidth then
				gap = 1
				diameter = math.max(1, math.floor((availableWidth - (count - 1)) / count))
			end
		end
	elseif count == 1 then
		diameter = model.clamp(math.floor(availableWidth), 8, 22)
	end

	local nodes: { ViewNode } = {}
	for i, sw in ipairs(swatches) do
		local isSelected = selectedHex ~= "" and selectedHex == sw.hex
		local borderColor = if isSelected
			then "bar.fg"
			elseif model.isBlack(sw.hex) then "#ffffff99"
			else "#ffffff59"
		local payload: { [string]: any } = { color = sw.hex }
		if deviceIndex ~= nil then
			payload.index = deviceIndex
		end
		table.insert(
			nodes,
			ui.dot({
				key = keyPrefix .. ":" .. tostring(i),
				diameter = diameter,
				fill = sw.hex,
				border_color = borderColor,
				border_width = if isSelected then 2 else 1,
				tooltip = sw.name,
				on_press = ui.action(actionHandler, payload),
			})
		)
	end
	return ui.row({
		key = keyPrefix .. ":row",
		width = availableWidth,
		gap = gap,
		align = "center",
		justify = if count > 1 then "space-between" else "start",
	}, nodes)
end

local function heroStatus(state: any): string
	if state.client.connected then
		local count = #state.client.devices
		if count == 0 then
			return "No devices found"
		end
		return model.plural(count, "device")
	end
	if state.client.serverStarting then
		return "Starting OpenRGB…"
	end
	return "Not connected"
end

local function isDeviceOff(state: any, name: string): boolean
	return state.off_map[name] ~= nil
end

local function isStealth(state: any): boolean
	local devices = state.client.devices
	if #devices == 0 then
		return false
	end
	for _, dev in ipairs(devices) do
		if not isDeviceOff(state, dev.name) then
			return false
		end
	end
	return true
end

local function renderDeviceRow(
	state: any,
	dev: DeviceInfo,
	rowIndex: number,
	swatches: { SwatchEntry },
	innerWidth: number
): ViewNode
	local mode = model.activeMode(dev)
	local off = isDeviceOff(state, dev.name)
	local expanded = state.expanded_device == rowIndex
	local selected = state.cursor_active and state.selected_index == rowIndex
	local editHex = model.hsvToHex(state.edit_hsv.h, state.edit_hsv.s, state.edit_hsv.v)
	local colorHex = ""
	if not off then
		if expanded and mode ~= nil and mode.acceptsColor then
			colorHex = editHex
		else
			colorHex = model.hexOf(dev.color)
		end
	end

	local header = ui.row({
		key = "device-header:" .. tostring(rowIndex),
		width = innerWidth,
		gap = 10,
		align = "center",
		padding = { v = 6 },
		radius = 6,
		bg = if expanded then "#ffffff14" elseif selected then "#ffffff0c" else nil,
		on_press = ui.action("toggle_expand", { index = rowIndex }),
		on_secondary_press = ui.action("step_mode", { index = rowIndex, delta = 1 }),
	}, {
		ui.icon({
			glyph = model.typeIcon(dev.typeName),
			size = 16,
			color = "bar.fg",
			opacity = if off then 0.55 else 1.0,
		}),
		ui.col({
			flex = 1,
			min_width = 0,
			gap = 2,
			opacity = if off then 0.55 else 1.0,
		}, {
			ui.text(model.displayName(dev), {
				color = "bar.fg",
				font_weight = "medium",
				ellipsize = true,
			}),
			ui.text(model.deviceSubtitle(dev), {
				color = "bar.fg",
				opacity = 0.65,
				font_size = 11,
				ellipsize = true,
			}),
		}),
		ui.dot({
			key = "device-dot:" .. tostring(rowIndex),
			diameter = 14,
			fill = if colorHex ~= "" then colorHex else "transparent",
			border_color = if colorHex ~= "" then "#ffffff80" else "#ffffff4d",
			border_width = 1,
		}),
		ui.button({
			key = "device-power:" .. tostring(rowIndex),
			label = "",
			icon = "\u{f0425}",
			variant = "ghost",
			width = 28,
			height = 28,
			padding = { h = 5, v = 1 },
			gap = 0,
			opacity = if off then 1.0 else 0.55,
			tooltip = if off then "Turn its lighting back on" else "Turn its lighting off",
			on_press = ui.action("toggle_device_power", { index = rowIndex }),
		}),
	})

	local rowChildren: { ViewNode } = { header }

	if expanded then
		local controlsWidth = math.max(120, innerWidth - DEVICE_CONTROLS_INDENT)
		local controlNodes: { ViewNode } = {}
		table.insert(
			controlNodes,
			ui.dropdown({
				key = "device-mode:" .. tostring(rowIndex),
				label = "Mode",
				width = controlsWidth,
				selected = tostring(dev.activeMode),
				options = model.modeOptions(dev),
				on_change = ui.action("set_mode", { device_index = rowIndex }),
			})
		)

		if mode ~= nil and mode.acceptsColor then
			table.insert(
				controlNodes,
				swatchRow(
					swatches,
					colorHex,
					"pick_device_color",
					rowIndex,
					"swatch:dev:" .. tostring(rowIndex),
					controlsWidth
				)
			)
			table.insert(
				controlNodes,
				ui.slider({
					key = "slider-hue:" .. tostring(rowIndex),
					label = "Hue",
					width = controlsWidth,
					min = 0,
					max = 359,
					step = 1,
					value = state.edit_hsv.h,
					unit = "°",
					on_change = ui.action("preview_hsv", { field = "h", index = rowIndex }),
					on_commit = ui.action("commit_hsv", { index = rowIndex }),
				})
			)
			table.insert(
				controlNodes,
				ui.slider({
					key = "slider-sat:" .. tostring(rowIndex),
					label = "Saturation",
					width = controlsWidth,
					min = 0,
					max = 100,
					step = 1,
					value = state.edit_hsv.s,
					unit = "%",
					on_change = ui.action("preview_hsv", { field = "s", index = rowIndex }),
					on_commit = ui.action("commit_hsv", { index = rowIndex }),
				})
			)
			table.insert(
				controlNodes,
				ui.slider({
					key = "slider-val:" .. tostring(rowIndex),
					label = "Value",
					width = controlsWidth,
					min = 0,
					max = 100,
					step = 1,
					value = state.edit_hsv.v,
					unit = "%",
					on_change = ui.action("preview_hsv", { field = "v", index = rowIndex }),
					on_commit = ui.action("commit_hsv", { index = rowIndex }),
				})
			)
		elseif mode ~= nil then
			table.insert(
				controlNodes,
				ui.text(
					mode.name .. " has no color of its own. Pick a swatch above to switch to a static color.",
					{
						width = controlsWidth,
						color = "bar.fg",
						opacity = 0.65,
						font_size = 11,
						wrap = true,
					}
				)
			)
		end

		if mode ~= nil and mode.hasBrightness then
			local pct = model.round(model.rangeT(mode.brightness, mode.brightnessMin, mode.brightnessMax) * 100)
			table.insert(
				controlNodes,
				ui.slider({
					key = "slider-brightness:" .. tostring(rowIndex),
					label = "Brightness",
					width = controlsWidth,
					min = 0,
					max = 100,
					step = 1,
					value = pct,
					unit = "%",
					on_commit = ui.action("set_brightness", { index = rowIndex }),
				})
			)
		end

		if mode ~= nil and mode.hasSpeed then
			local pct = model.round(model.rangeT(mode.speed, mode.speedMin, mode.speedMax) * 100)
			table.insert(
				controlNodes,
				ui.slider({
					key = "slider-speed:" .. tostring(rowIndex),
					label = "Speed",
					width = controlsWidth,
					min = 0,
					max = 100,
					step = 1,
					value = pct,
					unit = "%",
					on_commit = ui.action("set_speed", { index = rowIndex }),
				})
			)
		end

		if mode ~= nil and mode.canSave then
			table.insert(
				controlNodes,
				ui.button({
					key = "save-device:" .. tostring(rowIndex),
					label = "Save to device",
					icon = "\u{f0193}",
					width = controlsWidth,
					tooltip = "Write the current mode to the device's own memory so it survives a reboot",
					on_press = ui.action("save_device", { index = rowIndex }),
				})
			)
		end

		table.insert(
			rowChildren,
			ui.col({
				key = "device-controls:" .. tostring(rowIndex),
				width = innerWidth,
				padding = { top = 4, bottom = 8, left = DEVICE_CONTROLS_INDENT },
				gap = 10,
			}, controlNodes)
		)
	end

	return ui.col({
		key = "device-row:" .. tostring(rowIndex),
		width = innerWidth,
		align = "stretch",
		gap = 4,
	}, rowChildren)
end

function M.render(state: any, panelCtx: PanelCtx): ViewNode
	local connected = state.client.connected == true
	local devices: { DeviceInfo } = state.client.devices
	local stealth = isStealth(state)
	local summary = model.summaryColor(devices)
	local deviceAccent = state.get_device_accent()
	local swatches = model.swatches(deviceAccent)

	local innerWidth = if panelCtx.width > 0 then math.max(160, panelCtx.width) else 350
	local maxHeight: number? = if panelCtx.max_height > 0 then math.max(120, panelCtx.max_height) else nil

	local heroTrailing: ViewNode? = nil
	if connected and #devices > 0 then
		heroTrailing = ui.toggle({
			key = "master-stealth",
			label = "",
			checked = not stealth,
			width = 36,
			height = 24,
			padding = { h = 1 },
			gap = 0,
			tooltip = if stealth
				then "Lights back on"
				else "Stealth mode — every light off, remembered per device",
			on_change = "toggle_stealth",
		})
	end

	local children: { ViewNode } = {
		ui.panel_hero({
			key = "omargb-hero",
			icon = "\u{f0335}",
			title = "RuneGB",
			subtitle = heroStatus(state),
			trailing = heroTrailing,
		}),
		ui.separator(),
	}

	if not connected then
		local errMsg = state.client.lastError
		local desc: string
		if state.client.serverStarting then
			desc = "Waiting for the OpenRGB server to come up…"
		elseif errMsg ~= "" then
			desc = errMsg
		else
			desc = "Nothing answers on "
				.. state.client.host
				.. ":"
				.. tostring(state.client.port)
				.. ". OpenRGB has to run as an SDK server for the bar to talk to it."
		end

		local discNodes: { ViewNode } = {
			ui.text(desc, {
				width = innerWidth,
				color = "bar.fg",
				opacity = 0.7,
				wrap = true,
			}),
		}

		if not state.has_openrgb then
			table.insert(
				discNodes,
				ui.button({
					key = "install-openrgb",
					label = "Install OpenRGB",
					icon = "\u{f01da}",
					width = innerWidth,
					tooltip = "Install OpenRGB via floating terminal",
					on_press = "install_openrgb",
				})
			)
		elseif not state.client.serverStarting then
			table.insert(
				discNodes,
				ui.button({
					key = "start-openrgb",
					label = "Start OpenRGB server",
					icon = "\u{f0425}",
					width = innerWidth,
					on_press = "start_server",
				})
			)
		end

		table.insert(
			children,
			ui.col({
				key = "omargb-disconnected",
				width = innerWidth,
				align = "stretch",
				gap = 10,
			}, discNodes)
		)
	else
		if state.action_error ~= "" then
			table.insert(
				children,
				ui.text(state.action_error, {
					key = "omargb-error",
					width = innerWidth,
					color = "urgent",
					wrap = true,
				})
			)
		end

		-- All Devices section
		table.insert(
			children,
			ui.col({
				key = "omargb-all-devices",
				width = innerWidth,
				align = "stretch",
				gap = 10,
			}, {
				ui.section_header({ title = "ALL DEVICES" }),
				swatchRow(swatches, summary, "set_all", nil, "swatch:all", innerWidth),
				ui.col({
					key = "theme-sync-row",
					width = innerWidth,
					gap = 2,
				}, {
					ui.row({
						width = innerWidth,
						align = "center",
						gap = 10,
					}, {
						ui.text("Follow the theme accent", {
							flex = 1,
							min_width = 0,
							color = "bar.fg",
							ellipsize = true,
							on_press = "toggle_theme_sync",
						}),
						ui.toggle({
							key = "theme-sync-toggle",
							label = "",
							checked = state.config.themeSync == true,
							width = 36,
							height = 24,
							padding = { h = 1 },
							gap = 0,
							on_change = "toggle_theme_sync",
						}),
					}),
					ui.text("Repaint every device with the accent whenever the theme changes", {
						width = innerWidth,
						color = "bar.fg",
						opacity = 0.65,
						font_size = 11,
						wrap = true,
					}),
				}),
			})
		)

		table.insert(children, ui.separator())

		-- Devices section
		local deviceNodes: { ViewNode } = {
			ui.section_header({
				title = "DEVICES",
				trailing = ui.button({
					key = "refresh-devices",
					label = "",
					icon = "\u{f0450}",
					variant = "ghost",
					width = 28,
					height = 28,
					padding = { h = 5, v = 1 },
					gap = 0,
					tooltip = "Refresh devices",
					on_press = "refresh",
				}),
			}),
		}

		if #devices == 0 then
			table.insert(
				deviceNodes,
				ui.text(
					"OpenRGB found no devices. Check `openrgb --list-devices` after installing its udev rules.",
					{
						width = innerWidth,
						color = "bar.fg",
						opacity = 0.65,
						wrap = true,
					}
				)
			)
		else
			for i, dev in ipairs(devices) do
				table.insert(deviceNodes, renderDeviceRow(state, dev, i, swatches, innerWidth))
			end
		end

		table.insert(
			children,
			ui.col({
				key = "omargb-devices",
				width = innerWidth,
				align = "stretch",
				gap = 4,
			}, deviceNodes)
		)
	end

	return ui.scroll({
		key = "omargb-panel",
		width = innerWidth,
		max_height = maxHeight,
		on_key = "panel_key",
	}, {
		ui.col({
			width = innerWidth,
			align = "stretch",
			gap = 12,
		}, children),
	})
end

return M
