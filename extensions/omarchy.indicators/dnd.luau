--!strict
-- omarchy.indicators/dnd.luau (WI-13)
-- Revealable Do Not Disturb indicator wired to native `shell.notifications`
-- (with legacy `shell.hokum` fallback for older mocks until Hokum removal).

export type SubState = {
	active: boolean,
}

local M = {
	id = "dnd",
	glyph = "󰂛",
	urgent = false,
	reveal_when_inactive = true,
	clickable = true,
}

local function extract_dnd(val: any): boolean?
	if type(val) == "boolean" then
		return val
	end
	if type(val) == "table" then
		if type(val.dnd) == "boolean" then
			return val.dnd
		end
		if type(val.enabled) == "boolean" then
			return val.enabled
		end
	end
	return nil
end

function M.init(): SubState
	local sub: SubState = { active = false }
	if type(shell.notifications) == "table" and type(shell.notifications.on_change) == "function" then
		pcall(shell.notifications.on_change)
	end
	if type(shell.hokum) == "table" and type(shell.hokum.on_change) == "function" then
		pcall(shell.hokum.on_change)
	end
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	if type(shell.notifications) == "table" and type(shell.notifications.is_dnd) == "function" then
		local ok, res = pcall(shell.notifications.is_dnd)
		if ok then
			local dnd = extract_dnd(res)
			if dnd ~= nil then
				sub.active = dnd
				return
			end
		end
	end
	if type(shell.hokum) == "table" and type(shell.hokum.is_dnd) == "function" then
		local ok, res = pcall(shell.hokum.is_dnd)
		if ok then
			local dnd = extract_dnd(res)
			if dnd ~= nil then
				sub.active = dnd
				return
			end
		end
	end
	sub.active = false
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number): any
	return ui.bar_icon_button({
		key = "indicator.dnd",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		opacity = opacity,
		tooltip = if sub.active then "Do Not Disturb: On" else "Do Not Disturb: Off",
		on_press = ui.action("indicator_click", { id = M.id }),
	})
end

function M.on_click(sub: SubState)
	if type(shell.notifications) == "table" and type(shell.notifications.toggle_dnd) == "function" then
		local ok, res = pcall(shell.notifications.toggle_dnd)
		if ok then
			local dnd = extract_dnd(res)
			if dnd ~= nil then
				sub.active = dnd
			else
				M.refresh(sub)
			end
			return
		end
	end
	if type(shell.hokum) == "table" and type(shell.hokum.toggle_dnd) == "function" then
		local ok, res = pcall(shell.hokum.toggle_dnd)
		if ok then
			local dnd = extract_dnd(res)
			if dnd ~= nil then
				sub.active = dnd
			else
				M.refresh(sub)
			end
		end
	end
end

function M.on_event(sub: SubState, topic: string, payload: any)
	if topic == "notifications.changed" or topic == "hokum.changed" then
		local dnd = extract_dnd(payload)
		if dnd ~= nil then
			sub.active = dnd
		else
			M.refresh(sub)
		end
	end
end

return M
