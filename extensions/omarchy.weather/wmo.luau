--!strict
-- WMO & wttr.in weather code mappings, unit helpers, and lightweight pure-Luau JSON/URL utilities.

local M = {}

export type WeatherVisual = {
	icon: string,
	condition: string,
}

local WMO_TABLE: { [number]: { day: string, night: string, condition: string } } = {
	[0] = { day = "\u{e30d}", night = "\u{e32b}", condition = "Clear sky" },
	[1] = { day = "\u{e302}", night = "\u{e32e}", condition = "Mainly clear" },
	[2] = { day = "\u{e302}", night = "\u{e32e}", condition = "Partly cloudy" },
	[3] = { day = "\u{e33d}", night = "\u{e33d}", condition = "Overcast" },
	[45] = { day = "\u{e313}", night = "\u{e346}", condition = "Fog" },
	[48] = { day = "\u{e313}", night = "\u{e346}", condition = "Depositing rime fog" },
	[51] = { day = "\u{e318}", night = "\u{e318}", condition = "Light drizzle" },
	[53] = { day = "\u{e318}", night = "\u{e318}", condition = "Moderate drizzle" },
	[55] = { day = "\u{e318}", night = "\u{e318}", condition = "Dense drizzle" },
	[56] = { day = "\u{e3ad}", night = "\u{e3ad}", condition = "Light freezing drizzle" },
	[57] = { day = "\u{e3ad}", night = "\u{e3ad}", condition = "Dense freezing drizzle" },
	[61] = { day = "\u{e318}", night = "\u{e318}", condition = "Slight rain" },
	[63] = { day = "\u{e318}", night = "\u{e318}", condition = "Moderate rain" },
	[65] = { day = "\u{e318}", night = "\u{e318}", condition = "Heavy rain" },
	[66] = { day = "\u{e3ad}", night = "\u{e3ad}", condition = "Light freezing rain" },
	[67] = { day = "\u{e3ad}", night = "\u{e3ad}", condition = "Heavy freezing rain" },
	[71] = { day = "\u{e31a}", night = "\u{e31a}", condition = "Slight snow" },
	[73] = { day = "\u{e31a}", night = "\u{e31a}", condition = "Moderate snow" },
	[75] = { day = "\u{e31a}", night = "\u{e31a}", condition = "Heavy snow" },
	[77] = { day = "\u{e31a}", night = "\u{e31a}", condition = "Snow grains" },
	[80] = { day = "\u{e318}", night = "\u{e318}", condition = "Slight rain showers" },
	[81] = { day = "\u{e318}", night = "\u{e318}", condition = "Moderate rain showers" },
	[82] = { day = "\u{e318}", night = "\u{e318}", condition = "Violent rain showers" },
	[85] = { day = "\u{e31a}", night = "\u{e31a}", condition = "Slight snow showers" },
	[86] = { day = "\u{e31a}", night = "\u{e31a}", condition = "Heavy snow showers" },
	[95] = { day = "\u{e31d}", night = "\u{e31d}", condition = "Thunderstorm" },
	[96] = { day = "\u{e31d}", night = "\u{e31d}", condition = "Thunderstorm with slight hail" },
	[99] = { day = "\u{e31d}", night = "\u{e31d}", condition = "Thunderstorm with heavy hail" },
}

-- Maps an Open-Meteo WMO weather code and day/night flag to a Nerd Font glyph + condition string.
function M.from_wmo(code: number?, is_night: boolean?): WeatherVisual
	local night = is_night == true
	local c = if type(code) == "number" then math.floor(code) else -1
	local entry = WMO_TABLE[c]
	if entry then
		return {
			icon = if night then entry.night else entry.day,
			condition = entry.condition,
		}
	end
	return {
		icon = "\u{e33d}",
		condition = "Cloudy",
	}
end

-- Maps a wttr.in WWO weather code and day/night flag to a Nerd Font glyph + condition string.
function M.from_wttr(code: number?, is_night: boolean?, desc_override: string?): WeatherVisual
	local night = is_night == true
	local c = if type(code) == "number" then math.floor(code) else 119
	local icon = "\u{e33d}"
	local condition = "Cloudy"

	if c == 113 then
		icon = if night then "\u{e32b}" else "\u{e30d}"
		condition = if night then "Clear" else "Sunny"
	elseif c == 116 then
		icon = if night then "\u{e32e}" else "\u{e302}"
		condition = "Partly cloudy"
	elseif c == 119 or c == 122 then
		icon = "\u{e33d}"
		condition = if c == 122 then "Overcast" else "Cloudy"
	elseif c == 143 or c == 248 or c == 260 then
		icon = if night then "\u{e346}" else "\u{e313}"
		condition = "Fog"
	elseif c == 176 or c == 263 or c == 353 then
		icon = if night then "\u{e333}" else "\u{e308}"
		condition = "Patchy rain"
	elseif c == 179 or c == 227 or c == 230 or c == 323 or c == 326 or c == 368 then
		icon = if night then "\u{e327}" else "\u{e30a}"
		condition = "Patchy snow"
	elseif
		c == 182
		or c == 185
		or c == 281
		or c == 284
		or c == 311
		or c == 314
		or c == 317
		or c == 320
		or c == 350
		or c == 362
		or c == 365
		or c == 374
		or c == 377
	then
		icon = "\u{e3ad}"
		condition = "Sleet"
	elseif c == 200 or c == 386 or c == 389 or c == 392 or c == 395 then
		icon = "\u{e31d}"
		condition = "Thunderstorm"
	elseif
		c == 266
		or c == 293
		or c == 296
		or c == 299
		or c == 302
		or c == 305
		or c == 308
		or c == 356
		or c == 359
	then
		icon = "\u{e318}"
		condition = "Rain"
	elseif c == 329 or c == 332 or c == 335 or c == 338 or c == 371 then
		icon = "\u{e31a}"
		condition = "Snow"
	end

	if type(desc_override) == "string" and #desc_override > 0 then
		condition = desc_override
	end

	return {
		icon = icon,
		condition = condition,
	}
end

function M.round(value: number): number
	local rounded = if value >= 0 then math.floor(value + 0.5) else math.ceil(value - 0.5)
	if rounded == 0 then
		return 0
	end
	return rounded
end

function M.celsius_to_fahrenheit(c: number): number
	return (c * 9 / 5) + 32
end

function M.kmph_to_mph(kmph: number): number
	return kmph * 0.621371
end

function M.trim(s: string?): string
	if type(s) ~= "string" then
		return ""
	end
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

function M.country_code(value: any): string
	if type(value) ~= "string" then
		return ""
	end
	local code = string.upper(M.trim(value))
	if string.match(code, "^[A-Z][A-Z]$") then
		return code
	end
	return ""
end

local IMPERIAL_COUNTRIES: { [string]: boolean } = {
	us = true,
	usa = true,
	["united states"] = true,
	["united states of america"] = true,
	lr = true,
	liberia = true,
	mm = true,
	myanmar = true,
	burma = true,
}

function M.should_use_imperial(unit_setting: string?, country: string?): boolean
	local u = string.lower(M.trim(unit_setting))
	if u == "imperial" then
		return true
	elseif u == "metric" then
		return false
	end
	if type(country) == "string" and #country > 0 then
		local normalized = string.lower(string.gsub(M.trim(country), "[._%-]+", " "))
		return IMPERIAL_COUNTRIES[normalized] == true
	end
	return false
end

local WEEKDAYS = { "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday" }

-- Computes day-of-week name from an ISO date string "YYYY-MM-DD" using Sakamoto's algorithm.
function M.day_name(iso_date: string): string
	local y_s, m_s, d_s = string.match(iso_date, "^(%d%d%d%d)%-(%d%d)%-(%d%d)")
	if not y_s or not m_s or not d_s then
		return iso_date
	end
	local y = tonumber(y_s) or 2026
	local m = tonumber(m_s) or 1
	local d = tonumber(d_s) or 1
	local t = { 0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4 }
	if m < 3 then
		y -= 1
	end
	local w = (y + math.floor(y / 4) - math.floor(y / 100) + math.floor(y / 400) + t[m] + d) % 7
	return WEEKDAYS[w + 1] or iso_date
end

function M.today_iso(): string
	local now = os.date("!*t") :: any
	if type(now) == "table" and now.year and now.month and now.day then
		return string.format("%04d-%02d-%02d", now.year, now.month, now.day)
	end
	return "1970-01-01"
end

function M.url_encode(str: string): string
	local encoded = string.gsub(str, "([^%w%-_%.~])", function(ch: string): string
		return string.format("%%%02X", string.byte(ch))
	end)
	return encoded
end

--------------------------------------------------------------------------------
-- Fast Pure-Luau JSON Decoder
--------------------------------------------------------------------------------

local function skip_ws(src: string, pos: number): number
	local _, next_pos = string.find(src, "^[ \t\r\n]*", pos)
	return if next_pos then next_pos + 1 else pos
end

local parse_value: (src: string, pos: number) -> (any, number)

local function parse_string(src: string, pos: number): (string, number)
	local i = pos + 1 -- skip opening quote
	local len = #src
	local chunks: { string } = {}
	local start = i

	while i <= len do
		local b = string.byte(src, i)
		if b == 34 then -- '"'
			if #chunks == 0 then
				return string.sub(src, start, i - 1), i + 1
			end
			if i > start then
				table.insert(chunks, string.sub(src, start, i - 1))
			end
			return table.concat(chunks), i + 1
		elseif b == 92 then -- '\'
			if i > start then
				table.insert(chunks, string.sub(src, start, i - 1))
			end
			local esc = string.byte(src, i + 1)
			if esc == 34 then
				table.insert(chunks, '"')
				i += 2
			elseif esc == 92 then
				table.insert(chunks, "\\")
				i += 2
			elseif esc == 47 then
				table.insert(chunks, "/")
				i += 2
			elseif esc == 98 then
				table.insert(chunks, "\b")
				i += 2
			elseif esc == 102 then
				table.insert(chunks, "\f")
				i += 2
			elseif esc == 110 then
				table.insert(chunks, "\n")
				i += 2
			elseif esc == 114 then
				table.insert(chunks, "\r")
				i += 2
			elseif esc == 116 then
				table.insert(chunks, "\t")
				i += 2
			elseif esc == 117 then
				local hex = string.sub(src, i + 2, i + 5)
				if #hex ~= 4 or not string.match(hex, "^%x%x%x%x$") then
					error("invalid JSON unicode escape at position " .. tostring(i))
				end
				local cp = tonumber(hex, 16) :: number
				if cp >= 0xD800 and cp <= 0xDBFF then
					local next_bs = string.byte(src, i + 6)
					local next_u = string.byte(src, i + 7)
					local low_hex = string.sub(src, i + 8, i + 11)
					if next_bs == 92 and next_u == 117 and #low_hex == 4 and string.match(low_hex, "^%x%x%x%x$") then
						local low = tonumber(low_hex, 16) :: number
						if low >= 0xDC00 and low <= 0xDFFF then
							local scalar = 0x10000 + (cp - 0xD800) * 0x400 + (low - 0xDC00)
							table.insert(chunks, utf8.char(scalar))
							i += 12
						else
							table.insert(chunks, "\u{FFFD}")
							i += 6
						end
					else
						table.insert(chunks, "\u{FFFD}")
						i += 6
					end
				elseif cp >= 0xDC00 and cp <= 0xDFFF then
					table.insert(chunks, "\u{FFFD}")
					i += 6
				else
					table.insert(chunks, utf8.char(cp))
					i += 6
				end
			elseif esc == nil then
				error("unterminated JSON escape")
			else
				i += 2
			end
			start = i
		else
			i += 1
		end
	end
	error("unterminated JSON string")
end

local function parse_number(src: string, pos: number): (number, number)
	local s, e = string.find(src, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", pos)
	if not s or not e then
		error("invalid JSON number at position " .. tostring(pos))
	end
	local num = tonumber(string.sub(src, s, e))
	if not num then
		error("malformed JSON number at position " .. tostring(pos))
	end
	return num, e + 1
end

local function parse_array(src: string, pos: number): ({ any }, number)
	local arr: { any } = {}
	local i = skip_ws(src, pos + 1)
	if string.byte(src, i) == 93 then -- ']'
		return arr, i + 1
	end
	local idx = 1
	while true do
		local val, next_i = parse_value(src, i)
		arr[idx] = val
		idx += 1
		i = skip_ws(src, next_i)
		local b = string.byte(src, i)
		if b == 93 then -- ']'
			return arr, i + 1
		elseif b == 44 then -- ','
			i = skip_ws(src, i + 1)
		else
			error("expected ',' or ']' in JSON array at position " .. tostring(i))
		end
	end
end

local function parse_object(src: string, pos: number): ({ [string]: any }, number)
	local obj: { [string]: any } = {}
	local i = skip_ws(src, pos + 1)
	if string.byte(src, i) == 125 then -- '}'
		return obj, i + 1
	end
	while true do
		if string.byte(src, i) ~= 34 then
			error("expected string key in JSON object at position " .. tostring(i))
		end
		local key, after_key = parse_string(src, i)
		i = skip_ws(src, after_key)
		if string.byte(src, i) ~= 58 then -- ':'
			error("expected ':' in JSON object at position " .. tostring(i))
		end
		i = skip_ws(src, i + 1)
		local val, next_i = parse_value(src, i)
		obj[key] = val
		i = skip_ws(src, next_i)
		local b = string.byte(src, i)
		if b == 125 then -- '}'
			return obj, i + 1
		elseif b == 44 then -- ','
			i = skip_ws(src, i + 1)
		else
			error("expected ',' or '}' in JSON object at position " .. tostring(i))
		end
	end
end

parse_value = function(src: string, pos: number): (any, number)
	local i = skip_ws(src, pos)
	local b = string.byte(src, i)
	if not b then
		error("unexpected end of JSON")
	end
	if b == 123 then -- '{'
		return parse_object(src, i)
	elseif b == 91 then -- '['
		return parse_array(src, i)
	elseif b == 34 then -- '"'
		return parse_string(src, i)
	elseif b == 116 and string.sub(src, i, i + 3) == "true" then
		return true, i + 4
	elseif b == 102 and string.sub(src, i, i + 4) == "false" then
		return false, i + 5
	elseif b == 110 and string.sub(src, i, i + 3) == "null" then
		return nil, i + 4
	else
		return parse_number(src, i)
	end
end

function M.parse_json(raw: string?): any
	if type(raw) ~= "string" or #raw == 0 then
		return nil
	end
	local ok, val = pcall(function()
		local parsed, _ = parse_value(raw, 1)
		return parsed
	end)
	if ok then
		return val
	end
	return nil
end

return M
