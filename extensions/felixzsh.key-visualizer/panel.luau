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

function M.render(state: any, _panelCtx: PanelCtx): ViewNode
	local lingerSecs = math.floor(state.config.lingerMs / 1000 + 0.5)

	local lingerRowChildren: { ViewNode } = {
		ui.number_field({
			key = "kv-linger-field",
			label = "Linger (seconds)",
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
				color = "popup.fg",
				opacity = 0.7,
			})
		)
	end

	local dpad = ui.row({
		key = "kv-dpad",
		gap = 4,
		align = "center",
	}, {
		ui.button({
			key = "kv-dpad-left",
			label = "←",
			tooltip = "Move left",
			flex = 1,
			on_press = ui.action("nudge", { dx = -1, dy = 0 }),
		}),
		ui.col({
			flex = 1,
			gap = 2,
		}, {
			ui.button({
				key = "kv-dpad-up",
				label = "↑",
				tooltip = "Move up",
				on_press = ui.action("nudge", { dx = 0, dy = -1 }),
			}),
			ui.button({
				key = "kv-dpad-down",
				label = "↓",
				tooltip = "Move down",
				on_press = ui.action("nudge", { dx = 0, dy = 1 }),
			}),
		}),
		ui.button({
			key = "kv-dpad-right",
			label = "→",
			tooltip = "Move right",
			flex = 1,
			on_press = ui.action("nudge", { dx = 1, dy = 0 }),
		}),
	})

	return ui.col({
		key = "kv-settings-panel",
		width = 250,
		padding = 12,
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
		ui.row({
			gap = 8,
			align = "center",
			justify = "space-between",
		}, {
			ui.text("Filter", { color = "popup.fg" }),
			ui.segmented({
				key = "kv-mode-segmented",
				selected = state.config.mode,
				options = MODE_OPTIONS,
				on_change = "set_mode",
			}),
		}),
		ui.dropdown({
			key = "kv-position-dropdown",
			label = "Position",
			selected = state.config.position,
			options = POSITION_OPTIONS,
			on_change = "set_position",
		}),
		dpad,
		ui.row({
			gap = 8,
			align = "center",
			justify = "space-between",
		}, lingerRowChildren),
		ui.number_field({
			key = "kv-history-field",
			label = "History (count)",
			value = state.config.historyCount,
			min = 1,
			max = 5,
			step = 1,
			on_change = "set_history_count",
			on_commit = "set_history_count",
		}),
	})
end

return M
