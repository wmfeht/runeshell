--!strict
-- omarchy.indicators/stay_awake.luau (WI-13)
-- Revealable Stay Awake indicator wired to `shell.idle` & `idle` IPC target.

export type SubState = {
	active: boolean,
}

local M = {
	id = "stay_awake",
	glyph = "",
	urgent = false,
	reveal_when_inactive = true,
	clickable = true,
}

local function extract_inhibited(val: any): boolean?
	if type(val) == "boolean" then
		return val
	end
	if type(val) == "table" then
		if type(val.inhibited) == "boolean" then
			return val.inhibited
		end
		if type(val.stay_awake) == "boolean" then
			if val.stay_awake then
				return true
			end
			if type(val.active_inhibitors) == "number" then
				return val.active_inhibitors > 0
			end
			return false
		end
	end
	return nil
end

function M.init(): SubState
	local sub: SubState = { active = false }
	pcall(shell.idle.on_change)
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, res = pcall(shell.idle.is_inhibited)
	if ok then
		local inh = extract_inhibited(res)
		if inh ~= nil then
			sub.active = inh
			return
		end
	end
	sub.active = false
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number): any
	return ui.bar_icon_button({
		key = "indicator.stay_awake",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		opacity = opacity,
		tooltip = if sub.active then "Stay awake: On" else "Stay awake: Off",
		on_press = ui.action("indicator_click", { id = M.id }),
	})
end

function M.on_click(sub: SubState)
	local ok, res = pcall(shell.idle.toggle)
	if ok then
		local inh = extract_inhibited(res)
		if inh ~= nil then
			sub.active = inh
		else
			M.refresh(sub)
		end
	end
end

function M.on_event(sub: SubState, topic: string, payload: any)
	if topic == "idle.changed" then
		local inh = extract_inhibited(payload)
		if inh ~= nil then
			sub.active = inh
		else
			M.refresh(sub)
		end
	end
end

function M.on_ipc(sub: SubState, action: string, _args: { any }): any
	if action == "toggle" then
		M.on_click(sub)
	elseif action == "on" or action == "enable" or action == "inhibit" then
		local ok, res = pcall(shell.idle.set_inhibited, true)
		if ok then
			local inh = extract_inhibited(res)
			sub.active = if inh ~= nil then inh else true
		end
	elseif action == "off" or action == "disable" or action == "uninhibit" then
		local ok, res = pcall(shell.idle.set_inhibited, false)
		if ok then
			local inh = extract_inhibited(res)
			sub.active = if inh ~= nil then inh else false
		end
	elseif action == "refresh" then
		M.refresh(sub)
	elseif action ~= "status" then
		return { error = "unknown idle action: " .. tostring(action) }
	end
	return { inhibited = sub.active }
end

return M
