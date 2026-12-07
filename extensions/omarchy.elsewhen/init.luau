--!strict
-- Omarchy Elsewhen Extension (WI-17)
-- World clock with 5 default cities, astronomical DaylightStrip, GitHub avatars, localized greetings,
-- interactive 3D orthographic Globe, keyboard shortcuts, and omarchy.elsewhen IPC.

local globe = require("globe")
local greetings = require("greetings")
local panel = require("panel")

type CityEntry = panel.CityEntry
type CatalogCity = panel.CatalogCity
type CityWeather = panel.CityWeather
type ComputedCityRow = panel.ComputedCityRow
type SearchCandidate = panel.SearchCandidate
type ElsewhenState = panel.ElsewhenState

local WEATHER_TTL_SECS = 20 * 60
local AVATAR_TTL_SECS = 7 * 86400
local SCRUB_SNAPBACK_MS = 2500
local OPEN_METEO_UA = "omarchy-shell (+https://github.com/omacom/omarchy)"

local WEEKDAYS_SHORT = { "Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat" }
local MONTHS_SHORT = { "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec" }

-- Built-in city & timezone aliases for fast offline search
local CITY_ALIASES: { { alias: string, name: string, zone: string, lat: number, lon: number, region: string } } = {
	{ alias = "nyc", name = "New York", zone = "America/New_York", lat = 40.71, lon = -74.01, region = "New York, United States" },
	{ alias = "sf", name = "San Francisco", zone = "America/Los_Angeles", lat = 37.77, lon = -122.42, region = "California, United States" },
	{ alias = "la", name = "Los Angeles", zone = "America/Los_Angeles", lat = 34.05, lon = -118.24, region = "California, United States" },
	{ alias = "chi", name = "Chicago", zone = "America/Chicago", lat = 41.85, lon = -87.65, region = "Illinois, United States" },
	{ alias = "sp", name = "Sao Paulo", zone = "America/Sao_Paulo", lat = -23.55, lon = -46.64, region = "Sao Paulo, Brazil" },
	{ alias = "uk", name = "London", zone = "Europe/London", lat = 51.51, lon = -0.13, region = "England, United Kingdom" },
	{ alias = "uae", name = "Dubai", zone = "Asia/Dubai", lat = 25.08, lon = 55.31, region = "Dubai, United Arab Emirates" },
	{ alias = "jp", name = "Tokyo", zone = "Asia/Tokyo", lat = 35.69, lon = 139.69, region = "Tokyo, Japan" },
	{ alias = "sg", name = "Singapore", zone = "Asia/Singapore", lat = 1.29, lon = 103.85, region = "Singapore" },
	{ alias = "syd", name = "Sydney", zone = "Australia/Sydney", lat = -33.87, lon = 151.21, region = "New South Wales, Australia" },
	{ alias = "par", name = "Paris", zone = "Europe/Paris", lat = 48.85, lon = 2.35, region = "Ile-de-France, France" },
	{ alias = "ber", name = "Berlin", zone = "Europe/Berlin", lat = 52.52, lon = 13.41, region = "Berlin, Germany" },
}

--------------------------------------------------------------------------------
-- Host `shell.tz` Wrappers (supports direct methods or `shell.tz.query`)
--------------------------------------------------------------------------------

local function tz_call(method: string, params: any): any
	local tz_tbl = shell.tz :: any
	if type(tz_tbl) ~= "table" then
		return nil
	end
	local direct = tz_tbl[method]
	if type(direct) == "function" then
		local ok, res = pcall(direct, params)
		if ok and res ~= nil then
			return res
		end
	end
	if type(tz_tbl.query) == "function" then
		local ok, res = pcall(tz_tbl.query, method, params)
		if ok and res ~= nil then
			return res
		end
	end
	return nil
end

local function tz_local_zone(): string
	local res = tz_call("local_zone", nil)
	if type(res) == "string" and #res > 0 then
		return res
	elseif type(res) == "table" and type(res.zone) == "string" and #res.zone > 0 then
		return res.zone
	end
	return "UTC"
end

local function tz_list_zones(): { string }
	local res = tz_call("list_zones", nil)
	if type(res) == "table" then
		local out: { string } = {}
		for _, v in ipairs(res :: { any }) do
			if type(v) == "string" then
				table.insert(out, v)
			end
		end
		if #out > 0 then
			return out
		end
	end
	return {}
end

local function tz_zone_info(zone: string, unix_secs: number, lon_fallback: number?): (number, string)
	local info = tz_call("zone_info", { zone = zone, unix_secs = unix_secs })
	if type(info) == "table" then
		local off = tonumber(info.utc_offset_secs) or tonumber(info.offset_secs)
		if off ~= nil then
			local abbr = if type(info.abbreviation) == "string" then info.abbreviation else ""
			return off, abbr
		end
	end
	local off_res = tz_call("offset", { zone = zone, unix_secs = unix_secs })
	if type(off_res) == "table" then
		local off = tonumber(off_res.utc_offset_secs) or tonumber(off_res.offset_secs)
		if off ~= nil then
			local abbr = if type(off_res.abbreviation) == "string" then off_res.abbreviation else ""
			return off, abbr
		end
	elseif type(off_res) == "number" then
		return off_res, ""
	end
	-- Fallback estimate from longitude
	if lon_fallback ~= nil then
		local approx_hours = math.floor(lon_fallback / 15.0 + 0.5)
		return approx_hours * 3600, "UTC"
	end
	return 0, "UTC"
end

local function tz_subsolar(unix_secs: number): globe.SubsolarPoint
	local res = tz_call("subsolar_point", { unix_secs = unix_secs })
	if type(res) == "table" then
		local lat = tonumber(res.lat) or tonumber(res.latitude) or tonumber(res.declination_deg) or tonumber(res[1])
		local lon = tonumber(res.lon) or tonumber(res.longitude) or tonumber(res.subsolar_lon_deg) or tonumber(res[2])
		if lat ~= nil and lon ~= nil then
			return { lat = lat, lon = lon }
		end
	end
	return globe.fallback_subsolar(unix_secs)
end

local function tz_solar_position(unix_secs: number, lat: number, lon: number, sub: globe.SubsolarPoint): number
	local res = tz_call("solar_position", { unix_secs = unix_secs, lat = lat, lon = lon })
	if type(res) == "table" then
		local alt = tonumber(res.altitude_deg)
		if alt ~= nil then
			return alt
		end
	end
	return globe.solar_elevation(lat, lon, sub)
end

local function tz_daylight_times(
	unix_secs: number,
	lat: number,
	lon: number,
	offset_secs: number
): (string, number?, number?, number?, number?)
	local res = tz_call("daylight_times", { unix_secs = unix_secs, lat = lat, lon = lon })
	local local_day_start = math.floor((unix_secs + offset_secs) / 86400) * 86400 - offset_secs
	local function to_frac(ts: number?): number?
		if not ts then
			return nil
		end
		return ((ts - local_day_start) % 86400) / 86400
	end

	if type(res) == "table" and type(res.kind) == "string" then
		local kind = res.kind
		if kind == "polar-day" or kind == "polar_day" then
			return "polar-day", nil, nil, nil, nil
		elseif kind == "polar-night" or kind == "polar_night" then
			return "polar-night", nil, nil, nil, nil
		end
		return "normal",
			to_frac(tonumber(res.sunrise_unix)),
			to_frac(tonumber(res.sunset_unix)),
			to_frac(tonumber(res.civil_dawn_unix)),
			to_frac(tonumber(res.civil_dusk_unix))
	end

	-- Pure-Luau fallback daylight calculation
	local sub = globe.fallback_subsolar(unix_secs)
	local lat_rad = math.clamp(lat, -89.9, 89.9) * (math.pi / 180)
	local dec_rad = sub.lat * (math.pi / 180)
	local cos_ha = (math.cos(90.833 * math.pi / 180) - math.sin(lat_rad) * math.sin(dec_rad))
		/ math.max(1e-9, math.cos(lat_rad) * math.cos(dec_rad))
	if cos_ha < -1 then
		return "polar-day", nil, nil, nil, nil
	elseif cos_ha > 1 then
		return "polar-night", nil, nil, nil, nil
	end
	local ha_hours = (math.acos(cos_ha) * (180 / math.pi)) / 15.0
	local solar_noon_local_h = 12.0 + (offset_secs / 3600.0) - (lon / 15.0)
	local rise_f = ((solar_noon_local_h - ha_hours) % 24) / 24.0
	local set_f = ((solar_noon_local_h + ha_hours) % 24) / 24.0
	local dawn_f = (rise_f - 0.025) % 1
	local dusk_f = (set_f + 0.025) % 1
	return "normal", rise_f, set_f, dawn_f, dusk_f
end

local function tz_lunar_phase(unix_secs: number): number
	local res = tz_call("lunar_phase", { unix_secs = unix_secs })
	if type(res) == "table" and tonumber(res.phase) ~= nil then
		return (tonumber(res.phase) or 0) % 1
	end
	local jd = unix_secs / 86400.0 + 2440587.5
	local p = ((jd - 2451550.1) / 29.530588853) % 1
	return if p < 0 then p + 1 else p
end

--------------------------------------------------------------------------------
-- Formatting & State Helpers
--------------------------------------------------------------------------------

local function label_for_zone(zone: string): string
	local tail = string.match(zone, "([^/]+)$") or zone
	return (string.gsub(tail, "_", " "))
end

local function city_weather_key(c: CityEntry): string
	return string.lower(c.name) .. "|" .. c.zone
end

local function parse_people_string(raw: string): { string }
	local out: { string } = {}
	for part in string.gmatch(raw, "[^,]+") do
		local trimmed = greetings.trim(part)
		if #trimmed > 0 then
			table.insert(out, trimmed)
		end
	end
	return out
end

local function clean_cities(raw_cities: any): { CityEntry }
	local out: { CityEntry } = {}
	if type(raw_cities) ~= "table" then
		return out
	end
	for _, item in ipairs(raw_cities :: { any }) do
		if type(item) == "table" and type(item.zone) == "string" and #greetings.trim(item.zone) > 0 then
			local zone = greetings.trim(item.zone)
			local name = greetings.trim(item.name)
			if #name == 0 then
				name = label_for_zone(zone)
			end
			local people: { string } = {}
			if type(item.people) == "table" then
				for _, p in ipairs(item.people :: { any }) do
					if type(p) == "string" and #greetings.trim(p) > 0 then
						table.insert(people, greetings.trim(p))
					end
				end
			end
			table.insert(out, {
				name = name,
				zone = zone,
				lat = tonumber(item.lat),
				lon = tonumber(item.lon),
				region = if type(item.region) == "string" then greetings.trim(item.region) else nil,
				people = people,
			})
		end
	end
	return out
end

local function serialize_cities(cities: { CityEntry }): { { [string]: any } }
	local out: { { [string]: any } } = {}
	for _, c in ipairs(cities) do
		local entry: { [string]: any } = {
			name = c.name,
			zone = c.zone,
			people = table.clone(c.people),
		}
		if c.lat ~= nil and c.lon ~= nil then
			entry.lat = c.lat
			entry.lon = c.lon
		end
		if c.region and #c.region > 0 then
			entry.region = c.region
		end
		table.insert(out, entry)
	end
	return out
end

local function persist_cities(state: ElsewhenState)
	pcall(shell.config.update_self, { cities = serialize_cities(state.cities) })
end

local function load_catalog_cities(dir: string): { CatalogCity }
	local ok, raw = pcall(shell.fs.read, dir .. "/assets/cities.json")
	if not ok or type(raw) ~= "string" then
		return {}
	end
	local parsed = greetings.parse_json(raw)
	local out: { CatalogCity } = {}
	if type(parsed) == "table" then
		for _, item in ipairs(parsed :: { any }) do
			if type(item) == "table" and type(item[1]) == "string" and type(item[2]) == "string" then
				local lat = tonumber(item[3])
				local lon = tonumber(item[4])
				local rank = tonumber(item[5]) or 3
				if lat ~= nil and lon ~= nil then
					table.insert(out, {
						name = item[1],
						zone = item[2],
						lat = lat,
						lon = lon,
						rank = rank,
					})
				end
			end
		end
	end
	return out
end

local function ensure_world_rings(state: ElsewhenState)
	if state.world_rings ~= nil then
		return
	end
	local ok, raw = pcall(shell.fs.read, state.dir .. "/assets/world.json")
	if not ok or type(raw) ~= "string" then
		state.world_rings = {}
		return
	end
	local parsed = greetings.parse_json(raw)
	if type(parsed) == "table" then
		state.world_rings = parsed :: { { number } }
	else
		state.world_rings = {}
	end
end

local function fill_coords_from_catalog(state: ElsewhenState, entry: CityEntry)
	if entry.lat ~= nil and entry.lon ~= nil then
		return
	end
	local lower_name = string.lower(entry.name)
	for _, cat in ipairs(state.catalog_cities) do
		if string.lower(cat.name) == lower_name or cat.zone == entry.zone then
			entry.lat = cat.lat
			entry.lon = cat.lon
			return
		end
	end
end

local function format_clock_parts(unix_secs: number, offset_secs: number, hour24: boolean): (string, string, number, number, number, number, number, number)
	local shifted = math.floor(unix_secs + offset_secs)
	local t = os.date("!*t", shifted) :: any
	local hour = if type(t) == "table" and t.hour then t.hour else 0
	local min = if type(t) == "table" and t.min then t.min else 0
	local year = if type(t) == "table" and t.year then t.year else 2026
	local month = if type(t) == "table" and t.month then t.month else 1
	local day = if type(t) == "table" and t.day then t.day else 1
	local wday = if type(t) == "table" and t.wday then t.wday else 1

	local time_text: string
	local meridiem = ""
	if hour24 then
		time_text = string.format("%02d:%02d", hour, min)
	else
		local h12 = hour % 12
		if h12 == 0 then
			h12 = 12
		end
		time_text = string.format("%d:%02d", h12, min)
		meridiem = if hour < 12 then "AM" else "PM"
	end
	return time_text, meridiem, hour, min, year, month, day, wday
end

local function format_utc_offset(offset_secs: number): string
	local total_mins = math.floor(offset_secs / 60 + (if offset_secs >= 0 then 0.5 else -0.5))
	if total_mins == 0 then
		return "UTC"
	end
	local sign = if total_mins < 0 then "-" else "+"
	local abs_m = math.abs(total_mins)
	local h = math.floor(abs_m / 60)
	local m = abs_m % 60
	if m == 0 then
		return "UTC" .. sign .. tostring(h)
	end
	return string.format("UTC%s%d:%02d", sign, h, m)
end

local function format_relative_offset(diff_secs: number): string
	local total_mins = math.floor(diff_secs / 60 + (if diff_secs >= 0 then 0.5 else -0.5))
	if total_mins == 0 then
		return "Same"
	end
	local sign = if total_mins < 0 then "-" else "+"
	local abs_m = math.abs(total_mins)
	local h = math.floor(abs_m / 60)
	local m = abs_m % 60
	if m == 0 then
		return sign .. tostring(h) .. "h"
	end
	return string.format("%s%dh %dm", sign, h, m)
end

local function daylight_phase(altitude_deg: number, local_hour: number): string
	if altitude_deg >= 6.0 then
		return "day"
	elseif altitude_deg >= -6.0 then
		return if local_hour < 12 then "dawn" else "dusk"
	else
		return "night"
	end
end

local function fetch_batch_weather(state: ElsewhenState, force: boolean)
	local now = os.time()
	if not force and state.weather_last_fetch > 0 and (now - state.weather_last_fetch) < WEATHER_TTL_SECS then
		return
	end

	local lats: { string } = {}
	local lons: { string } = {}
	local targets: { CityEntry } = {}
	for _, c in ipairs(state.cities) do
		fill_coords_from_catalog(state, c)
		if c.lat ~= nil and c.lon ~= nil then
			table.insert(lats, tostring(c.lat))
			table.insert(lons, tostring(c.lon))
			table.insert(targets, c)
		end
	end
	if #targets == 0 then
		return
	end

	local url = "https://api.open-meteo.com/v1/forecast?latitude="
		.. table.concat(lats, ",")
		.. "&longitude="
		.. table.concat(lons, ",")
		.. "&current=temperature_2m,weather_code,is_day"

	local ok, resp = pcall(shell.http.get, url, {
		timeout_ms = 5000,
		headers = { ["User-Agent"] = OPEN_METEO_UA },
	})
	if not ok or type(resp) ~= "table" or resp.status < 200 or resp.status >= 300 then
		return
	end

	local parsed = greetings.parse_json(resp.body)
	if type(parsed) ~= "table" then
		return
	end

	-- Open-Meteo returns a single object for 1 location, or an array of objects for N locations.
	local entries: { any }
	if parsed.current ~= nil then
		entries = { parsed }
	else
		entries = parsed :: { any }
	end

	for i, c in ipairs(targets) do
		local item = entries[i]
		if type(item) == "table" and type(item.current) == "table" then
			local temp_c = tonumber(item.current.temperature_2m)
			if temp_c ~= nil then
				state.weather_by_key[city_weather_key(c)] = {
					temp_c = temp_c,
					code = tonumber(item.current.weather_code),
					is_day = tonumber(item.current.is_day) ~= 0,
					fetched_at = now,
				}
			end
		end
	end
	state.weather_last_fetch = now
end

local function fetch_github_avatars(state: ElsewhenState)
	for _, c in ipairs(state.cities) do
		for _, person in ipairs(c.people) do
			local handle = string.match(person, "^@([%w%-_]+)$")
			if handle then
				local key = string.lower(handle)
				if state.avatars_by_handle[key] == nil then
					local info: panel.AvatarInfo = {
						handle = handle,
						name = nil,
						avatar_path = nil,
					}
					local ok_u, resp = pcall(shell.http.get, "https://api.github.com/users/" .. greetings.url_encode(handle), {
						timeout_ms = 4000,
						headers = { ["User-Agent"] = OPEN_METEO_UA },
					})
					local avatar_url = "https://github.com/" .. greetings.url_encode(handle) .. ".png?size=96"
					if ok_u and type(resp) == "table" and resp.status >= 200 and resp.status < 300 then
						local data = greetings.parse_json(resp.body)
						if type(data) == "table" then
							if type(data.name) == "string" and #data.name > 0 then
								info.name = data.name
							end
							if type(data.avatar_url) == "string" and #data.avatar_url > 0 then
								avatar_url = data.avatar_url .. (if string.find(data.avatar_url, "?", 1, true) then "&s=96" else "?s=96")
							end
						end
					end
					local ok_dl, cached_path = pcall(shell.http.download_cached, avatar_url, AVATAR_TTL_SECS)
					if ok_dl and type(cached_path) == "string" and #cached_path > 0 then
						info.avatar_path = cached_path
					end
					state.avatars_by_handle[key] = info
				end
			end
		end
	end
end

local function recompute_clocks(state: ElsewhenState)
	local base_unix = os.time()
	state.now_unix = base_unix
	local effective_unix = base_unix + state.scrub_offset_mins * 60

	state.subsolar = tz_subsolar(effective_unix)
	state.moon_phase = tz_lunar_phase(effective_unix)

	local home_off, _ = tz_zone_info(state.local_zone, effective_unix, state.home_lon)
	local l_time, l_mer, _, _, _, l_month, l_day, l_wday =
		format_clock_parts(effective_unix, home_off, state.hour24)
	state.local_time_text = if #l_mer > 0 then (l_time .. " " .. l_mer) else l_time
	state.local_date_text = (WEEKDAYS_SHORT[l_wday] or "") .. " " .. (MONTHS_SHORT[l_month] or "") .. " " .. tostring(l_day)

	local home_day_num = math.floor((effective_unix + home_off) / 86400)
	local rows: { ComputedCityRow } = {}

	for i, c in ipairs(state.cities) do
		fill_coords_from_catalog(state, c)
		local off, abbr = tz_zone_info(c.zone, effective_unix, c.lon)
		local time_text, meridiem, hour, min, _, _, _, _ = format_clock_parts(effective_unix, off, state.hour24)
		local city_day_num = math.floor((effective_unix + off) / 86400)
		local day_delta = city_day_num - home_day_num
		local day_label = if day_delta == 1
			then "Tomorrow"
			elseif day_delta == -1 then "Yesterday"
			elseif day_delta > 1 then ("+" .. tostring(day_delta) .. "d")
			elseif day_delta < -1 then (tostring(day_delta) .. "d")
			else ""

		local offset_text = if state.offset_mode == "utc"
			then format_utc_offset(off)
			else format_relative_offset(off - home_off)

		local lat = c.lat or 0
		local lon = c.lon or (off / 240.0)
		local alt = tz_solar_position(effective_unix, lat, lon, state.subsolar)
		local phase = daylight_phase(alt, hour)
		local dl_kind, rise_f, set_f, dawn_f, dusk_f = tz_daylight_times(effective_unix, lat, lon, off)
		local progress = (hour * 60 + min) / 1440.0
		local is_day = if dl_kind == "polar-day"
			then true
			elseif dl_kind == "polar-night" then false
			else alt > -0.833

		local temp_text: string? = nil
		local w = state.weather_by_key[city_weather_key(c)]
		if w then
			if state.units == "F" then
				local tf = math.floor((w.temp_c * 9 / 5 + 32) + 0.5)
				temp_text = tostring(tf) .. "°F"
			else
				local tc = math.floor(w.temp_c + 0.5)
				temp_text = tostring(tc) .. "°C"
			end
		end

		local hovered = state.hovered_index == i
		local greeting_text = greetings.display_greeting(c.zone, hour, hovered)

		table.insert(rows, {
			index = i,
			name = c.name,
			zone = c.zone,
			lat = c.lat,
			lon = c.lon,
			region = c.region,
			people = c.people,
			offset_secs = off,
			abbr = abbr,
			time_text = time_text,
			meridiem = meridiem,
			offset_text = offset_text,
			day_delta = day_delta,
			day_label = day_label,
			local_hour = hour,
			local_min = min,
			progress = progress,
			phase = phase,
			daylight_kind = dl_kind,
			sunrise_frac = rise_f,
			sunset_frac = set_f,
			dawn_frac = dawn_f,
			dusk_frac = dusk_f,
			is_day = is_day,
			temp_text = temp_text,
			greeting_text = greeting_text,
		})
	end

	state.computed_rows = rows
	if #state.cities == 0 then
		state.focused_index = 0
	elseif state.focused_index < 1 or state.focused_index > #state.cities then
		state.focused_index = 1
	end
end

local function search_cities(state: ElsewhenState, query: string, include_remote: boolean): { SearchCandidate }
	local q = string.lower(greetings.trim(query))
	if #q == 0 then
		return {}
	end
	local out: { SearchCandidate } = {}
	local seen: { [string]: boolean } = {}

	local function push(cand: SearchCandidate)
		local k = string.lower(cand.name) .. "|" .. cand.zone
		if not seen[k] then
			seen[k] = true
			table.insert(out, cand)
		end
	end

	-- 1. Built-in aliases
	for _, a in ipairs(CITY_ALIASES) do
		if
			string.find(a.alias, q, 1, true)
			or string.find(string.lower(a.name), q, 1, true)
			or string.find(string.lower(a.zone), q, 1, true)
		then
			push({
				name = a.name,
				zone = a.zone,
				lat = a.lat,
				lon = a.lon,
				region = a.region,
				source = "alias",
			})
		end
	end

	-- 2. Bundled assets/cities.json catalog
	for _, c in ipairs(state.catalog_cities) do
		if string.find(string.lower(c.name), q, 1, true) or string.find(string.lower(c.zone), q, 1, true) then
			push({
				name = c.name,
				zone = c.zone,
				lat = c.lat,
				lon = c.lon,
				source = "catalog",
			})
		end
	end

	-- 3. IANA zones from shell.tz.list_zones()
	for _, z in ipairs(state.all_zones) do
		if #out >= 8 then
			break
		end
		if string.find(string.lower(z), q, 1, true) then
			push({
				name = label_for_zone(z),
				zone = z,
				source = "iana",
			})
		end
	end

	-- 4. Open-Meteo geocoding API for additional cities
	if include_remote and #q >= 2 and #out < 6 then
		local url = "https://geocoding-api.open-meteo.com/v1/search?name="
			.. greetings.url_encode(query)
			.. "&count=5&language=en&format=json"
		local ok, resp = pcall(shell.http.get, url, {
			timeout_ms = 3000,
			headers = { ["User-Agent"] = OPEN_METEO_UA },
		})
		if ok and type(resp) == "table" and resp.status >= 200 and resp.status < 300 then
			local data = greetings.parse_json(resp.body)
			if type(data) == "table" and type(data.results) == "table" then
				for _, r in ipairs(data.results :: { any }) do
					if type(r) == "table" and type(r.name) == "string" and type(r.timezone) == "string" then
						local region_parts: { string } = {}
						if type(r.admin1) == "string" and #r.admin1 > 0 then
							table.insert(region_parts, r.admin1)
						end
						if type(r.country) == "string" and #r.country > 0 then
							table.insert(region_parts, r.country)
						end
						push({
							name = r.name,
							zone = r.timezone,
							lat = tonumber(r.latitude),
							lon = tonumber(r.longitude),
							region = if #region_parts > 0 then table.concat(region_parts, ", ") else nil,
							source = "geocode",
						})
					end
				end
			end
		end
	end

	return out
end

local function cancel_scrub_snapback(state: ElsewhenState)
	if state.scrub_timer_id then
		pcall(shell.timer.cancel, state.scrub_timer_id)
		state.scrub_timer_id = nil
	end
end

local function restart_scrub_snapback(state: ElsewhenState)
	cancel_scrub_snapback(state)
	if state.scrub_offset_mins ~= 0 then
		local ok, tid = pcall(shell.timer.after_ms, SCRUB_SNAPBACK_MS, "elsewhen.scrub_snapback")
		if ok and type(tid) == "string" then
			state.scrub_timer_id = tid
		end
	end
end

local function is_finite(n: number?): boolean
	return n ~= nil and n == n and n ~= math.huge and n ~= -math.huge
end

local function finite_number(v: any): number?
	local n = tonumber(v)
	if is_finite(n) then
		return n
	end
	return nil
end

local function positive_finite(v: any): number?
	local n = finite_number(v)
	if n ~= nil and n > 0 then
		return n
	end
	return nil
end

local function valid_city_index(state: ElsewhenState, idx: number?): number?
	if idx ~= nil and is_finite(idx) and idx == math.floor(idx) and idx >= 1 and idx <= #state.cities then
		return idx
	end
	return nil
end

local function clear_globe_drag(state: ElsewhenState)
	state.dragging_globe = false
	state.globe_drag_start_spin = nil
	state.globe_drag_start_lat = nil
end

local function apply_globe_drag(
	state: ElsewhenState,
	dx: number,
	dy: number,
	width: number?,
	height: number?,
	use_snapshot: boolean?
)
	local safe_dx = if is_finite(dx) then dx else 0
	local safe_dy = if is_finite(dy) then dy else 0
	local use_snap = use_snapshot ~= false
	local start_spin = if use_snap and state.globe_drag_start_spin ~= nil
		then state.globe_drag_start_spin
		else state.globe_spin
	local start_lat = if use_snap and state.globe_drag_start_lat ~= nil
		then state.globe_drag_start_lat
		else state.globe_view_lat
	local w = positive_finite(width) or 312
	local h = positive_finite(height) or 262
	local r = math.max(40, math.min(w, h) * 0.42)
	-- Orthographic center sensitivity 180 / (pi * r) deg/px (~0.52 deg/px for r ≈ 110px)
	-- so dragging moves the grabbed point 1:1 with the cursor along both axes.
	local lat_scale = 180 / (math.pi * r)
	if state.slow_motion then
		lat_scale *= 0.35
	end
	local cos_lat = math.max(0.35, math.cos(start_lat * (math.pi / 180)))
	local lon_scale = lat_scale / cos_lat
	state.globe_spin = ((start_spin - safe_dx * lon_scale + 180) % 360) - 180
	state.globe_view_lat = math.clamp(start_lat + safe_dy * lat_scale, -75, 75)
end

local function fly_globe_to(state: ElsewhenState, lat: number?, lon: number?)
	clear_globe_drag(state)
	if lon ~= nil then
		state.globe_spin = ((lon + 180) % 360) - 180
	end
	if lat ~= nil then
		state.globe_view_lat = math.clamp(lat, -70, 70)
	end
end

local function add_city_entry(state: ElsewhenState, zone: string, name: string?, lat: number?, lon: number?, region: string?)
	local clean_zone = greetings.trim(zone)
	if #clean_zone == 0 then
		return
	end
	local clean_name = greetings.trim(name)
	if #clean_name == 0 then
		clean_name = label_for_zone(clean_zone)
	end
	for _, existing in ipairs(state.cities) do
		if existing.zone == clean_zone and string.lower(existing.name) == string.lower(clean_name) then
			return
		end
	end
	local entry: CityEntry = {
		name = clean_name,
		zone = clean_zone,
		lat = lat,
		lon = lon,
		region = region,
		people = {},
	}
	fill_coords_from_catalog(state, entry)
	table.insert(state.cities, entry)
	state.focused_index = #state.cities
	state.reorder_drag_start_index = nil
	state.reorder_drag_current_index = nil
	persist_cities(state)
	fetch_batch_weather(state, true)
	recompute_clocks(state)
end

local function remove_city_at(state: ElsewhenState, idx: number)
	local valid_idx = valid_city_index(state, idx)
	if valid_idx ~= nil then
		table.remove(state.cities, valid_idx)
		if state.focused_index > #state.cities then
			state.focused_index = #state.cities
		end
		state.reorder_drag_start_index = nil
		state.reorder_drag_current_index = nil
		persist_cities(state)
		recompute_clocks(state)
	end
end

local function move_city_index(state: ElsewhenState, from_idx: number, to_idx: number, persist: boolean): boolean
	local from_valid = valid_city_index(state, from_idx)
	local to_valid = valid_city_index(state, to_idx)
	if from_valid == nil or to_valid == nil or from_valid == to_valid then
		return false
	end
	local item = table.remove(state.cities, from_valid)
	if item then
		table.insert(state.cities, to_valid, item)
		state.focused_index = to_valid
		if persist then
			persist_cities(state)
		end
		recompute_clocks(state)
		return true
	end
	return false
end

local function move_city_by(state: ElsewhenState, idx: number, delta: number)
	state.reorder_drag_start_index = nil
	state.reorder_drag_current_index = nil
	if not is_finite(idx) or not is_finite(delta) then
		return
	end
	move_city_index(state, idx, idx + delta, true)
end

local function set_here(state: ElsewhenState, city_name: string, zone_opt: string?, lat_opt: number?, lon_opt: number?)
	local clean_name = greetings.trim(city_name)
	if #clean_name > 0 then
		state.home_city = clean_name
	end
	if type(zone_opt) == "string" and #greetings.trim(zone_opt) > 0 then
		local new_zone = greetings.trim(zone_opt)
		if new_zone ~= state.local_zone then
			pcall(shell.process.run, "sudo", { "-n", "timedatectl", "set-timezone", new_zone })
			state.local_zone = new_zone
		end
	end
	if lat_opt ~= nil and lon_opt ~= nil then
		state.home_lat = lat_opt
		state.home_lon = lon_opt
	else
		for _, cat in ipairs(state.catalog_cities) do
			if cat.zone == state.local_zone or string.lower(cat.name) == string.lower(state.home_city) then
				state.home_lat = cat.lat
				state.home_lon = cat.lon
				break
			end
		end
	end
	recompute_clocks(state)
end

--------------------------------------------------------------------------------
-- Extension Module Lifecycle
--------------------------------------------------------------------------------

local Elsewhen = {}

function Elsewhen.init(ctx: any): ElsewhenState
	local dir = if type(ctx) == "table" and type(ctx.dir) == "string" then ctx.dir else "."
	local cfg = if type(ctx) == "table" and type(ctx.config) == "table" then ctx.config else {}

	local local_zone = tz_local_zone()
	local catalog = load_catalog_cities(dir)
	local home_city = label_for_zone(local_zone)
	local home_lat = 41.85
	local home_lon = -87.65
	for _, cat in ipairs(catalog) do
		if cat.zone == local_zone then
			home_city = cat.name
			home_lat = cat.lat
			home_lon = cat.lon
			break
		end
	end

	local cities = clean_cities(cfg.cities)
	for _, c in ipairs(cities) do
		if c.lat == nil or c.lon == nil then
			for _, cat in ipairs(catalog) do
				if string.lower(cat.name) == string.lower(c.name) or cat.zone == c.zone then
					c.lat = cat.lat
					c.lon = cat.lon
					break
				end
			end
		end
	end

	local state: ElsewhenState = {
		dir = dir,
		cities = cities,
		session_cities = {},
		catalog_cities = catalog,
		world_rings = nil,
		all_zones = tz_list_zones(),
		local_zone = local_zone,
		home_city = home_city,
		home_lat = home_lat,
		home_lon = home_lon,
		hour24 = if type(cfg.hour24) == "boolean" then cfg.hour24 else true,
		offset_mode = if cfg.offsetMode == "utc" then "utc" else "home",
		units = if cfg.units == "F" then "F" else "C",
		globe_enabled = if type(cfg.globeEnabled) == "boolean" then cfg.globeEnabled else true,
		smooth_motion = if type(cfg.smoothMotion) == "boolean" then cfg.smoothMotion else true,
		globe_mode = false,
		slow_motion = false,
		globe_spin = home_lon,
		globe_view_lat = math.clamp(home_lat, -55, 55),
		dragging_globe = false,
		globe_drag_start_spin = nil,
		globe_drag_start_lat = nil,
		selected_globe_city = nil,
		panel_open = false,
		focused_index = if #cities > 0 then 1 else 0,
		hovered_index = nil,
		scrub_offset_mins = 0,
		scrub_drag_start_offset = nil,
		scrub_timer_id = nil,
		reorder_drag_start_index = nil,
		reorder_drag_current_index = nil,
		clock_timer_id = nil,
		now_unix = os.time(),
		moon_phase = 0,
		weather_by_key = {},
		weather_last_fetch = 0,
		avatars_by_handle = {},
		search_open = false,
		search_query = "",
		search_results = {},
		here_picker_open = false,
		here_query = "",
		here_results = {},
		jump_search_open = false,
		jump_query = "",
		jump_results = {},
		editing_people_index = nil,
		people_input = "",
		computed_rows = {},
		local_time_text = "",
		local_date_text = "",
		subsolar = globe.fallback_subsolar(os.time()),
	}

	pcall(shell.ipc.register, "omarchy.elsewhen")
	local ok_t, tid = pcall(shell.timer.wall_clock, 60000, "elsewhen.tick")
	if ok_t and type(tid) == "string" then
		state.clock_timer_id = tid
	end

	fetch_batch_weather(state, false)
	fetch_github_avatars(state)
	recompute_clocks(state)

	return state
end

function Elsewhen.render_bar(state: ElsewhenState, monitor_ctx: any): any
	if type(monitor_ctx) == "table" then
		state.panel_open = monitor_ctx.panel_open == true
	end
	return ui.bar_icon_button({
		key = "omarchy-elsewhen-bar",
		glyph = "\u{f01e7}",
		slot = "status",
		tooltip = "World Clock",
		active = state.panel_open,
		on_press = "toggle_panel",
		on_secondary_press = "refresh",
		on_middle_press = "refresh",
	})
end

function Elsewhen.render_panel(state: ElsewhenState, panel_ctx: any): any
	if state.globe_mode then
		ensure_world_rings(state)
	end
	return panel.render(state, panel_ctx)
end

function Elsewhen.on_action(state: ElsewhenState, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		state.panel_open = not state.panel_open
		pcall(shell.ui.toggle_panel, "omarchy.elsewhen")
		if state.panel_open then
			recompute_clocks(state)
		end
	elseif action_id == "refresh" then
		state.local_zone = tz_local_zone()
		fetch_batch_weather(state, true)
		fetch_github_avatars(state)
		recompute_clocks(state)
	elseif action_id == "toggle_globe" then
		if not state.globe_enabled then
			return
		end
		state.globe_mode = not state.globe_mode
		state.slow_motion = type(payload) == "table" and payload.shift == true
		clear_globe_drag(state)
		if state.globe_mode then
			ensure_world_rings(state)
			recompute_clocks(state)
			local cur = state.cities[state.focused_index]
			if cur and cur.lat ~= nil and cur.lon ~= nil then
				fly_globe_to(state, cur.lat, cur.lon)
			else
				fly_globe_to(state, state.home_lat, state.home_lon)
			end
		end
	elseif action_id == "toggle_hour24" then
		state.hour24 = not state.hour24
		pcall(shell.config.update_self, { hour24 = state.hour24 })
		recompute_clocks(state)
	elseif action_id == "toggle_offset_mode" then
		state.offset_mode = if state.offset_mode == "home" then "utc" else "home"
		pcall(shell.config.update_self, { offsetMode = state.offset_mode })
		recompute_clocks(state)
	elseif action_id == "toggle_units" then
		state.units = if state.units == "C" then "F" else "C"
		pcall(shell.config.update_self, { units = state.units })
		recompute_clocks(state)
	elseif action_id == "focus_city" then
		local idx = tonumber(payload)
		if idx and idx >= 1 and idx <= #state.cities then
			state.focused_index = idx
		end
	elseif action_id == "hover_city" then
		if type(payload) == "number" then
			state.hovered_index = payload
		elseif type(payload) == "table" then
			if payload.hovered == false then
				state.hovered_index = nil
			else
				state.hovered_index = tonumber(payload.index) or tonumber(payload.payload)
			end
		else
			state.hovered_index = nil
		end
		recompute_clocks(state)
	elseif action_id == "move_city" then
		if type(payload) == "table" then
			local idx = tonumber(payload.index)
			local delta = tonumber(payload.delta)
			if idx and delta then
				move_city_by(state, idx, delta)
			end
		end
	elseif action_id == "drag_reorder" then
		if type(payload) == "table" then
			local phase = if type(payload.phase) == "string" then payload.phase else nil
			local cancelled = payload.cancelled == true or phase == "cancel"
			local raw_idx = valid_city_index(
				state,
				finite_number(payload.index)
					or finite_number(payload.context)
					or finite_number(payload.payload)
					or state.focused_index
			)
			local dy = finite_number(payload.dy) or finite_number(payload.delta_y) or 0
			local ph = positive_finite(payload.h)
			local step = if ph ~= nil then math.max(24, ph) else 48
			local slot_delta = if dy >= 0 then math.floor(dy / step + 0.5) else -math.floor((-dy) / step + 0.5)

			if cancelled then
				local start_idx = valid_city_index(state, state.reorder_drag_start_index)
				local cur_idx = valid_city_index(state, state.reorder_drag_current_index)
				if start_idx ~= nil and cur_idx ~= nil and cur_idx ~= start_idx then
					move_city_index(state, cur_idx, start_idx, false)
				end
				state.reorder_drag_start_index = nil
				state.reorder_drag_current_index = nil
			elseif phase == "down" or phase == "start" then
				if raw_idx ~= nil then
					state.reorder_drag_start_index = raw_idx
					state.reorder_drag_current_index = raw_idx
				else
					state.reorder_drag_start_index = nil
					state.reorder_drag_current_index = nil
				end
			elseif phase == "up" or phase == "end" then
				local start_idx = valid_city_index(state, state.reorder_drag_start_index)
				local cur_idx = valid_city_index(state, state.reorder_drag_current_index)
				if start_idx ~= nil and cur_idx ~= nil and #state.cities > 0 then
					local target = math.clamp(start_idx + slot_delta, 1, #state.cities)
					if target ~= cur_idx then
						if move_city_index(state, cur_idx, target, false) then
							cur_idx = target
						end
					end
					if cur_idx ~= start_idx then
						persist_cities(state)
					end
				end
				state.reorder_drag_start_index = nil
				state.reorder_drag_current_index = nil
			elseif phase == "move" then
				if state.reorder_drag_start_index == nil and raw_idx ~= nil then
					state.reorder_drag_start_index = raw_idx
					state.reorder_drag_current_index = raw_idx
				end
				local start_idx = valid_city_index(state, state.reorder_drag_start_index)
				local cur_idx = valid_city_index(state, state.reorder_drag_current_index)
				if start_idx ~= nil and cur_idx ~= nil and #state.cities > 0 then
					local target = math.clamp(start_idx + slot_delta, 1, #state.cities)
					if target ~= cur_idx then
						if move_city_index(state, cur_idx, target, false) then
							state.reorder_drag_current_index = target
						end
					end
				end
			else
				-- Legacy single-shot payload without `phase`
				state.reorder_drag_start_index = nil
				state.reorder_drag_current_index = nil
				if raw_idx ~= nil and #state.cities > 0 and slot_delta ~= 0 then
					local target = math.clamp(raw_idx + slot_delta, 1, #state.cities)
					move_city_index(state, raw_idx, target, true)
				end
			end
		end
	elseif action_id == "remove_city" then
		local idx = tonumber(payload) or state.focused_index
		if idx then
			remove_city_at(state, idx)
		end
	elseif action_id == "edit_people" then
		local idx = tonumber(payload) or state.focused_index
		if idx and state.cities[idx] then
			state.editing_people_index = idx
			state.people_input = table.concat(state.cities[idx].people, ", ")
		end
	elseif action_id == "people_input" then
		if type(payload) == "string" then
			state.people_input = payload
		elseif type(payload) == "table" and type(payload.value) == "string" then
			state.people_input = payload.value
		end
	elseif action_id == "save_people" then
		local idx = tonumber(payload) or state.editing_people_index
		if idx and state.cities[idx] then
			state.cities[idx].people = parse_people_string(state.people_input)
			state.editing_people_index = nil
			persist_cities(state)
			fetch_github_avatars(state)
			recompute_clocks(state)
		end
	elseif action_id == "cancel_people" then
		state.editing_people_index = nil
	elseif action_id == "scrub_press" or action_id == "scrub_drag" then
		if type(payload) == "table" then
			local phase = if action_id == "scrub_drag" and type(payload.phase) == "string" then payload.phase else nil
			local cancelled = payload.cancelled == true or phase == "cancel"

			if cancelled then
				if state.scrub_drag_start_offset ~= nil then
					state.scrub_offset_mins = state.scrub_drag_start_offset
				end
				state.scrub_drag_start_offset = nil
				restart_scrub_snapback(state)
				recompute_clocks(state)
				return
			elseif phase == "down" or phase == "start" then
				state.scrub_drag_start_offset = state.scrub_offset_mins
			elseif action_id == "scrub_drag" and state.scrub_drag_start_offset == nil then
				state.scrub_drag_start_offset = state.scrub_offset_mins
			end

			local idx = valid_city_index(state, finite_number(payload.index) or state.focused_index)
			local row = if idx ~= nil then state.computed_rows[idx] else nil
			local frac = finite_number(payload.fraction)
			if frac == nil then
				local x = finite_number(payload.x)
				local w = positive_finite(payload.w) or positive_finite(payload.width) or 280
				if x ~= nil then
					frac = math.clamp(x / w, 0, 1)
				else
					local dx = finite_number(payload.dx) or 0
					local base_offset = if state.scrub_drag_start_offset ~= nil
						then state.scrub_drag_start_offset
						else state.scrub_offset_mins
					state.scrub_offset_mins = math.clamp(math.floor(base_offset + (dx / w) * 1440 + 0.5), -1440, 1440)
				end
			end
			if frac ~= nil and row then
				local base_mins = (row.local_hour * 60 + row.local_min) - state.scrub_offset_mins
				local target_mins = math.clamp(frac, 0, 1) * 1440
				local delta = target_mins - ((base_mins % 1440 + 1440) % 1440)
				state.scrub_offset_mins = math.floor(delta + 0.5)
			end
			if phase == "down" or phase == "start" or phase == "move" then
				cancel_scrub_snapback(state)
			else
				state.scrub_drag_start_offset = nil
				restart_scrub_snapback(state)
			end
			recompute_clocks(state)
		end
	elseif action_id == "reset_scrub" then
		state.scrub_offset_mins = 0
		state.scrub_drag_start_offset = nil
		cancel_scrub_snapback(state)
		recompute_clocks(state)
	elseif action_id == "open_add_search" then
		state.search_open = true
		state.search_query = ""
		state.search_results = {}
	elseif action_id == "close_add_search" then
		state.search_open = false
		state.search_query = ""
		state.search_results = {}
	elseif action_id == "search_input" then
		local q = if type(payload) == "string"
			then payload
			elseif type(payload) == "table" and type(payload.value) == "string" then payload.value
			else ""
		state.search_query = q
		state.search_results = search_cities(state, q, true)
	elseif action_id == "pick_add_city" then
		local idx = tonumber(payload) or 1
		local picked = state.search_results[idx]
		if picked then
			add_city_entry(state, picked.zone, picked.name, picked.lat, picked.lon, picked.region)
			state.search_open = false
			state.search_query = ""
			state.search_results = {}
		end
	elseif action_id == "open_here_picker" then
		state.here_picker_open = true
		state.here_query = ""
		state.here_results = {}
	elseif action_id == "close_here_picker" then
		state.here_picker_open = false
		state.here_query = ""
		state.here_results = {}
	elseif action_id == "here_input" then
		local q = if type(payload) == "string"
			then payload
			elseif type(payload) == "table" and type(payload.value) == "string" then payload.value
			else ""
		state.here_query = q
		state.here_results = search_cities(state, q, true)
	elseif action_id == "pick_here_city" then
		local idx = tonumber(payload) or 1
		local picked = state.here_results[idx]
		if picked then
			set_here(state, picked.name, picked.zone, picked.lat, picked.lon)
			state.here_picker_open = false
			state.here_query = ""
			state.here_results = {}
		end
	elseif action_id == "globe_drag" then
		if type(payload) == "table" then
			local phase = if type(payload.phase) == "string" then payload.phase else nil
			local cancelled = payload.cancelled == true or phase == "cancel"
			local dx = finite_number(payload.dx) or finite_number(payload.delta_x) or 0
			local dy = finite_number(payload.dy) or finite_number(payload.delta_y) or 0
			local w = positive_finite(payload.w) or positive_finite(payload.width)
			local h = positive_finite(payload.h) or positive_finite(payload.height)

			if cancelled then
				if state.globe_drag_start_spin ~= nil then
					state.globe_spin = state.globe_drag_start_spin
				end
				if state.globe_drag_start_lat ~= nil then
					state.globe_view_lat = state.globe_drag_start_lat
				end
				clear_globe_drag(state)
			elseif phase == "down" or phase == "start" then
				state.globe_drag_start_spin = state.globe_spin
				state.globe_drag_start_lat = state.globe_view_lat
				state.dragging_globe = true
				if dx ~= 0 or dy ~= 0 then
					apply_globe_drag(state, dx, dy, w, h, true)
				end
			elseif phase == "up" or phase == "end" then
				if state.globe_drag_start_spin ~= nil or state.globe_drag_start_lat ~= nil then
					apply_globe_drag(state, dx, dy, w, h, true)
				elseif dx ~= 0 or dy ~= 0 then
					apply_globe_drag(state, dx, dy, w, h, false)
				end
				clear_globe_drag(state)
			elseif phase == "move" then
				if state.globe_drag_start_spin == nil or state.globe_drag_start_lat == nil then
					state.globe_drag_start_spin = state.globe_spin
					state.globe_drag_start_lat = state.globe_view_lat
				end
				apply_globe_drag(state, dx, dy, w, h, true)
				state.dragging_globe = true
			else
				-- Legacy incremental / single-shot payload without `phase`
				state.globe_drag_start_spin = nil
				state.globe_drag_start_lat = nil
				if dx ~= 0 or dy ~= 0 then
					apply_globe_drag(state, dx, dy, w, h, false)
				end
				state.dragging_globe = payload.ended ~= true
			end
		end
	elseif action_id == "globe_click" then
		clear_globe_drag(state)
		if type(payload) == "table" and tonumber(payload.x) and tonumber(payload.y) then
			local w = tonumber(payload.width) or 312
			local h = tonumber(payload.height) or 270
			local markers: { globe.GlobeCityMarker } = {}
			local seen_names: { [string]: boolean } = {}
			local function same_coords(lat1: number, lon1: number, lat2: number, lon2: number): boolean
				return math.abs(lat1 - lat2) < 0.05 and math.abs(lon1 - lon2) < 0.05
			end

			-- Prefer tracked cities first so clicking a tracked city (even if it matches home)
			-- always resolves its tracked `index` and updates `focused_index`.
			for idx, c in ipairs(state.cities) do
				if c.lat and c.lon then
					seen_names[string.lower(c.name)] = true
					table.insert(markers, {
						name = c.name,
						zone = c.zone,
						lat = c.lat,
						lon = c.lon,
						kind = "tracked",
						rank = 1,
						selected = false,
						index = idx,
					})
				end
			end

			local home_shadowed = seen_names[string.lower(state.home_city)] == true
			if not home_shadowed then
				for _, m in ipairs(markers) do
					if same_coords(m.lat, m.lon, state.home_lat, state.home_lon) then
						home_shadowed = true
						break
					end
				end
			end
			if not home_shadowed then
				seen_names[string.lower(state.home_city)] = true
				table.insert(markers, {
					name = state.home_city,
					zone = state.local_zone,
					lat = state.home_lat,
					lon = state.home_lon,
					kind = "home",
					rank = 1,
					selected = false,
				})
			end

			for _, c in ipairs(state.session_cities) do
				if c.lat and c.lon and not seen_names[string.lower(c.name)] then
					seen_names[string.lower(c.name)] = true
					table.insert(markers, {
						name = c.name,
						zone = c.zone,
						lat = c.lat,
						lon = c.lon,
						kind = "session",
						rank = 2,
						selected = false,
					})
				end
			end
			for _, cat in ipairs(state.catalog_cities) do
				if not seen_names[string.lower(cat.name)] then
					seen_names[string.lower(cat.name)] = true
					table.insert(markers, {
						name = cat.name,
						zone = cat.zone,
						lat = cat.lat,
						lon = cat.lon,
						kind = "catalog",
						rank = cat.rank,
						selected = false,
					})
				end
			end
			local hit = globe.hit_test_marker(markers, state.globe_spin, state.globe_view_lat, w, h, tonumber(payload.x) or 0, tonumber(payload.y) or 0, 20)
			if hit then
				fly_globe_to(state, hit.lat, hit.lon)
				state.selected_globe_city = {
					name = hit.name,
					zone = hit.zone,
					lat = hit.lat,
					lon = hit.lon,
					people = {},
				}
				if hit.index then
					state.focused_index = hit.index
				end
			end
		end
	elseif action_id == "globe_wheel" then
		local dy = if type(payload) == "table" then (finite_number(payload.dy) or finite_number(payload.delta) or 0) else 0
		if dy ~= 0 then
			clear_globe_drag(state)
			state.globe_spin = ((state.globe_spin + (if dy > 0 then 12 else -12) + 180) % 360) - 180
		end
	elseif action_id == "open_jump_search" then
		state.jump_search_open = true
		state.jump_query = ""
		state.jump_results = {}
	elseif action_id == "close_jump_search" then
		state.jump_search_open = false
		state.jump_query = ""
		state.jump_results = {}
	elseif action_id == "jump_input" then
		local q = if type(payload) == "string"
			then payload
			elseif type(payload) == "table" and type(payload.value) == "string" then payload.value
			else ""
		state.jump_query = q
		state.jump_results = search_cities(state, q, true)
	elseif action_id == "pick_jump_city" then
		local idx = tonumber(payload) or 1
		local picked = state.jump_results[idx]
		if picked then
			local entry: CityEntry = {
				name = picked.name,
				zone = picked.zone,
				lat = picked.lat,
				lon = picked.lon,
				region = picked.region,
				people = {},
			}
			fill_coords_from_catalog(state, entry)
			state.selected_globe_city = entry
			table.insert(state.session_cities, entry)
			fly_globe_to(state, entry.lat, entry.lon)
			state.jump_search_open = false
			state.jump_query = ""
			state.jump_results = {}
		end
	elseif action_id == "fly_home" then
		state.selected_globe_city = nil
		fly_globe_to(state, state.home_lat, state.home_lon)
	elseif action_id == "add_selected_globe_city" then
		local sel = state.selected_globe_city
		if sel then
			add_city_entry(state, sel.zone, sel.name, sel.lat, sel.lon, sel.region)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "string"
			then payload
			elseif type(payload) == "table" and type(payload.key) == "string" then payload.key
			else ""
		local alt = type(payload) == "table" and payload.alt == true

		if key == "Escape" then
			if state.editing_people_index ~= nil then
				state.editing_people_index = nil
			elseif state.search_open then
				state.search_open = false
			elseif state.here_picker_open then
				state.here_picker_open = false
			elseif state.jump_search_open then
				state.jump_search_open = false
			elseif state.scrub_offset_mins ~= 0 then
				Elsewhen.on_action(state, "reset_scrub", nil)
			elseif state.globe_mode then
				state.globe_mode = false
				clear_globe_drag(state)
			else
				state.panel_open = false
				pcall(shell.ui.close_panel, "omarchy.elsewhen")
			end
			return
		end

		-- Never run navigation or destructive shortcuts (like Backspace/Delete) while an inline editor/picker is active.
		if
			state.editing_people_index ~= nil
			or state.search_open
			or state.here_picker_open
			or state.jump_search_open
		then
			return
		end

		if key == "j" or key == "Down" then
			if #state.cities > 0 then
				state.focused_index = (state.focused_index % #state.cities) + 1
				if state.globe_mode then
					local c = state.cities[state.focused_index]
					if c then
						fly_globe_to(state, c.lat, c.lon)
						state.selected_globe_city = c
					end
				end
			end
		elseif key == "k" or key == "Up" then
			if #state.cities > 0 then
				state.focused_index = ((state.focused_index - 2) % #state.cities) + 1
				if state.globe_mode then
					local c = state.cities[state.focused_index]
					if c then
						fly_globe_to(state, c.lat, c.lon)
						state.selected_globe_city = c
					end
				end
			end
		elseif key == "h" or key == "Left" then
			state.scrub_drag_start_offset = nil
			state.scrub_offset_mins -= 60
			restart_scrub_snapback(state)
			recompute_clocks(state)
		elseif key == "l" or key == "Right" then
			state.scrub_drag_start_offset = nil
			state.scrub_offset_mins += 60
			restart_scrub_snapback(state)
			recompute_clocks(state)
		elseif key == " " or key == "Space" then
			if state.scrub_offset_mins ~= 0 then
				Elsewhen.on_action(state, "reset_scrub", nil)
			else
				Elsewhen.on_action(state, "toggle_globe", nil)
			end
		elseif key == "a" then
			if state.globe_mode then
				Elsewhen.on_action(state, "open_jump_search", nil)
			else
				Elsewhen.on_action(state, "open_add_search", nil)
			end
		elseif key == "w" then
			Elsewhen.on_action(state, "open_here_picker", nil)
		elseif key == "p" then
			Elsewhen.on_action(state, "edit_people", state.focused_index)
		elseif key == "Delete" or key == "Backspace" then
			remove_city_at(state, state.focused_index)
		elseif (key == "t" or key == "T") and alt then
			Elsewhen.on_action(state, "toggle_offset_mode", nil)
		elseif key == "Alt+T" or key == "Alt+t" then
			Elsewhen.on_action(state, "toggle_offset_mode", nil)
		elseif key == "t" then
			Elsewhen.on_action(state, "toggle_hour24", nil)
		elseif key == "r" then
			Elsewhen.on_action(state, "refresh", nil)
		end
	end
end

function Elsewhen.on_event(state: ElsewhenState, topic: string, _payload: any)
	if topic == "elsewhen.tick" then
		fetch_batch_weather(state, false)
		recompute_clocks(state)
	elseif topic == "elsewhen.scrub_snapback" then
		state.scrub_timer_id = nil
		state.scrub_drag_start_offset = nil
		state.scrub_offset_mins = 0
		recompute_clocks(state)
	end
end

function Elsewhen.on_ipc(state: ElsewhenState, action: string, args: { any }): any
	if action == "open" or action == "show" then
		state.panel_open = true
		pcall(shell.ui.open_panel, "omarchy.elsewhen")
		recompute_clocks(state)
		return { ok = true, open = true }
	elseif action == "close" or action == "hide" then
		state.panel_open = false
		pcall(shell.ui.close_panel, "omarchy.elsewhen")
		return { ok = true, open = false }
	elseif action == "toggle" then
		state.panel_open = not state.panel_open
		pcall(shell.ui.toggle_panel, "omarchy.elsewhen")
		if state.panel_open then
			recompute_clocks(state)
		end
		return { ok = true, open = state.panel_open }
	elseif action == "refresh" then
		Elsewhen.on_action(state, "refresh", nil)
		return "ok"
	elseif action == "globe" then
		if not state.globe_enabled then
			return "disabled"
		end
		Elsewhen.on_action(state, "toggle_globe", nil)
		return if state.globe_mode then "globe" else "list"
	elseif action == "times" then
		recompute_clocks(state)
		local out: { { [string]: any } } = {}
		for _, r in ipairs(state.computed_rows) do
			table.insert(out, {
				name = r.name,
				zone = r.zone,
				time = r.time_text,
				meridiem = r.meridiem,
				offset = r.offset_text,
				phase = r.phase,
				day_delta = r.day_delta,
				temp = r.temp_text,
				greeting = r.greeting_text,
			})
		end
		return out
	elseif action == "add" then
		local zone = if type(args[1]) == "string" then args[1] else ""
		local label = if type(args[2]) == "string" then args[2] else nil
		add_city_entry(state, zone, label, nil, nil, nil)
		return serialize_cities(state.cities)
	elseif action == "remove" then
		local target = if type(args[1]) == "string" then string.lower(greetings.trim(args[1])) else ""
		for i, c in ipairs(state.cities) do
			if string.lower(c.zone) == target or string.lower(c.name) == target then
				remove_city_at(state, i)
				break
			end
		end
		return serialize_cities(state.cities)
	elseif action == "who" then
		local city = if type(args[1]) == "string" then string.lower(greetings.trim(args[1])) else ""
		local people_raw = if type(args[2]) == "string" then args[2] else ""
		for _, c in ipairs(state.cities) do
			if string.lower(c.name) == city then
				c.people = parse_people_string(people_raw)
				persist_cities(state)
				fetch_github_avatars(state)
				recompute_clocks(state)
				return c.people
			end
		end
		return "no city named " .. tostring(args[1] or "")
	elseif action == "here" then
		local city = if type(args[1]) == "string" then args[1] else ""
		local zone_opt = if type(args[2]) == "string" then args[2] else nil
		set_here(state, city, zone_opt, nil, nil)
		return state.home_city
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function Elsewhen.on_config_changed(state: ElsewhenState, new_config: any)
	if type(new_config) ~= "table" then
		return
	end
	if type(new_config.hour24) == "boolean" then
		state.hour24 = new_config.hour24
	end
	if new_config.offsetMode == "utc" or new_config.offsetMode == "home" then
		state.offset_mode = new_config.offsetMode
	end
	if new_config.units == "C" or new_config.units == "F" then
		state.units = new_config.units
	end
	if type(new_config.globeEnabled) == "boolean" then
		state.globe_enabled = new_config.globeEnabled
		if not state.globe_enabled then
			state.globe_mode = false
			clear_globe_drag(state)
		end
	end
	if type(new_config.smoothMotion) == "boolean" then
		state.smooth_motion = new_config.smoothMotion
	end
	if type(new_config.cities) == "table" then
		state.cities = clean_cities(new_config.cities)
		state.reorder_drag_start_index = nil
		state.reorder_drag_current_index = nil
		fetch_github_avatars(state)
	end
	recompute_clocks(state)
end

function Elsewhen.destroy(state: ElsewhenState)
	if state.clock_timer_id then
		pcall(shell.timer.cancel, state.clock_timer_id)
	end
	if state.scrub_timer_id then
		pcall(shell.timer.cancel, state.scrub_timer_id)
	end
end

return Elsewhen
