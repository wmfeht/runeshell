--!strict
-- Weather KeyboardPanel (480px): Hero conditions, inline location search editor, and 3-day forecast.

local wmo = require("wmo")

local Panel = {}

export type LocationData = {
	name: string,
	latitude: number?,
	longitude: number?,
	country: string,
}

export type LocationSuggestion = {
	name: string,
	description: string,
	latitude: number,
	longitude: number,
	country: string,
}

export type CurrentWeather = {
	temp_c: number,
	temp_f: number,
	feels_c: number,
	feels_f: number,
	wind_kmph: number,
	wind_mph: number,
	humidity: number,
	icon: string,
	condition: string,
	is_night: boolean,
	source: string,
	location_name: string,
	country: string,
}

export type ForecastDay = {
	date: string,
	day_name: string,
	max_c: number,
	min_c: number,
	max_f: number,
	min_f: number,
	icon: string,
	condition: string,
}

export type WeatherState = {
	unit: string,
	refresh_minutes: number,
	weather_file: string,
	configured_loc: LocationData?,
	detected_loc: LocationData?,
	current: CurrentWeather?,
	forecast: { ForecastDay },
	today_iso: string,
	panel_open: boolean,
	editing_location: boolean,
	search_query: string,
	suggestions: { LocationSuggestion },
	selected_suggestion: number,
	retry_count: number,
	max_retries: number,
	refresh_timer_id: string?,
	retry_timer_id: string?,
	geocode_timer_id: string?,
	last_error: string?,
}

local function format_temp_num(value: number): string
	return tostring(wmo.round(value))
end

local function build_location_editor(state: WeatherState): any
	local rows: { any } = {}

	local input_row = ui.row({
		gap = 6,
		align = "center",
	}, {
		ui.text_field({
			key = "weather-location-input",
			flex = 1,
			value = state.search_query,
			placeholder = "Search city or leave blank for auto…",
			autofocus = true,
			on_change = "search_input",
			on_submit = "submit_location",
		}),
		ui.button({
			key = "weather-auto-reset",
			label = "\u{f01a4}",
			variant = "ghost",
			tooltip = "Use auto-location",
			on_press = "reset_auto_location",
		}),
		ui.button({
			key = "weather-edit-cancel",
			label = "✕",
			variant = "ghost",
			tooltip = "Cancel",
			on_press = "cancel_edit_location",
		}),
	})

	table.insert(rows, input_row)

	if #state.suggestions > 0 then
		local suggestion_nodes: { any } = {}
		for i, item in ipairs(state.suggestions) do
			local is_selected = i == state.selected_suggestion
			table.insert(
				suggestion_nodes,
				ui.menu_row({
					key = "weather-suggestion-" .. tostring(i),
					label = item.name,
					subtitle = if #item.description > 0 then item.description else nil,
					icon = "\u{f041}",
					checked = is_selected,
					bg = if is_selected then "accent.subtle" else nil,
					on_press = ui.action("pick_suggestion", i),
				})
			)
		end
		table.insert(
			rows,
			ui.col({
				key = "weather-suggestions",
				gap = 2,
				padding = { top = 4 },
			}, suggestion_nodes)
		)
	end

	return ui.col({
		key = "weather-location-editor",
		gap = 6,
	}, rows)
end

local function build_forecast_row(state: WeatherState, use_imperial: boolean): any
	if #state.forecast == 0 then
		return ui.text("No 3-day forecast available yet", {
			key = "weather-no-forecast",
			opacity = 0.6,
			font_size = 12,
		})
	end

	local cards: { any } = {}
	for i, day in ipairs(state.forecast) do
		local high = if use_imperial then day.max_f else day.max_c
		local low = if use_imperial then day.min_f else day.min_c
		local range_text = format_temp_num(high) .. "° / " .. format_temp_num(low) .. "°"
		table.insert(
			cards,
			ui.col({
				key = "weather-day-" .. tostring(i),
				flex = 1,
				align = "center",
				gap = 4,
				padding = { v = 8, h = 6 },
				bg = "surface.subtle",
				radius = 4,
			}, {
				ui.text(day.day_name, {
					font_size = 12,
					font_weight = "medium",
					opacity = 0.85,
				}),
				ui.icon({
					glyph = day.icon,
					size = 24,
				}),
				ui.text(range_text, {
					font_size = 13,
					font_weight = "semibold",
				}),
			})
		)
	end

	return ui.row({
		key = "weather-forecast-row",
		gap = 8,
		align = "stretch",
	}, cards)
end

function Panel.render(state: WeatherState, panel_ctx: any): any
	local panel_width = if type(panel_ctx) == "table" and type(panel_ctx.width) == "number" and panel_ctx.width > 0
		then panel_ctx.width
		else 480

	local current = state.current
	if not current then
		local empty_children: { any } = {
			ui.panel_hero({
				icon = "\u{e33d}",
				icon_size = 48,
				title = "Weather",
				subtitle = state.last_error or "Fetching local weather…",
				trailing = ui.button({
					label = "Refresh",
					variant = "primary",
					on_press = "refresh",
				}),
			}),
		}
		if state.editing_location then
			table.insert(empty_children, build_location_editor(state))
		else
			table.insert(
				empty_children,
				ui.button({
					key = "weather-set-location-empty",
					label = "\u{f041} Set location",
					variant = "ghost",
					on_press = "start_edit_location",
				})
			)
		end

		return ui.col({
			key = "weather-panel-empty",
			width = panel_width,
			padding = 16,
			gap = 12,
			on_key = "panel_key",
		}, empty_children)
	end

	local eff_country = current.country
	if #eff_country == 0 and state.configured_loc and #state.configured_loc.country > 0 then
		eff_country = state.configured_loc.country
	elseif #eff_country == 0 and state.detected_loc and #state.detected_loc.country > 0 then
		eff_country = state.detected_loc.country
	end

	local use_imperial = wmo.should_use_imperial(state.unit, eff_country)
	local temp_val = if use_imperial then current.temp_f else current.temp_c
	local feels_val = if use_imperial then current.feels_f else current.feels_c
	local unit_symbol = if use_imperial then "°F" else "°C"
	local wind_val = if use_imperial then current.wind_mph else current.wind_kmph
	local wind_unit = if use_imperial then "mph" else "km/h"

	local location_label = current.location_name
	if #location_label == 0 then
		if state.configured_loc and #state.configured_loc.name > 0 then
			location_label = state.configured_loc.name
		elseif state.detected_loc and #state.detected_loc.name > 0 then
			location_label = state.detected_loc.name
		else
			location_label = "Auto Location"
		end
	end

	local location_section: any
	if state.editing_location then
		location_section = build_location_editor(state)
	else
		location_section = ui.row({
			key = "weather-location-bar",
			align = "center",
			justify = "space-between",
			gap = 8,
		}, {
			ui.button({
				key = "weather-location-btn",
				label = "\u{f041} " .. string.upper(location_label),
				variant = "ghost",
				tooltip = "Click or press Enter to change location",
				on_press = "start_edit_location",
			}),
			ui.text(current.condition, {
				key = "weather-condition",
				font_size = 13,
				opacity = 0.8,
			}),
		})
	end

	local hero = ui.row({
		key = "weather-hero",
		align = "center",
		gap = 16,
	}, {
		ui.icon({
			key = "weather-hero-icon",
			glyph = current.icon,
			size = 64,
		}),
		ui.col({
			flex = 1,
			gap = 6,
		}, {
			ui.row({
				align = "end",
				gap = 4,
			}, {
				ui.text(format_temp_num(temp_val), {
					key = "weather-hero-temp",
					font_size = 56,
					font_weight = "bold",
				}),
				ui.text(unit_symbol, {
					key = "weather-hero-unit",
					font_size = 22,
					font_weight = "semibold",
					opacity = 0.8,
				}),
			}),
			location_section,
			ui.row({
				key = "weather-stats-row",
				gap = 14,
				align = "center",
			}, {
				ui.text("Feels " .. format_temp_num(feels_val) .. unit_symbol, {
					key = "weather-feels",
					font_size = 12,
					opacity = 0.78,
				}),
				ui.text("Wind " .. format_temp_num(wind_val) .. " " .. wind_unit, {
					key = "weather-wind",
					font_size = 12,
					opacity = 0.78,
				}),
				ui.text("Humidity " .. tostring(wmo.round(current.humidity)) .. "%", {
					key = "weather-humidity",
					font_size = 12,
					opacity = 0.78,
				}),
			}),
		}),
	})

	return ui.col({
		key = "weather-panel",
		width = panel_width,
		padding = 16,
		gap = 14,
		on_key = "panel_key",
	}, {
		hero,
		ui.separator(),
		build_forecast_row(state, use_imperial),
	})
end

return Panel
