--!strict
-- omarchy.indicators/reminder.luau (WI-13)
-- Revealable reminder indicator reading JSON `{ count, tooltip }` from `omarchy-reminder show --json`.

export type SubState = {
	active: boolean,
	count: number,
	tooltip: string,
}

local M = {
	id = "reminder",
	glyph = "󰢌",
	urgent = false,
	reveal_when_inactive = true,
	clickable = true,
}

local function skip_ws(s: string, i: number): number
	local _, next_i = string.find(s, "^%s*", i)
	return (next_i or (i - 1)) + 1
end

local function parse_json_string(s: string, i: number): (string?, number)
	if string.sub(s, i, i) ~= '"' then
		return nil, i
	end
	i += 1
	local out: { string } = {}
	local n = #s
	while i <= n do
		local ch = string.sub(s, i, i)
		if ch == '"' then
			return table.concat(out), i + 1
		elseif ch == "\\" and i < n then
			local esc = string.sub(s, i + 1, i + 1)
			if esc == '"' then
				table.insert(out, '"')
				i += 2
			elseif esc == "\\" then
				table.insert(out, "\\")
				i += 2
			elseif esc == "/" then
				table.insert(out, "/")
				i += 2
			elseif esc == "b" then
				table.insert(out, "\b")
				i += 2
			elseif esc == "f" then
				table.insert(out, "\f")
				i += 2
			elseif esc == "n" then
				table.insert(out, "\n")
				i += 2
			elseif esc == "r" then
				table.insert(out, "\r")
				i += 2
			elseif esc == "t" then
				table.insert(out, "\t")
				i += 2
			elseif esc == "u" and i + 5 <= n then
				local hex = string.sub(s, i + 2, i + 5)
				local cp = if string.match(hex, "^%x%x%x%x$") ~= nil then tonumber(hex, 16) else nil
				if cp ~= nil then
					if cp >= 0xD800 and cp <= 0xDBFF then
						local paired = false
						if i + 11 <= n and string.sub(s, i + 6, i + 7) == "\\u" then
							local lo_hex = string.sub(s, i + 8, i + 11)
							local lo = if string.match(lo_hex, "^%x%x%x%x$") ~= nil then tonumber(lo_hex, 16) else nil
							if lo ~= nil and lo >= 0xDC00 and lo <= 0xDFFF then
								local combined = 0x10000 + (cp - 0xD800) * 0x400 + (lo - 0xDC00)
								table.insert(out, utf8.char(combined))
								i += 12
								paired = true
							end
						end
						if not paired then
							table.insert(out, "\u{FFFD}")
							i += 6
						end
					elseif cp >= 0xDC00 and cp <= 0xDFFF then
						table.insert(out, "\u{FFFD}")
						i += 6
					else
						table.insert(out, utf8.char(cp))
						i += 6
					end
				else
					i += 6
				end
			else
				table.insert(out, esc)
				i += 2
			end
		else
			table.insert(out, ch)
			i += 1
		end
	end
	return nil, i
end

local parse_json_value: (s: string, i: number) -> (any, number)

local function parse_json_object(s: string, i: number): ({ [string]: any }?, number)
	if string.sub(s, i, i) ~= "{" then
		return nil, i
	end
	i = skip_ws(s, i + 1)
	local obj: { [string]: any } = {}
	if string.sub(s, i, i) == "}" then
		return obj, i + 1
	end
	local n = #s
	while i <= n do
		i = skip_ws(s, i)
		local key, next_i = parse_json_string(s, i)
		if key == nil then
			return nil, i
		end
		i = skip_ws(s, next_i)
		if string.sub(s, i, i) ~= ":" then
			return nil, i
		end
		i = skip_ws(s, i + 1)
		local val, val_end = parse_json_value(s, i)
		obj[key] = val
		i = skip_ws(s, val_end)
		local sep = string.sub(s, i, i)
		if sep == "}" then
			return obj, i + 1
		elseif sep == "," then
			i += 1
		else
			return nil, i
		end
	end
	return nil, i
end

local function parse_json_array(s: string, i: number): ({ any }?, number)
	if string.sub(s, i, i) ~= "[" then
		return nil, i
	end
	i = skip_ws(s, i + 1)
	local arr: { any } = {}
	if string.sub(s, i, i) == "]" then
		return arr, i + 1
	end
	local n = #s
	while i <= n do
		i = skip_ws(s, i)
		local val, val_end = parse_json_value(s, i)
		table.insert(arr, val)
		i = skip_ws(s, val_end)
		local sep = string.sub(s, i, i)
		if sep == "]" then
			return arr, i + 1
		elseif sep == "," then
			i += 1
		else
			return nil, i
		end
	end
	return nil, i
end

parse_json_value = function(s: string, i: number): (any, number)
	i = skip_ws(s, i)
	local ch = string.sub(s, i, i)
	if ch == '"' then
		return parse_json_string(s, i)
	elseif ch == "{" then
		return parse_json_object(s, i)
	elseif ch == "[" then
		return parse_json_array(s, i)
	elseif string.sub(s, i, i + 3) == "true" then
		return true, i + 4
	elseif string.sub(s, i, i + 4) == "false" then
		return false, i + 5
	elseif string.sub(s, i, i + 3) == "null" then
		return nil, i + 4
	else
		local num_str = string.match(s, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", i)
		if num_str ~= nil and num_str ~= "" then
			return tonumber(num_str), i + #num_str
		end
	end
	return nil, i
end

local function decode_reminder_json(raw: string): (number, string?)
	local start_i = skip_ws(raw, 1)
	local parsed = parse_json_value(raw, start_i)
	if type(parsed) ~= "table" then
		return 0, nil
	end
	local count = if type(parsed.count) == "number" then math.max(0, math.floor(parsed.count)) else 0
	local tooltip = if type(parsed.tooltip) == "string" and parsed.tooltip ~= "" then parsed.tooltip else nil
	return count, tooltip
end

function M.init(): SubState
	local sub: SubState = {
		active = false,
		count = 0,
		tooltip = "Reminders",
	}
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, out = pcall(shell.process.run, "omarchy-reminder", { "show", "--json" })
	if ok and type(out) == "table" and out.exit_code == 0 and type(out.stdout) == "string" then
		local count, tooltip = decode_reminder_json(out.stdout)
		sub.count = count
		sub.active = count > 0
		if tooltip ~= nil then
			sub.tooltip = tooltip
		elseif count > 0 then
			sub.tooltip = string.format("Reminders (%d)", count)
		else
			sub.tooltip = "Reminders"
		end
	else
		sub.count = 0
		sub.active = false
		sub.tooltip = "Reminders"
	end
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number): any
	return ui.bar_icon_button({
		key = "indicator.reminder",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		opacity = opacity,
		tooltip = sub.tooltip,
		on_press = ui.action("indicator_click", { id = M.id }),
		on_secondary_press = ui.action("indicator_secondary_click", { id = M.id }),
	})
end

function M.on_click(sub: SubState)
	if sub.active then
		pcall(shell.process.spawn_detached, { "omarchy-reminder", "show" })
	else
		pcall(shell.process.spawn_detached, { "omarchy-reminder", "-i" })
	end
end

function M.on_secondary_click(_sub: SubState)
	pcall(shell.process.spawn_detached, { "omarchy-reminder", "-i" })
end

return M
