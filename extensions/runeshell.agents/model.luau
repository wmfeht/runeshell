--!strict
-- Data model, strict allowlist validators, JSON normalization, ISO-8601
-- countdown formatting, filtering, ordering, and severity classification
-- for runeshell.agents.

local Json = require("json")

export type Severity = "normal" | "warning" | "critical" | "error"

export type RateLimit = {
	label: string,
	title: string,
	percent: number, -- 0..100
	fraction: number, -- 0..1
	resets_at_raw: string,
	resets_at_ts: number?,
}

export type AccountInfo = {
	id: string,
	email: string,
	label: string,
	plan: string,
	active: boolean,
	primary: boolean,
	usage_status_text: string,
	auth_help_text: string,
}

export type BalanceInfo = {
	remaining: number,
	funded: number,
	spent: number,
	currency: string,
	estimated: boolean,
}

export type SpendInfo = {
	amount: number,
	cap: number,
	currency: string,
	estimated: boolean,
}

export type ProviderRecord = {
	id: string,
	name: string,
	ready: boolean,
	tier_label: string,
	account_name: string,
	usage_status_text: string,
	auth_help_text: string,
	limits: { RateLimit },
	limits_stale: boolean,
	limits_fetched_at: number,
	accounts: { AccountInfo },
	balance: BalanceInfo?,
	spend: SpendInfo?,
	today_prompts: number,
	today_sessions: number,
	today_total_tokens: number,
	total_prompts: number,
	total_sessions: number,
	active_days: number,
	updated_at: string,
	retry_advised: boolean,
	max_percent: number?,
	has_error: boolean,
	severity: Severity,
}

local Model = {}

Model.KNOWN_PROVIDER_IDS = {
	"claude",
	"codex",
	"grok",
	"kimi",
	"cursor",
	"grokbot",
	"copilot",
	"muse",
	"agy",
	"kimchi",
	"hermes",
	"devin",
	"vibe",
	"qwen",
	"opencode",
	"zai",
	"ollama",
	"minimax",
	"openrouter",
	"deepseek",
	"fireworks",
	"synthetic",
	"local",
}

-- Matches /usr/share/omarchy/shell/plugins/agents/Panel.qml:430-454, 1417-1434.
-- Only providers supported by `omarchy-agent-account-add` (excluding limitsElsewhere
-- providers like copilot & kimi) get the in-panel Sign in / Re-auth action.
local SIGN_IN_PROVIDERS: { [string]: boolean } = {
	claude = true,
	codex = true,
	grok = true,
	agy = true,
	muse = true,
	cursor = true,
	fireworks = true,
	opencode = true,
	openrouter = true,
	minimax = true,
	synthetic = true,
	zai = true,
	deepseek = true,
}

-- Providers whose keys/plans launch in OpenCode via `omarchy-agent --provider <id>`
-- (Panel.qml:1507).
local OPENCODE_KEY_PROVIDERS: { [string]: boolean } = {
	fireworks = true,
	openrouter = true,
	deepseek = true,
	minimax = true,
	synthetic = true,
	zai = true,
}

-- Multi-account providers whose card-level `Remove` requires a 2nd account arg
-- defaulting to "primary" (Panel.qml:46-51).
local MULTI_ACCOUNT_PROVIDERS: { [string]: boolean } = {
	claude = true,
	codex = true,
	grok = true,
}

-- Explicit CLI harness overrides (Panel.qml:1488-1499).
local HARNESS_OVERRIDES: { [string]: string } = {
	cursor = "cursor-agent",
}

local PROVIDER_GLYPHS: { [string]: string } = {
	claude = "󱚣",
	codex = "󰧑",
	grok = "󰚩",
	grokbot = "󰚩",
	agy = "󰫢",
	cursor = "󰇀",
	copilot = "󰞷",
	opencode = "󰆍",
	ollama = "󰒋",
	local_models = "󰒋",
	["local"] = "󰒋",
}

-- ============================================================================
-- Strict Allowlist Validators
-- ============================================================================

local MAX_PROVIDER_ID_LEN = 64
local MAX_IDENTIFIER_LEN = 128
local MAX_LOCAL_TARGET_LEN = 256

function Model.is_valid_provider_id(id: any): boolean
	if type(id) ~= "string" then
		return false
	end
	local len = #id
	if len < 1 or len > MAX_PROVIDER_ID_LEN then
		return false
	end
	if string.find(id, "..", 1, true) ~= nil then
		return false
	end
	return string.match(id, "^[a-z0-9][a-z0-9._-]*$") ~= nil
end

function Model.is_valid_account_id(id: any): boolean
	if type(id) ~= "string" then
		return false
	end
	local len = #id
	if len < 1 or len > MAX_IDENTIFIER_LEN then
		return false
	end
	if string.find(id, "..", 1, true) ~= nil then
		return false
	end
	return string.match(id, "^[A-Za-z0-9][A-Za-z0-9._:@-]*$") ~= nil
end

function Model.is_valid_recipe_id(id: any): boolean
	return Model.is_valid_account_id(id)
end

-- Validates either a single recipe (`<recipe>`) or a paired target (`<host>/<recipe>`).
function Model.is_valid_local_target(target: any): boolean
	if type(target) ~= "string" then
		return false
	end
	local len = #target
	if len < 1 or len > MAX_LOCAL_TARGET_LEN then
		return false
	end
	if string.find(target, "..", 1, true) ~= nil then
		return false
	end
	local slash = string.find(target, "/", 1, true)
	if slash == nil then
		return Model.is_valid_recipe_id(target)
	end
	-- Must have exactly one slash separating valid host and valid recipe segments
	if string.find(target, "/", slash + 1, true) ~= nil then
		return false
	end
	local host = string.sub(target, 1, slash - 1)
	local recipe = string.sub(target, slash + 1)
	return Model.is_valid_recipe_id(host) and Model.is_valid_recipe_id(recipe)
end

-- ============================================================================
-- Omarchy CLI Invocation Parity Helpers
-- ============================================================================

function Model.supports_sign_in(id: string): boolean
	return SIGN_IN_PROVIDERS[id] == true
end

function Model.is_opencode_key_provider(id: string): boolean
	return OPENCODE_KEY_PROVIDERS[id] == true
end

function Model.is_multi_account_provider(id: string): boolean
	return MULTI_ACCOUNT_PROVIDERS[id] == true
end

function Model.launch_agent_args(id: string): { string }?
	if not Model.is_valid_provider_id(id) then
		return nil
	end
	if OPENCODE_KEY_PROVIDERS[id] then
		return { "--provider", id }
	end
	local harness = HARNESS_OVERRIDES[id] or id
	return { "--agent", harness }
end

function Model.account_remove_args(id: string, account_id: string?): { string }?
	if not Model.is_valid_provider_id(id) then
		return nil
	end
	local argv: { string } = { "--yes", "--agent", id }
	if type(account_id) == "string" and account_id ~= "" then
		if not Model.is_valid_account_id(account_id) then
			return nil
		end
		table.insert(argv, account_id)
	elseif MULTI_ACCOUNT_PROVIDERS[id] then
		table.insert(argv, "primary")
	end
	return argv
end

function Model.provider_glyph(id: string): string
	return PROVIDER_GLYPHS[id] or "󱚣"
end

function Model.severity_color(sev: Severity): string
	if sev == "critical" then
		return "urgent"
	elseif sev == "error" then
		return "error"
	elseif sev == "warning" then
		return "warning"
	end
	return "success"
end

function Model.limit_color(pct: number): string
	if pct >= 90 then
		return "urgent"
	elseif pct >= 75 then
		return "warning"
	end
	return "accent"
end

local function is_finite_number(v: any): boolean
	return type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge
end

local function num_or(v: any, fallback: number): number
	if is_finite_number(v) then
		return v :: number
	end
	return fallback
end

local function str_or(v: any, fallback: string): string
	if type(v) == "string" then
		return v
	end
	return fallback
end

-- Howard Hinnant's civil-to-days algorithm (days since 1970-01-01 UTC).
local function days_from_civil(year: number, month: number, day: number): number
	local y = if month <= 2 then year - 1 else year
	local era = math.floor(y / 400)
	local yoe = y - era * 400
	local m_adj = if month > 2 then month - 3 else month + 9
	local doy = math.floor((153 * m_adj + 2) / 5) + day - 1
	local doe = yoe * 365 + math.floor(yoe / 4) - math.floor(yoe / 100) + doy
	return era * 146097 + doe - 719468
end

function Model.parse_iso8601_utc(raw: any): number?
	if type(raw) == "number" then
		if not is_finite_number(raw) or raw <= 0 then
			return nil
		end
		-- Handle millisecond epoch timestamps cleanly
		if raw > 1e12 then
			return math.floor(raw / 1000)
		end
		return math.floor(raw)
	end
	if type(raw) ~= "string" or raw == "" then
		return nil
	end

	local y_s, mo_s, d_s, h_s, mi_s, s_s, rest =
		string.match(raw, "^(%d%d%d%d)%-(%d%d)%-(%d%d)[T ](%d%d):(%d%d):(%d%d)(.*)$")
	if not y_s then
		return nil
	end

	local year = tonumber(y_s)
	local month = tonumber(mo_s)
	local day = tonumber(d_s)
	local hour = tonumber(h_s)
	local minute = tonumber(mi_s)
	local second = tonumber(s_s)
	if not year or not month or not day or not hour or not minute or not second then
		return nil
	end
	if month < 1 or month > 12 or day < 1 or day > 31 or hour > 23 or minute > 59 or second > 60 then
		return nil
	end

	-- Strip optional fractional seconds (.123456)
	local tz_part = rest or ""
	tz_part = string.gsub(tz_part, "^%.%d+", "")

	local tz_offset_secs = 0
	if tz_part == "Z" or tz_part == "z" or tz_part == "" then
		tz_offset_secs = 0
	else
		local sign_s, tzh_s, tzm_s = string.match(tz_part, "^([%+%-])(%d%d):?(%d%d)$")
		if not sign_s then
			return nil
		end
		local tzh = tonumber(tzh_s) or 0
		local tzm = tonumber(tzm_s) or 0
		local total = tzh * 3600 + tzm * 60
		tz_offset_secs = if sign_s == "-" then -total else total
	end

	local days = days_from_civil(year, month, day)
	return days * 86400 + hour * 3600 + minute * 60 + second - tz_offset_secs
end

function Model.format_reset_countdown(resets_at_ts: number?, now_ts: number): string?
	if resets_at_ts == nil or resets_at_ts <= 0 then
		return nil
	end
	local diff = math.floor(resets_at_ts - now_ts)
	if diff <= 0 then
		return nil
	end
	if diff < 60 then
		return "<1m"
	end
	local total_mins = math.floor(diff / 60)
	local days = math.floor(total_mins / 1440)
	local hours = math.floor((total_mins % 1440) / 60)
	local mins = total_mins % 60
	if days > 0 then
		if hours > 0 then
			return string.format("%dd %dh", days, hours)
		end
		return string.format("%dd", days)
	elseif hours > 0 then
		if mins > 0 then
			return string.format("%dh %dm", hours, mins)
		end
		return string.format("%dh", hours)
	end
	return string.format("%dm", mins)
end

-- Parses a limit entry's percentage cleanly:
-- - `percent` / `fraction` use fractional 0..1 scale (Omarchy collectors.py schema).
-- - `utilization` uses percentage 0..100 scale.
-- - Missing (`nil`), non-numeric, or negative (`< 0`) values are skipped instead of fabricating 0%.
local function parse_limit_percent(entry: { [string]: any }): (number?, number?)
	local frac_raw = entry.percent
	if frac_raw == nil then
		frac_raw = entry.fraction
	end
	if frac_raw ~= nil then
		if not is_finite_number(frac_raw) then
			return nil, nil
		end
		local v = frac_raw :: number
		if v < 0 then
			return nil, nil
		end
		local frac = math.clamp(v, 0, 1)
		return frac * 100, frac
	end

	local util_raw = entry.utilization
	if util_raw ~= nil then
		if not is_finite_number(util_raw) then
			return nil, nil
		end
		local v = util_raw :: number
		if v < 0 then
			return nil, nil
		end
		local pct = math.clamp(v, 0, 100)
		return pct, pct / 100
	end

	return nil, nil
end

local function parse_limits(raw_limits: any): { RateLimit }
	local out: { RateLimit } = {}
	if type(raw_limits) ~= "table" then
		return out
	end
	for _, entry in ipairs(raw_limits) do
		if type(entry) == "table" then
			local pct, frac = parse_limit_percent(entry)
			if pct ~= nil and frac ~= nil then
				local label = str_or(entry.label, str_or(entry.title, "Limit"))
				local title = str_or(entry.title, label)
				local reset_val = entry.resetsAt
				if reset_val == nil then
					reset_val = entry.resets_at
				end
				local reset_raw = if type(reset_val) == "string" then reset_val else ""
				local reset_ts = Model.parse_iso8601_utc(reset_val)
				table.insert(out, {
					label = label,
					title = title,
					percent = pct,
					fraction = frac,
					resets_at_raw = reset_raw,
					resets_at_ts = reset_ts,
				})
			end
		end
	end
	return out
end

local function parse_accounts(raw_accounts: any): { AccountInfo }
	local out: { AccountInfo } = {}
	if type(raw_accounts) ~= "table" then
		return out
	end
	for idx, entry in ipairs(raw_accounts) do
		if type(entry) == "table" then
			local raw_id = entry.id
			local id = if type(raw_id) == "string" and raw_id ~= ""
				then raw_id
				elseif type(raw_id) == "number" then tostring(raw_id)
				else tostring(idx)
			if Model.is_valid_account_id(id) then
				local email = str_or(entry.email, "")
				local label = str_or(entry.label, str_or(entry.name, if email ~= "" then email else id))
				table.insert(out, {
					id = id,
					email = email,
					label = label,
					plan = str_or(entry.plan, ""),
					active = entry.active == true,
					primary = entry.primary == true,
					usage_status_text = str_or(entry.usageStatusText, ""),
					auth_help_text = str_or(entry.authHelpText, ""),
				})
			end
		end
	end
	return out
end

local function parse_balance(raw: any): BalanceInfo?
	if type(raw) ~= "table" then
		return nil
	end
	if not is_finite_number(raw.remaining) or (raw.remaining :: number) < 0 then
		return nil
	end
	return {
		remaining = raw.remaining :: number,
		funded = math.max(0, num_or(raw.funded, 0)),
		spent = math.max(0, num_or(raw.spent, 0)),
		currency = str_or(raw.currency, "USD"),
		estimated = raw.estimated == true,
	}
end

local function parse_spend(raw: any): SpendInfo?
	if type(raw) ~= "table" then
		return nil
	end
	if not is_finite_number(raw.amount) or (raw.amount :: number) < 0 then
		return nil
	end
	return {
		amount = raw.amount :: number,
		cap = math.max(0, num_or(raw.cap, 0)),
		currency = str_or(raw.currency, "USD"),
		estimated = raw.estimated == true,
	}
end

local function detect_error_state(usage_status: string, auth_help: string, limits_stale: boolean): boolean
	local lower = string.lower(usage_status)
	if
		lower == "sign-in expired"
		or lower == "waiting for auth"
		or string.find(lower, "error", 1, true) ~= nil
		or string.find(lower, "expired", 1, true) ~= nil
		or string.find(lower, "auth", 1, true) ~= nil
		or string.find(lower, "failed", 1, true) ~= nil
		or string.find(lower, "paused", 1, true) ~= nil
	then
		return true
	end
	if limits_stale and auth_help ~= "" then
		return true
	end
	return false
end

local function classify_severity(max_pct: number?, has_error: boolean): Severity
	if max_pct ~= nil and max_pct >= 90 then
		return "critical"
	end
	if has_error then
		return "error"
	end
	if max_pct ~= nil and max_pct >= 75 then
		return "warning"
	end
	return "normal"
end

-- Computes effective (percent, fraction, countdown) for a rate-limit window at `now_ts`.
-- Expired reset windows (resets_at_ts <= now_ts) zero out cleanly to 0%.
function Model.effective_limit(lim: RateLimit, now_ts: number): (number, number, string?)
	local reset_ts = lim.resets_at_ts
	if reset_ts ~= nil and reset_ts <= now_ts then
		return 0, 0, nil
	end
	return lim.percent, lim.fraction, Model.format_reset_countdown(reset_ts, now_ts)
end

-- Computes effective (max_percent, severity) for a provider at `now_ts`,
-- zeroing out expired reset windows before classifying severity.
function Model.effective_provider_metrics(p: ProviderRecord, now_ts: number): (number?, Severity)
	local max_pct: number? = nil
	for _, lim in ipairs(p.limits) do
		local eff_pct = Model.effective_limit(lim, now_ts)
		if max_pct == nil or eff_pct > max_pct then
			max_pct = eff_pct
		end
	end
	return max_pct, classify_severity(max_pct, p.has_error)
end

function Model.parse_provider(raw: any, fallback_id: string?): ProviderRecord?
	if type(raw) ~= "table" then
		return nil
	end
	local id = str_or(raw.id, fallback_id or "")
	if not Model.is_valid_provider_id(id) then
		return nil
	end
	local name = str_or(raw.name, id)
	local limits = parse_limits(raw.limits)
	local accounts = parse_accounts(raw.accounts)
	local usage_status_text = str_or(raw.usageStatusText, str_or(raw.status, ""))
	local auth_help_text = str_or(raw.authHelpText, str_or(raw.error, ""))
	local limits_stale = raw.limitsStale == true

	local account_name = str_or(raw.accountName, str_or(raw.activeAccount, ""))
	if account_name == "" then
		for _, acc in ipairs(accounts) do
			if acc.active then
				account_name = if acc.email ~= "" then acc.email else acc.label
				break
			end
		end
	end

	local max_percent: number? = nil
	for _, lim in ipairs(limits) do
		if max_percent == nil or lim.percent > max_percent then
			max_percent = lim.percent
		end
	end

	local has_error = detect_error_state(usage_status_text, auth_help_text, limits_stale)
	local severity = classify_severity(max_percent, has_error)

	return {
		id = id,
		name = name,
		ready = raw.ready == true,
		tier_label = str_or(raw.tierLabel, ""),
		account_name = account_name,
		usage_status_text = usage_status_text,
		auth_help_text = auth_help_text,
		limits = limits,
		limits_stale = limits_stale,
		limits_fetched_at = num_or(raw.limitsFetchedAt, 0),
		accounts = accounts,
		balance = parse_balance(raw.balance),
		spend = parse_spend(raw.spend),
		today_prompts = num_or(raw.todayPrompts, 0),
		today_sessions = num_or(raw.todaySessions, 0),
		today_total_tokens = num_or(raw.todayTotalTokens, 0),
		total_prompts = num_or(raw.totalPrompts, 0),
		total_sessions = num_or(raw.totalSessions, 0),
		active_days = num_or(raw.activeDays, 0),
		updated_at = str_or(raw.updatedAt, ""),
		retry_advised = raw.retryAdvised == true,
		max_percent = max_percent,
		has_error = has_error,
		severity = severity,
	}
end

function Model.provider_enabled(config: { [string]: any }?, id: string): boolean
	if type(config) ~= "table" then
		return true
	end
	local providers = config.providers
	if type(providers) ~= "table" then
		return true
	end
	local entry = providers[id]
	if entry == false then
		return false
	end
	if type(entry) == "table" and entry.enabled == false then
		return false
	end
	return true
end

function Model.provider_has_data(p: ProviderRecord): boolean
	return #p.limits > 0
		or #p.accounts > 0
		or p.balance ~= nil
		or p.spend ~= nil
		or p.total_prompts > 0
		or p.total_sessions > 0
		or p.active_days > 0
		or p.today_prompts > 0
		or p.today_sessions > 0
		or p.usage_status_text ~= ""
		or p.auth_help_text ~= ""
		or (p.ready and p.tier_label ~= "")
end

function Model.parse_order_json(raw_text: string): { string }
	local parsed = Json.decode(raw_text)
	if type(parsed) ~= "table" then
		return {}
	end
	local out: { string } = {}
	local seen: { [string]: boolean } = {}
	for _, v in ipairs(parsed) do
		if type(v) == "string" and Model.is_valid_provider_id(v) and not seen[v] then
			seen[v] = true
			table.insert(out, v)
		end
	end
	return out
end

function Model.order_providers(list: { ProviderRecord }, order: { string }): { ProviderRecord }
	local rank: { [string]: number } = {}
	for idx, id in ipairs(order) do
		rank[id] = idx
	end
	local fallback_rank = #order + 1

	local copy: { ProviderRecord } = {}
	for _, p in ipairs(list) do
		table.insert(copy, p)
	end

	table.sort(copy, function(a: ProviderRecord, b: ProviderRecord): boolean
		local ra = rank[a.id] or fallback_rank
		local rb = rank[b.id] or fallback_rank
		if ra ~= rb then
			return ra < rb
		end
		return a.id < b.id
	end)
	return copy
end

function Model.move_order(
	visible_ids: { string },
	current_order: { string },
	id: string,
	delta: number
): ({ string }, boolean)
	local from_idx: number? = nil
	for idx, vid in ipairs(visible_ids) do
		if vid == id then
			from_idx = idx
			break
		end
	end
	if from_idx == nil then
		return current_order, false
	end

	local to_idx = math.clamp(from_idx + delta, 1, #visible_ids)
	if to_idx == from_idx then
		return current_order, false
	end

	local next_ids: { string } = {}
	local seen: { [string]: boolean } = {}
	for _, vid in ipairs(visible_ids) do
		table.insert(next_ids, vid)
		seen[vid] = true
	end

	local moved = table.remove(next_ids, from_idx)
	if moved then
		table.insert(next_ids, to_idx, moved)
	end

	-- Preserve any additional valid provider IDs already stored in order.json
	for _, old_id in ipairs(current_order) do
		if Model.is_valid_provider_id(old_id) and not seen[old_id] then
			seen[old_id] = true
			table.insert(next_ids, old_id)
		end
	end

	return next_ids, true
end

local function severity_weight(sev: Severity): number
	if sev == "critical" then
		return 4
	elseif sev == "error" then
		return 3
	elseif sev == "warning" then
		return 2
	end
	return 1
end

function Model.select_hero(
	providers: { ProviderRecord },
	hero_index: number,
	has_rotated: boolean,
	now_ts: number?
): (ProviderRecord?, number)
	if #providers == 0 then
		return nil, 1
	end
	if has_rotated then
		local idx = ((hero_index - 1) % #providers) + 1
		return providers[idx], idx
	end

	local eval_now = now_ts or os.time()
	-- Default: pick highest-severity / highest-utilization provider using effective limits
	local best_idx = 1
	local best = providers[1]
	local best_pct, best_sev = Model.effective_provider_metrics(best, eval_now)
	for idx = 2, #providers do
		local cand = providers[idx]
		local cand_pct, cand_sev = Model.effective_provider_metrics(cand, eval_now)
		local best_w = severity_weight(best_sev)
		local cand_w = severity_weight(cand_sev)
		local bp = best_pct or -1
		local cp = cand_pct or -1
		if cand_w > best_w or (cand_w == best_w and cp > bp) then
			best = cand
			best_idx = idx
			best_pct = cand_pct
			best_sev = cand_sev
		end
	end
	return best, best_idx
end

function Model.disabled_provider_ids(config: { [string]: any }?): { string }
	local out: { string } = {}
	if type(config) ~= "table" or type(config.providers) ~= "table" then
		return out
	end
	for id, entry in pairs(config.providers) do
		if
			type(id) == "string"
			and Model.is_valid_provider_id(id)
			and (entry == false or (type(entry) == "table" and entry.enabled == false))
		then
			table.insert(out, id)
		end
	end
	table.sort(out)
	return out
end

function Model.next_reset_countdown(p: ProviderRecord, now_ts: number): string?
	local soonest_ts: number? = nil
	for _, lim in ipairs(p.limits) do
		local reset_ts = lim.resets_at_ts
		if reset_ts ~= nil and reset_ts > now_ts then
			if soonest_ts == nil or reset_ts < soonest_ts then
				soonest_ts = reset_ts
			end
		end
	end
	return Model.format_reset_countdown(soonest_ts, now_ts)
end

function Model.format_tooltip(
	providers: { ProviderRecord },
	local_summary: string?,
	now_ts: number
): string
	local lines: { string } = {}
	for _, p in ipairs(providers) do
		local parts: { string } = { p.name }
		local eff_pct = Model.effective_provider_metrics(p, now_ts)
		if eff_pct ~= nil then
			table.insert(parts, string.format("%d%%", math.floor(eff_pct + 0.5)))
		end
		local countdown = Model.next_reset_countdown(p, now_ts)
		if countdown then
			table.insert(parts, "resets " .. countdown)
		end
		if p.has_error and p.usage_status_text ~= "" then
			table.insert(parts, p.usage_status_text)
		end
		table.insert(lines, table.concat(parts, " · "))
	end
	if local_summary and local_summary ~= "" then
		table.insert(lines, "Local: " .. local_summary)
	end
	if #lines == 0 then
		return "AI Agents"
	end
	return table.concat(lines, "\n")
end

-- Stable fingerprint of visible provider state, ignoring volatile timestamps
-- like updatedAt / limitsFetchedAt so unchanged watch reloads are no-ops.
function Model.providers_fingerprint(providers: { ProviderRecord }): string
	local snap: { any } = {}
	for _, p in ipairs(providers) do
		table.insert(snap, {
			id = p.id,
			name = p.name,
			ready = p.ready,
			tier_label = p.tier_label,
			account_name = p.account_name,
			usage_status_text = p.usage_status_text,
			auth_help_text = p.auth_help_text,
			limits_stale = p.limits_stale,
			limits = p.limits,
			accounts = p.accounts,
			balance = p.balance,
			spend = p.spend,
			today_prompts = p.today_prompts,
			today_sessions = p.today_sessions,
			total_prompts = p.total_prompts,
			total_sessions = p.total_sessions,
			active_days = p.active_days,
		})
	end
	return Json.encode(snap)
end

return Model
