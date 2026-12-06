--!strict
-- omarchy.power panel builder & 24h hourly usage chart (WI-20A)

export type BatteryInfo = {
	is_present: boolean,
	percentage: number,
	state: string,
	time_to_empty: number,
	time_to_full: number,
	energy: number,
	energy_rate: number,
	energy_full: number,
	energy_full_design: number,
	capacity: number,
}

export type SleepInfo = {
	drain_pct: number,
	duration_secs: number,
	s0ix_residency_pct: number?,
}

export type HourlyBucket = {
	hour_epoch: number,
	avg_percentage: number,
	min_percentage: number,
	max_percentage: number,
	charging: boolean,
	sample_count: number,
}

export type PowerState = {
	config: { [string]: any },
	show_percentage: boolean,
	on_battery: boolean,
	battery: BatteryInfo,
	active_profile: string,
	profiles: { string },
	charge_limit_enabled: boolean,
	charge_limit_percent: number,
	top_up_once: boolean,
	usage_24h: { HourlyBucket },
	last_sleep: SleepInfo?,
	hovered_bucket_idx: number?,
	panel_open: boolean,
	low_battery_notified: boolean,
}

local Panel = {}

local DISCHARGING_GLYPHS = { "󰂎", "󰁺", "󰁻", "󰁼", "󰁽", "󰁾", "󰁿", "󰂀", "󰂁", "󰂂", "󰁹" }
local CHARGING_GLYPHS = { "󰢟", "󰢜", "󰂆", "󰂇", "󰂈", "󰢝", "󰂉", "󰢞", "󰂊", "󰂋", "󰂅" }

local PROFILE_META: { [string]: { label: string, icon: string } } = {
	["power-saver"] = { label = "Power-saver", icon = "󰌪" },
	["balanced"] = { label = "Balanced", icon = "󰊚" },
	["performance"] = { label = "Performance", icon = "󰓅" },
}

function Panel.is_charging(batt_state: string): boolean
	return batt_state == "charging" or batt_state == "pending-charge"
end

function Panel.is_full(batt_state: string): boolean
	return batt_state == "fully-charged"
end

function Panel.battery_glyph(batt: BatteryInfo): string
	local pct = math.clamp(batt.percentage or 0, 0, 100)
	local idx = math.clamp(math.floor(pct / 10 + 0.5) + 1, 1, 11)
	if Panel.is_full(batt.state) then
		return "󰁹"
	elseif Panel.is_charging(batt.state) then
		return CHARGING_GLYPHS[idx]
	end
	return DISCHARGING_GLYPHS[idx]
end

function Panel.format_duration(secs: number): string
	if not secs or secs <= 0 then
		return "--"
	end
	local total_mins = math.floor(secs / 60 + 0.5)
	local hours = math.floor(total_mins / 60)
	local mins = total_mins % 60
	if hours > 0 and mins > 0 then
		return string.format("%dh %dm", hours, mins)
	elseif hours > 0 then
		return string.format("%dh", hours)
	end
	return string.format("%dm", math.max(1, mins))
end

function Panel.status_phrase(state: PowerState): string
	local b = state.battery
	if b.state == "charging" then
		return "Charging"
	elseif b.state == "fully-charged" then
		return "Fully charged"
	elseif b.state == "pending-charge" then
		if state.charge_limit_enabled then
			return string.format("Plugged in (%d%% limit)", state.charge_limit_percent)
		end
		return "Plugged in"
	elseif b.state == "empty" then
		return "Empty"
	elseif b.state == "discharging" or b.state == "pending-discharge" then
		return "Discharging"
	end
	return if state.on_battery then "On battery" else "On AC power"
end

function Panel.bar_tooltip(state: PowerState): string
	local pct = math.floor(math.clamp(state.battery.percentage or 0, 0, 100) + 0.5)
	local phrase = Panel.status_phrase(state)
	if Panel.is_charging(state.battery.state) and state.battery.time_to_full > 0 then
		return string.format("%d%% · %s · %s to full", pct, phrase, Panel.format_duration(state.battery.time_to_full))
	elseif state.battery.state == "discharging" and state.battery.time_to_empty > 0 then
		return string.format("%d%% · %s · %s left", pct, phrase, Panel.format_duration(state.battery.time_to_empty))
	end
	return string.format("%d%% · %s", pct, phrase)
end

local function battery_health_pct(b: BatteryInfo): number
	if b.capacity and b.capacity > 0 then
		return math.clamp(b.capacity, 0, 100)
	end
	if b.energy_full_design and b.energy_full_design > 0 and b.energy_full and b.energy_full > 0 then
		return math.clamp((b.energy_full / b.energy_full_design) * 100, 0, 100)
	end
	return 100
end

local function stat_tile(label: string, value: string, color: string?, sub: string?): any
	local items: { any } = {
		ui.text(label, { font_size = 10, opacity = 0.65 }),
		ui.text(value, { font_size = 12, font_weight = "semibold", color = color }),
	}
	if sub and sub ~= "" then
		table.insert(items, ui.text(sub, { font_size = 10, color = color, opacity = if color then 1.0 else 0.7 }))
	end
	return ui.col({
		padding = { v = 6, h = 8 },
		gap = 2,
		bg = "surface.raised",
		radius = 4,
	}, items)
end

function Panel.build_usage_chart(state: PowerState, width: number, height: number): any
	local pad_left = 28
	local pad_right = 8
	local pad_top = 10
	local pad_bottom = 18
	local plot_w = math.max(1, width - pad_left - pad_right)
	local plot_h = math.max(1, height - pad_top - pad_bottom)

	local ops: { any } = {
		ui.draw.rect({
			x = 0,
			y = 0,
			width = width,
			height = height,
			fill = "surface.raised",
			stroke = "popup.border",
			stroke_width = 1,
			radius = 4,
		}),
	}

	-- Horizontal reference lines at 100%, 50%, 0%
	for _, ref in ipairs({ { pct = 100, label = "100" }, { pct = 50, label = "50" }, { pct = 0, label = "0" } }) do
		local y = pad_top + plot_h * (1 - ref.pct / 100)
		table.insert(
			ops,
			ui.draw.line({
				x1 = pad_left,
				y1 = y,
				x2 = pad_left + plot_w,
				y2 = y,
				stroke = "border.muted",
				stroke_width = 1,
			})
		)
		table.insert(
			ops,
			ui.draw.text({
				x = pad_left - 4,
				y = y - 4,
				text = ref.label,
				color = "bar.fg",
				font_size = 8,
				align = "right",
			})
		)
	end

	-- Optional charge limit reference line
	if state.charge_limit_enabled and state.charge_limit_percent > 0 then
		local ly = pad_top + plot_h * (1 - math.clamp(state.charge_limit_percent, 0, 100) / 100)
		table.insert(
			ops,
			ui.draw.line({
				x1 = pad_left,
				y1 = ly,
				x2 = pad_left + plot_w,
				y2 = ly,
				stroke = "accent",
				stroke_width = 1,
			})
		)
	end

	local buckets = state.usage_24h
	local n = math.min(#buckets, 24)
	if n > 0 then
		local slots = 24
		local slot_w = plot_w / slots
		local bar_w = math.max(3, slot_w - 3)
		local start_slot = slots - n
		local line_points: { { x: number, y: number } } = {}

		for i = 1, n do
			local b = buckets[i]
			local pct = math.clamp(b.avg_percentage or 0, 0, 100)
			local bar_h = math.max(2, plot_h * (pct / 100))
			local bx = pad_left + (start_slot + i - 1) * slot_w + 1
			local by = pad_top + plot_h - bar_h
			local bar_color = if pct <= 15
				then "urgent"
				elseif b.charging then "accent"
				else "bar.fg"
			local is_hovered = (state.hovered_bucket_idx == i)

			table.insert(
				ops,
				ui.draw.rect({
					x = bx,
					y = by,
					width = bar_w,
					height = bar_h,
					fill = bar_color,
					stroke = if is_hovered then "bar.fg" else nil,
					stroke_width = if is_hovered then 1 else nil,
					radius = 2,
				})
			)

			table.insert(line_points, { x = bx + bar_w / 2, y = by })
		end

		if #line_points >= 2 then
			table.insert(
				ops,
				ui.draw.polyline({
					points = line_points,
					stroke = "accent",
					stroke_width = 1.5,
				})
			)
		end
	else
		table.insert(
			ops,
			ui.draw.text({
				x = pad_left + plot_w / 2,
				y = pad_top + plot_h / 2 - 5,
				text = "Collecting 24h battery history...",
				color = "bar.fg",
				font_size = 10,
				align = "center",
			})
		)
	end

	-- X-axis labels
	table.insert(
		ops,
		ui.draw.text({
			x = pad_left,
			y = height - 12,
			text = "-24h",
			color = "bar.fg",
			font_size = 8,
			align = "left",
		})
	)
	table.insert(
		ops,
		ui.draw.text({
			x = pad_left + plot_w / 2,
			y = height - 12,
			text = "-12h",
			color = "bar.fg",
			font_size = 8,
			align = "center",
		})
	)
	table.insert(
		ops,
		ui.draw.text({
			x = pad_left + plot_w,
			y = height - 12,
			text = "Now",
			color = "bar.fg",
			font_size = 8,
			align = "right",
		})
	)

	local tooltip = "24-hour battery history"
	if state.hovered_bucket_idx ~= nil then
		local hb = buckets[state.hovered_bucket_idx]
		if hb ~= nil then
			local mode_tag = if hb.charging then "Charging" else "Discharging"
			tooltip = string.format("%d%% · %s", math.floor(hb.avg_percentage + 0.5), mode_tag)
		end
	end

	return ui.canvas({
		key = "battery_usage_chart",
		width = width,
		height = height,
		ops = ops,
		tooltip = tooltip,
		on_hover_change = "chart_hover",
	})
end

function Panel.render(state: PowerState, panel_ctx: any): any
	if not state.battery.is_present then
		return nil
	end

	local b = state.battery
	local pct = math.clamp(b.percentage or 0, 0, 100)
	local rounded_pct = math.floor(pct + 0.5)
	local charging = Panel.is_charging(b.state)
	local low = (b.state == "discharging" and pct <= 10)
	local glyph = Panel.battery_glyph(b)
	local panel_width = if panel_ctx and panel_ctx.width and panel_ctx.width > 0 then panel_ctx.width else 380

	local time_label = if charging then "Time to full" else "Time left"
	local time_secs = if charging then b.time_to_full else b.time_to_empty
	local time_value = Panel.format_duration(time_secs)

	local charge_limit_fraction: number? = if state.charge_limit_enabled
		then math.clamp(state.charge_limit_percent / 100, 0, 1)
		else nil

	local stat_tiles: { any } = {
		stat_tile("Battery size", string.format("%.1f Wh", b.energy_full or 0), nil, nil),
		stat_tile("Battery health", string.format("%d%%", math.floor(battery_health_pct(b) + 0.5)), nil, nil),
		stat_tile(time_label, time_value, nil, nil),
		stat_tile("Rate", string.format("%.1f W", b.energy_rate or 0), nil, nil),
	}

	if state.last_sleep ~= nil then
		local sl = state.last_sleep
		local sleep_val = string.format("-%.0f%% · %s", sl.drain_pct, Panel.format_duration(sl.duration_secs))
		local s0ix_warn: string? = nil
		local warn_color: string? = nil
		if sl.s0ix_residency_pct ~= nil and sl.s0ix_residency_pct < 80 then
			s0ix_warn = string.format("Low S0ix residency (%d%%)", math.floor(sl.s0ix_residency_pct + 0.5))
			warn_color = "#e0af68"
		end
		table.insert(stat_tiles, stat_tile("Last sleep", sleep_val, warn_color, s0ix_warn))
	end

	-- Power profile options
	local available_profiles = if #state.profiles > 0
		then state.profiles
		else { "power-saver", "balanced", "performance" }
	local profile_options: { any } = {}
	for _, prof in ipairs(available_profiles) do
		local meta = PROFILE_META[prof]
		table.insert(profile_options, {
			value = prof,
			label = if meta then meta.label else prof,
			icon = if meta then meta.icon else nil,
		})
	end

	local children: { any } = {
		ui.panel_hero({
			key = "power_hero",
			icon = glyph,
			icon_size = 24,
			title = Panel.status_phrase(state),
			subtitle = time_value ~= "--" and (time_value .. (if charging then " to full" else " remaining")) or nil,
			color = if low then "urgent" else nil,
			trailing = ui.text(string.format("%d%%", rounded_pct), {
				key = "power_hero_pct",
				font_size = 28,
				font_weight = "bold",
				color = if low then "urgent" else nil,
			}),
		}),
		ui.progress({
			key = "battery_progress",
			fraction = pct / 100,
			tick = charge_limit_fraction,
			pulsing = charging,
			height = 8,
			color = if low then "urgent" else "accent",
		}),
		ui.grid({
			key = "power_stats_grid",
			columns = 2,
			col_gap = 8,
			row_gap = 6,
		}, stat_tiles),
		ui.section_header({ title = "Last 24 Hours" }),
		Panel.build_usage_chart(state, 352, 104),
		ui.separator(),
		ui.toggle({
			key = "charge_limit_toggle",
			label = string.format("Battery Saver (%d%% limit)", state.charge_limit_percent),
			description = "Cap charging threshold to preserve battery health",
			checked = state.charge_limit_enabled,
			on_change = "toggle_charge_limit",
		}),
		ui.toggle({
			key = "top_up_once_toggle",
			label = "Top up to 100% once",
			description = "Temporarily charge to 100% for the current cycle",
			checked = state.top_up_once,
			disabled = not state.charge_limit_enabled,
			on_change = "top_up_once",
		}),
		ui.section_header({ title = "Power Profile" }),
		ui.segmented({
			key = "power_profile_picker",
			selected = state.active_profile,
			options = profile_options,
			on_change = "set_power_profile",
		}),
	}

	return ui.col({
		key = "power_panel_root",
		width = panel_width,
		padding = 14,
		gap = 10,
		bg = "popup.bg",
		on_key = "panel_key",
	}, children)
end

return Panel
