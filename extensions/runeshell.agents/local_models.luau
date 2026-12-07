--!strict
-- Local Models state management and serialized setup/control dispatcher
-- for runeshell.agents (replaces omarchy.local-models service).

local Json = require("json")
local Model = require("model")

export type InstalledModel = {
	recipe: string,
	name: string,
	vendor: string,
	kind: string,
	unit: string,
	sub_state: string,
	error: string,
	fits: boolean,
	fit_reason: string,
	shared: boolean,
	port: number?,
	endpoint: string,
	ctx: number?,
}

export type CatalogRecipe = {
	id: string,
	name: string,
	vendor: string,
	kind: string,
	installed: boolean,
	available: boolean,
	best: boolean,
	active: boolean,
	memory_gib: number?,
	download_gib: number?,
	reason: string,
}

export type NetworkModel = {
	id: string,
	host: string,
	dns: string,
	recipe: string,
	name: string,
	kind: string,
	unit: string,
	sub_state: string,
}

export type LocalModelsState = {
	has_state: boolean,
	models: { InstalledModel },
	models_by_recipe: { [string]: InstalledModel },
	recipes: { CatalogRecipe },
	network_models: { NetworkModel },
	last_recipe: string,
	active_model_name: string?,
	active_recipe: string?,
	running_count: number,
	ram_total_gib: number?,
	vram_total_gib: number?,
	vram_free_gib: number?,
	can_share: boolean,
	-- Serialized setup/action tracking so duplicate clicks never spawn overlaps
	pending_setup: string?,
	setup_queue: { string },
	busy_recipes: { [string]: string }, -- recipe -> "start" | "stop"
	last_launchable_key: string?,
}

local LocalModels = {}

local VALID_UNITS: { [string]: boolean } = {
	installing = true,
	active = true,
	activating = true,
	inactive = true,
	failed = true,
	deactivating = true,
	removing = true,
}

local function str_or(v: any, fallback: string): string
	if type(v) == "string" then
		return v
	end
	return fallback
end

local function num_opt(v: any): number?
	if type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge then
		return v
	end
	return nil
end

function LocalModels.new(): LocalModelsState
	return {
		has_state = false,
		models = {},
		models_by_recipe = {},
		recipes = {},
		network_models = {},
		last_recipe = "",
		active_model_name = nil,
		active_recipe = nil,
		running_count = 0,
		ram_total_gib = nil,
		vram_total_gib = nil,
		vram_free_gib = nil,
		can_share = false,
		pending_setup = nil,
		setup_queue = {},
		busy_recipes = {},
		last_launchable_key = nil,
	}
end

-- Matches Models.qml: a model is running only when unit is "active" AND sub_state is "running"
-- (never treat "activating" as running).
function LocalModels.is_running_unit(unit: string, sub_state: string?): boolean
	return unit == "active" and sub_state == "running"
end

local function compute_launchable_key(models: { InstalledModel }): string
	local ids: { string } = {}
	for _, m in ipairs(models) do
		if m.unit ~= "installing" and m.unit ~= "removing" then
			table.insert(ids, m.recipe)
		end
	end
	table.sort(ids)
	return table.concat(ids, "\n")
end

-- Loads status.json, list.json, network.json from `local_dir`.
-- Returns (launchables_changed: boolean, next_queued_setup: string?).
function LocalModels.reload(lm: LocalModelsState, local_dir: string): (boolean, string?)
	local status_path = local_dir .. "/status.json"
	local list_path = local_dir .. "/list.json"
	local network_path = local_dir .. "/network.json"

	local any_loaded = false
	local launchables_changed = false
	local next_setup: string? = nil

	-- 1. status.json
	local ok_st_exists, st_exists = pcall(shell.fs.exists, status_path)
	if ok_st_exists and st_exists then
		local ok_read, raw = pcall(shell.fs.read, status_path)
		if ok_read and type(raw) == "string" and raw ~= "" then
			local parsed = Json.decode(raw)
			if type(parsed) == "table" and type(parsed.models) == "table" then
				local valid = true
				local all_models: { InstalledModel } = {}
				local text_models: { InstalledModel } = {}
				local by_recipe: { [string]: InstalledModel } = {}
				for id, entry in pairs(parsed.models) do
					if type(id) ~= "string" or not Model.is_valid_recipe_id(id) or type(entry) ~= "table" then
						valid = false
						break
					end
					-- Reject mismatched or missing entry.recipe (half-written or corrupt status.json)
					if entry.recipe ~= id then
						valid = false
						break
					end
					local unit = str_or(entry.unit, "")
					if not VALID_UNITS[unit] then
						valid = false
						break
					end
					local kind = str_or(entry.kind, "")
					local m: InstalledModel = {
						recipe = id,
						name = str_or(entry.name, id),
						vendor = str_or(entry.vendor, ""),
						kind = kind,
						unit = unit,
						sub_state = str_or(entry.sub_state, ""),
						error = str_or(entry.error, ""),
						fits = entry.fits ~= false,
						fit_reason = str_or(entry.fit_reason, ""),
						shared = entry.shared == true,
						port = num_opt(entry.port),
						endpoint = str_or(entry.endpoint, ""),
						ctx = num_opt(entry.ctx),
					}
					table.insert(all_models, m)
					-- Coding panel only surfaces text models (image/video/music managed elsewhere)
					if kind == "text" then
						table.insert(text_models, m)
						by_recipe[id] = m
					end
				end

				if valid then
					any_loaded = true
					table.sort(text_models, function(a: InstalledModel, b: InstalledModel): boolean
						local a_run = LocalModels.is_running_unit(a.unit, a.sub_state)
						local b_run = LocalModels.is_running_unit(b.unit, b.sub_state)
						if a_run ~= b_run then
							return a_run
						end
						return a.recipe < b.recipe
					end)

					lm.models = text_models
					lm.models_by_recipe = by_recipe
					local last_raw = str_or(parsed.last, "")
					lm.last_recipe = if Model.is_valid_recipe_id(last_raw) then last_raw else ""
					lm.ram_total_gib = num_opt(parsed.ram_total_gib)
					lm.vram_total_gib = num_opt(parsed.vram_total_gib)
					lm.vram_free_gib = num_opt(parsed.vram_free_gib)

					local active_name: string? = nil
					local active_recipe: string? = nil
					local running_count = 0
					for _, m in ipairs(text_models) do
						if LocalModels.is_running_unit(m.unit, m.sub_state) then
							running_count += 1
							if active_name == nil then
								active_name = m.name
								active_recipe = m.recipe
							end
						end
						-- Clear per-recipe busy guard once unit settles
						local busy_kind = lm.busy_recipes[m.recipe]
						if busy_kind == "start" and (LocalModels.is_running_unit(m.unit, m.sub_state) or m.unit == "failed") then
							lm.busy_recipes[m.recipe] = nil
						elseif busy_kind == "stop" and (m.unit == "inactive" or m.unit == "failed") then
							lm.busy_recipes[m.recipe] = nil
						end
					end
					lm.active_model_name = active_name
					lm.active_recipe = active_recipe
					lm.running_count = running_count

					-- If the pending setup now appears in status.json, hand off & pop next queued
					local pending = lm.pending_setup
					if pending ~= nil then
						local appeared = by_recipe[pending] ~= nil
						if not appeared then
							for _, m in ipairs(all_models) do
								if m.recipe == pending then
									appeared = true
									break
								end
							end
						end
						if appeared then
							lm.pending_setup = nil
							if #lm.setup_queue > 0 then
								next_setup = table.remove(lm.setup_queue, 1)
							end
						end
					end

					-- Detect launchable set changes across all installed models (Models.qml:349-356)
					local next_key = compute_launchable_key(all_models)
					if lm.last_launchable_key ~= nil and lm.last_launchable_key ~= next_key then
						launchables_changed = true
					end
					lm.last_launchable_key = next_key
				end
			end
		end
	end

	-- 2. list.json
	local ok_li_exists, li_exists = pcall(shell.fs.exists, list_path)
	if ok_li_exists and li_exists then
		local ok_read, raw = pcall(shell.fs.read, list_path)
		if ok_read and type(raw) == "string" and raw ~= "" then
			local parsed = Json.decode(raw)
			if type(parsed) == "table" then
				local recipes: { CatalogRecipe } = {}
				for _, entry in ipairs(parsed) do
					if type(entry) == "table" and Model.is_valid_recipe_id(entry.id) then
						local recipe_id = entry.id :: string
						table.insert(recipes, {
							id = recipe_id,
							name = str_or(entry.name, recipe_id),
							vendor = str_or(entry.vendor, ""),
							kind = str_or(entry.kind, ""),
							installed = entry.installed == true,
							available = entry.available == true,
							best = entry.best == true,
							active = entry.active == true,
							memory_gib = num_opt(entry.memory_gib),
							download_gib = num_opt(entry.download_gib),
							reason = str_or(entry.reason, ""),
						})
					end
				end
				any_loaded = true
				lm.recipes = recipes
			end
		end
	end

	-- 3. network.json (strictly matching Models.qml:277-297 + paired/online/text/active filter)
	local ok_net_exists, net_exists = pcall(shell.fs.exists, network_path)
	if ok_net_exists and net_exists then
		local ok_read, raw = pcall(shell.fs.read, network_path)
		if ok_read and type(raw) == "string" and raw ~= "" then
			local parsed = Json.decode(raw)
			if type(parsed) == "table" and type(parsed.models) == "table" then
				local net_valid = true
				local net_models: { NetworkModel } = {}
				for id, entry in pairs(parsed.models) do
					if type(id) ~= "string" or type(entry) ~= "table" then
						net_valid = false
						break
					end
					local host = str_or(entry.host, "")
					local recipe = str_or(entry.recipe, "")
					local unit = str_or(entry.unit, "")
					if
						entry.id ~= id
						or host == ""
						or recipe == ""
						or id ~= (host .. "/" .. recipe)
						or not Model.is_valid_local_target(id)
						or not VALID_UNITS[unit]
					then
						net_valid = false
						break
					end

					local kind = str_or(entry.kind, "")
					local offline = str_or(entry.offline, "")
					if entry.paired == true and offline == "" and kind == "text" and unit == "active" then
						table.insert(net_models, {
							id = id,
							host = host,
							dns = str_or(entry.dns, ""),
							recipe = recipe,
							name = str_or(entry.name, recipe),
							kind = kind,
							unit = unit,
							sub_state = str_or(entry.sub_state, ""),
						})
					end
				end

				if net_valid then
					any_loaded = true
					lm.can_share = parsed.can_share == true
					table.sort(net_models, function(a: NetworkModel, b: NetworkModel): boolean
						return a.id < b.id
					end)
					lm.network_models = net_models
				end
			end
		end
	end

	if any_loaded then
		lm.has_state = true
	end

	return launchables_changed, next_setup
end

-- Serialized `omarchy-models use --detach <recipe>` invocation.
-- Returns "started" | "queued" | "duplicate" | "invalid".
function LocalModels.request_use(lm: LocalModelsState, recipe: string): string
	if not Model.is_valid_recipe_id(recipe) then
		return "invalid"
	end
	if lm.pending_setup == recipe then
		return "duplicate"
	end
	for _, queued in ipairs(lm.setup_queue) do
		if queued == recipe then
			return "duplicate"
		end
	end

	if lm.pending_setup ~= nil then
		table.insert(lm.setup_queue, recipe)
		return "queued"
	end

	lm.pending_setup = recipe
	pcall(shell.process.spawn_detached, "omarchy-models", { "use", "--detach", recipe })
	return "started"
end

-- Serialized `omarchy-models start <recipe>` invocation.
function LocalModels.request_start(lm: LocalModelsState, recipe: string): boolean
	if not Model.is_valid_recipe_id(recipe) then
		return false
	end
	if lm.busy_recipes[recipe] ~= nil then
		return false
	end
	lm.busy_recipes[recipe] = "start"
	pcall(shell.process.spawn_detached, "omarchy-models", { "start", recipe })
	return true
end

-- Serialized `omarchy-models stop <recipe>` invocation.
function LocalModels.request_stop(lm: LocalModelsState, recipe: string): boolean
	if not Model.is_valid_recipe_id(recipe) then
		return false
	end
	if lm.busy_recipes[recipe] ~= nil then
		return false
	end
	lm.busy_recipes[recipe] = "stop"
	pcall(shell.process.spawn_detached, "omarchy-models", { "stop", recipe })
	return true
end

function LocalModels.sync_launchers()
	pcall(shell.process.spawn_detached, "omarchy-models-launchers", {})
end

function LocalModels.summary_text(lm: LocalModelsState): string?
	if not lm.has_state then
		return nil
	end
	local active_name = lm.active_model_name
	if active_name ~= nil then
		if lm.running_count > 1 then
			return string.format("%s (+%d running)", active_name, lm.running_count - 1)
		end
		return active_name .. " (running)"
	end
	if #lm.models > 0 then
		return string.format("%d installed · stopped", #lm.models)
	end
	return nil
end

function LocalModels.available_text_recipes(lm: LocalModelsState): { CatalogRecipe }
	local out: { CatalogRecipe } = {}
	for _, r in ipairs(lm.recipes) do
		if r.kind == "text" and r.available and lm.models_by_recipe[r.id] == nil then
			table.insert(out, r)
		end
	end
	table.sort(out, function(a: CatalogRecipe, b: CatalogRecipe): boolean
		if a.best ~= b.best then
			return a.best
		end
		return a.name < b.name
	end)
	return out
end

-- Stable fingerprint of visible local model state (ignores volatile last_seen_ms / updated_ms).
function LocalModels.fingerprint(lm: LocalModelsState): string
	return Json.encode({
		has_state = lm.has_state,
		models = lm.models,
		recipes = lm.recipes,
		network_models = lm.network_models,
		last_recipe = lm.last_recipe,
		vram_total_gib = lm.vram_total_gib,
		vram_free_gib = lm.vram_free_gib,
		can_share = lm.can_share,
		pending_setup = lm.pending_setup,
		setup_queue = lm.setup_queue,
	})
end

return LocalModels
