--!strict
-- Elsewhen World Clock & 3D Globe KeyboardPanel (340px).

local globe = require("globe")
local greetings = require("greetings")

local Panel = {}

export type CityEntry = {
	name: string,
	zone: string,
	lat: number?,
	lon: number?,
	region: string?,
	people: { string },
}

export type CatalogCity = {
	name: string,
	zone: string,
	lat: number,
	lon: number,
	rank: number,
}

export type CityWeather = {
	temp_c: number,
	code: number?,
	is_day: boolean,
	fetched_at: number,
}

export type AvatarInfo = {
	handle: string,
	name: string?,
	avatar_path: string?,
}

export type ComputedCityRow = {
	index: number,
	name: string,
	zone: string,
	lat: number?,
	lon: number?,
	region: string?,
	people: { string },
	offset_secs: number,
	abbr: string,
	time_text: string,
	meridiem: string,
	offset_text: string,
	day_delta: number,
	day_label: string,
	local_hour: number,
	local_min: number,
	progress: number,
	phase: string, -- "day" | "dawn" | "dusk" | "night"
	daylight_kind: string, -- "normal" | "polar-day" | "polar-night"
	sunrise_frac: number?,
	sunset_frac: number?,
	dawn_frac: number?,
	dusk_frac: number?,
	is_day: boolean,
	temp_text: string?,
	greeting_text: string,
}

export type SearchCandidate = {
	name: string,
	zone: string,
	lat: number?,
	lon: number?,
	region: string?,
	source: string,
}

export type ElsewhenState = {
	dir: string,
	cities: { CityEntry },
	session_cities: { CityEntry },
	catalog_cities: { CatalogCity },
	world_rings: { { number } }?,
	all_zones: { string },
	local_zone: string,
	home_city: string,
	home_lat: number,
	home_lon: number,
	hour24: boolean,
	offset_mode: string, -- "home" | "utc"
	units: string, -- "C" | "F"
	globe_enabled: boolean,
	smooth_motion: boolean,
	globe_mode: boolean,
	slow_motion: boolean,
	globe_spin: number,
	globe_view_lat: number,
	dragging_globe: boolean,
	globe_drag_start_spin: number?,
	globe_drag_start_lat: number?,
	selected_globe_city: CityEntry?,
	panel_open: boolean,
	focused_index: number,
	hovered_index: number?,
	scrub_offset_mins: number,
	scrub_drag_start_offset: number?,
	scrub_timer_id: string?,
	reorder_drag_start_index: number?,
	reorder_drag_current_index: number?,
	clock_timer_id: string?,
	now_unix: number,
	moon_phase: number,
	weather_by_key: { [string]: CityWeather },
	weather_last_fetch: number,
	avatars_by_handle: { [string]: AvatarInfo },
	search_open: boolean,
	search_query: string,
	search_results: { SearchCandidate },
	here_picker_open: boolean,
	here_query: string,
	here_results: { SearchCandidate },
	jump_search_open: boolean,
	jump_query: string,
	jump_results: { SearchCandidate },
	editing_people_index: number?,
	people_input: string,
	computed_rows: { ComputedCityRow },
	local_time_text: string,
	local_date_text: string,
	subsolar: globe.SubsolarPoint,
}

local function phase_bg(phase: string, focused: boolean): string
	if focused then
		if phase == "day" then
			return "#e5c73626"
		elseif phase == "dawn" then
			return "#ff9e6428"
		elseif phase == "dusk" then
			return "#bb9af728"
		else
			return "#7aa2f728"
		end
	end
	if phase == "day" then
		return "#e5c73614"
	elseif phase == "dawn" then
		return "#ff9e6416"
	elseif phase == "dusk" then
		return "#bb9af716"
	else
		return "#1a223844"
	end
end

local function phase_border(phase: string, focused: boolean): string
	if focused then
		return "accent"
	end
	if phase == "day" then
		return "#e5c73633"
	elseif phase == "dawn" then
		return "#ff9e6433"
	elseif phase == "dusk" then
		return "#bb9af733"
	else
		return "#ffffff14"
	end
end

local function format_scrub_pill(mins: number): string
	local sign = if mins >= 0 then "+" else "-"
	local abs_m = math.abs(math.floor(mins + 0.5))
	local h = math.floor(abs_m / 60)
	local m = abs_m % 60
	if m == 0 then
		return sign .. tostring(h) .. "h"
	end
	return string.format("%s%dh %02dm", sign, h, m)
end

local function build_people_row(state: ElsewhenState, row: ComputedCityRow, row_width: number): any?
	if state.editing_people_index == row.index then
		local save_w = 52
		local cancel_w = 28
		local gap = 4
		local field_w = math.max(40, row_width - save_w - cancel_w - gap * 2)
		return ui.row({
			key = "elsewhen-people-editor-" .. tostring(row.index),
			width = row_width,
			gap = gap,
			align = "center",
		}, {
			ui.text_field({
				key = "elsewhen-people-field",
				width = field_w,
				value = state.people_input,
				placeholder = "Names or @github handles, comma-separated",
				autofocus = true,
				on_change = "people_input",
				on_submit = ui.action("save_people", row.index),
			}),
			ui.button({
				label = "Save",
				variant = "primary",
				width = save_w,
				height = 30,
				padding = { h = 6 },
				justify = "center",
				on_press = ui.action("save_people", row.index),
			}),
			ui.button({
				label = "✕",
				variant = "ghost",
				width = cancel_w,
				height = 30,
				padding = { h = 4 },
				justify = "center",
				on_press = "cancel_people",
			}),
		})
	end

	if #row.people == 0 then
		return nil
	end

	local chips: { any } = {}
	for p_idx, person in ipairs(row.people) do
		local handle = string.match(person, "^@([%w%-_]+)$")
		if handle then
			local info = state.avatars_by_handle[string.lower(handle)]
			local chip_children: { any } = {}
			if info and info.avatar_path and #info.avatar_path > 0 then
				table.insert(
					chip_children,
					ui.image({
						source = info.avatar_path,
						width = 18,
						height = 18,
						fit = "cover",
						radius = 9,
					})
				)
			end
			table.insert(
				chip_children,
				ui.text(if info and info.name and #info.name > 0 then info.name else ("@" .. handle), {
					font_size = 11,
					opacity = 0.85,
				})
			)
			table.insert(
				chips,
				ui.row({
					key = "person-" .. tostring(row.index) .. "-" .. tostring(p_idx),
					gap = 4,
					align = "center",
					padding = { v = 2, h = 5 },
					bg = "#ffffff12",
					radius = 8,
				}, chip_children)
			)
		else
			table.insert(
				chips,
				ui.text(person, {
					key = "person-txt-" .. tostring(row.index) .. "-" .. tostring(p_idx),
					font_size = 11,
					opacity = 0.8,
					padding = { v = 2, h = 5 },
					bg = "#ffffff10",
					radius = 8,
				})
			)
		end
	end

	return ui.row({
		key = "elsewhen-people-row-" .. tostring(row.index),
		gap = 4,
		align = "center",
	}, chips)
end

local function build_city_card(state: ElsewhenState, row: ComputedCityRow, card_width: number): any
	local is_focused = state.focused_index == row.index
	local is_hovered = state.hovered_index == row.index
	local inner_w = math.max(160, card_width - 22)

	local title_items: { any } = {
		ui.text(row.name, {
			font_size = 14,
			font_weight = "semibold",
			ellipsize = true,
		}),
	}
	if #row.day_label > 0 then
		table.insert(
			title_items,
			ui.text(row.day_label, {
				font_size = 10,
				color = "accent",
				padding = { v = 1, h = 4 },
				bg = "#7aa2f722",
				radius = 3,
			})
		)
	end
	if row.temp_text and #row.temp_text > 0 then
		table.insert(
			title_items,
			ui.button({
				key = "elsewhen-temp-" .. tostring(row.index),
				label = row.temp_text,
				variant = "pill",
				tooltip = "Click to toggle °C / °F",
				on_press = "toggle_units",
			})
		)
	end

	local left_col_children: { any } = {
		ui.row({ gap = 6, align = "center" }, title_items),
		ui.text(row.greeting_text, {
			key = "elsewhen-greeting-" .. tostring(row.index),
			font_size = 11,
			opacity = if is_hovered then 0.95 else 0.68,
			italic = is_hovered,
			ellipsize = true,
		}),
	}

	local people_node = build_people_row(state, row, math.max(50, inner_w - 110))
	if people_node then
		table.insert(left_col_children, people_node)
	end

	local time_display = if #row.meridiem > 0 then (row.time_text .. " " .. row.meridiem) else row.time_text

	local action_buttons: { any } = {
		ui.button({
			key = "elsewhen-up-" .. tostring(row.index),
			label = "↑",
			variant = "ghost",
			width = 24,
			height = 24,
			padding = { h = 2 },
			justify = "center",
			disabled = row.index <= 1,
			tooltip = "Move up",
			on_press = ui.action("move_city", { index = row.index, delta = -1 }),
		}),
		ui.button({
			key = "elsewhen-down-" .. tostring(row.index),
			label = "↓",
			variant = "ghost",
			width = 24,
			height = 24,
			padding = { h = 2 },
			justify = "center",
			disabled = row.index >= #state.cities,
			tooltip = "Move down",
			on_press = ui.action("move_city", { index = row.index, delta = 1 }),
		}),
		ui.button({
			key = "elsewhen-edit-people-" .. tostring(row.index),
			label = "\u{f0014}",
			variant = "ghost",
			width = 24,
			height = 24,
			padding = { h = 2 },
			justify = "center",
			tooltip = "Edit people",
			on_press = ui.action("edit_people", row.index),
		}),
		ui.button({
			key = "elsewhen-remove-" .. tostring(row.index),
			label = "×",
			variant = "danger",
			width = 24,
			height = 24,
			padding = { h = 2 },
			justify = "center",
			tooltip = "Remove city",
			on_press = ui.action("remove_city", row.index),
		}),
	}

	local right_col = ui.col({
		align = "end",
		gap = 2,
	}, {
		ui.button({
			key = "elsewhen-time-" .. tostring(row.index),
			label = time_display,
			variant = "ghost",
			height = 24,
			padding = { h = 4, v = 1 },
			font_size = 18,
			font_weight = "bold",
			tooltip = "Click to toggle 12h / 24h",
			on_press = "toggle_hour24",
		}),
		ui.button({
			key = "elsewhen-offset-" .. tostring(row.index),
			label = row.offset_text,
			variant = "ghost",
			height = 20,
			padding = { h = 4, v = 1 },
			font_size = 11,
			opacity = 0.78,
			tooltip = "Click to toggle relative / UTC offset",
			on_press = "toggle_offset_mode",
		}),
		ui.row({ gap = 2, align = "center" }, action_buttons),
	})

	local strip_canvas = globe.render_daylight_strip({
		key = "elsewhen-strip-" .. tostring(row.index),
		index = row.index,
		progress = row.progress,
		kind = row.daylight_kind,
		sunrise_frac = row.sunrise_frac,
		sunset_frac = row.sunset_frac,
		dawn_frac = row.dawn_frac,
		dusk_frac = row.dusk_frac,
		is_day = row.is_day,
		hovered = is_hovered,
		moon_phase = state.moon_phase,
	}, inner_w, 18)

	return ui.col({
		key = "elsewhen-city-card-" .. tostring(row.index),
		width = card_width,
		padding = { v = 8, h = 10 },
		gap = 6,
		bg = phase_bg(row.phase, is_focused),
		border_color = phase_border(row.phase, is_focused),
		border_width = 1,
		radius = 4,
		on_press = ui.action("focus_city", row.index),
		on_hover_change = ui.action("hover_city", row.index),
		on_drag = ui.action("drag_reorder", { index = row.index }),
	}, {
		ui.row({
			width = inner_w,
			align = "start",
			justify = "space-between",
			gap = 8,
		}, {
			ui.col({ flex = 1, min_width = 0, gap = 3 }, left_col_children),
			right_col,
		}),
		strip_canvas,
	})
end

local function build_search_box(
	key_prefix: string,
	query: string,
	placeholder: string,
	results: { SearchCandidate },
	change_action: string,
	pick_action: string,
	cancel_action: string,
	box_width: number
): any
	local inner_w = math.max(120, box_width - 18)
	local cancel_w = 30
	local row_gap = 6
	local input_w = math.max(80, inner_w - cancel_w - row_gap)
	local rows: { any } = {
		ui.row({ width = inner_w, gap = row_gap, align = "center" }, {
			ui.text_field({
				key = key_prefix .. "-input",
				width = input_w,
				value = query,
				placeholder = placeholder,
				autofocus = true,
				on_change = change_action,
				on_submit = ui.action(pick_action, 1),
			}),
			ui.button({
				key = key_prefix .. "-cancel",
				label = "✕",
				variant = "ghost",
				width = cancel_w,
				height = 30,
				padding = { h = 4 },
				justify = "center",
				on_press = cancel_action,
			}),
		}),
	}
	for i, cand in ipairs(results) do
		if i > 6 then
			break
		end
		local sub = cand.zone
		if cand.region and #cand.region > 0 then
			sub = cand.region .. " · " .. cand.zone
		end
		table.insert(
			rows,
			ui.menu_row({
				key = key_prefix .. "-result-" .. tostring(i),
				label = cand.name,
				subtitle = sub,
				icon = "\u{f041}",
				on_press = ui.action(pick_action, i),
			})
		)
	end
	return ui.col({
		key = key_prefix .. "-box",
		width = box_width,
		gap = 4,
		padding = 8,
		bg = "surface",
		border_color = "accent",
		border_width = 1,
		radius = 4,
	}, rows)
end

local function build_globe_markers(state: ElsewhenState): { globe.GlobeCityMarker }
	local markers: { globe.GlobeCityMarker } = {}
	local seen: { [string]: boolean } = {}
	local sel_name = if state.selected_globe_city then string.lower(state.selected_globe_city.name) else ""

	-- Home city marker
	local home_key = string.lower(state.home_city)
	seen[home_key] = true
	table.insert(markers, {
		name = state.home_city,
		zone = state.local_zone,
		lat = state.home_lat,
		lon = state.home_lon,
		kind = "home",
		rank = 1,
		selected = sel_name == home_key,
	})

	-- Tracked cities
	for idx, c in ipairs(state.cities) do
		if c.lat ~= nil and c.lon ~= nil then
			local k = string.lower(c.name)
			seen[k] = true
			table.insert(markers, {
				name = c.name,
				zone = c.zone,
				lat = c.lat,
				lon = c.lon,
				kind = "tracked",
				rank = 1,
				selected = sel_name == k or (sel_name == "" and state.focused_index == idx),
				index = idx,
			})
		end
	end

	-- Session cities added temporarily on the globe
	for _, c in ipairs(state.session_cities) do
		if c.lat ~= nil and c.lon ~= nil then
			local k = string.lower(c.name)
			if not seen[k] then
				seen[k] = true
				table.insert(markers, {
					name = c.name,
					zone = c.zone,
					lat = c.lat,
					lon = c.lon,
					kind = "session",
					rank = 2,
					selected = sel_name == k,
				})
			end
		end
	end

	-- Catalog reference cities from assets/cities.json
	for _, cat in ipairs(state.catalog_cities) do
		local k = string.lower(cat.name)
		if not seen[k] then
			seen[k] = true
			table.insert(markers, {
				name = cat.name,
				zone = cat.zone,
				lat = cat.lat,
				lon = cat.lon,
				kind = "catalog",
				rank = cat.rank,
				selected = sel_name == k,
			})
		end
	end

	return markers
end

local function build_globe_view(state: ElsewhenState, content_width: number): any
	local markers = build_globe_markers(state)
	local rings = state.world_rings or {}
	local globe_w = math.min(content_width, 320)
	local globe_h = math.min(264, math.max(204, math.floor(globe_w * 0.84)))
	local globe_canvas = globe.render_globe(
		rings,
		markers,
		state.globe_spin,
		state.globe_view_lat,
		state.subsolar,
		state.dragging_globe,
		state.smooth_motion,
		globe_w,
		globe_h
	)

	local sel_name = state.home_city
	local sel_zone = state.local_zone
	local sel_sub = "Home · " .. state.local_zone
	local can_add = false

	if state.selected_globe_city then
		sel_name = state.selected_globe_city.name
		sel_zone = state.selected_globe_city.zone
		sel_sub = sel_zone
		local already = false
		for _, c in ipairs(state.cities) do
			if string.lower(c.name) == string.lower(sel_name) and c.zone == sel_zone then
				already = true
				break
			end
		end
		can_add = not already
	elseif state.computed_rows[state.focused_index] then
		local r = state.computed_rows[state.focused_index]
		sel_name = r.name
		sel_zone = r.zone
		sel_sub = r.time_text .. (if #r.meridiem > 0 then " " .. r.meridiem else "") .. " · " .. r.offset_text
	end

	local selection_trailing: any
	if can_add and state.selected_globe_city then
		selection_trailing = ui.row({ gap = 6, align = "center" }, {
			ui.text(greetings.greeting(sel_zone, 12).language, { font_size = 11, opacity = 0.65 }),
			ui.button({
				key = "elsewhen-globe-add-selected",
				label = "+ Track",
				variant = "primary",
				width = 74,
				height = 26,
				padding = { h = 6 },
				justify = "center",
				on_press = "add_selected_globe_city",
			}),
		})
	else
		selection_trailing = ui.text(greetings.greeting(sel_zone, 12).language, { font_size = 11, opacity = 0.65 })
	end

	local list_btn_w = 52
	local home_btn_w = 56
	local footer_gap = 6
	local jump_btn_w = math.max(96, content_width - list_btn_w - home_btn_w - footer_gap * 2)

	local footer_items: { any } = {
		ui.button({
			key = "elsewhen-globe-back",
			label = "List",
			variant = "ghost",
			width = list_btn_w,
			height = 30,
			padding = { h = 6 },
			justify = "center",
			on_press = "toggle_globe",
		}),
		ui.button({
			key = "elsewhen-globe-jump",
			label = "Jump to city",
			variant = "default",
			width = jump_btn_w,
			height = 30,
			padding = { h = 8 },
			justify = "center",
			on_press = "open_jump_search",
		}),
		ui.button({
			key = "elsewhen-globe-home",
			label = "Home",
			variant = "ghost",
			width = home_btn_w,
			height = 30,
			padding = { h = 6 },
			justify = "center",
			on_press = "fly_home",
		}),
	}

	local children: { any } = {
		globe_canvas,
		ui.row({
			key = "elsewhen-globe-selection",
			width = content_width,
			align = "center",
			justify = "space-between",
			gap = 8,
			padding = { v = 6, h = 8 },
			bg = "surface",
			radius = 6,
		}, {
			ui.col({ flex = 1, min_width = 0, gap = 2 }, {
				ui.text(sel_name, { font_size = 13, font_weight = "semibold", ellipsize = true }),
				ui.text(sel_sub, { font_size = 11, opacity = 0.75, ellipsize = true }),
			}),
			selection_trailing,
		}),
	}

	if state.jump_search_open then
		table.insert(
			children,
			build_search_box(
				"elsewhen-jump",
				state.jump_query,
				"Jump to city on globe…",
				state.jump_results,
				"jump_input",
				"pick_jump_city",
				"close_jump_search",
				content_width
			)
		)
	end

	table.insert(
		children,
		ui.row({
			key = "elsewhen-globe-footer",
			width = content_width,
			gap = footer_gap,
			align = "center",
			justify = "space-between",
		}, footer_items)
	)

	return ui.col({
		key = "elsewhen-globe-view",
		width = content_width,
		align = "center",
		gap = 8,
	}, children)
end

function Panel.render(state: ElsewhenState, panel_ctx: any): any
	local content_width = if type(panel_ctx) == "table" and type(panel_ctx.width) == "number" and panel_ctx.width > 0
		then panel_ctx.width
		else 312
	local max_height = if type(panel_ctx) == "table"
			and type(panel_ctx.max_height) == "number"
			and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 680

	-- Header: "World [MiniGlobe] Clock"
	local header_children: { any } = {
		ui.text("World", { font_size = 13, font_weight = "semibold", opacity = 0.85 }),
	}
	if state.globe_enabled then
		table.insert(
			header_children,
			globe.render_mini_globe(state.globe_spin, state.globe_view_lat, state.subsolar, state.globe_mode, 24)
		)
	end
	table.insert(header_children, ui.text("Clock", { font_size = 13, font_weight = "semibold", opacity = 0.85 }))

	local hero_children: { any } = {
		ui.row({
			key = "elsewhen-title-row",
			align = "center",
			justify = "center",
			gap = 8,
		}, header_children),
		ui.text(state.local_time_text, {
			key = "elsewhen-local-time",
			font_size = 34,
			font_weight = "bold",
			align = "center",
		}),
		ui.row({
			key = "elsewhen-home-row",
			align = "center",
			justify = "center",
			gap = 8,
		}, {
			ui.button({
				key = "elsewhen-here-btn",
				label = "\u{f041} " .. state.home_city,
				variant = "ghost",
				height = 24,
				padding = { h = 6, v = 2 },
				tooltip = "Where are you? Click to set local city & timezone",
				on_press = "open_here_picker",
			}),
			ui.text(state.local_date_text, {
				font_size = 11,
				opacity = 0.7,
			}),
		}),
	}

	if state.scrub_offset_mins ~= 0 then
		table.insert(
			hero_children,
			ui.row({
				key = "elsewhen-scrub-banner",
				align = "center",
				justify = "center",
				gap = 8,
				padding = { v = 4, h = 8 },
				bg = "#7aa2f722",
				radius = 4,
			}, {
				ui.text("Scrubbing " .. format_scrub_pill(state.scrub_offset_mins), {
					font_size = 11,
					color = "accent",
					font_weight = "semibold",
				}),
				ui.button({
					key = "elsewhen-scrub-reset",
					label = "Now",
					variant = "pill",
					on_press = "reset_scrub",
				}),
			})
		)
	end

	local root_children: { any } = {
		ui.col({
			key = "elsewhen-hero",
			width = content_width,
			align = "center",
			gap = 4,
		}, hero_children),
		ui.separator(),
	}

	if state.here_picker_open then
		table.insert(
			root_children,
			build_search_box(
				"elsewhen-here",
				state.here_query,
				"Where are you? Search city or timezone…",
				state.here_results,
				"here_input",
				"pick_here_city",
				"close_here_picker",
				content_width
			)
		)
	end

	if state.globe_mode and state.globe_enabled then
		table.insert(root_children, build_globe_view(state, content_width))
	else
		local card_nodes: { any } = {}
		for _, row in ipairs(state.computed_rows) do
			table.insert(card_nodes, build_city_card(state, row, content_width))
		end

		table.insert(
			root_children,
			ui.scroll({
				key = "elsewhen-city-list",
				width = content_width,
				axis = "vertical",
				flex = 1,
				gap = 6,
			}, card_nodes)
		)

		if state.search_open then
			table.insert(
				root_children,
				build_search_box(
					"elsewhen-add",
					state.search_query,
					"Add city or IANA timezone…",
					state.search_results,
					"search_input",
					"pick_add_city",
					"close_add_search",
					content_width
				)
			)
		else
			local refresh_w = 34
			local footer_gap = 8
			local add_w = math.max(120, content_width - refresh_w - footer_gap)
			table.insert(
				root_children,
				ui.row({
					key = "elsewhen-footer",
					width = content_width,
					align = "center",
					justify = "space-between",
					gap = footer_gap,
				}, {
					ui.button({
						key = "elsewhen-add-btn",
						label = "+ Add city",
						variant = "default",
						width = add_w,
						height = 30,
						justify = "center",
						on_press = "open_add_search",
					}),
					ui.button({
						key = "elsewhen-refresh-btn",
						label = "\u{f0450}",
						variant = "ghost",
						width = refresh_w,
						height = 30,
						padding = { h = 4 },
						justify = "center",
						tooltip = "Refresh offsets & weather",
						on_press = "refresh",
					}),
				})
			)
		end
	end

	return ui.col({
		key = "elsewhen-panel",
		width = content_width,
		max_height = max_height,
		gap = 10,
		on_key = "panel_key",
	}, root_children)
end

return Panel
