--!strict
-- Pure color math, device type icons/labels, swatches, and range normalization
-- for the RuneGB OpenRGB extension.

export type RgbColor = {
	r: number,
	g: number,
	b: number,
}

export type HsvColor = {
	h: number,
	s: number,
	v: number,
}

export type SwatchEntry = {
	name: string,
	hex: string,
	accent: boolean?,
}

export type ModeInfo = {
	index: number,
	name: string,
	value: number,
	flags: number,
	speedMin: number,
	speedMax: number,
	brightnessMin: number,
	brightnessMax: number,
	colorsMin: number,
	colorsMax: number,
	speed: number,
	brightness: number,
	direction: number,
	colorMode: number,
	colorModeName: string,
	colors: { string },
	hasSpeed: boolean,
	hasBrightness: boolean,
	hasDirection: boolean,
	acceptsColor: boolean,
	canSave: boolean,
}

export type SegmentInfo = {
	name: string,
	type: number,
	startIdx: number,
	ledsCount: number,
}

export type ZoneInfo = {
	index: number,
	name: string,
	type: number,
	typeName: string,
	ledsMin: number,
	ledsMax: number,
	ledsCount: number,
	segments: { SegmentInfo }?,
	flags: number?,
}

export type DeviceInfo = {
	index: number,
	name: string,
	vendor: string,
	type: number,
	typeName: string,
	description: string,
	version: string,
	serial: string,
	location: string,
	activeMode: number,
	modes: { ModeInfo },
	zones: { ZoneInfo },
	ledCount: number,
	ledNames: { string },
	color: string?,
	uniform: boolean,
	supportsColor: boolean,
	_colors: { string },
}

local M = {}

-- Ordered 0-based OpenRGB DEVICE_TYPE enum (indexed via dev_type + 1 in Luau).
M.DEVICE_TYPES = {
	"motherboard",
	"dram",
	"gpu",
	"cooler",
	"ledstrip",
	"keyboard",
	"mouse",
	"mousemat",
	"headset",
	"headset_stand",
	"gamepad",
	"light",
	"speaker",
	"virtual",
	"storage",
	"case",
	"microphone",
	"accessory",
	"keypad",
	"laptop",
	"monitor",
}

M.TYPE_ICONS = {
	motherboard = "\u{f01a0}",
	dram = "\u{f035b}",
	gpu = "\u{f08ae}",
	cooler = "\u{f0210}",
	ledstrip = "\u{f07d6}",
	keyboard = "\u{f030c}",
	mouse = "\u{f037d}",
	mousemat = "\u{f037f}",
	headset = "\u{f02ce}",
	headset_stand = "\u{f02cb}",
	gamepad = "\u{f0296}",
	light = "\u{f0335}",
	speaker = "\u{f04c3}",
	virtual = "\u{f0765}",
	storage = "\u{f02ca}",
	case = "\u{f0104}",
	microphone = "\u{f036c}",
	accessory = "\u{f0299}",
	keypad = "\u{f030c}",
	laptop = "\u{f0322}",
	monitor = "\u{f0379}",
} :: { [string]: string }

M.TYPE_LABELS = {
	motherboard = "Motherboard",
	dram = "Memory",
	gpu = "Graphics card",
	cooler = "Cooler",
	ledstrip = "LED strip",
	keyboard = "Keyboard",
	mouse = "Mouse",
	mousemat = "Mouse mat",
	headset = "Headset",
	headset_stand = "Headset stand",
	gamepad = "Gamepad",
	light = "Light",
	speaker = "Speaker",
	virtual = "Virtual",
	storage = "Storage",
	case = "Case",
	microphone = "Microphone",
	accessory = "Accessory",
	keypad = "Keypad",
	laptop = "Laptop",
	monitor = "Monitor",
} :: { [string]: string }

M.PRESETS = {
	{ name = "White", hex = "#ffffff" },
	{ name = "Red", hex = "#ff0000" },
	{ name = "Orange", hex = "#ff6a00" },
	{ name = "Yellow", hex = "#ffd000" },
	{ name = "Green", hex = "#00ff40" },
	{ name = "Cyan", hex = "#00e5ff" },
	{ name = "Blue", hex = "#0040ff" },
	{ name = "Purple", hex = "#8a2bff" },
	{ name = "Magenta", hex = "#ff00c8" },
	{ name = "Off", hex = "#000000" },
} :: { SwatchEntry }

function M.clamp(v: number, lo: number, hi: number): number
	if v < lo then
		return lo
	elseif v > hi then
		return hi
	end
	return v
end

function M.round(v: number): number
	if v >= 0 then
		return math.floor(v + 0.5)
	end
	return math.ceil(v - 0.5)
end

function M.deviceTypeName(devType: number): string
	local name = M.DEVICE_TYPES[devType + 1]
	if name ~= nil then
		return name
	end
	return "unknown"
end

function M.typeIcon(typeName: string?): string
	if typeName ~= nil and M.TYPE_ICONS[typeName] ~= nil then
		return M.TYPE_ICONS[typeName]
	end
	return "\u{f06e8}"
end

function M.typeLabel(typeName: string?): string
	if typeName ~= nil and M.TYPE_LABELS[typeName] ~= nil then
		return M.TYPE_LABELS[typeName]
	end
	return "Device"
end

function M.hex2(n: number): string
	local v = M.clamp(M.round(n), 0, 255)
	return string.format("%02x", v)
end

function M.rgbToHex(r: number, g: number, b: number): string
	return "#" .. M.hex2(r) .. M.hex2(g) .. M.hex2(b)
end

-- Normalizes "#rrggbb", "#rgb", or "#rrggbbaa" into lowercase "#rrggbb" (or "" if invalid).
function M.hexOf(color: any): string
	if type(color) == "string" then
		local s = string.match(color, "^%s*(.-)%s*$") or ""
		if string.sub(s, 1, 1) == "#" then
			s = string.sub(s, 2)
		end
		if #s == 8 then
			-- Standard CSS/RuneShell #rrggbbaa
			s = string.sub(s, 1, 6)
		elseif #s == 3 then
			local c1 = string.sub(s, 1, 1)
			local c2 = string.sub(s, 2, 2)
			local c3 = string.sub(s, 3, 3)
			s = c1 .. c1 .. c2 .. c2 .. c3 .. c3
		end
		if #s ~= 6 or string.match(s, "^[0-9a-fA-F]+$") == nil then
			return ""
		end
		return "#" .. string.lower(s)
	elseif type(color) == "table" then
		local r = color.r
		local g = color.g
		local b = color.b
		if type(r) == "number" and type(g) == "number" and type(b) == "number" then
			local scale = if r <= 1 and g <= 1 and b <= 1 then 255 else 1
			return M.rgbToHex(r * scale, g * scale, b * scale)
		end
	end
	return ""
end

function M.hexToRgb(hex: string?): RgbColor
	local h = M.hexOf(hex)
	if h == "" then
		return { r = 0, g = 0, b = 0 }
	end
	local r = tonumber(string.sub(h, 2, 3), 16) or 0
	local g = tonumber(string.sub(h, 4, 5), 16) or 0
	local b = tonumber(string.sub(h, 6, 7), 16) or 0
	return { r = r, g = g, b = b }
end

-- Converts hex to HSV with h in 0..359, s and v in 0..100.
function M.rgbToHsv(hex: string?): HsvColor
	local c = M.hexToRgb(hex)
	local r = c.r / 255
	local g = c.g / 255
	local b = c.b / 255
	local maxC = math.max(r, g, b)
	local minC = math.min(r, g, b)
	local d = maxC - minC
	local h = 0
	if d > 0 then
		if maxC == r then
			h = 60 * (((g - b) / d) % 6)
		elseif maxC == g then
			h = 60 * ((b - r) / d + 2)
		else
			h = 60 * ((r - g) / d + 4)
		end
		if h < 0 then
			h += 360
		end
	end
	local s = if maxC == 0 then 0 else d / maxC
	return {
		h = M.round(h) % 360,
		s = M.round(s * 100),
		v = M.round(maxC * 100),
	}
end

function M.hsvToHex(h: number, s: number, v: number): string
	local hue = ((h % 360) + 360) % 360
	local sat = M.clamp(s, 0, 100) / 100
	local val = M.clamp(v, 0, 100) / 100
	local c = val * sat
	local x = c * (1 - math.abs((hue / 60) % 2 - 1))
	local m = val - c
	local r = 0
	local g = 0
	local b = 0
	if hue < 60 then
		r = c
		g = x
	elseif hue < 120 then
		r = x
		g = c
	elseif hue < 180 then
		g = c
		b = x
	elseif hue < 240 then
		g = x
		b = c
	elseif hue < 300 then
		r = x
		b = c
	else
		r = c
		b = x
	end
	return M.rgbToHex((r + m) * 255, (g + m) * 255, (b + m) * 255)
end

-- HSV lift for hardware LEDs: muted screen accents read as white on LEDs, so
-- preserve hue while lifting s >= 70 and v >= 90 unless the color is neutral (s < 5).
function M.ledAccent(hex: string?): string
	local h = M.hexOf(hex)
	if h == "" then
		return ""
	end
	local hsv = M.rgbToHsv(h)
	if hsv.s < 5 then
		return h
	end
	return M.hsvToHex(hsv.h, math.max(hsv.s, 70), math.max(hsv.v, 90))
end

function M.isLight(hex: string?): boolean
	local c = M.hexToRgb(hex)
	return (0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b) / 255 > 0.6
end

function M.isBlack(hex: string?): boolean
	return M.hexOf(hex) == "#000000"
end

function M.withAlpha(hex: string?, alpha: number): string
	local h = M.hexOf(hex)
	if h == "" then
		h = "#ffffff"
	end
	local a = M.hex2(M.clamp(alpha, 0, 1) * 255)
	return h .. a
end

-- Normalizes normal or inverted (e.g. speedMin=255, speedMax=0) controller ranges to 0..1.
function M.rangeT(value: number, lo: number, hi: number): number
	if lo == hi then
		return 1
	end
	return M.clamp((value - lo) / (hi - lo), 0, 1)
end

function M.rangeValue(t: number, lo: number, hi: number): number
	return M.round(lo + M.clamp(t, 0, 1) * (hi - lo))
end

function M.swatches(accentHex: string?): { SwatchEntry }
	local list: { SwatchEntry } = {}
	local accent = M.hexOf(accentHex)
	if accent ~= "" then
		table.insert(list, { name = "Theme accent", hex = accent, accent = true })
	end
	for _, preset in ipairs(M.PRESETS) do
		table.insert(list, preset)
	end
	return list
end

function M.activeMode(dev: DeviceInfo?): ModeInfo?
	if dev == nil or dev.modes == nil then
		return nil
	end
	local idx = dev.activeMode
	if type(idx) ~= "number" or idx < 0 or idx >= #dev.modes then
		return nil
	end
	return dev.modes[idx + 1]
end

function M.hasColorMode(dev: DeviceInfo?): boolean
	if dev == nil or dev.modes == nil then
		return false
	end
	for _, mode in ipairs(dev.modes) do
		if mode.acceptsColor then
			return true
		end
	end
	return false
end

function M.offModeIndex(dev: DeviceInfo?): number
	if dev == nil or dev.modes == nil then
		return -1
	end
	for _, mode in ipairs(dev.modes) do
		local trimmed = string.lower(string.match(mode.name, "^%s*(.-)%s*$") or "")
		if trimmed == "off" and mode.colorModeName == "none" then
			return mode.index
		end
	end
	return -1
end

function M.modeOptions(dev: DeviceInfo?): { { value: string, label: string } }
	local out: { { value: string, label: string } } = {}
	if dev == nil or dev.modes == nil then
		return out
	end
	for _, mode in ipairs(dev.modes) do
		table.insert(out, {
			value = tostring(mode.index),
			label = mode.name,
		})
	end
	return out
end

function M.summaryColor(devices: { DeviceInfo }?): string
	if devices == nil or #devices == 0 then
		return ""
	end
	for _, dev in ipairs(devices) do
		local c = M.hexOf(dev.color)
		if c ~= "" and c ~= "#000000" then
			return c
		end
	end
	return ""
end

function M.plural(n: number, singular: string, pluralForm: string?): string
	if n == 1 then
		return tostring(n) .. " " .. singular
	end
	return tostring(n) .. " " .. (pluralForm or (singular .. "s"))
end

-- Strips redundant vendor prefix from device name ("SteelSeries Apex Pro TKL" -> "Apex Pro TKL").
function M.displayName(dev: DeviceInfo?): string
	if dev == nil then
		return ""
	end
	local name = string.match(dev.name or "", "^%s*(.-)%s*$") or ""
	local vendor = string.match(dev.vendor or "", "^%s*(.-)%s*$") or ""
	if vendor ~= "" then
		local prefix = string.lower(vendor) .. " "
		if string.sub(string.lower(name), 1, #prefix) == prefix then
			name = string.match(string.sub(name, #prefix + 1), "^%s*(.-)%s*$") or ""
		end
	end
	if name ~= "" then
		return name
	end
	return vendor
end

function M.deviceSubtitle(dev: DeviceInfo?): string
	if dev == nil then
		return ""
	end
	local parts: { string } = { M.typeLabel(dev.typeName) }
	local mode = M.activeMode(dev)
	if mode ~= nil then
		table.insert(parts, mode.name)
	end
	if dev.ledCount > 0 then
		table.insert(parts, M.plural(dev.ledCount, "LED"))
	end
	return table.concat(parts, " · ")
end

return M
