--!strict
-- omarchy.monitor panel builder (WI-19)

local LayoutMap = require("layout_map")

type MonitorInfo = LayoutMap.MonitorInfo
type MonitorMode = LayoutMap.MonitorMode

export type MonitorState = {
	config: { [string]: any },
	monitors: { MonitorInfo },
	selected_index: number,
	text_size_px: number,
	mirror: boolean,
	rotate_menu_open: boolean,
	panel_open: boolean,
	brightness_holdoff: boolean,
	brightness_timer_id: string?,
	queue_busy: boolean,
	pending_queue: { { key: string, program: string, args: { string } } },
	canvas_width: number,
	canvas_height: number,
	drag_session: LayoutMap.DragSession?,
	slider_timers: { [string]: string },
	slider_pending: { [string]: { program: string, args: { string }, sig: string } },
	last_written_slider: { [string]: string },
}

local Panel = {}

Panel.TEXT_SIZE_STOPS = { 9, 10, 11, 12, 14, 16, 20 }

local SCALE_CANDIDATES: { { label: string, value: number, num: number, den: number } } = {
	{ label = "1", value = 1.0, num = 1, den = 1 },
	{ label = "1.25", value = 1.25, num = 5, den = 4 },
	{ label = "1.6", value = 1.6, num = 8, den = 5 },
	{ label = "2", value = 2.0, num = 2, den = 1 },
	{ label = "3", value = 3.0, num = 3, den = 1 },
	{ label = "4", value = 4.0, num = 4, den = 1 },
}

local RESOLUTION_PRESETS: { { label: string, width: number, height: number } } = {
	{ label = "1080p", width = 1920, height = 1080 },
	{ label = "1440p", width = 2560, height = 1440 },
	{ label = "4K", width = 3840, height = 2160 },
	{ label = "5K", width = 5120, height = 2880 },
	{ label = "6K", width = 6016, height = 3384 },
	{ label = "8K", width = 7680, height = 4320 },
}

local ROTATION_OPTIONS: { { transform: number, label: string } } = {
	{ transform = 0, label = "0° (Landscape)" },
	{ transform = 1, label = "90° (Portrait)" },
	{ transform = 2, label = "180° (Flipped)" },
	{ transform = 3, label = "270° (Portrait Flipped)" },
}

-- Exact rational divisor check: (width * den) % num == 0 and (height * den) % num == 0
function Panel.is_exact_scale(width: number, height: number, num: number, den: number): boolean
	if width <= 0 or height <= 0 or num <= 0 or den <= 0 then
		return false
	end
	return ((width * den) % num == 0) and ((height * den) % num == 0)
end

function Panel.valid_scales_for(mon: MonitorInfo): { { label: string, value: number } }
	local out: { { label: string, value: number } } = {}
	for _, cand in ipairs(SCALE_CANDIDATES) do
		if Panel.is_exact_scale(mon.width, mon.height, cand.num, cand.den) then
			table.insert(out, { label = cand.label, value = cand.value })
		end
	end
	if #out == 0 then
		table.insert(out, { label = "1", value = 1.0 })
	end
	return out
end

function Panel.text_size_to_stop_index(px: number): number
	local best_idx = 4 -- default 12px
	local best_diff = math.huge
	for i, stop in ipairs(Panel.TEXT_SIZE_STOPS) do
		local diff = math.abs(stop - px)
		if diff < best_diff then
			best_diff = diff
			best_idx = i
		end
	end
	return best_idx
end

local function compute_ppi(mon: MonitorInfo): number?
	if mon.ppi and mon.ppi > 0 then
		return math.floor(mon.ppi + 0.5)
	end
	if mon.width_mm and mon.height_mm and mon.width_mm > 0 and mon.height_mm > 0 then
		local diag_px = math.sqrt(mon.width * mon.width + mon.height * mon.height)
		local diag_in = math.sqrt(mon.width_mm * mon.width_mm + mon.height_mm * mon.height_mm) / 25.4
		if diag_in > 0 then
			return math.floor(diag_px / diag_in + 0.5)
		end
	end
	return nil
end

local function resolution_label(w: number, h: number): string
	for _, preset in ipairs(RESOLUTION_PRESETS) do
		if preset.width == w and preset.height == h then
			return preset.label
		end
	end
	return string.format("%dx%d", w, h)
end

local function available_resolutions(mon: MonitorInfo): { { label: string, width: number, height: number } }
	local seen: { [string]: boolean } = {}
	local out: { { label: string, width: number, height: number } } = {}
	if mon.modes and #mon.modes > 0 then
		for _, mode in ipairs(mon.modes) do
			local key = string.format("%dx%d", mode.width, mode.height)
			if not seen[key] then
				seen[key] = true
				table.insert(out, {
					label = resolution_label(mode.width, mode.height),
					width = mode.width,
					height = mode.height,
				})
			end
		end
	else
		-- Include current resolution plus standard presets up to current native width
		local curr_key = string.format("%dx%d", mon.width, mon.height)
		seen[curr_key] = true
		table.insert(out, {
			label = resolution_label(mon.width, mon.height),
			width = mon.width,
			height = mon.height,
		})
		for _, preset in ipairs(RESOLUTION_PRESETS) do
			local key = string.format("%dx%d", preset.width, preset.height)
			if not seen[key] and preset.width <= mon.width then
				seen[key] = true
				table.insert(out, preset)
			end
		end
	end
	return out
end

local function available_refresh_rates(mon: MonitorInfo): { number }
	local seen: { [number]: boolean } = {}
	local out: { number } = {}
	if mon.modes and #mon.modes > 0 then
		for _, mode in ipairs(mon.modes) do
			if mode.width == mon.width and mode.height == mon.height then
				local hz = math.floor(mode.refresh + 0.5)
				if hz > 0 and not seen[hz] then
					seen[hz] = true
					table.insert(out, hz)
				end
			end
		end
	end
	local cur_hz = math.floor((mon.refresh or 60) + 0.5)
	if not seen[cur_hz] then
		table.insert(out, cur_hz)
	end
	table.sort(out)
	return out
end

function Panel.render(state: MonitorState, panel_ctx: any): any
	local mon = state.monitors[state.selected_index] or state.monitors[1]
	local panel_width = if panel_ctx and panel_ctx.width and panel_ctx.width > 0 then panel_ctx.width else 380

	if mon == nil then
		return ui.col({
			key = "monitor_panel_empty",
			width = panel_width,
			padding = 14,
			gap = 10,
			bg = "popup.bg",
			on_key = "panel_key",
		}, {
			ui.panel_hero({
				icon = "󰍹",
				icon_size = 24,
				title = "No displays detected",
				subtitle = "Waiting for compositor output",
			}),
		})
	end

	local hero_icon = if mon.internal then "󰌢" else "󰍹"
	local title = if mon.description and mon.description ~= "" then mon.description else mon.name
	local ppi = compute_ppi(mon)
	local hz_int = math.floor((mon.refresh or 60) + 0.5)
	local subtitle = if ppi
		then string.format("%d×%d · %d Hz · %d ppi", mon.width, mon.height, hz_int, ppi)
		else string.format("%d×%d · %d Hz", mon.width, mon.height, hz_int)

	local children: { any } = {
		ui.panel_hero({
			key = "monitor_hero",
			icon = hero_icon,
			icon_size = 24,
			title = title,
			subtitle = subtitle,
			trailing = ui.button({
				key = "rotate_btn",
				label = string.format("%d°", LayoutMap.rotation_degrees(mon.transform)),
				variant = "pill",
				tooltip = "Rotation (r)",
				on_press = "toggle_rotate_menu",
			}),
		}),
	}

	-- Multi-display switcher
	if #state.monitors > 1 then
		local switcher_btns: { any } = {}
		for i, m in ipairs(state.monitors) do
			table.insert(
				switcher_btns,
				ui.button({
					key = "select_monitor:" .. m.name,
					label = string.format("%d · %s", i, m.name),
					icon = if m.internal then "󰌢" else "󰍹",
					variant = "pill",
					active = (i == state.selected_index),
					on_press = ui.action("select_monitor", { index = i }),
				})
			)
		end
		table.insert(children, ui.row({ key = "monitor_switcher", gap = 6 }, switcher_btns))
	end

	-- Brightness slider (1..100%)
	table.insert(
		children,
		ui.slider({
			key = "brightness_slider",
			label = "Brightness",
			min = 1,
			max = 100,
			step = 1,
			unit = "%",
			value = math.clamp(math.floor((mon.brightness or 100) + 0.5), 1, 100),
			on_change = "brightness_change",
			on_commit = "brightness_commit",
		})
	)

	-- 7-stop session Text Size slider ([9, 10, 11, 12, 14, 16, 20]px)
	local text_ticks: { any } = {}
	for i, stop in ipairs(Panel.TEXT_SIZE_STOPS) do
		table.insert(text_ticks, { value = i, label = tostring(stop) })
	end
	table.insert(
		children,
		ui.slider({
			key = "text_size_slider",
			label = string.format("Text Size (%dpx)", state.text_size_px),
			min = 1,
			max = #Panel.TEXT_SIZE_STOPS,
			step = 1,
			value = Panel.text_size_to_stop_index(state.text_size_px),
			ticks = text_ticks,
			on_change = "text_size_change",
			on_commit = "text_size_commit",
		})
	)

	-- Exact fractional Scale pills
	local valid_scales = Panel.valid_scales_for(mon)
	local scale_btns: { any } = {}
	for _, sc in ipairs(valid_scales) do
		local is_active = math.abs((mon.scale or 1) - sc.value) < 0.01
		table.insert(
			scale_btns,
			ui.button({
				key = "scale:" .. sc.label,
				label = sc.label .. "×",
				variant = "pill",
				active = is_active,
				on_press = ui.action("set_scale", { monitor = mon.name, scale = sc.label, value = sc.value }),
			})
		)
	end
	table.insert(children, ui.section_header({ title = "Scale" }))
	table.insert(children, ui.row({ key = "scale_pills", gap = 6 }, scale_btns))

	-- Resolution pills
	local res_btns: { any } = {}
	for _, res in ipairs(available_resolutions(mon)) do
		local is_active = (mon.width == res.width and mon.height == res.height)
		table.insert(
			res_btns,
			ui.button({
				key = string.format("res:%dx%d", res.width, res.height),
				label = res.label,
				variant = "pill",
				active = is_active,
				on_press = ui.action("set_resolution", {
					monitor = mon.name,
					width = res.width,
					height = res.height,
					refresh = mon.refresh,
				}),
			})
		)
	end
	table.insert(children, ui.section_header({ title = "Resolution" }))
	table.insert(children, ui.row({ key = "resolution_pills", gap = 6 }, res_btns))

	-- Refresh Rate pills
	local hz_btns: { any } = {}
	for _, hz in ipairs(available_refresh_rates(mon)) do
		local is_active = (math.floor((mon.refresh or 60) + 0.5) == hz)
		table.insert(
			hz_btns,
			ui.button({
				key = "hz:" .. tostring(hz),
				label = tostring(hz) .. " Hz",
				variant = "pill",
				active = is_active,
				on_press = ui.action("set_refresh", {
					monitor = mon.name,
					width = mon.width,
					height = mon.height,
					refresh = hz,
				}),
			})
		)
	end
	table.insert(children, ui.section_header({ title = "Refresh Rate" }))
	table.insert(children, ui.row({ key = "refresh_pills", gap = 6 }, hz_btns))

	-- Mirror / Extend segmented control (multi-monitor)
	if #state.monitors > 1 then
		table.insert(
			children,
			ui.segmented({
				key = "mirror_extend_toggle",
				selected = if state.mirror then "mirror" else "extend",
				options = {
					{ value = "extend", label = "Extend" },
					{ value = "mirror", label = "Mirror" },
				},
				on_change = "set_mirror_mode",
			})
		)
	end

	-- Interactive drag-to-arrange monitor layout map
	table.insert(
		children,
		ui.section_header({
			title = "Arrangement",
			trailing = ui.text("Ctrl+hjkl · r rotate", { font_size = 10, opacity = 0.6 }),
		})
	)
	table.insert(
		children,
		LayoutMap.render(state.monitors, state.selected_index, state.canvas_width, state.canvas_height, state.mirror)
	)

	-- Quarter-turn rotation menu when opened via right-click or 'r'
	if state.rotate_menu_open then
		local rot_rows: { any } = {}
		local cur_t = (mon.transform or 0) % 4
		for _, opt in ipairs(ROTATION_OPTIONS) do
			table.insert(
				rot_rows,
				ui.menu_row({
					key = "rotate:" .. tostring(opt.transform),
					label = opt.label,
					checked = (cur_t == opt.transform),
					on_press = ui.action("set_rotation", {
						monitor = mon.name,
						transform = opt.transform,
					}),
				})
			)
		end
		table.insert(
			children,
			ui.col({
				key = "rotation_menu",
				padding = 6,
				gap = 2,
				bg = "surface.raised",
				border_color = "accent",
				border_width = 1,
				radius = 4,
			}, rot_rows)
		)
	end

	return ui.col({
		key = "monitor_panel_root",
		width = panel_width,
		max_height = 860,
		padding = 14,
		gap = 10,
		bg = "popup.bg",
		on_key = "panel_key",
	}, children)
end

return Panel
