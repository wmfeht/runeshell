--!strict
-- Fullscreen HUD state machine, pure-Luau JSON codec for Hyprland capture files,
-- adaptive keycap stack layout, stale-chord release, and render_overlay builder.

local combo = require("combo")

export type KeyEntry = {
	id: number,
	keys: { string },
	released_at_ms: number,
}

export type DisplayRow = {
	entry: KeyEntry,
	pos: number,
}

local M = {}

M.MAX_STATE_AGE_MS = 1500
M.MIN_EXPIRY_MS = 50

--------------------------------------------------------------------------------
-- Minimal Pure-Luau JSON Codec (UTF-8 safe for arrow/keycap symbols)
--------------------------------------------------------------------------------

local function skipWs(s: string, i: number): number
	local n = #s
	while i <= n do
		local b = string.byte(s, i)
		if b == 32 or b == 9 or b == 10 or b == 13 then
			i += 1
		else
			break
		end
	end
	return i
end

local parseValue: (s: string, i: number) -> (any, number)

local function encodeUtf8(cp: number): string
	if cp < 0x80 then
		return string.char(cp)
	elseif cp < 0x800 then
		return string.char(0xC0 + math.floor(cp / 64), 0x80 + (cp % 64))
	elseif cp < 0x10000 then
		return string.char(
			0xE0 + math.floor(cp / 4096),
			0x80 + (math.floor(cp / 64) % 64),
			0x80 + (cp % 64)
		)
	end
	return string.char(
		0xF0 + math.floor(cp / 262144),
		0x80 + (math.floor(cp / 4096) % 64),
		0x80 + (math.floor(cp / 64) % 64),
		0x80 + (cp % 64)
	)
end

local function parseString(s: string, i: number): (string, number)
	-- s[i] is '"'
	i += 1
	local parts: { string } = {}
	local n = #s
	while i <= n do
		local ch = string.sub(s, i, i)
		if ch == '"' then
			return table.concat(parts), i + 1
		elseif ch == "\\" then
			local esc = string.sub(s, i + 1, i + 1)
			if esc == '"' or esc == "\\" or esc == "/" then
				table.insert(parts, esc)
				i += 2
			elseif esc == "b" then
				table.insert(parts, "\b")
				i += 2
			elseif esc == "f" then
				table.insert(parts, "\f")
				i += 2
			elseif esc == "n" then
				table.insert(parts, "\n")
				i += 2
			elseif esc == "r" then
				table.insert(parts, "\r")
				i += 2
			elseif esc == "t" then
				table.insert(parts, "\t")
				i += 2
			elseif esc == "u" then
				local hex = string.sub(s, i + 2, i + 5)
				local cp = tonumber(hex, 16)
				if cp == nil then
					error("invalid unicode escape")
				end
				table.insert(parts, encodeUtf8(cp))
				i += 6
			else
				error("invalid escape \\" .. esc)
			end
		else
			local nextSpecial = string.find(s, '[\\"]', i)
			if nextSpecial == nil then
				error("unterminated string")
			end
			table.insert(parts, string.sub(s, i, nextSpecial - 1))
			i = nextSpecial
		end
	end
	error("unterminated string")
end

local function parseArray(s: string, i: number): ({ any }, number)
	i = skipWs(s, i + 1)
	local out: { any } = {}
	if string.sub(s, i, i) == "]" then
		return out, i + 1
	end
	while true do
		local val
		val, i = parseValue(s, i)
		table.insert(out, val)
		i = skipWs(s, i)
		local ch = string.sub(s, i, i)
		if ch == "]" then
			return out, i + 1
		elseif ch == "," then
			i = skipWs(s, i + 1)
		else
			error("expected ',' or ']' in array")
		end
	end
end

local function parseObject(s: string, i: number): ({ [string]: any }, number)
	i = skipWs(s, i + 1)
	local out: { [string]: any } = {}
	if string.sub(s, i, i) == "}" then
		return out, i + 1
	end
	while true do
		if string.sub(s, i, i) ~= '"' then
			error("expected string key in object")
		end
		local key
		key, i = parseString(s, i)
		i = skipWs(s, i)
		if string.sub(s, i, i) ~= ":" then
			error("expected ':' after object key")
		end
		i = skipWs(s, i + 1)
		local val
		val, i = parseValue(s, i)
		out[key] = val
		i = skipWs(s, i)
		local ch = string.sub(s, i, i)
		if ch == "}" then
			return out, i + 1
		elseif ch == "," then
			i = skipWs(s, i + 1)
		else
			error("expected ',' or '}' in object")
		end
	end
end

parseValue = function(s: string, i: number): (any, number)
	i = skipWs(s, i)
	local ch = string.sub(s, i, i)
	if ch == '"' then
		return parseString(s, i)
	elseif ch == "[" then
		return parseArray(s, i)
	elseif ch == "{" then
		return parseObject(s, i)
	elseif string.sub(s, i, i + 3) == "true" then
		return true, i + 4
	elseif string.sub(s, i, i + 4) == "false" then
		return false, i + 5
	elseif string.sub(s, i, i + 3) == "null" then
		return nil, i + 4
	else
		local numStr = string.match(s, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", i)
		if numStr == nil or numStr == "" then
			error("unexpected JSON token at " .. tostring(i))
		end
		local num = tonumber(numStr)
		if num == nil then
			error("invalid number " .. numStr)
		end
		return num, i + #numStr
	end
end

function M.jsonDecode(raw: string?): any
	if type(raw) ~= "string" or raw == "" then
		return nil
	end
	local ok, val = pcall(function()
		local v = parseValue(raw, 1)
		return v
	end)
	if not ok then
		return nil
	end
	return val
end

local function jsonEscapeString(s: string): string
	local escaped = string.gsub(s, '[\\"\b\f\n\r\t]', function(c: string): string
		if c == "\\" then
			return "\\\\"
		elseif c == '"' then
			return '\\"'
		elseif c == "\b" then
			return "\\b"
		elseif c == "\f" then
			return "\\f"
		elseif c == "\n" then
			return "\\n"
		elseif c == "\r" then
			return "\\r"
		elseif c == "\t" then
			return "\\t"
		end
		return c
	end)
	return '"' .. escaped .. '"'
end

function M.jsonEncode(val: any): string
	local tv = type(val)
	if val == nil then
		return "null"
	elseif tv == "boolean" then
		return if val then "true" else "false"
	elseif tv == "number" then
		if val ~= val or val == math.huge or val == -math.huge then
			return "0"
		end
		return tostring(val)
	elseif tv == "string" then
		return jsonEscapeString(val)
	elseif tv == "table" then
		local t = val :: { [any]: any }
		local isArr = true
		local count = 0
		for k in pairs(t) do
			count += 1
			if type(k) ~= "number" or k < 1 or k ~= math.floor(k) then
				isArr = false
				break
			end
		end
		if isArr and count > 0 and count == #t then
			local parts: { string } = {}
			for idx = 1, #t do
				parts[idx] = M.jsonEncode(t[idx])
			end
			return "[" .. table.concat(parts, ",") .. "]"
		elseif count == 0 then
			return "[]"
		else
			local keys: { string } = {}
			for k in pairs(t) do
				if type(k) == "string" then
					table.insert(keys, k)
				end
			end
			table.sort(keys)
			local parts: { string } = {}
			for _, k in ipairs(keys) do
				table.insert(parts, jsonEscapeString(k) .. ":" .. M.jsonEncode(t[k]))
			end
			return "{" .. table.concat(parts, ",") .. "}"
		end
	end
	return "null"
end

function M.encodeKeyState(keys: { string }, timestampSec: number): string
	local keyParts: { string } = {}
	for i, k in ipairs(keys) do
		keyParts[i] = jsonEscapeString(k)
	end
	return '{"keys":[' .. table.concat(keyParts, ",") .. '],"t":' .. tostring(math.floor(timestampSec)) .. "}"
end

--------------------------------------------------------------------------------
-- Keycap Stack State Machine
--------------------------------------------------------------------------------

function M.entryOpacity(pos: number): number
	return math.max(0.25, 1.0 - pos * 0.22)
end

local function cloneStrings(list: { string }): { string }
	local out: { string } = {}
	for i, v in ipairs(list) do
		out[i] = v
	end
	return out
end

function M.sameKeys(a: { string }, b: { string }): boolean
	if #a ~= #b then
		return false
	end
	local sa = cloneStrings(a)
	local sb = cloneStrings(b)
	table.sort(sa)
	table.sort(sb)
	for i = 1, #sa do
		if sa[i] ~= sb[i] then
			return false
		end
	end
	return true
end

function M.isSupersetOf(base: { string }, nextKeys: { string }): boolean
	if #nextKeys <= #base then
		return false
	end
	local set: { [string]: boolean } = {}
	for _, k in ipairs(nextKeys) do
		set[k] = true
	end
	for _, k in ipairs(base) do
		if not set[k] then
			return false
		end
	end
	return true
end

function M.trimEntries(entries: { KeyEntry }, maxCount: number): { KeyEntry }
	local limit = math.max(1, math.min(5, math.floor(maxCount)))
	while #entries > limit do
		table.remove(entries)
	end
	return entries
end

function M.anchorY(state: any, screenHeight: number): number
	local isTopPreset = string.find(state.config.position, "top", 1, true) ~= nil
	local baseY = if isTopPreset then state.config.margin else (screenHeight - state.config.margin)
	return baseY + state.config.offsetY
end

function M.isTopHalf(state: any, screenHeight: number): boolean
	return M.anchorY(state, screenHeight) < (screenHeight / 2)
end

function M.displayModel(entries: { KeyEntry }, stackDown: boolean): { DisplayRow }
	local list: { DisplayRow } = {}
	local n = #entries
	if not stackDown then
		for i = n, 1, -1 do
			table.insert(list, { entry = entries[i], pos = i - 1 })
		end
	else
		for i = 1, n do
			table.insert(list, { entry = entries[i], pos = i - 1 })
		end
	end
	return list
end

-- Applies a decoded `{ keys = {...}, t = ... }` payload into state.entries.
-- Returns the Combo PressOutcome when a chord completes.
function M.applyKeys(
	state: any,
	rawKeys: { string }?,
	stateTimestampSec: number?,
	nowMs: number,
	nowSec: number
): combo.PressOutcome?
	local nextKeys: { string } = {}
	if not state.paused and type(rawKeys) == "table" then
		local tSec = stateTimestampSec or 0
		local fresh = true
		if tSec > 0 then
			local ageSec = nowSec - tSec
			if ageSec > math.ceil(M.MAX_STATE_AGE_MS / 1000) then
				fresh = false
			end
			state.last_state_t = tSec
		end
		if fresh then
			for _, k in ipairs(rawKeys) do
				if type(k) == "string" and k ~= "" then
					table.insert(nextKeys, k)
				end
			end
		end
	end

	-- Filter non-modifier keys in "bindings" mode
	if #nextKeys > 0 and state.config.mode == "bindings" then
		if combo.modCount(nextKeys) == 0 then
			nextKeys = {}
		end
	end

	local entries: { KeyEntry } = state.entries
	local outcome: combo.PressOutcome? = nil
	local function allocId(): number
		local nextId = (state.next_entry_id or 0) + 1
		state.next_entry_id = nextId
		return nextId
	end

	if #nextKeys == 0 then
		-- All keys released -> complete top held chord
		if #entries > 0 and entries[1].released_at_ms == 0 then
			local completed = cloneStrings(entries[1].keys)
			if combo.isModifierOnly(completed) then
				-- Modifier-only chords disappear immediately on release
				table.remove(entries, 1)
			else
				entries[1] = {
					id = entries[1].id,
					keys = entries[1].keys,
					released_at_ms = nowMs,
				}
				outcome = combo.press(state.combo, state.config.comboMode, completed)
			end
		end
	elseif #entries > 0 and M.sameKeys(entries[1].keys, nextKeys) then
		entries[1] = {
			id = entries[1].id,
			keys = entries[1].keys,
			released_at_ms = 0,
		}
		state.last_active_ms = nowMs
	elseif #entries > 0 and entries[1].released_at_ms == 0 and M.isSupersetOf(entries[1].keys, nextKeys) then
		-- Growing chord: replace in place so partial combos do not pollute history
		entries[1] = {
			id = entries[1].id,
			keys = nextKeys,
			released_at_ms = 0,
		}
		state.last_active_ms = nowMs
	else
		if #entries > 0 and entries[1].released_at_ms == 0 then
			local completed = cloneStrings(entries[1].keys)
			if combo.isModifierOnly(completed) then
				table.remove(entries, 1)
			else
				entries[1] = {
					id = entries[1].id,
					keys = entries[1].keys,
					released_at_ms = nowMs,
				}
				outcome = combo.press(state.combo, state.config.comboMode, completed)
			end
		end
		table.insert(entries, 1, {
			id = allocId(),
			keys = nextKeys,
			released_at_ms = 0,
		})
		state.last_active_ms = nowMs
	end

	M.trimEntries(entries, state.config.historyCount)
	state.opened = #entries > 0
	return outcome
end

-- Exact-deadline expiry check: releases stale held chords (>1500ms) and prunes expired linger rows.
-- Returns true if the overlay should now be hidden.
function M.pruneHistory(state: any, nowMs: number, nowSec: number): boolean
	local entries: { KeyEntry } = state.entries
	if #entries > 0 and entries[1].released_at_ms == 0 then
		local staleByEpoch = state.last_state_t > 0
			and (nowSec - state.last_state_t) > math.ceil(M.MAX_STATE_AGE_MS / 1000)
		local staleByClock = state.last_active_ms > 0 and (nowMs - state.last_active_ms) >= M.MAX_STATE_AGE_MS
		if staleByEpoch or staleByClock then
			if combo.isModifierOnly(entries[1].keys) then
				table.remove(entries, 1)
			else
				entries[1] = {
					id = entries[1].id,
					keys = entries[1].keys,
					released_at_ms = nowMs,
				}
			end
		end
	end

	local lingerMs = state.config.lingerMs
	local kept: { KeyEntry } = {}
	for _, e in ipairs(entries) do
		if e.released_at_ms == 0 or lingerMs <= 0 or (nowMs - e.released_at_ms) < lingerMs then
			table.insert(kept, e)
		end
	end
	M.trimEntries(kept, state.config.historyCount)
	state.entries = kept
	state.opened = #kept > 0

	if #kept == 0 and state.combo.score ~= 0 then
		combo.resetAll(state.combo)
	end
	return not state.opened
end

-- Computes exact remaining milliseconds until the next stale-chord or linger expiry,
-- clamped to >= MIN_EXPIRY_MS, or nil when no timed expiry is pending.
function M.nextExpiryMs(state: any, nowMs: number): number?
	local entries: { KeyEntry } = state.entries
	if #entries == 0 then
		return nil
	end
	local earliest: number? = nil
	local lingerMs = state.config.lingerMs

	if entries[1].released_at_ms == 0 then
		local age = if state.last_active_ms > 0 then math.max(0, nowMs - state.last_active_ms) else 0
		earliest = math.max(0, M.MAX_STATE_AGE_MS - age)
	end

	if lingerMs > 0 then
		for _, e in ipairs(entries) do
			if e.released_at_ms > 0 then
				local rem = math.max(0, lingerMs - math.max(0, nowMs - e.released_at_ms))
				if earliest == nil or rem < earliest then
					earliest = rem
				end
			end
		end
	end

	if earliest == nil then
		return nil
	end
	return math.max(M.MIN_EXPIRY_MS, math.ceil(earliest))
end

--------------------------------------------------------------------------------
-- Fullscreen Overlay ViewNode Rendering
--------------------------------------------------------------------------------

local function horizontalAlign(position: string): Align
	if string.find(position, "left", 1, true) ~= nil then
		return "start"
	elseif string.find(position, "right", 1, true) ~= nil then
		return "end"
	end
	return "center"
end

-- Minimum vertical clearance (logical px) from the top edge so top-half HUD cards always
-- sit cleanly below the top bar (26 * fontScale docked or +8px floating) with breathing room.
function M.minTopClearance(fontScale: number): number
	local scale = if type(fontScale) == "number" and fontScale > 0 then fontScale else 1.0
	local barClearance = math.ceil(26 * scale) + 8
	return math.max(48, barClearance + 14)
end

function M.renderOverlay(state: any, overlayCtx: OverlayCtx): ViewNode?
	if state.paused or #state.entries == 0 then
		return nil
	end

	local ctxAny: any = overlayCtx
	local screenW = if type(ctxAny) == "table" and type(ctxAny.width) == "number" and ctxAny.width > 0
		then ctxAny.width
		else 1920
	local screenH = if type(ctxAny) == "table" and type(ctxAny.height) == "number" and ctxAny.height > 0
		then ctxAny.height
		else 1080
	local fontScale = if type(ctxAny) == "table"
			and type(ctxAny.font_scale) == "number"
			and ctxAny.font_scale > 0
		then ctxAny.font_scale
		else 1.0
	local anchorY = M.anchorY(state, screenH)
	local topHalf = anchorY < (screenH / 2)
	local rows = M.displayModel(state.entries, topHalf)

	local rowNodes: { ViewNode } = {}
	for rowIdx, item in ipairs(rows) do
		local entryId = item.entry.id or rowIdx
		local chipNodes: { ViewNode } = {}
		for chipIdx, keyLabel in ipairs(item.entry.keys) do
			table.insert(
				chipNodes,
				ui.box({
					key = "kv-chip:" .. tostring(entryId) .. ":" .. tostring(chipIdx),
					padding = { v = 4, h = 9 },
					radius = 4,
					bg = "#ffffff1a",
					border_color = "#ffffff59",
					border_width = 1,
				}, {
					ui.text(keyLabel, {
						color = "popup.fg",
						font_weight = "bold",
					}),
				})
			)
		end

		table.insert(
			rowNodes,
			ui.row({
				key = "kv-row:" .. tostring(entryId),
				gap = 8,
				align = "center",
				opacity = M.entryOpacity(item.pos),
				transition = { opacity = 0.0, offset_y = 6 },
			}, chipNodes)
		)
	end

	local card = ui.col({
		key = "kv-card",
		hit_region = state.super_held == true,
		bg = "popup.bg",
		border_color = "popup.border",
		border_width = 2,
		padding = 10,
		gap = 6,
		on_hover_change = "card_hover",
		on_drag = "card_drag",
	}, rowNodes)

	local groupChildren: { ViewNode } = {}
	local showBanner = combo.bannerVisible(state.combo, state.config.comboMode)

	local bannerNode: ViewNode? = nil
	if showBanner then
		local bannerColor = combo.bannerColor(state.combo)
		local bannerItems: { ViewNode } = {}
		local popSlotChildren: { ViewNode } = {}
		if state.combo.pop_visible and state.combo.pop_text ~= "" and state.combo.pop_gen > 0 then
			table.insert(
				popSlotChildren,
				ui.text(state.combo.pop_text, {
					key = "kv-score-pop",
					color = state.combo.pop_color,
					font_weight = "bold",
					effect_sequence = {
						preset = "pop-up",
						trigger = state.combo.pop_gen,
					},
				})
			)
		end
		-- Fixed-height slot prevents `kv-combo-banner` from jumping vertically when pop text
		-- toggles or fades out.
		table.insert(
			bannerItems,
			ui.box({
				key = "kv-score-pop-slot",
				height = 18,
				align = horizontalAlign(state.config.position),
				justify = "center",
			}, popSlotChildren)
		)
		local bannerProps: { [string]: any } = {
			key = "kv-combo-banner",
			bg = "popup.bg",
			border_color = bannerColor,
			border_width = 2,
			padding = { v = 6, h = 14 },
			motion = "glide",
		}
		if state.combo.count >= 10 then
			bannerProps.loop_opacity = { period = 1.4, low = 0.78, high = 1.0, fps = 30 }
		end
		table.insert(
			bannerItems,
			ui.box(bannerProps, {
				ui.text(combo.bannerText(state.combo), {
					color = bannerColor,
					font_weight = "bold",
					motion = "glide",
				}),
			})
		)
		bannerNode = ui.col({
			key = "kv-combo-wrap",
			gap = 4,
			align = horizontalAlign(state.config.position),
		}, bannerItems)
	end

	if topHalf then
		if bannerNode ~= nil then
			table.insert(groupChildren, bannerNode)
		end
		table.insert(groupChildren, card)
	else
		table.insert(groupChildren, card)
		if bannerNode ~= nil then
			table.insert(groupChildren, bannerNode)
		end
	end

	if state.debug_overlay then
		local debugStr = "offX="
			.. tostring(state.config.offsetX)
			.. " offY="
			.. tostring(state.config.offsetY)
			.. " half="
			.. (if topHalf then "top" else "bottom")
			.. (if state.dragging then " DRAG" else "")
		table.insert(
			groupChildren,
			ui.box({
				key = "kv-debug",
				bg = "popup.bg",
				border_color = "popup.border",
				border_width = 1,
				padding = 8,
			}, {
				ui.text(debugStr, {
					color = "popup.fg",
					font_size = 11,
				}),
			})
		)
	end

	local marginPx = state.config.margin
	local minTop = math.min(math.floor(screenH / 2), M.minTopClearance(fontScale))
	local padTop = if topHalf then math.max(minTop, anchorY) else 0
	local padBottom = if not topHalf then math.max(0, screenH - anchorY) else 0
	local padLeft = math.max(0, marginPx + state.config.offsetX)
	local padRight = math.max(0, marginPx - state.config.offsetX)

	local rootChildren: { ViewNode } = {}
	if not topHalf then
		table.insert(rootChildren, ui.spacer())
	end
	local groupProps: { [string]: any } = {
		key = "kv-group",
		gap = 8,
		align = horizontalAlign(state.config.position),
	}
	if state.combo.count >= 20 then
		groupProps.effect_sequence = "jitter"
	elseif state.combo.shake_gen > 0 and state.combo.shake_amp > 0 then
		groupProps.effect_sequence = {
			preset = "shake",
			amplitude = state.combo.shake_amp,
			trigger = state.combo.shake_gen,
		}
	end
	table.insert(rootChildren, ui.col(groupProps, groupChildren))

	return ui.col({
		key = "kv-overlay-root",
		width = screenW,
		height = screenH,
		align = horizontalAlign(state.config.position),
		justify = if topHalf then "start" else "end",
		padding = {
			top = padTop,
			right = padRight,
			bottom = padBottom,
			left = padLeft,
		},
	}, rootChildren)
end

return M
