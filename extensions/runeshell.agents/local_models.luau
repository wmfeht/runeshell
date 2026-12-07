--!strict
-- Local Models state management and serialized setup/control dispatcher
-- for runeshell.agents (replaces omarchy.local-models service).

local Json = require("json")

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

function LocalModels.is_running_unit(unit: string): boolean
	return unit == "active" or unit == "activating"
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
				local models: { InstalledModel } = {}
				local by_recipe: { [string]: InstalledModel } = {}
				for id, entry in pairs(parsed.models) do
					if type(id) ~= "string" or id == "" or type(entry) ~= "table" then
						valid = false
						break
					end
					local unit = str_or(entry.unit, "")
					if not VALID_UNITS[unit] then
						valid = false
						break
					end
					local recipe = str_or(entry.recipe, id)
					local m: InstalledModel = {
						recipe = recipe,
						name = str_or(entry.name, recipe),
						vendor = str_or(entry.vendor, ""),
						kind = str_or(entry.kind, "text"),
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
					table.insert(models, m)
					by_recipe[recipe] = m
				end

				if valid then
					any_loaded = true
					table.sort(models, function(a: InstalledModel, b: InstalledModel): boolean
						local a_run = LocalModels.is_running_unit(a.unit)
						local b_run = LocalModels.is_running_unit(b.unit)
						if a_run ~= b_run then
							return a_run
						end
						return a.recipe < b.recipe
					end)

					lm.models = models
					lm.models_by_recipe = by_recipe
					lm.last_recipe = str_or(parsed.last, "")
					lm.ram_total_gib = num_opt(parsed.ram_total_gib)
					lm.vram_total_gib = num_opt(parsed.vram_total_gib)
					lm.vram_free_gib = num_opt(parsed.vram_free_gib)

					local active_name: string? = nil
					local active_recipe: string? = nil
					local running_count = 0
					for _, m in ipairs(models) do
						if LocalModels.is_running_unit(m.unit) then
							running_count += 1
							if active_name == nil then
								active_name = m.name
								active_recipe = m.recipe
							end
						end
						-- Clear per-recipe busy guard once unit settles into a matching state
						local busy_kind = lm.busy_recipes[m.recipe]
						if busy_kind == "start" and (m.unit == "active" or m.unit == "failed") then
							lm.busy_recipes[m.recipe] = nil
						elseif busy_kind == "stop" and (m.unit == "inactive" or m.unit == "failed") then
							lm.busy_recipes[m.recipe] = nil
						end
					end
					lm.active_model_name = active_name
					lm.active_recipe = active_recipe
					lm.running_count = running_count

					-- If the pending setup now appears in status.json, hand off & pop next queued
					if lm.pending_setup ~= nil and by_recipe[lm.pending_setup] ~= nil then
						lm.pending_setup = nil
						if #lm.setup_queue > 0 then
							next_setup = table.remove(lm.setup_queue, 1)
						end
					end

					-- Detect launchable set changes (matching omarchy.local-models noteLaunchableModels)
					local next_key = compute_launchable_key(models)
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
					if type(entry) == "table" and type(entry.id) == "string" and entry.id ~= "" then
						table.insert(recipes, {
							id = entry.id,
							name = str_or(entry.name, entry.id),
							vendor = str_or(entry.vendor, ""),
							kind = str_or(entry.kind, "text"),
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

	-- 3. network.json
	local ok_net_exists, net_exists = pcall(shell.fs.exists, network_path)
	if ok_net_exists and net_exists then
		local ok_read, raw = pcall(shell.fs.read, network_path)
		if ok_read and type(raw) == "string" and raw ~= "" then
			local parsed = Json.decode(raw)
			if type(parsed) == "table" then
				any_loaded = true
				lm.can_share = parsed.can_share == true
				local net_models: { NetworkModel } = {}
				if type(parsed.models) == "table" then
					for id, entry in pairs(parsed.models) do
						if type(id) == "string" and type(entry) == "table" then
							local unit = str_or(entry.unit, "")
							if VALID_UNITS[unit] then
								table.insert(net_models, {
									id = id,
									host = str_or(entry.host, ""),
									dns = str_or(entry.dns, ""),
									recipe = str_or(entry.recipe, id),
									name = str_or(entry.name, str_or(entry.recipe, id)),
									kind = str_or(entry.kind, "text"),
									unit = unit,
									sub_state = str_or(entry.sub_state, ""),
								})
							end
						end
					end
				end
				table.sort(net_models, function(a: NetworkModel, b: NetworkModel): boolean
					return a.id < b.id
				end)
				lm.network_models = net_models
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
	if type(recipe) ~= "string" or recipe == "" then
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
	if type(recipe) ~= "string" or recipe == "" then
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
	if type(recipe) ~= "string" or recipe == "" then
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
	if lm.active_model_name ~= nil then
		if lm.running_count > 1 then
			return string.format("%s (+%d running)", lm.active_model_name, lm.running_count - 1)
		end
		return lm.active_model_name .. " (running)"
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

return LocalModels
