--!strict
-- Localized time-of-day greetings per IANA timezone + fast pure-Luau JSON & URL utilities.

local M = {}

export type GreetingBand = {
	from: number,
	text: string,
	roman: string,
}

export type GreetingLanguage = {
	name: string,
	bands: { GreetingBand },
}

export type GreetingResult = {
	text: string,
	roman: string,
	language: string,
	key: string,
}

local LANGUAGES: { [string]: GreetingLanguage } = {
	en = {
		name = "English",
		bands = {
			{ from = 0, text = "Good night", roman = "" },
			{ from = 5, text = "Good morning", roman = "" },
			{ from = 12, text = "Good afternoon", roman = "" },
			{ from = 18, text = "Good evening", roman = "" },
		},
	},
	enAU = {
		name = "Australian English",
		bands = {
			{ from = 0, text = "Night", roman = "" },
			{ from = 5, text = "Morning", roman = "" },
			{ from = 12, text = "G'day", roman = "" },
			{ from = 18, text = "Evening", roman = "" },
		},
	},
	pt = {
		name = "Portuguese",
		bands = {
			{ from = 0, text = "Boa noite", roman = "" },
			{ from = 6, text = "Bom dia", roman = "" },
			{ from = 12, text = "Boa tarde", roman = "" },
			{ from = 20, text = "Boa noite", roman = "" },
		},
	},
	es = {
		name = "Spanish",
		bands = {
			{ from = 0, text = "Buenas noches", roman = "" },
			{ from = 6, text = "Buenos días", roman = "" },
			{ from = 12, text = "Buenas tardes", roman = "" },
			{ from = 19, text = "Buenas noches", roman = "" },
		},
	},
	fr = {
		name = "French",
		bands = {
			{ from = 0, text = "Bonne nuit", roman = "" },
			{ from = 6, text = "Bonjour", roman = "" },
			{ from = 18, text = "Bonsoir", roman = "" },
			{ from = 22, text = "Bonne nuit", roman = "" },
		},
	},
	de = {
		name = "German",
		bands = {
			{ from = 0, text = "Gute Nacht", roman = "" },
			{ from = 5, text = "Guten Morgen", roman = "" },
			{ from = 11, text = "Guten Tag", roman = "" },
			{ from = 18, text = "Guten Abend", roman = "" },
			{ from = 22, text = "Gute Nacht", roman = "" },
		},
	},
	deCH = {
		name = "Swiss German",
		bands = {
			{ from = 0, text = "Gute Nacht", roman = "" },
			{ from = 5, text = "Guete Morge", roman = "" },
			{ from = 11, text = "Grüezi", roman = "" },
			{ from = 18, text = "Guete Abig", roman = "" },
			{ from = 22, text = "Gute Nacht", roman = "" },
		},
	},
	it = {
		name = "Italian",
		bands = {
			{ from = 0, text = "Buonanotte", roman = "" },
			{ from = 5, text = "Buongiorno", roman = "" },
			{ from = 14, text = "Buon pomeriggio", roman = "" },
			{ from = 18, text = "Buonasera", roman = "" },
			{ from = 23, text = "Buonanotte", roman = "" },
		},
	},
	nl = {
		name = "Dutch",
		bands = {
			{ from = 0, text = "Goedenacht", roman = "" },
			{ from = 6, text = "Goedemorgen", roman = "" },
			{ from = 12, text = "Goedemiddag", roman = "" },
			{ from = 18, text = "Goedenavond", roman = "" },
		},
	},
	da = {
		name = "Danish",
		bands = {
			{ from = 0, text = "Godnat", roman = "" },
			{ from = 5, text = "Godmorgen", roman = "" },
			{ from = 10, text = "Goddag", roman = "" },
			{ from = 18, text = "Godaften", roman = "" },
		},
	},
	sv = {
		name = "Swedish",
		bands = {
			{ from = 0, text = "God natt", roman = "" },
			{ from = 5, text = "God morgon", roman = "" },
			{ from = 10, text = "God dag", roman = "" },
			{ from = 18, text = "God kväll", roman = "" },
		},
	},
	no = {
		name = "Norwegian",
		bands = {
			{ from = 0, text = "God natt", roman = "" },
			{ from = 5, text = "God morgen", roman = "" },
			{ from = 10, text = "God dag", roman = "" },
			{ from = 18, text = "God kveld", roman = "" },
		},
	},
	fi = {
		name = "Finnish",
		bands = {
			{ from = 0, text = "Hyvää yötä", roman = "" },
			{ from = 5, text = "Huomenta", roman = "" },
			{ from = 11, text = "Päivää", roman = "" },
			{ from = 18, text = "Iltaa", roman = "" },
			{ from = 23, text = "Hyvää yötä", roman = "" },
		},
	},
	pl = {
		name = "Polish",
		bands = {
			{ from = 0, text = "Dobranoc", roman = "" },
			{ from = 5, text = "Dzień dobry", roman = "" },
			{ from = 18, text = "Dobry wieczór", roman = "" },
			{ from = 22, text = "Dobranoc", roman = "" },
		},
	},
	cs = {
		name = "Czech",
		bands = {
			{ from = 0, text = "Dobrou noc", roman = "" },
			{ from = 5, text = "Dobré ráno", roman = "" },
			{ from = 10, text = "Dobrý den", roman = "" },
			{ from = 18, text = "Dobrý večer", roman = "" },
		},
	},
	tr = {
		name = "Turkish",
		bands = {
			{ from = 0, text = "İyi geceler", roman = "" },
			{ from = 5, text = "Günaydın", roman = "" },
			{ from = 12, text = "İyi günler", roman = "" },
			{ from = 18, text = "İyi akşamlar", roman = "" },
			{ from = 22, text = "İyi geceler", roman = "" },
		},
	},
	el = {
		name = "Greek",
		bands = {
			{ from = 0, text = "Καληνύχτα", roman = "Kalinychta" },
			{ from = 5, text = "Καλημέρα", roman = "Kalimera" },
			{ from = 12, text = "Καλό απόγευμα", roman = "Kalo apogevma" },
			{ from = 18, text = "Καλησπέρα", roman = "Kalispera" },
		},
	},
	ru = {
		name = "Russian",
		bands = {
			{ from = 0, text = "Доброй ночи", roman = "Dobroy nochi" },
			{ from = 5, text = "Доброе утро", roman = "Dobroye utro" },
			{ from = 12, text = "Добрый день", roman = "Dobryy den" },
			{ from = 18, text = "Добрый вечер", roman = "Dobryy vecher" },
		},
	},
	uk = {
		name = "Ukrainian",
		bands = {
			{ from = 0, text = "На добраніч", roman = "Na dobranich" },
			{ from = 5, text = "Доброго ранку", roman = "Dobroho ranku" },
			{ from = 12, text = "Добрий день", roman = "Dobryy den" },
			{ from = 18, text = "Добрий вечір", roman = "Dobryy vechir" },
		},
	},
	ar = {
		name = "Arabic",
		bands = {
			{ from = 0, text = "تصبح على خير", roman = "Tisbah ala khair" },
			{ from = 5, text = "صباح الخير", roman = "Sabah al-khair" },
			{ from = 12, text = "مساء الخير", roman = "Masa al-khair" },
			{ from = 22, text = "تصبح على خير", roman = "Tisbah ala khair" },
		},
	},
	he = {
		name = "Hebrew",
		bands = {
			{ from = 0, text = "לילה טוב", roman = "Laila tov" },
			{ from = 5, text = "בוקר טוב", roman = "Boker tov" },
			{ from = 12, text = "צהריים טובים", roman = "Tzohorayim tovim" },
			{ from = 18, text = "ערב טוב", roman = "Erev tov" },
		},
	},
	hi = {
		name = "Hindi",
		bands = {
			{ from = 0, text = "शुभ रात्रि", roman = "Shubh ratri" },
			{ from = 5, text = "सुप्रभात", roman = "Suprabhat" },
			{ from = 12, text = "नमस्ते", roman = "Namaste" },
			{ from = 18, text = "शुभ संध्या", roman = "Shubh sandhya" },
		},
	},
	ja = {
		name = "Japanese",
		bands = {
			{ from = 0, text = "おやすみなさい", roman = "Oyasuminasai" },
			{ from = 5, text = "おはようございます", roman = "Ohayou gozaimasu" },
			{ from = 11, text = "こんにちは", roman = "Konnichiwa" },
			{ from = 18, text = "こんばんは", roman = "Konbanwa" },
			{ from = 23, text = "おやすみなさい", roman = "Oyasuminasai" },
		},
	},
	ko = {
		name = "Korean",
		bands = {
			{ from = 0, text = "안녕히 주무세요", roman = "Annyeonghi jumuseyo" },
			{ from = 5, text = "좋은 아침이에요", roman = "Joeun achimieyo" },
			{ from = 12, text = "안녕하세요", roman = "Annyeonghaseyo" },
			{ from = 18, text = "좋은 저녁이에요", roman = "Joeun jeonyeogieyo" },
		},
	},
	zh = {
		name = "Chinese",
		bands = {
			{ from = 0, text = "晚安", roman = "Wan'an" },
			{ from = 5, text = "早上好", roman = "Zaoshang hao" },
			{ from = 12, text = "下午好", roman = "Xiawu hao" },
			{ from = 18, text = "晚上好", roman = "Wanshang hao" },
			{ from = 22, text = "晚安", roman = "Wan'an" },
		},
	},
	th = {
		name = "Thai",
		bands = {
			{ from = 0, text = "ราตรีสวัสดิ์", roman = "Ratri sawat" },
			{ from = 5, text = "สวัสดีตอนเช้า", roman = "Sawatdi ton chao" },
			{ from = 12, text = "สวัสดีตอนบ่าย", roman = "Sawatdi ton bai" },
			{ from = 18, text = "สวัสดีตอนเย็น", roman = "Sawatdi ton yen" },
		},
	},
	id = {
		name = "Indonesian",
		bands = {
			{ from = 0, text = "Selamat malam", roman = "" },
			{ from = 5, text = "Selamat pagi", roman = "" },
			{ from = 11, text = "Selamat siang", roman = "" },
			{ from = 15, text = "Selamat sore", roman = "" },
			{ from = 19, text = "Selamat malam", roman = "" },
		},
	},
	vi = {
		name = "Vietnamese",
		bands = {
			{ from = 0, text = "Chúc ngủ ngon", roman = "" },
			{ from = 5, text = "Chào buổi sáng", roman = "" },
			{ from = 12, text = "Chào buổi chiều", roman = "" },
			{ from = 18, text = "Chào buổi tối", roman = "" },
		},
	},
}

local ZONE_LANGUAGE: { [string]: string } = {
	["America/Sao_Paulo"] = "pt",
	["America/Fortaleza"] = "pt",
	["America/Recife"] = "pt",
	["America/Bahia"] = "pt",
	["America/Manaus"] = "pt",
	["Europe/Lisbon"] = "pt",
	["America/Mexico_City"] = "es",
	["America/Bogota"] = "es",
	["America/Lima"] = "es",
	["America/Santiago"] = "es",
	["America/Argentina/Buenos_Aires"] = "es",
	["America/Caracas"] = "es",
	["Europe/Madrid"] = "es",
	["Europe/Paris"] = "fr",
	["Europe/Brussels"] = "fr",
	["America/Montreal"] = "fr",
	["Europe/Berlin"] = "de",
	["Europe/Vienna"] = "de",
	["Europe/Zurich"] = "deCH",
	["Europe/Rome"] = "it",
	["Europe/Amsterdam"] = "nl",
	["Europe/Copenhagen"] = "da",
	["Europe/Stockholm"] = "sv",
	["Europe/Oslo"] = "no",
	["Europe/Helsinki"] = "fi",
	["Europe/Warsaw"] = "pl",
	["Europe/Prague"] = "cs",
	["Europe/Istanbul"] = "tr",
	["Europe/Athens"] = "el",
	["Europe/Moscow"] = "ru",
	["Europe/Kyiv"] = "uk",
	["Asia/Dubai"] = "ar",
	["Asia/Riyadh"] = "ar",
	["Africa/Cairo"] = "ar",
	["Asia/Qatar"] = "ar",
	["Asia/Kuwait"] = "ar",
	["Asia/Jerusalem"] = "he",
	["Asia/Kolkata"] = "hi",
	["Asia/Tokyo"] = "ja",
	["Asia/Seoul"] = "ko",
	["Asia/Shanghai"] = "zh",
	["Asia/Hong_Kong"] = "zh",
	["Asia/Taipei"] = "zh",
	["Asia/Bangkok"] = "th",
	["Asia/Jakarta"] = "id",
	["Asia/Ho_Chi_Minh"] = "vi",
	["Australia/Sydney"] = "enAU",
	["Australia/Melbourne"] = "enAU",
	["Australia/Brisbane"] = "enAU",
	["Australia/Perth"] = "enAU",
	["Australia/Adelaide"] = "enAU",
	["Australia/Darwin"] = "enAU",
}

function M.language_for(zone_id: string?): string
	if type(zone_id) ~= "string" then
		return "en"
	end
	local direct = ZONE_LANGUAGE[zone_id]
	if direct and LANGUAGES[direct] then
		return direct
	end
	return "en"
end

function M.greeting(zone_id: string?, local_hour: number): GreetingResult
	local key = M.language_for(zone_id)
	local lang = LANGUAGES[key] or LANGUAGES.en
	local h = math.clamp(math.floor(local_hour), 0, 23)
	local chosen = lang.bands[1]
	for i = 2, #lang.bands do
		if lang.bands[i].from > h then
			break
		end
		chosen = lang.bands[i]
	end
	return {
		text = chosen.text,
		roman = chosen.roman,
		language = lang.name,
		key = key,
	}
end

-- Returns the greeting text displayed on a city card, morphing to romanization/English on hover.
function M.display_greeting(zone_id: string?, local_hour: number, hovered: boolean): string
	local g = M.greeting(zone_id, local_hour)
	if not hovered then
		return g.text
	end
	if #g.roman > 0 then
		return g.roman
	end
	if g.key ~= "en" then
		local en = M.greeting("UTC", local_hour)
		return en.text .. " · " .. g.language
	end
	return g.text
end

function M.trim(s: string?): string
	if type(s) ~= "string" then
		return ""
	end
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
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
	local i = pos + 1
	local len = #src
	local chunks: { string } = {}
	local start = i
	while i <= len do
		local b = string.byte(src, i)
		if b == 34 then
			if #chunks == 0 then
				return string.sub(src, start, i - 1), i + 1
			end
			if i > start then
				table.insert(chunks, string.sub(src, start, i - 1))
			end
			return table.concat(chunks), i + 1
		elseif b == 92 then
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
					error("invalid JSON unicode escape")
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
		error("invalid JSON number")
	end
	local num = tonumber(string.sub(src, s, e))
	if not num then
		error("malformed JSON number")
	end
	return num, e + 1
end

local function parse_array(src: string, pos: number): ({ any }, number)
	local arr: { any } = {}
	local i = skip_ws(src, pos + 1)
	if string.byte(src, i) == 93 then
		return arr, i + 1
	end
	local idx = 1
	while true do
		local val, next_i = parse_value(src, i)
		arr[idx] = val
		idx += 1
		i = skip_ws(src, next_i)
		local b = string.byte(src, i)
		if b == 93 then
			return arr, i + 1
		elseif b == 44 then
			i = skip_ws(src, i + 1)
		else
			error("expected ',' or ']' in JSON array")
		end
	end
end

local function parse_object(src: string, pos: number): ({ [string]: any }, number)
	local obj: { [string]: any } = {}
	local i = skip_ws(src, pos + 1)
	if string.byte(src, i) == 125 then
		return obj, i + 1
	end
	while true do
		if string.byte(src, i) ~= 34 then
			error("expected string key in JSON object")
		end
		local key, after_key = parse_string(src, i)
		i = skip_ws(src, after_key)
		if string.byte(src, i) ~= 58 then
			error("expected ':' in JSON object")
		end
		i = skip_ws(src, i + 1)
		local val, next_i = parse_value(src, i)
		obj[key] = val
		i = skip_ws(src, next_i)
		local b = string.byte(src, i)
		if b == 125 then
			return obj, i + 1
		elseif b == 44 then
			i = skip_ws(src, i + 1)
		else
			error("expected ',' or '}' in JSON object")
		end
	end
end

parse_value = function(src: string, pos: number): (any, number)
	local i = skip_ws(src, pos)
	local b = string.byte(src, i)
	if not b then
		error("unexpected end of JSON")
	end
	if b == 123 then
		return parse_object(src, i)
	elseif b == 91 then
		return parse_array(src, i)
	elseif b == 34 then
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
