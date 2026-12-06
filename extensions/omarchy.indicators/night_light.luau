--!strict
-- omarchy.indicators/night_light.luau (WI-13)
-- Revealable Night Light indicator driving hyprsunset (4000K / 6500K + identity) & `nightlight` IPC.

export type SubState = {
	active: boolean,
	temperature: number,
}

local WARM_TEMP = 4000
local DAY_TEMP = 6500

local M = {
	id = "night_light",
	glyph = "󰔎",
	urgent = false,
	reveal_when_inactive = true,
	clickable = true,
}

local function parse_temperature(stdout: string): number?
	local digits = string.match(stdout, "(%d+)")
	if digits ~= nil then
		return tonumber(digits)
	end
	return nil
end

local function ensure_hyprsunset_running(): boolean
	local ok, out = pcall(shell.process.run, "hyprctl", { "hyprsunset", "temperature" })
	if ok and type(out) == "table" and out.exit_code == 0 then
		return true
	end
	pcall(shell.process.spawn_detached, { "hyprsunset" })
	return false
end

local function apply_night_light(sub: SubState, enabled: boolean)
	ensure_hyprsunset_running()
	if enabled then
		pcall(shell.process.run, "hyprctl", { "hyprsunset", "temperature", tostring(WARM_TEMP) })
		sub.active = true
		sub.temperature = WARM_TEMP
	else
		pcall(shell.process.run, "hyprctl", { "hyprsunset", "temperature", tostring(DAY_TEMP) })
		pcall(shell.process.run, "hyprctl", { "hyprsunset", "identity" })
		sub.active = false
		sub.temperature = DAY_TEMP
	end
end

function M.init(): SubState
	local sub: SubState = {
		active = false,
		temperature = DAY_TEMP,
	}
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, out = pcall(shell.process.run, "hyprctl", { "hyprsunset", "temperature" })
	if ok and type(out) == "table" and out.exit_code == 0 and type(out.stdout) == "string" then
		local temp = parse_temperature(out.stdout)
		if temp ~= nil then
			sub.temperature = temp
			sub.active = temp < 6000
			return
		end
	end
	sub.temperature = DAY_TEMP
	sub.active = false
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number): any
	local tooltip = if sub.active
		then string.format("Night light (%dK)", sub.temperature)
		else "Night light"
	return ui.bar_icon_button({
		key = "indicator.night_light",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		opacity = opacity,
		tooltip = tooltip,
		on_press = ui.action("indicator_click", { id = M.id }),
	})
end

function M.on_click(sub: SubState)
	apply_night_light(sub, not sub.active)
end

function M.on_ipc(sub: SubState, action: string, _args: { any }): any
	if action == "toggle" then
		apply_night_light(sub, not sub.active)
	elseif action == "on" or action == "enable" then
		apply_night_light(sub, true)
	elseif action == "off" or action == "disable" then
		apply_night_light(sub, false)
	elseif action == "refresh" then
		M.refresh(sub)
	elseif action ~= "status" then
		return { error = "unknown nightlight action: " .. tostring(action) }
	end
	return {
		active = sub.active,
		temperature = sub.temperature,
	}
end

return M
