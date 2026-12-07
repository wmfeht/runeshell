--!strict
-- omarchy.indicators/screen_recording.luau (WI-13)
-- Revealable screen recording indicator with live PipeWire mic-level pulsing circle.

export type SubState = {
	active: boolean,
	mic_active: boolean,
	mic_level: number, -- normalized 0..1 over -45..-15 dBFS
	mic_dbfs: number,
}

local DBFS_MIN = -45.0
local DBFS_MAX = -15.0

local M = {
	id = "screen_recording",
	glyph = "󰻂",
	urgent = true,
	reveal_when_inactive = true,
	clickable = true,
}

local function clamp01(v: number): number
	if v < 0 then
		return 0
	end
	if v > 1 then
		return 1
	end
	return v
end

local function normalize_dbfs(dbfs: number): number
	return clamp01((dbfs - DBFS_MIN) / (DBFS_MAX - DBFS_MIN))
end

local function apply_peak_payload(sub: SubState, peak: any)
	if type(peak) == "number" then
		sub.mic_dbfs = peak
		sub.mic_level = normalize_dbfs(peak)
		sub.mic_active = sub.mic_level > 0
		return
	end
	if type(peak) == "table" then
		local src = if type(peak.mic_peak) == "table" then peak.mic_peak else peak
		if type(src.dbfs) == "number" then
			sub.mic_dbfs = src.dbfs
			sub.mic_level = if type(src.normalized) == "number"
				then clamp01(src.normalized)
				else normalize_dbfs(src.dbfs)
		elseif type(src.normalized) == "number" then
			sub.mic_level = clamp01(src.normalized)
		end
		if type(src.active) == "boolean" then
			sub.mic_active = src.active
		else
			sub.mic_active = sub.mic_level > 0
		end
	end
end

local function poll_mic_peak(sub: SubState)
	if not sub.active then
		sub.mic_active = false
		sub.mic_level = 0
		sub.mic_dbfs = -90.0
		return
	end
	local ok, peak = pcall(shell.pipewire.peak_level)
	if ok and peak ~= nil then
		apply_peak_payload(sub, peak)
	end
end

function M.init(): SubState
	local sub: SubState = {
		active = false,
		mic_active = false,
		mic_level = 0,
		mic_dbfs = -90.0,
	}
	pcall(shell.pipewire.on_change)
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, out = pcall(shell.process.run, "omarchy-capture-screenrecording", { "--status" })
	sub.active = ok and type(out) == "table" and out.exit_code == 0 and not out.timed_out
	poll_mic_peak(sub)
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number): any
	local btn = ui.bar_icon_button({
		key = "indicator.screen_recording.btn",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		color = if sub.active then "urgent" else nil,
		opacity = opacity,
		tooltip = if sub.active then "Recording screen (click to stop)" else "Start screen recording",
		on_press = ui.action("indicator_click", { id = M.id }),
	})

	if not sub.active then
		return btn
	end

	local pulse_diameter = 8 + (sub.mic_level * 10)
	local pulse_opacity = if sub.mic_active or sub.mic_level > 0 then (0.25 + sub.mic_level * 0.55) else 0.2

	return ui.stack({
		key = "indicator.screen_recording",
		width = 21,
		height = 21,
		align = "center",
		justify = "center",
	}, {
		ui.box({
			key = "indicator.screen_recording.mic_pulse_wrap",
			width = 21,
			height = 21,
			align = "center",
			justify = "center",
		}, {
			ui.dot({
				key = "indicator.screen_recording.mic_pulse",
				diameter = pulse_diameter,
				fill = "urgent",
				opacity = pulse_opacity,
				motion = "snap",
			}),
		}),
		btn,
	})
end

function M.on_click(sub: SubState)
	if sub.active then
		pcall(shell.process.spawn_detached, { "omarchy-capture-screenrecording", "--stop-recording" })
		sub.active = false
		sub.mic_active = false
		sub.mic_level = 0
	else
		pcall(shell.process.spawn_detached, { "omarchy-capture-screenrecording" })
	end
end

function M.on_event(sub: SubState, topic: string, payload: any)
	if topic == "pipewire.changed" then
		if sub.active then
			if payload ~= nil then
				apply_peak_payload(sub, payload)
			else
				poll_mic_peak(sub)
			end
		end
	end
end

return M
