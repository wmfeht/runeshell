--!strict
-- Omarchy Weather Extension (WI-16)
-- Watches weather.json, auto-locates via geo.omarchy.org, fetches Open-Meteo with wttr.in fallback,
-- renders bar glyph + 480px KeyboardPanel + omarchy.weather IPC.

local wmo = require("wmo")
local panel = require("panel")

type LocationData = panel.LocationData
type LocationSuggestion = panel.LocationSuggestion
type CurrentWeather = panel.CurrentWeather
type ForecastDay = panel.ForecastDay
type WeatherState = panel.WeatherState

local OPEN_METEO_UA = "omarchy-shell (+https://github.com/omacom/omarchy)"
local GEO_URL = "https://geo.omarchy.org/"
local MAX_RETRIES = 3
local RETRY_DELAY_MS = 2500
local GEOCODE_DEBOUNCE_MS = 300

local function clamp_refresh_minutes(value: any): number
	local n = tonumber(value)
	if not n then
		return 15
	end
	if n < 5 then
		return 5
	elseif n > 180 then
		return 180
	end
	return math.floor(n)
end

local function resolve_weather_file(): string
	local ok, paths = pcall(shell.fs.xdg_paths)
	if ok and type(paths) == "table" and type(paths.state_home) == "string" and #paths.state_home > 0 then
		return paths.state_home .. "/omarchy/settings/weather.json"
	end
	if ok and type(paths) == "table" and type(paths.home) == "string" and #paths.home > 0 then
		return paths.home .. "/.local/state/omarchy/settings/weather.json"
	end
	return ".local/state/omarchy/settings/weather.json"
end

local function parse_location_json(raw: string?): LocationData?
	local parsed = wmo.parse_json(raw)
	if type(parsed) ~= "table" then
		return nil
	end
	local name = wmo.trim(parsed.name)
	local lat = tonumber(parsed.latitude)
	local lon = tonumber(parsed.longitude)
	local has_coords = lat ~= nil and lon ~= nil and math.abs(lat) <= 90 and math.abs(lon) <= 180
	local country = wmo.country_code(parsed.country)
	if #name == 0 and not has_coords then
		return nil
	end
	return {
		name = name,
		latitude = if has_coords then lat else nil,
		longitude = if has_coords then lon else nil,
		country = country,
	}
end

local function is_auto_location(loc: LocationData?): boolean
	if not loc then
		return true
	end
	return #loc.name == 0 and loc.latitude == nil
end

local function effective_location(state: WeatherState): LocationData?
	if not is_auto_location(state.configured_loc) then
		return state.configured_loc
	end
	return state.detected_loc
end

local function read_location_file(state: WeatherState)
	local ok_exists, exists = pcall(shell.fs.exists, state.weather_file)
	if not ok_exists or not exists then
		state.configured_loc = nil
		return
	end
	local ok_read, content = pcall(shell.fs.read, state.weather_file)
	if not ok_read or type(content) ~= "string" then
		state.configured_loc = nil
		return
	end
	state.configured_loc = parse_location_json(content)
end

local function auto_detect_location(state: WeatherState)
	local ok, resp = pcall(shell.http.get, GEO_URL, {
		timeout_ms = 4000,
		headers = { ["User-Agent"] = OPEN_METEO_UA },
	})
	if ok and type(resp) == "table" and resp.status >= 200 and resp.status < 300 then
		local detected = parse_location_json(resp.body)
		if detected then
			state.detected_loc = detected
		end
	end
end

local function parse_open_meteo(body: string, loc: LocationData?, today_iso: string): (CurrentWeather?, { ForecastDay })
	local data = wmo.parse_json(body)
	if type(data) ~= "table" then
		return nil, {}
	end
	local cur = data.current
	if type(cur) ~= "table" or tonumber(cur.temperature_2m) == nil then
		return nil, {}
	end

	local temp_c = tonumber(cur.temperature_2m) or 0
	local feels_c = tonumber(cur.apparent_temperature) or temp_c
	local wind_kmph = tonumber(cur.wind_speed_10m) or 0
	local humidity = tonumber(cur.relative_humidity_2m) or 0
	local code = tonumber(cur.weather_code)
	local is_night = tonumber(cur.is_day) == 0
	local visual = wmo.from_wmo(code, is_night)

	local current: CurrentWeather = {
		temp_c = temp_c,
		temp_f = wmo.celsius_to_fahrenheit(temp_c),
		feels_c = feels_c,
		feels_f = wmo.celsius_to_fahrenheit(feels_c),
		wind_kmph = wind_kmph,
		wind_mph = wmo.kmph_to_mph(wind_kmph),
		humidity = humidity,
		icon = visual.icon,
		condition = visual.condition,
		is_night = is_night,
		source = "open-meteo",
		location_name = if loc and #loc.name > 0 then loc.name else "",
		country = if loc then loc.country else "",
	}

	local forecast: { ForecastDay } = {}
	local daily = data.daily
	if type(daily) == "table" and type(daily.time) == "table" then
		local times = daily.time :: { any }
		local maxes = if type(daily.temperature_2m_max) == "table" then daily.temperature_2m_max :: { any } else {}
		local mins = if type(daily.temperature_2m_min) == "table" then daily.temperature_2m_min :: { any } else {}
		local codes = if type(daily.weather_code) == "table" then daily.weather_code :: { any } else {}

		-- Anchor today unconditionally to the provider's first daily date when valid YYYY-MM-DD,
		-- so Western-Hemisphere evenings after UTC midnight never skip tomorrow.
		local ref_today = today_iso
		if type(times[1]) == "string" then
			local first_date = string.match(times[1], "^(%d%d%d%d%-%d%d%-%d%d)")
			if first_date then
				ref_today = first_date
			end
		end

		for i = 1, #times do
			if #forecast >= 3 then
				break
			end
			local date_str = times[i]
			if type(date_str) == "string" then
				local short_date = string.sub(date_str, 1, 10)
				if short_date > ref_today then
					local max_c = tonumber(maxes[i]) or temp_c
					local min_c = tonumber(mins[i]) or temp_c
					local day_vis = wmo.from_wmo(tonumber(codes[i]), false)
					table.insert(forecast, {
						date = short_date,
						day_name = wmo.day_name(short_date),
						max_c = max_c,
						min_c = min_c,
						max_f = wmo.celsius_to_fahrenheit(max_c),
						min_f = wmo.celsius_to_fahrenheit(min_c),
						icon = day_vis.icon,
						condition = day_vis.condition,
					})
				end
			end
		end
	end

	return current, forecast
end

local function parse_wttr(body: string, loc: LocationData?, today_iso: string): (CurrentWeather?, { ForecastDay })
	local data = wmo.parse_json(body)
	if type(data) ~= "table" or type(data.current_condition) ~= "table" then
		return nil, {}
	end
	local cur = (data.current_condition :: { any })[1]
	if type(cur) ~= "table" then
		return nil, {}
	end

	local temp_c = tonumber(cur.temp_C)
	if temp_c == nil then
		return nil, {}
	end
	local temp_f = tonumber(cur.temp_F) or wmo.celsius_to_fahrenheit(temp_c)
	local feels_c = tonumber(cur.FeelsLikeC) or temp_c
	local feels_f = tonumber(cur.FeelsLikeF) or wmo.celsius_to_fahrenheit(feels_c)
	local wind_kmph = tonumber(cur.windspeedKmph) or 0
	local wind_mph = tonumber(cur.windspeedMiles) or wmo.kmph_to_mph(wind_kmph)
	local humidity = tonumber(cur.humidity) or 0

	local desc: string? = nil
	if type(cur.weatherDesc) == "table" and type(cur.weatherDesc[1]) == "table" then
		desc = cur.weatherDesc[1].value
	end
	local visual = wmo.from_wttr(tonumber(cur.weatherCode), false, desc)

	local loc_name = if loc and #loc.name > 0 then loc.name else ""
	local country = if loc then loc.country else ""
	if type(data.nearest_area) == "table" and type(data.nearest_area[1]) == "table" then
		local area = data.nearest_area[1]
		if #loc_name == 0 and type(area.areaName) == "table" and type(area.areaName[1]) == "table" then
			loc_name = wmo.trim(area.areaName[1].value)
		end
		if #country == 0 and type(area.country) == "table" and type(area.country[1]) == "table" then
			country = wmo.trim(area.country[1].value)
		end
	end

	local current: CurrentWeather = {
		temp_c = temp_c,
		temp_f = temp_f,
		feels_c = feels_c,
		feels_f = feels_f,
		wind_kmph = wind_kmph,
		wind_mph = wind_mph,
		humidity = humidity,
		icon = visual.icon,
		condition = visual.condition,
		is_night = false,
		source = "wttr.in",
		location_name = loc_name,
		country = country,
	}

	local forecast: { ForecastDay } = {}
	if type(data.weather) == "table" then
		local days = data.weather :: { any }
		local ref_today = today_iso
		if type(days[1]) == "table" and type(days[1].date) == "string" then
			local first_date = string.match(days[1].date, "^(%d%d%d%d%-%d%d%-%d%d)")
			if first_date then
				ref_today = first_date
			end
		end

		for i = 1, #days do
			if #forecast >= 3 then
				break
			end
			local d = days[i]
			if type(d) == "table" and type(d.date) == "string" then
				local short_date = string.sub(d.date, 1, 10)
				if short_date > ref_today then
					local max_c = tonumber(d.maxtempC) or temp_c
					local min_c = tonumber(d.mintempC) or temp_c
					local max_f = tonumber(d.maxtempF) or wmo.celsius_to_fahrenheit(max_c)
					local min_f = tonumber(d.mintempF) or wmo.celsius_to_fahrenheit(min_c)
					local code: number? = nil
					if type(d.hourly) == "table" and #d.hourly > 0 then
						local best = d.hourly[1]
						local best_dist = 9999
						for _, h in ipairs(d.hourly) do
							if type(h) == "table" then
								local t = tonumber(h.time) or 0
								local dist = math.abs(t - 1200)
								if dist < best_dist then
									best_dist = dist
									best = h
								end
							end
						end
						if type(best) == "table" then
							code = tonumber(best.weatherCode)
						end
					end
					local day_vis = wmo.from_wttr(code, false, nil)
					table.insert(forecast, {
						date = short_date,
						day_name = wmo.day_name(short_date),
						max_c = max_c,
						min_c = min_c,
						max_f = max_f,
						min_f = min_f,
						icon = day_vis.icon,
						condition = day_vis.condition,
					})
				end
			end
		end
	end

	return current, forecast
end

local function wttr_query_segment(loc: LocationData?): string
	if not loc then
		return ""
	end
	if loc.latitude ~= nil and loc.longitude ~= nil then
		return tostring(loc.latitude) .. "," .. tostring(loc.longitude)
	end
	if #loc.name > 0 then
		return wmo.url_encode(loc.name)
	end
	return ""
end

local function schedule_retry(state: WeatherState)
	if state.retry_count >= state.max_retries then
		return
	end
	state.retry_count += 1
	if state.retry_timer_id then
		pcall(shell.timer.cancel, state.retry_timer_id)
		state.retry_timer_id = nil
	end
	local ok, tid = pcall(shell.timer.after_ms, RETRY_DELAY_MS, "weather.retry")
	if ok and type(tid) == "string" then
		state.retry_timer_id = tid
	end
end

local function fetch_weather(state: WeatherState): boolean
	state.today_iso = wmo.today_iso()

	if is_auto_location(state.configured_loc) and state.detected_loc == nil then
		auto_detect_location(state)
	end

	local loc = effective_location(state)

	-- Primary provider: Open-Meteo (requires latitude + longitude)
	if loc and loc.latitude ~= nil and loc.longitude ~= nil then
		local url = "https://api.open-meteo.com/v1/forecast"
			.. "?latitude="
			.. wmo.url_encode(tostring(loc.latitude))
			.. "&longitude="
			.. wmo.url_encode(tostring(loc.longitude))
			.. "&daily=weather_code,temperature_2m_max,temperature_2m_min"
			.. "&current=temperature_2m,apparent_temperature,relative_humidity_2m,wind_speed_10m,weather_code,is_day"
			.. "&forecast_days=4&timezone=auto"
		local ok, resp = pcall(shell.http.get, url, {
			timeout_ms = 5000,
			headers = { ["User-Agent"] = OPEN_METEO_UA },
		})
		if ok and type(resp) == "table" and resp.status >= 200 and resp.status < 300 then
			local cur, fc = parse_open_meteo(resp.body, loc, state.today_iso)
			if cur then
				state.current = cur
				state.forecast = fc
				state.retry_count = 0
				state.last_error = nil
				return true
			end
		end
	end

	-- Fallback provider: wttr.in
	local q = wttr_query_segment(loc)
	local wttr_url = "https://wttr.in/" .. q .. "?format=j1"
	local ok_w, resp_w = pcall(shell.http.get, wttr_url, {
		timeout_ms = 10000,
		headers = { ["User-Agent"] = OPEN_METEO_UA },
	})
	if ok_w and type(resp_w) == "table" and resp_w.status >= 200 and resp_w.status < 300 then
		local cur, fc = parse_wttr(resp_w.body, loc, state.today_iso)
		if cur then
			state.current = cur
			state.forecast = fc
			state.retry_count = 0
			state.last_error = nil
			return true
		end
	end

	state.last_error = "Unable to fetch weather data"
	schedule_retry(state)
	return false
end

local function run_geocode(state: WeatherState)
	local q = wmo.trim(state.search_query)
	if #q < 2 then
		state.suggestions = {}
		state.selected_suggestion = 1
		return
	end
	local url = "https://geocoding-api.open-meteo.com/v1/search?name="
		.. wmo.url_encode(q)
		.. "&count=5&language=en&format=json"
	local ok, resp = pcall(shell.http.get, url, {
		timeout_ms = 4000,
		headers = { ["User-Agent"] = OPEN_METEO_UA },
	})
	if not ok or type(resp) ~= "table" or resp.status < 200 or resp.status >= 300 then
		state.suggestions = {}
		state.selected_suggestion = 1
		return
	end

	local data = wmo.parse_json(resp.body)
	local out: { LocationSuggestion } = {}
	if type(data) == "table" and type(data.results) == "table" then
		for _, item in ipairs(data.results :: { any }) do
			if type(item) == "table" and type(item.name) == "string" then
				local lat = tonumber(item.latitude)
				local lon = tonumber(item.longitude)
				if lat ~= nil and lon ~= nil then
					local parts: { string } = {}
					if type(item.admin1) == "string" and #item.admin1 > 0 then
						table.insert(parts, item.admin1)
					end
					if type(item.country) == "string" and #item.country > 0 then
						table.insert(parts, item.country)
					end
					table.insert(out, {
						name = item.name,
						description = table.concat(parts, ", "),
						latitude = lat,
						longitude = lon,
						country = wmo.country_code(item.country_code),
					})
				end
			end
		end
	end
	state.suggestions = out
	state.selected_suggestion = 1
end

local function persist_location(state: WeatherState, loc: LocationData?)
	local args: { string } = {}
	if loc and #loc.name > 0 then
		table.insert(args, "--set")
		table.insert(args, loc.name)
		if loc.latitude ~= nil and loc.longitude ~= nil then
			table.insert(args, tostring(loc.latitude) .. "," .. tostring(loc.longitude))
		end
		if #loc.country > 0 then
			table.insert(args, "--country")
			table.insert(args, loc.country)
		end
	else
		table.insert(args, "--clear")
	end

	pcall(shell.process.run, "omarchy-weather-location", args)
	state.configured_loc = loc
	if loc == nil then
		state.detected_loc = nil
	end
	state.editing_location = false
	state.suggestions = {}
	state.selected_suggestion = 1
	state.retry_count = 0
	fetch_weather(state)
end

local function schedule_refresh_timer(state: WeatherState)
	if state.refresh_timer_id then
		pcall(shell.timer.cancel, state.refresh_timer_id)
		state.refresh_timer_id = nil
	end
	local interval_ms = state.refresh_minutes * 60 * 1000
	local ok, tid = pcall(shell.timer.every_ms, interval_ms, "weather.refresh")
	if ok and type(tid) == "string" then
		state.refresh_timer_id = tid
	end
end

local Weather = {}

function Weather.init(ctx: any): WeatherState
	local cfg = if type(ctx) == "table" and type(ctx.config) == "table" then ctx.config else {}
	local state: WeatherState = {
		unit = if type(cfg.unit) == "string" then cfg.unit else "auto",
		refresh_minutes = clamp_refresh_minutes(cfg.refreshMinutes),
		weather_file = resolve_weather_file(),
		configured_loc = nil,
		detected_loc = nil,
		current = nil,
		forecast = {},
		today_iso = wmo.today_iso(),
		panel_open = false,
		editing_location = false,
		search_query = "",
		suggestions = {},
		selected_suggestion = 1,
		retry_count = 0,
		max_retries = MAX_RETRIES,
		refresh_timer_id = nil,
		retry_timer_id = nil,
		geocode_timer_id = nil,
		last_error = nil,
	}

	pcall(shell.fs.watch, state.weather_file, "weather.location_file")
	pcall(shell.network.on_connectivity)
	pcall(shell.ipc.register, "omarchy.weather")
	schedule_refresh_timer(state)

	read_location_file(state)
	fetch_weather(state)

	return state
end

function Weather.render_bar(state: WeatherState, monitor_ctx: any): any
	if not state.current then
		return nil
	end
	if type(monitor_ctx) == "table" then
		state.panel_open = monitor_ctx.panel_open == true
		if not state.panel_open then
			state.editing_location = false
		end
	end
	return ui.bar_icon_button({
		key = "omarchy-weather-bar",
		glyph = state.current.icon,
		slot = "status",
		active = state.panel_open,
		on_press = "toggle_panel",
		on_secondary_press = "send_notification",
		on_middle_press = "refresh",
	})
end

function Weather.render_panel(state: WeatherState, panel_ctx: any): any
	return panel.render(state, panel_ctx)
end

function Weather.on_action(state: WeatherState, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		state.panel_open = not state.panel_open
		if not state.panel_open then
			state.editing_location = false
		end
		pcall(shell.ui.toggle_panel, "omarchy.weather")
	elseif action_id == "send_notification" then
		pcall(
			shell.process.spawn_detached,
			"sh",
			{ "-c", 'omarchy-notification-send "$(omarchy-weather-status)"' }
		)
	elseif action_id == "refresh" then
		state.retry_count = 0
		fetch_weather(state)
	elseif action_id == "start_edit_location" then
		state.editing_location = true
		local loc = effective_location(state)
		state.search_query = if loc then loc.name else ""
		state.suggestions = {}
		state.selected_suggestion = 1
	elseif action_id == "cancel_edit_location" then
		state.editing_location = false
		state.suggestions = {}
		state.selected_suggestion = 1
	elseif action_id == "search_input" then
		local text = ""
		local immediate = false
		if type(payload) == "string" then
			text = payload
		elseif type(payload) == "table" then
			if type(payload.value) == "string" then
				text = payload.value
			elseif type(payload.text) == "string" then
				text = payload.text
			end
			immediate = payload.immediate == true
		end
		state.search_query = text
		if state.geocode_timer_id then
			pcall(shell.timer.cancel, state.geocode_timer_id)
			state.geocode_timer_id = nil
		end
		if #wmo.trim(text) < 2 then
			state.suggestions = {}
			state.selected_suggestion = 1
		elseif immediate then
			run_geocode(state)
		else
			local ok, tid = pcall(shell.timer.after_ms, GEOCODE_DEBOUNCE_MS, "weather.geocode")
			if ok and type(tid) == "string" then
				state.geocode_timer_id = tid
			else
				run_geocode(state)
			end
		end
	elseif action_id == "pick_suggestion" then
		local idx = tonumber(payload)
		if idx and state.suggestions[idx] then
			local picked = state.suggestions[idx]
			persist_location(state, {
				name = picked.name,
				latitude = picked.latitude,
				longitude = picked.longitude,
				country = picked.country,
			})
		elseif type(payload) == "table" and type(payload.name) == "string" then
			persist_location(state, {
				name = wmo.trim(payload.name),
				latitude = tonumber(payload.latitude),
				longitude = tonumber(payload.longitude),
				country = wmo.country_code(payload.country),
			})
		end
	elseif action_id == "submit_location" then
		local text = state.search_query
		if type(payload) == "string" then
			text = payload
		elseif type(payload) == "table" and type(payload.value) == "string" then
			text = payload.value
		end
		local trimmed = wmo.trim(text)
		if #trimmed == 0 then
			persist_location(state, nil)
		else
			if #state.suggestions == 0 and #trimmed >= 2 then
				state.search_query = trimmed
				run_geocode(state)
			end
			local picked = state.suggestions[state.selected_suggestion] or state.suggestions[1]
			if picked then
				persist_location(state, {
					name = picked.name,
					latitude = picked.latitude,
					longitude = picked.longitude,
					country = picked.country,
				})
			else
				persist_location(state, {
					name = trimmed,
					latitude = nil,
					longitude = nil,
					country = "",
				})
			end
		end
	elseif action_id == "reset_auto_location" then
		persist_location(state, nil)
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "string"
			then payload
			elseif type(payload) == "table" and type(payload.key) == "string" then payload.key
			else ""
		if key == "Escape" then
			if state.editing_location then
				state.editing_location = false
				state.suggestions = {}
			else
				state.panel_open = false
				pcall(shell.ui.close_panel, "omarchy.weather")
			end
		elseif key == "Enter" or key == "Return" then
			if not state.editing_location then
				Weather.on_action(state, "start_edit_location", nil)
			else
				Weather.on_action(state, "submit_location", nil)
			end
		elseif (key == "Down" or key == "j") and state.editing_location and #state.suggestions > 0 then
			state.selected_suggestion = math.min(#state.suggestions, state.selected_suggestion + 1)
		elseif (key == "Up" or key == "k") and state.editing_location and #state.suggestions > 0 then
			state.selected_suggestion = math.max(1, state.selected_suggestion - 1)
		elseif key == "r" and not state.editing_location then
			state.retry_count = 0
			fetch_weather(state)
		end
	end
end

function Weather.on_event(state: WeatherState, topic: string, payload: any)
	if topic == "weather.location_file" then
		read_location_file(state)
		state.detected_loc = nil
		state.retry_count = 0
		fetch_weather(state)
	elseif topic == "weather.refresh" then
		state.retry_count = 0
		fetch_weather(state)
	elseif topic == "weather.retry" then
		state.retry_timer_id = nil
		fetch_weather(state)
	elseif topic == "weather.geocode" then
		state.geocode_timer_id = nil
		run_geocode(state)
	elseif topic == "network.connectivity" then
		local conn = if type(payload) == "string"
			then payload
			elseif type(payload) == "table" then (payload.connectivity or payload.state)
			else nil
		if type(conn) == "string" and string.lower(conn) == "full" then
			state.retry_count = 0
			fetch_weather(state)
		end
	end
end

function Weather.on_ipc(state: WeatherState, action: string, _args: { any }): any
	if action == "open" or action == "show" then
		state.panel_open = true
		pcall(shell.ui.open_panel, "omarchy.weather")
		return { ok = true, open = true }
	elseif action == "close" or action == "hide" then
		state.panel_open = false
		state.editing_location = false
		pcall(shell.ui.close_panel, "omarchy.weather")
		return { ok = true, open = false }
	elseif action == "toggle" then
		state.panel_open = not state.panel_open
		if not state.panel_open then
			state.editing_location = false
		end
		pcall(shell.ui.toggle_panel, "omarchy.weather")
		return { ok = true, open = state.panel_open }
	elseif action == "edit" then
		state.panel_open = true
		pcall(shell.ui.open_panel, "omarchy.weather")
		Weather.on_action(state, "start_edit_location", nil)
		return { ok = true, open = true, editing = true }
	elseif action == "refresh" then
		state.retry_count = 0
		local loaded = fetch_weather(state)
		return { ok = true, loaded = loaded }
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function Weather.on_config_changed(state: WeatherState, new_config: any)
	if type(new_config) ~= "table" then
		return
	end
	if type(new_config.unit) == "string" then
		state.unit = new_config.unit
	end
	local new_refresh = clamp_refresh_minutes(new_config.refreshMinutes)
	if new_refresh ~= state.refresh_minutes then
		state.refresh_minutes = new_refresh
		schedule_refresh_timer(state)
	end
end

function Weather.destroy(state: WeatherState)
	if state.refresh_timer_id then
		pcall(shell.timer.cancel, state.refresh_timer_id)
	end
	if state.retry_timer_id then
		pcall(shell.timer.cancel, state.retry_timer_id)
	end
	if state.geocode_timer_id then
		pcall(shell.timer.cancel, state.geocode_timer_id)
	end
end

return Weather
