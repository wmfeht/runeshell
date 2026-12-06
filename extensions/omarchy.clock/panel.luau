--!strict
-- omarchy.clock/panel.luau (WI-10)
-- 560px Calendar KeyboardPanel with Hero, Year/Memento Mori progress,
-- fixed 6x7 month grid + ISO week column, wheel & keyboard navigation.

export type DateParts = {
	year: number,
	month: number,
	day: number,
	hour: number,
	min: number,
	sec: number,
	wday: number, -- 1=Sunday .. 7=Saturday
	yday: number,
}

export type ClockConfig = {
	format: string,
	formatAlt: string,
	verticalFormat: string,
	verticalFormatAlt: string,
	weekStartDay: string,
	birthYear: number,
	lifeExpectancy: number,
}

export type ClockState = {
	config: ClockConfig,
	now_ts: number,
	now_parts: DateParts,
	view_year: number,
	view_month: number,
	memento_editing: boolean,
	draft_birth_year: number,
	draft_life_expectancy: number,
	timer_id: string?,
	timer_step_ms: number,
	last_vertical: boolean,
	ring_horizontal: { string },
	ring_vertical: { string },
}

export type DateHelpers = {
	is_leap_year: (year: number) -> boolean,
	days_in_year: (year: number) -> number,
	days_from_civil: (y: number, m: number, d: number) -> number,
	civil_from_days: (z: number) -> (number, number, number),
	iso_week_number: (y: number, m: number, d: number) -> number,
	month_name: (m: number) -> string,
	weekday_name: (sun0_dow: number) -> string,
}

local Panel = {}

local WEEKDAY_SHORT_MON = { "Mo", "Tu", "We", "Th", "Fr", "Sa", "Su" }
local WEEKDAY_SHORT_SUN = { "Su", "Mo", "Tu", "We", "Th", "Fr", "Sa" }

function Panel.render(state: ClockState, panel_ctx: any, helpers: DateHelpers): any
	local today = state.now_parts
	local width = if type(panel_ctx) == "table" and type(panel_ctx.width) == "number" and panel_ctx.width > 0
		then panel_ctx.width
		else 560

	local today_z = helpers.days_from_civil(today.year, today.month, today.day)
	local today_sun_dow = (today_z + 4) % 7
	local today_iso_week = helpers.iso_week_number(today.year, today.month, today.day)
	local today_doy = today_z - helpers.days_from_civil(today.year, 1, 1) + 1
	local year_total = helpers.days_in_year(today.year)
	local year_fraction = math.max(0, math.min(1, (today_doy - 1) / year_total))
	local year_pct = math.floor(year_fraction * 100 + 0.5)

	local hero_title = string.format(
		"%s, %d %s %04d",
		helpers.weekday_name(today_sun_dow),
		today.day,
		helpers.month_name(today.month),
		today.year
	)
	local hero_subtitle = string.format("W%02d · Day %d of %d", today_iso_week, today_doy, year_total)

	local hero = ui.panel_hero({
		key = "clock-panel-hero",
		icon = "󰃭",
		icon_size = 48,
		title = hero_title,
		subtitle = hero_subtitle,
		tooltip = "Click to return to today · Double-click for Memento Mori",
		on_press = "jump_today",
		on_double_press = "toggle_memento_editor",
	})

	-- Year + optional Memento Mori Life progress bars
	local progress_children: { any } = {
		ui.col({
			key = "clock-year-progress-block",
			gap = 4,
			on_double_press = "toggle_memento_editor",
		}, {
			ui.row({ justify = "space-between", align = "center" }, {
				ui.text(string.format("Year %04d", today.year), { font_size = 11, opacity = 0.8 }),
				ui.text(string.format("%d%%", year_pct), { font_size = 11, font_weight = "semibold" }),
			}),
			ui.progress({
				key = "clock-year-progress",
				fraction = year_fraction,
				height = 6,
				color = "accent",
			}),
		}),
	}

	if state.config.birthYear > 0 then
		local age_years = (today.year - state.config.birthYear) + ((today_doy - 1) / year_total)
		local life_exp = math.max(1, state.config.lifeExpectancy)
		local life_fraction = math.max(0, math.min(1, age_years / life_exp))
		local life_pct = math.floor(life_fraction * 100 + 0.5)
		table.insert(
			progress_children,
			ui.col({
				key = "clock-life-progress-block",
				gap = 4,
				on_double_press = "toggle_memento_editor",
			}, {
				ui.row({ justify = "space-between", align = "center" }, {
					ui.text(
						string.format("Life (%d / %d yrs)", math.max(0, math.floor(age_years)), life_exp),
						{ font_size = 11, opacity = 0.8 }
					),
					ui.text(string.format("%d%%", life_pct), { font_size = 11, font_weight = "semibold" }),
				}),
				ui.progress({
					key = "clock-life-progress",
					fraction = life_fraction,
					height = 6,
					color = "accent",
				}),
			})
		)
	end

	if state.memento_editing then
		table.insert(
			progress_children,
			ui.row({
				key = "clock-memento-editor",
				gap = 10,
				align = "end",
				padding = { v = 6, h = 8 },
				bg = "surface.raised",
				border_color = "border",
				border_width = 1,
			}, {
				ui.number_field({
					key = "memento-born-field",
					label = "Born",
					value = state.draft_birth_year,
					min = 0,
					max = 2100,
					step = 1,
					flex = 1,
					on_change = "memento_born_change",
					on_commit = "memento_commit",
				}),
				ui.number_field({
					key = "memento-live-to-field",
					label = "Live to",
					value = state.draft_life_expectancy,
					min = 1,
					max = 150,
					step = 1,
					unit = "yrs",
					flex = 1,
					on_change = "memento_live_to_change",
					on_commit = "memento_commit",
				}),
				ui.button({
					key = "memento-save-btn",
					label = "Done",
					variant = "primary",
					on_press = "memento_commit",
				}),
			})
		)
	end

	local progress_section = ui.col({
		key = "clock-progress-section",
		gap = 8,
		on_double_press = "toggle_memento_editor",
	}, progress_children)

	-- Month navigation bar
	local month_title = string.format("%s %04d", helpers.month_name(state.view_month), state.view_year)
	local nav_row = ui.row({
		key = "clock-month-nav",
		justify = "space-between",
		align = "center",
	}, {
		ui.button({
			key = "clock-prev-month",
			label = "‹",
			variant = "ghost",
			tooltip = "Previous month (h / [)",
			on_press = "prev_month",
		}),
		ui.box({
			key = "clock-month-title",
			padding = { v = 4, h = 10 },
			tooltip = "Jump to today (t)",
			on_press = "jump_today",
		}, {
			ui.text(month_title, { font_size = 15, font_weight = "semibold", align = "center" }),
		}),
		ui.button({
			key = "clock-next-month",
			label = "›",
			variant = "ghost",
			tooltip = "Next month (l / ])",
			on_press = "next_month",
		}),
	})

	-- Fixed 6x7 month grid with leading ISO week column (8 columns x 7 rows including header)
	local start_sunday = state.config.weekStartDay == "sunday"
	local day_headers = if start_sunday then WEEKDAY_SHORT_SUN else WEEKDAY_SHORT_MON

	local grid_cells: { any } = {
		ui.box({
			key = "clock-week-header",
			padding = { v = 4, h = 2 },
			align = "center",
			justify = "center",
			tooltip = "Toggle week start (Monday / Sunday)",
			on_press = "toggle_week_start",
		}, {
			ui.text("W", { font_size = 11, font_weight = "bold", align = "center", opacity = 0.7 }),
		}),
	}

	for idx, label in ipairs(day_headers) do
		table.insert(
			grid_cells,
			ui.box({
				key = "clock-dow-" .. tostring(idx),
				padding = { v = 4, h = 2 },
				align = "center",
				justify = "center",
			}, {
				ui.text(label, { font_size = 11, font_weight = "medium", align = "center", opacity = 0.7 }),
			})
		)
	end

	local first_z = helpers.days_from_civil(state.view_year, state.view_month, 1)
	local leading = if start_sunday then (first_z + 4) % 7 else (first_z + 3) % 7
	local grid_start_z = first_z - leading

	for row = 0, 5 do
		local row_start_z = grid_start_z + row * 7
		-- Pick Thursday of the row for the ISO week number (offset 3 from Monday, 4 from Sunday)
		local thu_z = row_start_z + (if start_sunday then 4 else 3)
		local thu_y, thu_m, thu_d = helpers.civil_from_days(thu_z)
		local iso_w = helpers.iso_week_number(thu_y, thu_m, thu_d)

		table.insert(
			grid_cells,
			ui.box({
				key = "clock-iso-w-" .. tostring(row),
				padding = { v = 6, h = 2 },
				align = "center",
				justify = "center",
			}, {
				ui.text(string.format("%02d", iso_w), {
					font_size = 11,
					align = "center",
					opacity = 0.5,
				}),
			})
		)

		for col = 0, 6 do
			local cell_z = row_start_z + col
			local cy, cm, cd = helpers.civil_from_days(cell_z)
			local is_current_month = (cm == state.view_month and cy == state.view_year)
			local is_today = (cy == today.year and cm == today.month and cd == today.day)

			local cell_props: { [string]: any } = {
				key = string.format("clock-day-%04d-%02d-%02d", cy, cm, cd),
				padding = { v = 6, h = 2 },
				align = "center",
				justify = "center",
			}
			if is_today then
				cell_props.border_width = 1
				cell_props.border_color = "accent"
			end

			table.insert(
				grid_cells,
				ui.box(cell_props, {
					ui.text(tostring(cd), {
						font_size = 12,
						font_weight = if is_today then "bold" else "normal",
						color = if is_today then "accent" else nil,
						opacity = if is_current_month then 1.0 else 0.35,
						align = "center",
					}),
				})
			)
		end
	end

	local calendar_grid = ui.grid({
		key = "clock-calendar-grid",
		columns = 8,
		row_gap = 2,
		col_gap = 4,
	}, grid_cells)

	return ui.col({
		key = "omarchy.clock.panel",
		width = width,
		padding = 16,
		gap = 12,
		on_key = "panel_key",
		on_wheel = "panel_wheel",
	}, {
		hero,
		ui.separator(),
		progress_section,
		ui.separator(),
		nav_row,
		calendar_grid,
	})
end

return Panel
