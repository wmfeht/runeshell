--!strict
-- runeshell.agents first-party extension entrypoint.
-- Replaces omarchy.agents + omarchy.local-models with a native, event-driven
-- RuneShell bar widget and popup panel.

local Json = require("json")
local LocalModels = require("local_models")
local Model = require("model")
local Panel = require("panel")

type AgentsState = Panel.AgentsState
type ProviderRecord = Model.ProviderRecord

local M = {}

local EXT_ID = "runeshell.agents"
local TOPIC_USAGE_WATCH = "agents.usage_changed"
local TOPIC_ORDER_WATCH = "agents.order_changed"
local TOPIC_LOCAL_WATCH = "agents.local_changed"
local TOPIC_HERO_ROTATE = "agents.hero_rotate"
local TOPIC_COUNTDOWN_TICK = "agents.countdown_tick"

local COUNTDOWN_TICK_MS = 30000
local DEFAULT_HERO_ROTATE_SECS = 60

local function is_safe_abs_dir(path: any): boolean
	if type(path) ~= "string" then
		return false
	end
	local len = #path
	if len < 2 or len > 1024 then
		return false
	end
	if string.sub(path, 1, 1) ~= "/" then
		return false
	end
	if string.find(path, "\0", 1, true) ~= nil then
		return false
	end
	if string.find(path, "/../", 1, true) ~= nil or string.sub(path, -3) == "/.." then
		return false
	end
	return true
end

local function resolve_state_paths(): (string, string, string)
	local ok, xdg = pcall(shell.fs.xdg_paths)
	local state_home = ""
	if ok and type(xdg) == "table" then
		if type(xdg.state_home) == "string" and xdg.state_home ~= "" then
			state_home = xdg.state_home
		elseif type(xdg.home) == "string" and xdg.home ~= "" then
			state_home = xdg.home .. "/.local/state"
		end
	end
	if not is_safe_abs_dir(state_home) then
		state_home = "/tmp/runeshell-state"
	end
	local usage_dir = state_home .. "/omarchy/agents/usage"
	local order_path = state_home .. "/omarchy/agents/order.json"
	local local_dir = state_home .. "/omarchy/agent-local"
	return usage_dir, order_path, local_dir
end

local function cancel_timer(timer_id: string?): nil
	if type(timer_id) == "string" and timer_id ~= "" then
		pcall(shell.timer.cancel, timer_id)
	end
	return nil
end

local function sync_hero_timer(state: AgentsState)
	if state.destroyed then
		state.hero_timer_id = cancel_timer(state.hero_timer_id)
		return
	end
	local should_run = #state.providers > 1 and state.hero_rotate_secs > 0
	if should_run then
		if state.hero_timer_id == nil then
			local interval_ms = math.max(5, math.floor(state.hero_rotate_secs)) * 1000
			local ok, tid = pcall(shell.timer.every_ms, interval_ms, TOPIC_HERO_ROTATE)
			if ok and type(tid) == "string" and tid ~= "" then
				state.hero_timer_id = tid
			end
		end
	else
		state.hero_timer_id = cancel_timer(state.hero_timer_id)
	end
end

local function sync_countdown_timer(state: AgentsState)
	if state.destroyed then
		state.countdown_timer_id = cancel_timer(state.countdown_timer_id)
		return
	end
	if state.panel_open then
		if state.countdown_timer_id == nil then
			local ok, tid = pcall(shell.timer.every_ms, COUNTDOWN_TICK_MS, TOPIC_COUNTDOWN_TICK)
			if ok and type(tid) == "string" and tid ~= "" then
				state.countdown_timer_id = tid
			end
		end
	else
		state.countdown_timer_id = cancel_timer(state.countdown_timer_id)
	end
end

local function close_panel_state(state: AgentsState)
	state.panel_open = false
	state.panel_open_by_monitor = {}
	sync_countdown_timer(state)
end

local function load_order(state: AgentsState): boolean
	local next_order: { string } = {}
	local ok_exists, exists = pcall(shell.fs.exists, state.order_path)
	if ok_exists and exists then
		local ok_read, raw = pcall(shell.fs.read, state.order_path)
		if ok_read and type(raw) == "string" then
			next_order = Model.parse_order_json(raw)
		end
	end
	state.provider_order = next_order
	local next_fp = Json.encode(next_order)
	local changed = next_fp ~= state.order_fingerprint
	state.order_fingerprint = next_fp
	return changed
end

local function save_order(state: AgentsState, order: { string })
	local clean_order: { string } = {}
	for _, id in ipairs(order) do
		if Model.is_valid_provider_id(id) then
			table.insert(clean_order, id)
		end
	end
	state.provider_order = clean_order
	state.order_fingerprint = Json.encode(clean_order)
	local encoded = state.order_fingerprint .. "\n"
	pcall(shell.fs.write_atomic, state.order_path, encoded)
end

-- Discovers candidate *.json files inside usage_dir cleanly with strict ID allowlisting:
-- 1) Uses shell.fs.list_dir when exposed by the host.
-- 2) Otherwise guards state.usage_dir as an absolute safe path before running `find`,
--    and merges with known/configured/ordered IDs probed via shell.fs.exists.
local function discover_usage_files(state: AgentsState): { { id: string, path: string } }
	if not is_safe_abs_dir(state.usage_dir) then
		return {}
	end
	local seen: { [string]: boolean } = {}
	local entries: { { id: string, path: string } } = {}

	local function add_filename(name: string)
		if string.sub(name, 1, 1) == "." then
			return
		end
		if string.sub(name, -5) ~= ".json" then
			return
		end
		local stem = string.sub(name, 1, #name - 5)
		if not Model.is_valid_provider_id(stem) then
			return
		end
		if not seen[stem] then
			seen[stem] = true
			table.insert(entries, {
				id = stem,
				path = state.usage_dir .. "/" .. stem .. ".json",
			})
		end
	end

	-- Fast native directory listing when available on the host
	local fs_any: any = shell.fs
	if type(fs_any.list_dir) == "function" then
		local ok_list, files = pcall(fs_any.list_dir, state.usage_dir)
		if ok_list and type(files) == "table" then
			for _, f in ipairs(files) do
				if type(f) == "string" then
					add_filename(f)
				elseif type(f) == "table" and type(f.name) == "string" then
					add_filename(f.name)
				end
			end
		end
	else
		local ok_find, out = pcall(
			shell.process.run,
			"find",
			{ state.usage_dir, "-maxdepth", "1", "-name", "*.json", "-printf", "%f\n" },
			{ timeout_ms = 2000 }
		)
		if ok_find and type(out) == "table" and out.exit_code == 0 and type(out.stdout) == "string" then
			for line in string.gmatch(out.stdout, "[^\r\n]+") do
				local trimmed = string.match(line, "^%s*(.-)%s*$") or ""
				if trimmed ~= "" then
					add_filename(trimmed)
				end
			end
		end
	end

	-- Merge known provider IDs, configured provider keys, and order.json entries via fs.exists
	local probe_ids: { string } = {}
	local probe_seen: { [string]: boolean } = {}
	local function queue_probe(id: string)
		if Model.is_valid_provider_id(id) and not seen[id] and not probe_seen[id] then
			probe_seen[id] = true
			table.insert(probe_ids, id)
		end
	end

	for _, id in ipairs(Model.KNOWN_PROVIDER_IDS) do
		queue_probe(id)
	end
	for _, id in ipairs(state.provider_order) do
		queue_probe(id)
	end
	if type(state.config) == "table" and type(state.config.providers) == "table" then
		for id in pairs(state.config.providers) do
			if type(id) == "string" then
				queue_probe(id)
			end
		end
	end

	for _, id in ipairs(probe_ids) do
		if Model.is_valid_provider_id(id) then
			local path = state.usage_dir .. "/" .. id .. ".json"
			local ok_ex, exists = pcall(shell.fs.exists, path)
			if ok_ex and exists then
				add_filename(id .. ".json")
			end
		end
	end

	table.sort(entries, function(a, b)
		return a.id < b.id
	end)
	return entries
end

local function load_providers(state: AgentsState): boolean
	local candidates = discover_usage_files(state)
	local loaded: { ProviderRecord } = {}
	local seen_ids: { [string]: boolean } = {}

	for _, item in ipairs(candidates) do
		local ok_read, raw = pcall(shell.fs.read, item.path)
		if ok_read and type(raw) == "string" and raw ~= "" then
			local parsed = Json.decode(raw)
			local rec = Model.parse_provider(parsed, item.id)
			if rec ~= nil and not seen_ids[rec.id] then
				seen_ids[rec.id] = true
				if Model.provider_enabled(state.config, rec.id) and Model.provider_has_data(rec) then
					table.insert(loaded, rec)
				end
			end
		end
	end

	state.providers = Model.order_providers(loaded, state.provider_order)
	if #state.providers == 0 then
		state.hero_index = 1
		state.hero_has_rotated = false
	elseif state.hero_index > #state.providers then
		state.hero_index = 1
	end
	sync_hero_timer(state)

	local next_fp = Model.providers_fingerprint(state.providers)
	local changed = next_fp ~= state.providers_fingerprint
	state.providers_fingerprint = next_fp
	return changed
end

local function reload_local_models(state: AgentsState): boolean
	local launchables_changed, next_setup = LocalModels.reload(state.local_models, state.local_dir)
	if launchables_changed then
		LocalModels.sync_launchers()
	end
	if next_setup ~= nil then
		LocalModels.request_use(state.local_models, next_setup)
	end
	local next_fp = LocalModels.fingerprint(state.local_models)
	local changed = next_fp ~= state.local_fingerprint or launchables_changed or next_setup ~= nil
	state.local_fingerprint = next_fp
	return changed
end

local function reload_all(state: AgentsState)
	load_order(state)
	load_providers(state)
	reload_local_models(state)
end

local function trigger_usage_refresh(state: AgentsState, force: boolean)
	local args: { string } = {}
	if force then
		table.insert(args, "--force")
	end
	local disabled = Model.disabled_provider_ids(state.config)
	for _, id in ipairs(disabled) do
		if Model.is_valid_provider_id(id) then
			table.insert(args, "--except")
			table.insert(args, id)
		end
	end
	pcall(shell.process.spawn_detached, "omarchy-agent-usage-update", args)
end

local function apply_config(state: AgentsState, cfg: { [string]: any }?)
	local next_cfg = if type(cfg) == "table" then cfg else {}
	state.config = next_cfg
	if type(next_cfg.hero_rotate_secs) == "number" and next_cfg.hero_rotate_secs >= 0 then
		state.hero_rotate_secs = math.floor(next_cfg.hero_rotate_secs)
	else
		state.hero_rotate_secs = DEFAULT_HERO_ROTATE_SECS
	end
	state.show_percentage = next_cfg.showPercentage ~= false
end

local function set_provider_enabled(state: AgentsState, provider_id: string, enabled: boolean)
	if not Model.is_valid_provider_id(provider_id) then
		return
	end
	local providers_copy: { [string]: any } = {}
	if type(state.config.providers) == "table" then
		for k, v in pairs(state.config.providers) do
			if type(k) == "string" and Model.is_valid_provider_id(k) then
				providers_copy[k] = v
			end
		end
	end
	providers_copy[provider_id] = { enabled = enabled }
	local ok, updated = pcall(shell.config.update_self, { providers = providers_copy })
	if ok and type(updated) == "table" then
		apply_config(state, updated)
	else
		state.config.providers = providers_copy
	end
end

local function register_watch(state: AgentsState, path: string, topic: string)
	local ok, watch_id = pcall(shell.fs.watch, path, topic)
	if ok and type(watch_id) == "string" and watch_id ~= "" then
		table.insert(state.watch_ids, watch_id)
	end
end

function M.init(ctx: any): AgentsState
	local usage_dir, order_path, local_dir = resolve_state_paths()
	local cfg = if type(ctx) == "table" and type(ctx.config) == "table" then ctx.config else {}

	local state: AgentsState = {
		config = cfg,
		usage_dir = usage_dir,
		order_path = order_path,
		local_dir = local_dir,
		providers = {},
		provider_order = {},
		local_models = LocalModels.new(),
		panel_open = false,
		panel_open_by_monitor = {},
		expanded_id = nil,
		focused_id = nil,
		hero_index = 1,
		hero_has_rotated = false,
		hero_rotate_secs = DEFAULT_HERO_ROTATE_SECS,
		show_percentage = true,
		hero_timer_id = nil,
		countdown_timer_id = nil,
		watch_ids = {},
		providers_fingerprint = "",
		order_fingerprint = "",
		local_fingerprint = "",
		destroyed = false,
	}

	apply_config(state, cfg)

	pcall(shell.ipc.register, EXT_ID)
	register_watch(state, state.usage_dir, TOPIC_USAGE_WATCH)
	register_watch(state, state.order_path, TOPIC_ORDER_WATCH)
	register_watch(state, state.local_dir, TOPIC_LOCAL_WATCH)

	reload_all(state)
	return state
end

function M.render_bar(state: AgentsState, monitor_ctx: any): any
	if state.destroyed then
		return nil
	end
	-- Track panel_open per monitor so multi-monitor renders never thrash countdown_timer_id
	if type(monitor_ctx) == "table" and type(monitor_ctx.panel_open) == "boolean" then
		local mon_key = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
			then monitor_ctx.monitor_name
			else "default"
		local prev = state.panel_open_by_monitor[mon_key]
		state.panel_open_by_monitor[mon_key] = monitor_ctx.panel_open
		if prev ~= nil and prev ~= monitor_ctx.panel_open then
			local any_open = false
			for _, is_open in pairs(state.panel_open_by_monitor) do
				if is_open then
					any_open = true
					break
				end
			end
			if state.panel_open ~= any_open then
				state.panel_open = any_open
				sync_countdown_timer(state)
			end
		end
	end
	return Panel.render_bar(state, monitor_ctx, os.time())
end

function M.render_panel(state: AgentsState, panel_ctx: any): any
	if state.destroyed then
		return nil
	end
	return Panel.render_panel(state, panel_ctx, os.time())
end

function M.on_action(state: AgentsState, action_id: string, payload: any)
	if state.destroyed then
		return
	end
	local tbl = if type(payload) == "table" then payload else {}

	if action_id == "toggle_panel" then
		local monitor = if type(tbl.monitor) == "string" and tbl.monitor ~= "" then tbl.monitor else nil
		state.panel_open = not state.panel_open
		if monitor ~= nil then
			state.panel_open_by_monitor[monitor] = state.panel_open
		elseif not state.panel_open then
			state.panel_open_by_monitor = {}
		end
		sync_countdown_timer(state)
		pcall(shell.ui.toggle_panel, EXT_ID, monitor)
		if state.panel_open then
			reload_all(state)
		end
	elseif action_id == "refresh" then
		trigger_usage_refresh(state, true)
		reload_all(state)
		pcall(shell.ui.request_redraw)
	elseif action_id == "launch_default" then
		pcall(shell.process.spawn_detached, "omarchy-agent", {})
	elseif action_id == "toggle_expand" then
		local id = if type(tbl.id) == "string" then tbl.id else ""
		if Model.is_valid_provider_id(id) then
			if state.expanded_id == id then
				state.expanded_id = nil
			else
				state.expanded_id = id
				state.focused_id = id
			end
			pcall(shell.ui.request_redraw)
		end
	elseif action_id == "move_provider" then
		local id = if type(tbl.id) == "string" then tbl.id else ""
		local delta = if type(tbl.delta) == "number" then tbl.delta else 0
		if Model.is_valid_provider_id(id) and delta ~= 0 then
			local visible_ids: { string } = {}
			for _, p in ipairs(state.providers) do
				table.insert(visible_ids, p.id)
			end
			local next_order, changed = Model.move_order(visible_ids, state.provider_order, id, delta)
			if changed then
				save_order(state, next_order)
				state.providers = Model.order_providers(state.providers, state.provider_order)
				state.providers_fingerprint = Model.providers_fingerprint(state.providers)
				pcall(shell.ui.request_redraw)
			end
		end
	elseif action_id == "launch_agent" then
		local id = if type(tbl.id) == "string" then tbl.id else ""
		local argv = Model.launch_agent_args(id)
		if argv ~= nil then
			pcall(shell.process.spawn_detached, "omarchy-agent", argv)
			close_panel_state(state)
			pcall(shell.ui.close_panel, EXT_ID)
		end
	elseif action_id == "account_add" then
		local id = if type(tbl.id) == "string" then tbl.id else ""
		if Model.is_valid_provider_id(id) and Model.supports_sign_in(id) then
			pcall(shell.process.spawn_detached, "omarchy-agent-account-add", { id })
		end
	elseif action_id == "account_reauth" then
		local id = if type(tbl.id) == "string" then tbl.id else ""
		if Model.is_valid_provider_id(id) and Model.supports_sign_in(id) then
			pcall(shell.process.spawn_detached, "omarchy-agent-account-add", { "--reauth", ":primary", id })
		end
	elseif action_id == "account_use" then
		local id = if type(tbl.id) == "string" then tbl.id else ""
		local account_id = if type(tbl.account_id) == "string" then tbl.account_id else ""
		if Model.is_valid_provider_id(id) and Model.is_valid_account_id(account_id) then
			pcall(shell.process.spawn_detached, "omarchy-agent-account-use", { id, account_id })
		end
	elseif action_id == "account_remove" then
		local id = if type(tbl.id) == "string" then tbl.id else ""
		local account_id = if type(tbl.account_id) == "string" then tbl.account_id else nil
		local argv = Model.account_remove_args(id, account_id)
		if argv ~= nil then
			pcall(shell.process.spawn_detached, "omarchy-agent-account-remove", argv)
		end
	elseif action_id == "local_use" then
		local recipe = if type(tbl.recipe) == "string" then tbl.recipe else ""
		if Model.is_valid_recipe_id(recipe) then
			local status = LocalModels.request_use(state.local_models, recipe)
			if status == "started" or status == "queued" then
				state.local_fingerprint = LocalModels.fingerprint(state.local_models)
				pcall(shell.ui.request_redraw)
			end
		end
	elseif action_id == "local_start" then
		local recipe = if type(tbl.recipe) == "string" then tbl.recipe else ""
		if Model.is_valid_recipe_id(recipe) and LocalModels.request_start(state.local_models, recipe) then
			pcall(shell.ui.request_redraw)
		end
	elseif action_id == "local_stop" then
		local recipe = if type(tbl.recipe) == "string" then tbl.recipe else ""
		if Model.is_valid_recipe_id(recipe) and LocalModels.request_stop(state.local_models, recipe) then
			pcall(shell.ui.request_redraw)
		end
	elseif action_id == "local_open" then
		local recipe = if type(tbl.recipe) == "string" then tbl.recipe else ""
		if Model.is_valid_local_target(recipe) then
			pcall(shell.process.spawn_detached, "omarchy-agent", { "--local-model", recipe })
			close_panel_state(state)
			pcall(shell.ui.close_panel, EXT_ID)
		end
	elseif action_id == "local_sync_launchers" then
		LocalModels.sync_launchers()
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(tbl.key) == "string" then tbl.key else tostring(payload or "")
		if key == "Escape" then
			close_panel_state(state)
			pcall(shell.ui.close_panel, EXT_ID)
		elseif key == "r" or key == "R" then
			trigger_usage_refresh(state, true)
			reload_all(state)
			pcall(shell.ui.request_redraw)
		end
	end
end

-- Returns `true` ONLY when visible state changed; returns `false` on no-ops so
-- ExtensionManager avoids unnecessary dirty marks, cache clears, and redraws.
function M.on_event(state: AgentsState, topic: string, _payload: any): boolean
	if state.destroyed then
		return false
	end
	if topic == TOPIC_USAGE_WATCH then
		return load_providers(state)
	elseif topic == TOPIC_ORDER_WATCH then
		local order_changed = load_order(state)
		state.providers = Model.order_providers(state.providers, state.provider_order)
		local next_fp = Model.providers_fingerprint(state.providers)
		local providers_changed = next_fp ~= state.providers_fingerprint
		state.providers_fingerprint = next_fp
		return order_changed or providers_changed
	elseif topic == TOPIC_LOCAL_WATCH then
		return reload_local_models(state)
	elseif topic == TOPIC_HERO_ROTATE then
		if #state.providers > 1 then
			state.hero_has_rotated = true
			state.hero_index = (state.hero_index % #state.providers) + 1
			return true
		end
		state.hero_timer_id = cancel_timer(state.hero_timer_id)
		return false
	elseif topic == TOPIC_COUNTDOWN_TICK then
		if state.panel_open then
			return true
		end
		state.countdown_timer_id = cancel_timer(state.countdown_timer_id)
		return false
	end
	return false
end

function M.on_ipc(state: AgentsState, action: string, args: { any }): any
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	if action == "open" or action == "show" then
		state.panel_open = true
		sync_countdown_timer(state)
		reload_all(state)
		pcall(shell.ui.open_panel, EXT_ID)
		return { ok = true, open = true }
	elseif action == "close" or action == "hide" then
		close_panel_state(state)
		pcall(shell.ui.close_panel, EXT_ID)
		return { ok = true, open = false }
	elseif action == "toggle" then
		if state.panel_open then
			close_panel_state(state)
		else
			state.panel_open = true
			sync_countdown_timer(state)
		end
		pcall(shell.ui.toggle_panel, EXT_ID)
		if state.panel_open then
			reload_all(state)
		end
		return { ok = true, open = state.panel_open }
	elseif action == "refresh" then
		trigger_usage_refresh(state, true)
		reload_all(state)
		pcall(shell.ui.request_redraw)
		return { ok = true, refreshing = true }
	elseif action == "showAgent" then
		local provider_id = if type(args) == "table" and type(args[1]) == "string" then args[1] else ""
		if not Model.is_valid_provider_id(provider_id) then
			return { ok = false, error = "invalid provider_id" }
		end
		local shown_arg = if type(args) == "table" then args[2] else nil
		if shown_arg == false or shown_arg == "false" then
			set_provider_enabled(state, provider_id, false)
			load_providers(state)
			pcall(shell.ui.request_redraw)
			return { ok = true, provider = provider_id, shown = false }
		end

		if not Model.provider_enabled(state.config, provider_id) then
			set_provider_enabled(state, provider_id, true)
		end
		reload_all(state)
		state.expanded_id = provider_id
		state.focused_id = provider_id
		state.panel_open = true
		sync_countdown_timer(state)
		pcall(shell.ui.open_panel, EXT_ID)
		pcall(shell.ui.request_redraw)
		return {
			ok = true,
			open = true,
			provider = provider_id,
			focused = provider_id,
			expanded = provider_id,
		}
	elseif action == "status" then
		local ids: { string } = {}
		for _, p in ipairs(state.providers) do
			table.insert(ids, p.id)
		end
		local hero, _ = Model.select_hero(state.providers, state.hero_index, state.hero_has_rotated, os.time())
		return {
			ok = true,
			open = state.panel_open,
			providers = ids,
			hero_id = if hero ~= nil then hero.id else nil,
			expanded_id = state.expanded_id,
			focused_id = state.focused_id,
			local_running = state.local_models.running_count,
			local_active = state.local_models.active_model_name,
		}
	end

	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: AgentsState, new_config: { [string]: any })
	if state.destroyed then
		return
	end
	local prev_rotate = state.hero_rotate_secs
	apply_config(state, new_config)
	if prev_rotate ~= state.hero_rotate_secs then
		state.hero_timer_id = cancel_timer(state.hero_timer_id)
	end
	load_providers(state)
	pcall(shell.ui.request_redraw)
end

function M.destroy(state: AgentsState)
	state.destroyed = true
	state.panel_open = false
	state.panel_open_by_monitor = {}
	state.hero_timer_id = cancel_timer(state.hero_timer_id)
	state.countdown_timer_id = cancel_timer(state.countdown_timer_id)

	local fs_any: any = shell.fs
	if type(fs_any.unwatch) == "function" then
		for _, wid in ipairs(state.watch_ids) do
			pcall(fs_any.unwatch, wid)
		end
	end
	state.watch_ids = {}
end

return M
