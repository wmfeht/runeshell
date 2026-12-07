--!strict
-- Arcade Combo Mode state machine for Key Visualizer:
-- HIT (+10) vs COMBO ((20 + 15*(mods-1) + 5*(keys-1)) * mult),
-- multipliers x1..x8 at streaks 0/5/10/15/20/30/40/50, 2000ms streak window,
-- and declarative Rune sequence/motion cues (pop-up, shake, 20+ jitter, 10+ glow/OKLab hue).

export type ComboState = {
	count: number,
	score: number,
	multiplier: number,
	hue: number,
	banner_scale: number,
	shake_gen: number,
	shake_amp: number,
	pop_gen: number,
	pop_text: string,
	pop_color: string,
	pop_visible: boolean,
}

export type PressOutcome = {
	kind: "none" | "hit" | "combo",
	points: number,
	need_window_timer: boolean,
}

local M = {}

M.COMBO_WINDOW_MS = 2000
M.HIT_POINTS = 10
M.COMBO_BASE_POINTS = 20
M.COMBO_PER_MOD = 15
M.COMBO_PER_KEY = 5

M.MOD_LABELS = {
	Super = true,
	Ctrl = true,
	Alt = true,
	Shift = true,
	Menu = true,
	AltGr = true,
} :: { [string]: boolean }

local function clamp(v: number, lo: number, hi: number): number
	if v < lo then
		return lo
	elseif v > hi then
		return hi
	end
	return v
end

local function hex2(n: number): string
	local v = clamp(math.floor(n + 0.5), 0, 255)
	return string.format("%02x", v)
end

-- Converts normalized HSV (h, s, v in 0..1) into "#rrggbb".
function M.hsvToHex(h: number, s: number, v: number): string
	local hue = ((h % 1) + 1) % 1
	local sat = clamp(s, 0, 1)
	local val = clamp(v, 0, 1)
	local c = val * sat
	local h6 = hue * 6
	local x = c * (1 - math.abs((h6 % 2) - 1))
	local m = val - c
	local r = 0
	local g = 0
	local b = 0
	if h6 < 1 then
		r, g = c, x
	elseif h6 < 2 then
		r, g = x, c
	elseif h6 < 3 then
		g, b = c, x
	elseif h6 < 4 then
		g, b = x, c
	elseif h6 < 5 then
		r, b = x, c
	else
		r, b = c, x
	end
	return "#" .. hex2((r + m) * 255) .. hex2((g + m) * 255) .. hex2((b + m) * 255)
end

function M.new(): ComboState
	return {
		count = 0,
		score = 0,
		multiplier = 1,
		hue = 0.12,
		banner_scale = 1.0,
		shake_gen = 0,
		shake_amp = 0,
		pop_gen = 0,
		pop_text = "",
		pop_color = "popup.fg",
		pop_visible = false,
	}
end

function M.multiplierFor(count: number): number
	if count >= 50 then
		return 8
	elseif count >= 40 then
		return 7
	elseif count >= 30 then
		return 6
	elseif count >= 20 then
		return 5
	elseif count >= 15 then
		return 4
	elseif count >= 10 then
		return 3
	elseif count >= 5 then
		return 2
	end
	return 1
end

function M.tierOf(count: number): number
	if count >= 20 then
		return 3
	elseif count >= 10 then
		return 2
	elseif count >= 5 then
		return 1
	end
	return 0
end

function M.modCount(keys: { string }): number
	local n = 0
	for _, k in ipairs(keys) do
		if M.MOD_LABELS[k] then
			n += 1
		end
	end
	return n
end

function M.isModifierOnly(keys: { string }): boolean
	if #keys == 0 then
		return false
	end
	return M.modCount(keys) >= #keys
end

function M.formatScore(n: number): string
	local s = tostring(math.floor(n))
	local out = ""
	local c = 0
	for i = #s, 1, -1 do
		out = string.sub(s, i, i) .. out
		c += 1
		if c % 3 == 0 and i > 1 then
			out = "," .. out
		end
	end
	return out
end

function M.press(cstate: ComboState, enabled: boolean, keys: { string }): PressOutcome
	local none: PressOutcome = {
		kind = "none",
		points = 0,
		need_window_timer = false,
	}
	if not enabled or #keys == 0 then
		return none
	end
	local mods = M.modCount(keys)
	if mods == 0 then
		-- HIT: plain character adds flat +10 without touching combo streak or window
		cstate.score += M.HIT_POINTS
		cstate.banner_scale = 1.08
		cstate.pop_gen += 1
		cstate.pop_text = "+" .. tostring(M.HIT_POINTS)
		cstate.pop_color = "popup.fg"
		cstate.pop_visible = true
		return {
			kind = "hit",
			points = M.HIT_POINTS,
			need_window_timer = false,
		}
	end

	-- Modifier-only chord scores 0 and touches neither streak nor window.
	if mods >= #keys then
		return none
	end

	-- COMBO: 1+ modifier plus 1+ non-modifier key
	cstate.count += 1
	cstate.multiplier = M.multiplierFor(cstate.count)
	local pts = (M.COMBO_BASE_POINTS + M.COMBO_PER_MOD * (mods - 1) + M.COMBO_PER_KEY * (#keys - 1))
		* cstate.multiplier
	cstate.score += pts

	local tier = M.tierOf(cstate.count)
	if tier >= 2 then
		cstate.hue = (cstate.hue + 0.055) % 1
	else
		cstate.hue = (0.12 + mods * 0.06 + cstate.count * 0.015) % 1
	end
	cstate.banner_scale = math.min(1.6, 1.2 + mods * 0.06 + cstate.count * 0.004)
	cstate.pop_gen += 1
	cstate.pop_text = "+" .. tostring(pts)
	cstate.pop_color = M.hsvToHex(cstate.hue, 0.85, 1.0)
	cstate.pop_visible = true

	if tier < 3 then
		cstate.shake_amp = math.min(5, 1 + mods * 0.8 + tier * 1.2)
		cstate.shake_gen += 1
	else
		cstate.shake_amp = 0
	end

	return {
		kind = "combo",
		points = pts,
		need_window_timer = true,
	}
end

function M.expireWindow(cstate: ComboState)
	cstate.count = 0
	cstate.multiplier = 1
	cstate.banner_scale = 1.0
	cstate.shake_amp = 0
	cstate.pop_visible = false
end

function M.resetAll(cstate: ComboState)
	cstate.count = 0
	cstate.score = 0
	cstate.multiplier = 1
	cstate.hue = 0.12
	cstate.banner_scale = 1.0
	cstate.shake_amp = 0
	cstate.pop_text = ""
	cstate.pop_visible = false
end

function M.bannerText(cstate: ComboState): string
	if cstate.count > 0 then
		local t = "COMBO " .. tostring(cstate.count)
		if cstate.multiplier > 1 then
			t ..= " ×" .. tostring(cstate.multiplier)
		end
		return t .. " · " .. M.formatScore(cstate.score)
	end
	return "SCORE " .. M.formatScore(cstate.score)
end

function M.bannerColor(cstate: ComboState): string
	if cstate.count <= 0 then
		return "popup.fg"
	end
	return M.hsvToHex(cstate.hue, 0.85, 1.0)
end

function M.bannerVisible(cstate: ComboState, enabled: boolean): boolean
	return enabled and cstate.score > 0
end

return M
