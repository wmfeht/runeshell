--!strict
-- Strict RFC 8259 JSON decoder and encoder for runeshell.agents.
-- Safely returns nil on malformed/truncated input so partial or corrupt state
-- files never crash the extension.

local Json = {}

local UTF8_REPLACEMENT = "\xEF\xBF\xBD"

local function encode_utf8(codepoint: number): string
	if codepoint < 0 or codepoint > 0x10FFFF or (codepoint >= 0xD800 and codepoint <= 0xDFFF) then
		return UTF8_REPLACEMENT
	elseif codepoint < 0x80 then
		return string.char(codepoint)
	elseif codepoint < 0x800 then
		return string.char(
			0xC0 + math.floor(codepoint / 0x40),
			0x80 + (codepoint % 0x40)
		)
	elseif codepoint < 0x10000 then
		return string.char(
			0xE0 + math.floor(codepoint / 0x1000),
			0x80 + (math.floor(codepoint / 0x40) % 0x40),
			0x80 + (codepoint % 0x40)
		)
	else
		return string.char(
			0xF0 + math.floor(codepoint / 0x40000),
			0x80 + (math.floor(codepoint / 0x1000) % 0x40),
			0x80 + (math.floor(codepoint / 0x40) % 0x40),
			0x80 + (codepoint % 0x40)
		)
	end
end

function Json.decode(src: string): any
	if type(src) ~= "string" then
		return nil
	end
	local len = #src
	if len == 0 then
		return nil
	end
	local pos = 1

	local function skip_ws()
		while pos <= len do
			local b = string.byte(src, pos)
			if b == 32 or b == 9 or b == 10 or b == 13 then
				pos += 1
			else
				break
			end
		end
	end

	local parse_value: () -> any

	local function parse_string(): string
		if string.sub(src, pos, pos) ~= '"' then
			error("expected string quote")
		end
		pos += 1
		local out: { string } = {}
		while pos <= len do
			local ch = string.sub(src, pos, pos)
			if ch == '"' then
				pos += 1
				return table.concat(out)
			elseif ch == "\\" then
				pos += 1
				if pos > len then
					error("unterminated escape")
				end
				local esc = string.sub(src, pos, pos)
				if esc == '"' or esc == "\\" or esc == "/" then
					table.insert(out, esc)
					pos += 1
				elseif esc == "b" then
					table.insert(out, "\b")
					pos += 1
				elseif esc == "f" then
					table.insert(out, "\f")
					pos += 1
				elseif esc == "n" then
					table.insert(out, "\n")
					pos += 1
				elseif esc == "r" then
					table.insert(out, "\r")
					pos += 1
				elseif esc == "t" then
					table.insert(out, "\t")
					pos += 1
				elseif esc == "u" then
					local hex = string.sub(src, pos + 1, pos + 4)
					local cp = tonumber(hex, 16)
					if not cp or #hex ~= 4 then
						error("invalid unicode escape")
					end
					pos += 5
					-- Handle UTF-16 surrogate pairs
					if cp >= 0xD800 and cp <= 0xDBFF and string.sub(src, pos, pos + 1) == "\\u" then
						local lo_hex = string.sub(src, pos + 2, pos + 5)
						local lo = tonumber(lo_hex, 16)
						if lo and #lo_hex == 4 and lo >= 0xDC00 and lo <= 0xDFFF then
							cp = 0x10000 + ((cp - 0xD800) * 0x400) + (lo - 0xDC00)
							pos += 6
						end
					end
					table.insert(out, encode_utf8(cp))
				else
					error("invalid escape sequence")
				end
			else
				local b = string.byte(src, pos)
				if b < 0x20 then
					error("unescaped control character")
				end
				table.insert(out, ch)
				pos += 1
			end
		end
		error("unterminated string")
	end

	local function parse_number(): number
		local start = pos
		local _, finish = string.find(src, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", pos)
		if not finish then
			error("invalid number")
		end
		local num_str = string.sub(src, start, finish)
		local n = tonumber(num_str)
		if not n then
			error("invalid number literal")
		end
		pos = finish + 1
		return n
	end

	local function parse_array(): { any }
		pos += 1
		local arr: { any } = {}
		skip_ws()
		if pos <= len and string.sub(src, pos, pos) == "]" then
			pos += 1
			return arr
		end
		while pos <= len do
			skip_ws()
			local v = parse_value()
			table.insert(arr, v)
			skip_ws()
			local ch = string.sub(src, pos, pos)
			if ch == "," then
				pos += 1
			elseif ch == "]" then
				pos += 1
				return arr
			else
				error("expected ',' or ']' in array")
			end
		end
		error("unterminated array")
	end

	local function parse_object(): { [string]: any }
		pos += 1
		local obj: { [string]: any } = {}
		skip_ws()
		if pos <= len and string.sub(src, pos, pos) == "}" then
			pos += 1
			return obj
		end
		while pos <= len do
			skip_ws()
			if string.sub(src, pos, pos) ~= '"' then
				error("expected object key")
			end
			local k = parse_string()
			skip_ws()
			if string.sub(src, pos, pos) ~= ":" then
				error("expected ':' after object key")
			end
			pos += 1
			skip_ws()
			obj[k] = parse_value()
			skip_ws()
			local ch = string.sub(src, pos, pos)
			if ch == "," then
				pos += 1
			elseif ch == "}" then
				pos += 1
				return obj
			else
				error("expected ',' or '}' in object")
			end
		end
		error("unterminated object")
	end

	parse_value = function(): any
		skip_ws()
		if pos > len then
			error("unexpected end of JSON")
		end
		local ch = string.sub(src, pos, pos)
		if ch == '"' then
			return parse_string()
		elseif ch == "{" then
			return parse_object()
		elseif ch == "[" then
			return parse_array()
		elseif string.sub(src, pos, pos + 3) == "true" then
			pos += 4
			return true
		elseif string.sub(src, pos, pos + 4) == "false" then
			pos += 5
			return false
		elseif string.sub(src, pos, pos + 3) == "null" then
			pos += 4
			return nil
		else
			return parse_number()
		end
	end

	local ok, val = pcall(function()
		local parsed = parse_value()
		skip_ws()
		if pos <= len then
			error("trailing characters in JSON")
		end
		return parsed
	end)
	if ok then
		return val
	end
	return nil
end

local function escape_string(s: string): string
	local out: { string } = { '"' }
	for i = 1, #s do
		local b = string.byte(s, i)
		if b == 34 then
			table.insert(out, '\\"')
		elseif b == 92 then
			table.insert(out, "\\\\")
		elseif b == 8 then
			table.insert(out, "\\b")
		elseif b == 12 then
			table.insert(out, "\\f")
		elseif b == 10 then
			table.insert(out, "\\n")
		elseif b == 13 then
			table.insert(out, "\\r")
		elseif b == 9 then
			table.insert(out, "\\t")
		elseif b < 0x20 then
			table.insert(out, string.format("\\u%04x", b))
		else
			table.insert(out, string.sub(s, i, i))
		end
	end
	table.insert(out, '"')
	return table.concat(out)
end

local function is_array(tbl: { [any]: any }): boolean
	local count = 0
	for k in pairs(tbl) do
		if type(k) ~= "number" or k < 1 or math.floor(k) ~= k then
			return false
		end
		count += 1
	end
	return count == #tbl
end

function Json.encode(val: any): string
	local t = type(val)
	if val == nil then
		return "null"
	elseif t == "boolean" then
		return if val then "true" else "false"
	elseif t == "number" then
		if val ~= val or val == math.huge or val == -math.huge then
			return "null"
		end
		return tostring(val)
	elseif t == "string" then
		return escape_string(val)
	elseif t == "table" then
		if is_array(val) then
			local items: { string } = {}
			for i = 1, #val do
				table.insert(items, Json.encode(val[i]))
			end
			return "[" .. table.concat(items, ",") .. "]"
		else
			local keys: { string } = {}
			for k in pairs(val) do
				if type(k) == "string" then
					table.insert(keys, k)
				end
			end
			table.sort(keys)
			local parts: { string } = {}
			for _, k in ipairs(keys) do
				table.insert(parts, escape_string(k) .. ":" .. Json.encode(val[k]))
			end
			return "{" .. table.concat(parts, ",") .. "}"
		end
	end
	return "null"
end

return Json
