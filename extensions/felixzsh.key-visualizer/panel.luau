--!strict
-- Declarative 250px KeyboardPanel settings menu for Key Visualizer.

local M = {}

local POSITION_OPTIONS = {
	{ value = "top-left", label = "Top left" },
	{ value = "top-center", label = "Top center" },
	{ value = "top-right", label = "Top right" },
	{ value = "bottom-left", label = "Bottom left" },
	{ value = "bottom-center", label = "Bottom center" },
	{ value = "bottom-right", label = "Bottom right" },
}

local MODE_OPTIONS = {
	{ value = "all", label = "All keys" },
	{ value = "bindings", label = "Bindings" },
}

function M.render(state: any, panelCtx: PanelCtx): ViewNode
	local ctx_any: any = panelCtx
	local panel_width = if type(ctx_any) == "table" and type(ctx_any.width) == "number" and ctx_any.width > 0
		then ctx_any.width
		else 250
	local font_scale = if type(ctx_any) == "table" and type(ctx_any.font_scale) == "number" and ctx_any.font_scale > 0
		then ctx_any.font_scale
		else 1.0

	local lingerSecs = math.floor(state.config.lingerMs / 1000 + 0.5)
	local stepper_w = math.min(panel_width, math.max(114, math.ceil(114 * font_scale)))

	local lingerRowChildren: { ViewNode } = {
		ui.number_field({
			key = "kv-linger-field",
			width = stepper_w,
			value = lingerSecs,
			min = 0,
			max = 10,
			step = 1,
			on_change = "set_linger_secs",
			on_commit = "set_linger_secs",
		}),
	}
	if state.config.lingerMs == 0 then
		table.insert(
			lingerRowChildren,
			ui.text("never hide", {
				key = "kv-never-hide",
				font_size = 12,
				color = "muted",
			})
		)
	end

	-- Filter row: keep inline when both label and segmented options fit comfortably without
	-- truncation; fall back to a stacked caption + full-width segmented control on narrow widths.
	local filter_gap = 8
	local filter_label_reserve = math.ceil(52 * font_scale)
	local avail_seg_w = panel_width - filter_label_reserve - filter_gap
	local min_inline_seg_w = math.ceil(162 * font_scale)
	local filter_section: ViewNode
	if avail_seg_w >= min_inline_seg_w then
		local seg_w = math.min(avail_seg_w, math.ceil(196 * font_scale))
		filter_section = ui.row({
			key = "kv-filter-row",
			width = panel_width,
			gap = filter_gap,
			align = "center",
			justify = "space-between",
		}, {
			ui.text("Filter", { color = "popup.fg" }),
			ui.segmented({
				key = "kv-mode-segmented",
				width = seg_w,
				selected = state.config.mode,
				options = MODE_OPTIONS,
				on_change = "set_mode",
			}),
		})
	else
		filter_section = ui.col({
			key = "kv-filter-row",
			width = panel_width,
			gap = 4,
		}, {
			ui.text("Filter", {
				font_size = 11.5,
				font_weight = "medium",
				color = "muted",
			}),
			ui.segmented({
				key = "kv-mode-segmented",
				width = panel_width,
				selected = state.config.mode,
				options = MODE_OPTIONS,
				on_change = "set_mode",
			}),
		})
	end

	-- Compact centered directional arrow pad (`←`, `↑`/`↓`, `→`) with centered glyphs.
	local pad_btn_w = 36
	local pad_side_h = 36
	local pad_vert_h = 26
	local dpad = ui.row({
		key = "kv-dpad",
		width = panel_width,
		gap = 6,
		align = "center",
		justify = "center",
	}, {
		ui.button({
			key = "kv-dpad-left",
			label = "←",
			tooltip = "Move left",
			width = pad_btn_w,
			height = pad_side_h,
			padding = { h = 2 },
			justify = "center",
			on_press = ui.action("nudge", { dx = -1, dy = 0 }),
		}),
		ui.col({
			width = pad_btn_w,
			gap = 4,
			align = "center",
		}, {
			ui.button({
				key = "kv-dpad-up",
				label = "↑",
				tooltip = "Move up",
				width = pad_btn_w,
				height = pad_vert_h,
				padding = { h = 2 },
				justify = "center",
				on_press = ui.action("nudge", { dx = 0, dy = -1 }),
			}),
			ui.button({
				key = "kv-dpad-down",
				label = "↓",
				tooltip = "Move down",
				width = pad_btn_w,
				height = pad_vert_h,
				padding = { h = 2 },
				justify = "center",
				on_press = ui.action("nudge", { dx = 0, dy = 1 }),
			}),
		}),
		ui.button({
			key = "kv-dpad-right",
			label = "→",
			tooltip = "Move right",
			width = pad_btn_w,
			height = pad_side_h,
			padding = { h = 2 },
			justify = "center",
			on_press = ui.action("nudge", { dx = 1, dy = 0 }),
		}),
	})

	-- Linger & History follow Omarchy Panel.qml: caption label above the stepper so the full
	-- label never truncates and "never hide" sits cleanly beside the Linger stepper at 0s.
	local linger_section = ui.col({
		key = "kv-linger-section",
		width = panel_width,
		gap = 4,
	}, {
		ui.text("Linger (seconds)", {
			key = "kv-linger-label",
			font_size = 11.5,
			font_weight = "medium",
			color = "muted",
		}),
		ui.row({
			key = "kv-linger-row",
			width = panel_width,
			gap = 8,
			align = "center",
			justify = "space-between",
		}, lingerRowChildren),
	})

	local history_section = ui.col({
		key = "kv-history-section",
		width = panel_width,
		gap = 4,
	}, {
		ui.text("History (count)", {
			key = "kv-history-label",
			font_size = 11.5,
			font_weight = "medium",
			color = "muted",
		}),
		ui.number_field({
			key = "kv-history-field",
			width = stepper_w,
			value = state.config.historyCount,
			min = 1,
			max = 5,
			step = 1,
			on_change = "set_history_count",
			on_commit = "set_history_count",
		}),
	})

	return ui.col({
		key = "kv-settings-panel",
		width = panel_width,
		gap = 12,
	}, {
		ui.toggle({
			key = "kv-show-keys",
			label = "Show keys",
			checked = not state.paused,
			on_change = "toggle_show_keys",
		}),
		ui.toggle({
			key = "kv-combo-mode",
			label = "Combo mode",
			checked = state.config.comboMode == true,
			on_change = "toggle_combo_mode",
		}),
		filter_section,
		ui.dropdown({
			key = "kv-position-dropdown",
			label = "Position",
			selected = state.config.position,
			options = POSITION_OPTIONS,
			on_change = "set_position",
		}),
		dpad,
		linger_section,
		history_section,
	})
end

return M
