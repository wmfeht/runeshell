--!strict
-- Bar widget and popup panel ViewNode builders for runeshell.agents.

local LocalModels = require("local_models")
local Model = require("model")

type ProviderRecord = Model.ProviderRecord
type LocalModelsState = LocalModels.LocalModelsState
type InstalledModel = LocalModels.InstalledModel

export type AgentsState = {
	config: { [string]: any },
	usage_dir: string,
	order_path: string,
	local_dir: string,
	providers: { ProviderRecord },
	provider_order: { string },
	local_models: LocalModelsState,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	expanded_id: string?,
	focused_id: string?,
	hero_index: number,
	hero_has_rotated: boolean,
	hero_rotate_secs: number,
	show_percentage: boolean,
	hero_timer_id: string?,
	countdown_timer_id: string?,
	watch_ids: { string },
	providers_fingerprint: string,
	order_fingerprint: string,
	local_fingerprint: string,
	destroyed: boolean,
}

local Panel = {}

local function format_currency(amount: number, currency: string): string
	local prefix = if currency == "USD" or currency == "" then "$" else currency .. " "
	return string.format("%s%.2f", prefix, amount)
end

local function local_unit_status(m: InstalledModel, busy_kind: string?): (string, string)
	if busy_kind == "start" then
		return "Starting...", "warning"
	elseif busy_kind == "stop" then
		return "Stopping...", "warning"
	end
	if LocalModels.is_running_unit(m.unit, m.sub_state) then
		return "Running", "success"
	elseif m.unit == "active" or m.unit == "activating" then
		return "Starting...", "warning"
	elseif m.unit == "installing" then
		return "Installing...", "accent"
	elseif m.unit == "deactivating" then
		return "Stopping...", "warning"
	elseif m.unit == "removing" then
		return "Removing...", "warning"
	elseif m.unit == "failed" then
		return "Failed", "error"
	end
	return "Stopped", "muted"
end

function Panel.render_bar(state: AgentsState, monitor_ctx: any, now_ts: number): any
	local has_providers = #state.providers > 0
	local has_local = state.local_models.has_state
		and (#state.local_models.models > 0 or state.local_models.pending_setup ~= nil)

	if not has_providers and not has_local then
		return nil
	end

	local local_summary = LocalModels.summary_text(state.local_models)
	local tooltip = Model.format_tooltip(state.providers, local_summary, now_ts)

	local hero, _ = Model.select_hero(state.providers, state.hero_index, state.hero_has_rotated, now_ts)
	local glyph = if hero ~= nil then Model.provider_glyph(hero.id) else "󰒋"
	local pct_text: string? = nil
	local dot_color = "success"
	local accent_color: string? = nil

	if hero ~= nil then
		local eff_pct, eff_sev = Model.effective_provider_metrics(hero, now_ts)
		dot_color = Model.severity_color(eff_sev)
		if eff_sev == "critical" then
			accent_color = "urgent"
		elseif eff_sev == "error" then
			accent_color = "error"
		elseif eff_sev == "warning" then
			accent_color = "warning"
		end
		if state.show_percentage and eff_pct ~= nil then
			pct_text = string.format("%d%%", math.floor(eff_pct + 0.5))
		end
	else
		-- Local models only
		dot_color = if state.local_models.running_count > 0 then "success" else "muted"
	end

	local monitor_name = if type(monitor_ctx) == "table" then monitor_ctx.monitor_name else nil
	local on_press = ui.action("toggle_panel", { monitor = monitor_name })

	if type(monitor_ctx) == "table" and monitor_ctx.vertical == true then
		local v_children: { any } = {
			ui.icon({
				key = "agents_bar_icon",
				glyph = glyph,
				size = 14,
				color = accent_color or "bar.fg",
			}),
			ui.dot({
				key = "agents_bar_dot",
				diameter = 6,
				fill = dot_color,
			}),
		}
		return ui.col({
			key = "agents_bar_slot",
			align = "center",
			justify = "center",
			gap = 3,
			padding = { v = 4, h = 4 },
			radius = 4,
			bg = if state.panel_open then "accent.bg" else nil,
			hover_bg = "hover",
			tooltip = tooltip,
			on_press = on_press,
			on_middle_press = "refresh",
			on_secondary_press = "launch_default",
		}, v_children)
	end

	local children: { any } = {
		ui.icon({
			key = "agents_bar_icon",
			glyph = glyph,
			size = 14,
			color = accent_color or "bar.fg",
		}),
	}
	if pct_text ~= nil then
		table.insert(
			children,
			ui.text(pct_text, {
				key = "agents_bar_pct",
				font_size = 11,
				font_weight = "semibold",
				color = accent_color or "bar.fg",
			})
		)
	end
	table.insert(
		children,
		ui.dot({
			key = "agents_bar_dot",
			diameter = 6,
			fill = dot_color,
		})
	)

	return ui.row({
		key = "agents_bar_slot",
		align = "center",
		gap = 4,
		padding = { h = 6, v = 2 },
		radius = 4,
		bg = if state.panel_open then "accent.bg" else nil,
		hover_bg = "hover",
		tooltip = tooltip,
		on_press = on_press,
		on_middle_press = "refresh",
		on_secondary_press = "launch_default",
	}, children)
end

local function build_provider_card(
	state: AgentsState,
	p: ProviderRecord,
	idx: number,
	total: number,
	now_ts: number,
	row_width: number
): any
	local card_inner_w = math.max(140, row_width - 22)
	local expanded = state.expanded_id == p.id
	local focused = state.focused_id == p.id
	local border_color = if expanded or focused
		then "accent"
		elseif p.has_error then "error"
		else "border.muted"

	local title_items: { any } = {
		ui.icon({
			glyph = Model.provider_glyph(p.id),
			size = 14,
			color = if p.has_error then "error" else "accent",
		}),
		ui.text(p.name, {
			font_size = 13,
			font_weight = "semibold",
			color = "text.strong",
		}),
	}

	if p.tier_label ~= "" then
		table.insert(
			title_items,
			ui.box({
				padding = { h = 5, v = 1 },
				radius = 4,
				bg = "accent.bg",
			}, {
				ui.text(p.tier_label, {
					font_size = 10,
					font_weight = "medium",
					color = "accent.fg",
				}),
			})
		)
	end

	local header_left_children: { any } = {
		ui.row({ align = "center", gap = 6 }, title_items),
	}

	if p.account_name ~= "" then
		table.insert(
			header_left_children,
			ui.text(p.account_name, {
				key = "account_badge_" .. p.id,
				font_size = 10,
				color = "text.muted",
				ellipsize = true,
			})
		)
	end

	local header_row = ui.row({
		width = card_inner_w,
		align = "center",
		justify = "space-between",
		gap = 6,
	}, {
		ui.col({
			key = "provider_toggle_" .. p.id,
			flex = 1,
			min_width = 0,
			gap = 2,
			on_press = ui.action("toggle_expand", { id = p.id }),
		}, header_left_children),
		ui.row({ align = "center", gap = 2 }, {
			ui.button({
				key = "move_up_" .. p.id,
				label = "↑",
				variant = "ghost",
				disabled = idx <= 1,
				tooltip = "Move provider up",
				on_press = ui.action("move_provider", { id = p.id, delta = -1 }),
			}),
			ui.button({
				key = "move_down_" .. p.id,
				label = "↓",
				variant = "ghost",
				disabled = idx >= total,
				tooltip = "Move provider down",
				on_press = ui.action("move_provider", { id = p.id, delta = 1 }),
			}),
		}),
	})

	local card_children: { any } = { header_row }

	-- Error / auth callout (Sign in button restricted to providers supported by omarchy-agent-account-add)
	if p.has_error or p.usage_status_text ~= "" or p.auth_help_text ~= "" then
		local callout_lines: { any } = {}
		if p.usage_status_text ~= "" then
			table.insert(
				callout_lines,
				ui.text(p.usage_status_text, {
					font_size = 11,
					font_weight = "semibold",
					color = if p.has_error then "error" else "warning",
				})
			)
		end
		if p.auth_help_text ~= "" then
			table.insert(
				callout_lines,
				ui.text(p.auth_help_text, {
					font_size = 10,
					color = "text.muted",
					wrap = true,
				})
			)
		end
		local callout_children: { any } = {
			ui.col({ flex = 1, min_width = 0, gap = 2 }, callout_lines),
		}
		if Model.supports_sign_in(p.id) then
			table.insert(
				callout_children,
				ui.button({
					key = "reauth_" .. p.id,
					label = "Sign in",
					variant = "primary",
					on_press = ui.action("account_reauth", { id = p.id }),
				})
			)
		end
		table.insert(
			card_children,
			ui.row({
				key = "auth_callout_" .. p.id,
				width = card_inner_w,
				align = "center",
				justify = "space-between",
				gap = 8,
				padding = { h = 8, v = 6 },
				radius = 6,
				bg = "urgent.bg",
				border_color = if p.has_error then "error" else "warning",
				border_width = 1,
			}, callout_children)
		)
	end

	-- Rate-limit windows (expired reset windows zero out cleanly)
	for lim_idx, lim in ipairs(p.limits) do
		local eff_pct, eff_frac, countdown = Model.effective_limit(lim, now_ts)
		local pct_rounded = math.floor(eff_pct + 0.5)
		local right_text = if countdown ~= nil
			then string.format("%d%% · %s", pct_rounded, countdown)
			else string.format("%d%%", pct_rounded)
		local bar_color = Model.limit_color(eff_pct)

		table.insert(
			card_children,
			ui.col({
				key = "limit_row_" .. p.id .. "_" .. tostring(lim_idx),
				width = card_inner_w,
				gap = 3,
			}, {
				ui.row({ width = card_inner_w, align = "center", justify = "space-between", gap = 6 }, {
					ui.text(lim.label, {
						font_size = 11,
						color = "text.base",
						ellipsize = true,
					}),
					ui.text(right_text, {
						font_size = 11,
						font_weight = "medium",
						color = if eff_pct >= 75 then bar_color else "text.muted",
					}),
				}),
				ui.progress({
					key = "limit_bar_" .. p.id .. "_" .. tostring(lim_idx),
					width = card_inner_w,
					fraction = eff_frac,
					height = 6,
					color = bar_color,
					track_color = "surface.deep",
				}),
			})
		)
	end

	-- Prepaid balance / spend summary (narrowed to locals for --!strict safety)
	local bal = p.balance
	local spend = p.spend
	if bal ~= nil then
		local bal_text = "Balance: " .. format_currency(bal.remaining, bal.currency)
		table.insert(
			card_children,
			ui.text(bal_text, {
				key = "balance_" .. p.id,
				font_size = 11,
				color = "text.muted",
			})
		)
	elseif spend ~= nil then
		local spend_text = if spend.cap > 0
			then string.format(
				"Spend: %s / %s",
				format_currency(spend.amount, spend.currency),
				format_currency(spend.cap, spend.currency)
			)
			else "Spend: " .. format_currency(spend.amount, spend.currency)
		table.insert(
			card_children,
			ui.text(spend_text, {
				key = "spend_" .. p.id,
				font_size = 11,
				color = "text.muted",
			})
		)
	end

	-- Expandable provider actions
	if expanded then
		table.insert(card_children, ui.separator({ width = card_inner_w }))

		if #p.accounts > 0 then
			local acc_rows: { any } = {}
			for _, acc in ipairs(p.accounts) do
				local acc_label = if acc.email ~= "" then acc.email else acc.label
				local acc_buttons: { any } = {}
				if not acc.active then
					table.insert(
						acc_buttons,
						ui.button({
							key = "switch_acc_" .. p.id .. "_" .. acc.id,
							label = "Switch",
							variant = "ghost",
							on_press = ui.action("account_use", { id = p.id, account_id = acc.id }),
						})
					)
				end
				table.insert(
					acc_buttons,
					ui.button({
						key = "remove_acc_" .. p.id .. "_" .. acc.id,
						label = "Remove",
						variant = "danger",
						on_press = ui.action("account_remove", { id = p.id, account_id = acc.id }),
					})
				)
				table.insert(
					acc_rows,
					ui.row({
						key = "acc_row_" .. p.id .. "_" .. acc.id,
						width = card_inner_w,
						align = "center",
						justify = "space-between",
						gap = 6,
					}, {
						ui.row({ align = "center", gap = 4, flex = 1, min_width = 0 }, {
							ui.dot({
								diameter = 6,
								fill = if acc.active then "success" else "border.muted",
							}),
							ui.text(acc_label, {
								font_size = 11,
								font_weight = if acc.active then "semibold" else "normal",
								color = if acc.active then "text.strong" else "text.muted",
								ellipsize = true,
							}),
						}),
						ui.row({ align = "center", gap = 4 }, acc_buttons),
					})
				)
			end
			table.insert(card_children, ui.col({ width = card_inner_w, gap = 4 }, acc_rows))
		end

		local action_buttons: { any } = {
			ui.button({
				key = "launch_agent_" .. p.id,
				label = "Launch",
				variant = "primary",
				on_press = ui.action("launch_agent", { id = p.id }),
			}),
		}
		if Model.supports_sign_in(p.id) then
			table.insert(
				action_buttons,
				ui.button({
					key = "add_account_" .. p.id,
					label = "Add account",
					variant = "default",
					on_press = ui.action("account_add", { id = p.id }),
				})
			)
		end
		table.insert(
			action_buttons,
			ui.button({
				key = "remove_account_" .. p.id,
				label = "Remove",
				variant = "danger",
				on_press = ui.action("account_remove", { id = p.id }),
			})
		)

		table.insert(
			card_children,
			ui.row({
				key = "provider_actions_" .. p.id,
				align = "center",
				gap = 6,
			}, action_buttons)
		)
	end

	return ui.col({
		key = "provider_card_" .. p.id,
		width = row_width,
		padding = 10,
		gap = 6,
		radius = 8,
		bg = if expanded then "surface.raised" else "surface.card",
		border_color = border_color,
		border_width = 1,
	}, card_children)
end

local function build_local_models_section(state: AgentsState, row_width: number): any?
	local lm = state.local_models
	if not lm.has_state then
		return nil
	end

	local active_name = lm.active_model_name
	local status_label = if active_name ~= nil then "Running · " .. active_name else "Stopped"
	local status_color = if active_name ~= nil then "success" else "text.muted"

	local section_children: { any } = {
		ui.section_header({
			width = row_width,
			title = "Local Models",
			trailing = ui.text(status_label, {
				key = "local_models_status",
				font_size = 10,
				font_weight = "semibold",
				color = status_color,
			}),
		}),
	}

	local vram_total = lm.vram_total_gib
	local vram_free = lm.vram_free_gib
	if vram_total ~= nil and vram_free ~= nil then
		table.insert(
			section_children,
			ui.text(string.format("VRAM: %.1f / %.1f GiB free", vram_free, vram_total), {
				font_size = 10,
				color = "text.muted",
			})
		)
	end

	-- Pending setup row if not yet reflected in status.json
	local pending = lm.pending_setup
	if pending ~= nil and lm.models_by_recipe[pending] == nil then
		table.insert(
			section_children,
			ui.row({
				key = "local_setup_pending_" .. pending,
				width = row_width,
				align = "center",
				justify = "space-between",
				padding = 8,
				radius = 6,
				bg = "surface.card",
				border_color = "accent",
				border_width = 1,
			}, {
				ui.col({ flex = 1, min_width = 0, gap = 2 }, {
					ui.text(pending, { font_size = 12, font_weight = "semibold", ellipsize = true }),
					ui.text("Setting up...", { font_size = 10, color = "accent" }),
				}),
				ui.dot({ diameter = 6, fill = "accent" }),
			})
		)
	end

	-- Queued setups waiting behind pending setup
	for _, queued_recipe in ipairs(lm.setup_queue) do
		if lm.models_by_recipe[queued_recipe] == nil then
			table.insert(
				section_children,
				ui.row({
					key = "local_setup_queued_" .. queued_recipe,
					width = row_width,
					align = "center",
					justify = "space-between",
					padding = 8,
					radius = 6,
					bg = "surface.card",
					border_color = "border.muted",
					border_width = 1,
				}, {
					ui.col({ flex = 1, min_width = 0, gap = 2 }, {
						ui.text(queued_recipe, { font_size = 12, font_weight = "medium", ellipsize = true }),
						ui.text("Queued", { font_size = 10, color = "text.muted" }),
					}),
					ui.dot({ diameter = 6, fill = "warning" }),
				})
			)
		end
	end

	-- Installed coding models from status.json
	for _, m in ipairs(lm.models) do
		local busy_kind = lm.busy_recipes[m.recipe]
		local unit_label, unit_color = local_unit_status(m, busy_kind)
		local is_running = LocalModels.is_running_unit(m.unit, m.sub_state)
		local is_busy = busy_kind ~= nil
			or m.unit == "installing"
			or m.unit == "activating"
			or m.unit == "deactivating"
			or m.unit == "removing"
			or pending == m.recipe

		local actions: { any } = {}
		if is_running then
			table.insert(
				actions,
				ui.button({
					key = "local_open_" .. m.recipe,
					label = "Use",
					variant = "primary",
					on_press = ui.action("local_open", { recipe = m.recipe }),
				})
			)
			table.insert(
				actions,
				ui.button({
					key = "local_stop_" .. m.recipe,
					label = "Stop",
					variant = "danger",
					disabled = is_busy,
					on_press = ui.action("local_stop", { recipe = m.recipe }),
				})
			)
		else
			table.insert(
				actions,
				ui.button({
					key = "local_start_" .. m.recipe,
					label = "Start",
					variant = "default",
					disabled = is_busy or not m.fits,
					on_press = ui.action("local_start", { recipe = m.recipe }),
				})
			)
			table.insert(
				actions,
				ui.button({
					key = "local_use_" .. m.recipe,
					label = "Use",
					variant = "primary",
					disabled = is_busy,
					on_press = ui.action("local_use", { recipe = m.recipe }),
				})
			)
		end

		local info_children: { any } = {
			ui.row({ align = "center", gap = 6 }, {
				ui.dot({ diameter = 6, fill = unit_color }),
				ui.text(m.name, {
					font_size = 12,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
			}),
			ui.text(unit_label, {
				font_size = 10,
				color = unit_color,
			}),
		}
		if m.error ~= "" then
			table.insert(
				info_children,
				ui.text(m.error, { font_size = 10, color = "error", wrap = true })
			)
		end

		table.insert(
			section_children,
			ui.row({
				key = "local_model_" .. m.recipe,
				width = row_width,
				align = "center",
				justify = "space-between",
				gap = 8,
				padding = 8,
				radius = 6,
				bg = if is_running then "surface.raised" else "surface.card",
				border_color = if is_running then "success" else "border.muted",
				border_width = 1,
			}, {
				ui.col({ flex = 1, min_width = 0, gap = 2 }, info_children),
				ui.row({ align = "center", gap = 4 }, actions),
			})
		)
	end

	-- Available catalog text models from list.json
	local available = LocalModels.available_text_recipes(lm)
	local max_catalog = math.min(#available, 4)
	if max_catalog > 0 then
		table.insert(
			section_children,
			ui.text("Available to install", {
				font_size = 10,
				font_weight = "semibold",
				color = "text.muted",
			})
		)
		for i = 1, max_catalog do
			local r = available[i]
			local is_pending = pending == r.id
			local mem_gib = r.memory_gib
			local sub = if mem_gib ~= nil then string.format("%.0f GiB", mem_gib) else r.vendor
			table.insert(
				section_children,
				ui.row({
					key = "local_recipe_" .. r.id,
					width = row_width,
					align = "center",
					justify = "space-between",
					gap = 8,
					padding = { h = 8, v = 6 },
					radius = 6,
					bg = "surface.card",
					border_color = "border.muted",
					border_width = 1,
				}, {
					ui.col({ flex = 1, min_width = 0, gap = 1 }, {
						ui.text(r.name, { font_size = 11, font_weight = "medium", ellipsize = true }),
						ui.text(sub, { font_size = 10, color = "text.muted" }),
					}),
					ui.button({
						key = "local_setup_" .. r.id,
						label = if is_pending then "Setting up..." else "Use",
						variant = "ghost",
						disabled = is_pending,
						on_press = ui.action("local_use", { recipe = r.id }),
					}),
				})
			)
		end
	end

	-- Paired, online, active text models from network.json
	for _, nm in ipairs(lm.network_models) do
		table.insert(
			section_children,
			ui.row({
				key = "network_model_" .. nm.id,
				width = row_width,
				align = "center",
				justify = "space-between",
				gap = 8,
				padding = { h = 8, v = 6 },
				radius = 6,
				bg = "surface.card",
				border_color = "border.muted",
				border_width = 1,
			}, {
				ui.col({ flex = 1, min_width = 0, gap = 1 }, {
					ui.text(nm.name, { font_size = 11, font_weight = "medium", ellipsize = true }),
					ui.text(nm.host .. " · " .. nm.unit, {
						font_size = 10,
						color = "success",
						ellipsize = true,
					}),
				}),
				ui.button({
					key = "network_use_" .. nm.id,
					label = "Use",
					variant = "ghost",
					on_press = ui.action("local_open", { recipe = nm.id }),
				}),
			})
		)
	end

	table.insert(
		section_children,
		ui.row({ width = row_width, justify = "end" }, {
			ui.button({
				key = "local_sync_launchers_btn",
				label = "Sync launchers",
				variant = "ghost",
				on_press = "local_sync_launchers",
			}),
		})
	)

	return ui.col({
		key = "local_models_section",
		width = row_width,
		gap = 6,
	}, section_children)
end

function Panel.render_panel(state: AgentsState, panel_ctx: any, now_ts: number): any
	local raw_width = if type(panel_ctx) == "table" and type(panel_ctx.width) == "number" and panel_ctx.width > 0
		then panel_ctx.width
		else 332
	local inner_width = math.max(240, raw_width)
	local raw_max_h = if type(panel_ctx) == "table"
			and type(panel_ctx.max_height) == "number"
			and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 560
	local scroll_max_h = math.max(200, raw_max_h - 92)
	local row_width = math.max(180, inner_width - 16)

	local subtitle_parts: { string } = {}
	if #state.providers == 1 then
		table.insert(subtitle_parts, "1 provider")
	elseif #state.providers > 1 then
		table.insert(subtitle_parts, string.format("%d providers", #state.providers))
	end
	if state.local_models.has_state then
		if state.local_models.running_count > 0 then
			table.insert(subtitle_parts, string.format("%d local running", state.local_models.running_count))
		elseif #state.local_models.models > 0 then
			table.insert(subtitle_parts, string.format("%d local installed", #state.local_models.models))
		end
	end
	local subtitle = if #subtitle_parts > 0 then table.concat(subtitle_parts, " · ") else "No active providers"

	local body_children: { any } = {}
	for idx, p in ipairs(state.providers) do
		table.insert(body_children, build_provider_card(state, p, idx, #state.providers, now_ts, row_width))
	end

	local local_section = build_local_models_section(state, row_width)
	if local_section ~= nil then
		if #body_children > 0 then
			table.insert(body_children, ui.separator({ width = row_width }))
		end
		table.insert(body_children, local_section)
	end

	if #body_children == 0 then
		table.insert(
			body_children,
			ui.col({
				key = "agents_empty_state",
				width = row_width,
				align = "center",
				padding = 16,
				gap = 8,
				radius = 8,
				bg = "surface.card",
			}, {
				ui.text("No active AI agents found", {
					font_size = 12,
					color = "text.muted",
				}),
				ui.button({
					key = "agents_empty_refresh",
					label = "Refresh usage",
					variant = "primary",
					on_press = "refresh",
				}),
			})
		)
	end

	return ui.col({
		key = "agents_panel_root",
		width = inner_width,
		gap = 10,
		on_key = "panel_key",
	}, {
		ui.panel_hero({
			key = "agents_panel_header",
			width = inner_width,
			icon = "󱚣",
			icon_size = 22,
			title = "AI Agents",
			subtitle = subtitle,
			trailing = ui.button({
				key = "agents_refresh_btn",
				icon = "󰑐",
				label = "Refresh",
				variant = "ghost",
				on_press = "refresh",
			}),
		}),
		ui.separator({ width = inner_width }),
		ui.scroll({
			key = "agents_panel_scroll",
			width = inner_width,
			axis = "vertical",
			max_height = scroll_max_h,
			clip = true,
			padding = { right = 16, bottom = 4 },
			gap = 8,
		}, body_children),
	})
end

return Panel
