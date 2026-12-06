--!strict
-- omarchy.mv7plus panel builder (WI-20B)

export type Mv7DspState = {
	muted: boolean,
	mode: string, -- "auto" | "manual"
	gain: number, -- 0..36 step 0.5 dB
	tone: number, -- -100..+100
	hpf: string, -- "off" | "75" | "150"
	denoiser: boolean,
	popper_stopper: boolean,
	limiter: boolean,
	compressor: string, -- "off" | "light" | "medium" | "heavy"
	reverb_enabled: boolean,
	reverb_type: string, -- "plate" | "hall" | "studio"
	reverb_intensity: number, -- 0..100
	reverb_monitor: boolean,
	monitor_mic_level: number, -- 0..100
	monitor_playback_level: number, -- 0..100
}

export type Mv7State = {
	config: { [string]: any },
	connected: boolean,
	node_id: number?,
	device_name: string,
	dsp: Mv7DspState,
	permission_error: boolean,
	error_message: string?,
	panel_open: boolean,
	focused_control_idx: number,
	queue_busy: boolean,
	pending_queue: { { key: string, args: { string } } },
	slider_timers: { [string]: string },
	slider_pending: { [string]: { args: { string }, sig: string } },
	last_written_slider: { [string]: string },
}

local Panel = {}

Panel.GLYPH_LIVE = ""
Panel.GLYPH_MUTED = ""

Panel.FOCUS_CONTROLS = {
	"gain",
	"tone",
	"hpf",
	"denoiser",
	"popper_stopper",
	"limiter",
	"compressor",
	"reverb",
	"reverb_intensity",
	"monitor_mic",
	"monitor_playback",
}

local function format_gain(gain: number): string
	local rounded = math.floor(gain * 2 + 0.5) / 2
	if rounded == math.floor(rounded) then
		return string.format("%d", math.floor(rounded))
	end
	return string.format("%.1f", rounded)
end

function Panel.status_summary(dsp: Mv7DspState): string
	if dsp.muted then
		return "Muted"
	elseif dsp.mode == "auto" then
		return "Auto Level"
	end
	return string.format("Manual · %s dB", format_gain(dsp.gain))
end

function Panel.render(state: Mv7State, panel_ctx: any): any
	if not state.connected then
		return nil
	end

	local dsp = state.dsp
	local panel_width = if panel_ctx and panel_ctx.width and panel_ctx.width > 0 then panel_ctx.width else 380
	local glyph = if dsp.muted then Panel.GLYPH_MUTED else Panel.GLYPH_LIVE
	local focused_name = Panel.FOCUS_CONTROLS[state.focused_control_idx] or ""

	local children: { any } = {
		ui.panel_hero({
			key = "mv7_hero",
			icon = glyph,
			icon_size = 24,
			title = state.device_name,
			subtitle = Panel.status_summary(dsp),
			color = if dsp.muted then "urgent" else nil,
			trailing = ui.toggle({
				key = "mv7_mute_toggle",
				label = if dsp.muted then "Muted" else "Live",
				checked = not dsp.muted,
				on_change = "toggle_mute",
			}),
		}),
	}

	if state.permission_error then
		table.insert(
			children,
			ui.col({
				key = "mv7_permission_hint",
				padding = 10,
				gap = 6,
				bg = "urgent.bg",
				border_color = "urgent",
				border_width = 1,
				radius = 4,
			}, {
				ui.text("USB HID permission denied", { font_size = 12, font_weight = "semibold" }),
				ui.text(
					state.error_message
						or "Install the udev rule for Shure MV7+ (VID 14ed) and replug the microphone.",
					{ font_size = 10, wrap = true }
				),
				ui.button({
					key = "mv7_retry_btn",
					label = "Retry",
					variant = "primary",
					on_press = "refresh",
				}),
			})
		)
	end

	-- Auto / Manual mode segmented control
	table.insert(
		children,
		ui.segmented({
			key = "mv7_mode_segmented",
			selected = dsp.mode,
			options = {
				{ value = "auto", label = "Auto" },
				{ value = "manual", label = "Manual" },
			},
			on_change = "set_mode",
		})
	)

	-- Gain (0-36 dB, 0.5 step)
	table.insert(
		children,
		ui.slider({
			key = "mv7_gain_slider",
			label = "Gain",
			min = 0,
			max = 36,
			step = 0.5,
			unit = " dB",
			value = math.clamp(dsp.gain, 0, 36),
			disabled = (dsp.mode == "auto"),
			border_color = if focused_name == "gain" then "accent" else nil,
			border_width = if focused_name == "gain" then 1 else nil,
			on_change = "gain_change",
			on_commit = "gain_commit",
		})
	)

	-- Tone (-100..+100)
	table.insert(
		children,
		ui.slider({
			key = "mv7_tone_slider",
			label = "Tone",
			min = -100,
			max = 100,
			step = 1,
			value = math.clamp(dsp.tone, -100, 100),
			ticks = {
				{ value = -100, label = "Dark" },
				{ value = 0, label = "Natural" },
				{ value = 100, label = "Bright" },
			},
			border_color = if focused_name == "tone" then "accent" else nil,
			border_width = if focused_name == "tone" then 1 else nil,
			on_change = "tone_change",
			on_commit = "tone_commit",
		})
	)

	-- High-Pass Filter dropdown (Off / 75 Hz / 150 Hz)
	table.insert(
		children,
		ui.dropdown({
			key = "mv7_hpf_dropdown",
			label = "High-Pass Filter",
			selected = dsp.hpf,
			options = {
				{ value = "off", label = "Off" },
				{ value = "75", label = "75 Hz" },
				{ value = "150", label = "150 Hz" },
			},
			on_change = "set_hpf",
		})
	)

	-- DSP Processing section
	table.insert(children, ui.section_header({ title = "DSP Processing" }))
	table.insert(
		children,
		ui.toggle({
			key = "mv7_denoiser_toggle",
			label = "Denoiser",
			checked = dsp.denoiser,
			on_change = "toggle_denoiser",
		})
	)
	table.insert(
		children,
		ui.toggle({
			key = "mv7_popper_toggle",
			label = "Popper Stopper",
			checked = dsp.popper_stopper,
			on_change = "toggle_popper_stopper",
		})
	)
	table.insert(
		children,
		ui.toggle({
			key = "mv7_limiter_toggle",
			label = "Limiter",
			checked = dsp.limiter,
			on_change = "toggle_limiter",
		})
	)

	table.insert(children, ui.text("Compressor", { font_size = 11, opacity = 0.75 }))
	table.insert(
		children,
		ui.segmented({
			key = "mv7_compressor_segmented",
			selected = dsp.compressor,
			options = {
				{ value = "off", label = "Off" },
				{ value = "light", label = "Light" },
				{ value = "medium", label = "Medium" },
				{ value = "heavy", label = "Heavy" },
			},
			on_change = "set_compressor",
		})
	)

	-- Reverb section
	table.insert(children, ui.separator())
	table.insert(
		children,
		ui.toggle({
			key = "mv7_reverb_toggle",
			label = "Reverb",
			checked = dsp.reverb_enabled,
			on_change = "toggle_reverb",
		})
	)
	table.insert(
		children,
		ui.segmented({
			key = "mv7_reverb_type_segmented",
			selected = dsp.reverb_type,
			disabled = not dsp.reverb_enabled,
			options = {
				{ value = "plate", label = "Plate" },
				{ value = "hall", label = "Hall" },
				{ value = "studio", label = "Studio" },
			},
			on_change = "set_reverb_type",
		})
	)
	table.insert(
		children,
		ui.slider({
			key = "mv7_reverb_intensity_slider",
			label = "Reverb Intensity",
			min = 0,
			max = 100,
			step = 1,
			unit = "%",
			value = math.clamp(dsp.reverb_intensity, 0, 100),
			disabled = not dsp.reverb_enabled,
			on_change = "reverb_intensity_change",
			on_commit = "reverb_intensity_commit",
		})
	)
	table.insert(
		children,
		ui.toggle({
			key = "mv7_reverb_monitor_toggle",
			label = "Monitor Reverb",
			checked = dsp.reverb_monitor,
			disabled = not dsp.reverb_enabled,
			on_change = "toggle_reverb_monitor",
		})
	)

	-- Headphone Monitor Mix section
	table.insert(children, ui.section_header({ title = "Headphone Monitor Mix" }))
	table.insert(
		children,
		ui.slider({
			key = "mv7_monitor_mic_slider",
			label = "Mic Level",
			min = 0,
			max = 100,
			step = 1,
			unit = "%",
			value = math.clamp(dsp.monitor_mic_level, 0, 100),
			on_change = "monitor_mic_change",
			on_commit = "monitor_mic_commit",
		})
	)
	table.insert(
		children,
		ui.slider({
			key = "mv7_monitor_playback_slider",
			label = "Playback Level",
			min = 0,
			max = 100,
			step = 1,
			unit = "%",
			value = math.clamp(dsp.monitor_playback_level, 0, 100),
			on_change = "monitor_playback_change",
			on_commit = "monitor_playback_commit",
		})
	)

	-- Presets row
	table.insert(children, ui.separator())
	table.insert(
		children,
		ui.row({ key = "mv7_presets_row", justify = "space-between", gap = 8 }, {
			ui.button({
				key = "mv7_preset_neutral",
				label = "Neutral",
				flex = 1,
				on_press = ui.action("apply_preset", { preset = "neutral" }),
			}),
			ui.button({
				key = "mv7_preset_factory",
				label = "Factory",
				flex = 1,
				on_press = ui.action("apply_preset", { preset = "factory" }),
			}),
		})
	)

	return ui.col({
		key = "mv7_panel_root",
		width = panel_width,
		max_height = 840,
		padding = 14,
		gap = 8,
		bg = "popup.bg",
		on_key = "panel_key",
	}, children)
end

return Panel
