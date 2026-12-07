--!strict
-- runeshell.notifications first-party extension entrypoint.
-- Native Notification Center bar bell widget and popup panel with zero idle polling.

local Panel = require("panel")

type NotificationActionItem = Panel.NotificationActionItem
type NotificationEntry = Panel.NotificationEntry
type NotificationsState = Panel.NotificationsState

local M = {}

local EXT_ID = "runeshell.notifications"
local HISTORY_FETCH_LIMIT = 100

local function normalize_action(raw: any): NotificationActionItem?
	if type(raw) ~= "table" or type(raw.key) ~= "string" or raw.key == "" then
		return nil
	end
	local label = if type(raw.label) == "string" and raw.label ~= "" then raw.label else raw.key
	local icon_name = if type(raw.icon_name) == "string" and raw.icon_name ~= "" then raw.icon_name else nil
	return {
		key = raw.key,
		label = label,
		icon_name = icon_name,
	}
end

local function normalize_entry(raw: any, active_ids: { [number]: boolean }): NotificationEntry?
	if type(raw) ~= "table" or type(raw.id) ~= "number" then
		return nil
	end
	local id = math.floor(raw.id)
	local actions: { NotificationActionItem } = {}
	if type(raw.actions) == "table" then
		for _, raw_act in ipairs(raw.actions) do
			local act = normalize_action(raw_act)
			if act ~= nil then
				table.insert(actions, act)
			end
		end
	end

	local omarchy_glyph: string? = nil
	if type(raw.omarchy_glyph) == "string" and raw.omarchy_glyph ~= "" then
		omarchy_glyph = raw.omarchy_glyph
	elseif type(raw.overlay) == "table" and type(raw.overlay.omarchy_glyph) == "string" and raw.overlay.omarchy_glyph ~= "" then
		omarchy_glyph = raw.overlay.omarchy_glyph
	end

	local body_plain = if type(raw.body_plain) == "string"
		then raw.body_plain
		elseif type(raw.body) == "string" then raw.body
		else ""

	local urgency = if type(raw.urgency) == "string" and raw.urgency ~= ""
		then string.lower(raw.urgency)
		else "normal"

	return {
		id = id,
		app_name = if type(raw.app_name) == "string" then raw.app_name else "",
		desktop_entry = if type(raw.desktop_entry) == "string" and raw.desktop_entry ~= ""
			then raw.desktop_entry
			else nil,
		source_origin = if type(raw.source_origin) == "string" and raw.source_origin ~= ""
			then raw.source_origin
			else nil,
		category = if type(raw.category) == "string" and raw.category ~= "" then raw.category else nil,
		app_icon = if type(raw.app_icon) == "string" and raw.app_icon ~= "" then raw.app_icon else nil,
		app_icon_path = if type(raw.app_icon_path) == "string" and raw.app_icon_path ~= ""
			then raw.app_icon_path
			else nil,
		app_icon_symbolic = raw.app_icon_symbolic == true,
		image_path = if type(raw.image_path) == "string" and raw.image_path ~= "" then raw.image_path else nil,
		summary = if type(raw.summary) == "string" then raw.summary else "",
		body_plain = body_plain,
		urgency = urgency,
		actions = actions,
		omarchy_glyph = omarchy_glyph,
		created_at_ms = if type(raw.created_at_ms) == "number" then math.floor(raw.created_at_ms) else 0,
		silenced = raw.silenced == true,
		read = raw.read == true,
		is_active = raw.is_active == true or active_ids[id] == true,
	}
end

local function compute_fingerprint(state: NotificationsState): string
	local muted_list: { string } = {}
	for k, v in pairs(state.muted_apps) do
		if v then
			table.insert(muted_list, k)
		end
	end
	table.sort(muted_list)

	local active_list: { number } = {}
	for id, v in pairs(state.active_ids) do
		if v then
			table.insert(active_list, id)
		end
	end
	table.sort(active_list)

	local parts: { string } = {
		if state.owned_dbus then "1" else "0",
		state.owner_name or "",
		if state.dnd then "1" else "0",
		tostring(state.active_count),
		tostring(state.unread_count),
		"M:" .. table.concat(muted_list, ","),
		"A:" .. tostring(#active_list),
	}
	for _, id in ipairs(active_list) do
		table.insert(parts, tostring(id))
	end

	table.insert(parts, "H:" .. tostring(#state.history))
	for _, item in ipairs(state.history) do
		local act_keys: { string } = {}
		for _, a in ipairs(item.actions) do
			table.insert(act_keys, a.key .. "=" .. a.label)
		end
		table.insert(
			parts,
			string.format(
				"%d|%s|%s|%s|%s|%s|%d|%s|%s|%s",
				item.id,
				item.app_name,
				item.source_origin or "",
				item.summary,
				item.body_plain,
				item.urgency,
				item.created_at_ms,
				if item.read then "1" else "0",
				if item.silenced then "1" else "0",
				table.concat(act_keys, ",")
			)
		)
	end

	return table.concat(parts, ";")
end

local function update_fingerprint(state: NotificationsState): boolean
	local next_fp = compute_fingerprint(state)
	local changed = next_fp ~= state.fingerprint
	state.fingerprint = next_fp
	return changed
end

local function apply_status_table(state: NotificationsState, status: any)
	if type(status) ~= "table" then
		return
	end
	if type(status.owned_dbus) == "boolean" then
		state.owned_dbus = status.owned_dbus
	elseif type(status.dbus_owned) == "boolean" then
		state.owned_dbus = status.dbus_owned
	end
	if type(status.owner_name) == "string" and status.owner_name ~= "" then
		state.owner_name = status.owner_name
	elseif status.owner_name == nil and (status.owned_dbus == true or status.dbus_owned == true) then
		state.owner_name = nil
	end
	if type(status.dnd) == "boolean" then
		state.dnd = status.dnd
	end
	if type(status.active_count) == "number" then
		state.active_count = math.max(0, math.floor(status.active_count))
	end
	if type(status.unread_count) == "number" then
		state.unread_count = math.max(0, math.floor(status.unread_count))
	end
	if type(status.muted_apps) == "table" then
		local muted: { [string]: boolean } = {}
		for _, app in ipairs(status.muted_apps) do
			if type(app) == "string" and app ~= "" then
				muted[string.lower(app)] = true
			end
		end
		state.muted_apps = muted
	end
end

local function apply_active_list(state: NotificationsState, list: any)
	if type(list) ~= "table" then
		return
	end
	local ids: { [number]: boolean } = {}
	local count = 0
	for _, raw in ipairs(list) do
		if type(raw) == "table" and type(raw.id) == "number" then
			ids[math.floor(raw.id)] = true
			count += 1
		end
	end
	state.active_ids = ids
	state.active_count = count
end

local function apply_history_list(state: NotificationsState, list: any)
	if type(list) ~= "table" then
		return
	end
	local entries: { NotificationEntry } = {}
	for _, raw in ipairs(list) do
		local entry = normalize_entry(raw, state.active_ids)
		if entry ~= nil then
			table.insert(entries, entry)
		end
	end
	state.history = entries
end

local function refresh_all(state: NotificationsState): boolean
	local ok_status, status = pcall(shell.notifications.status)
	if ok_status and type(status) == "table" then
		apply_status_table(state, status)
	else
		local ok_dnd, dnd = pcall(shell.notifications.is_dnd)
		if ok_dnd and type(dnd) == "boolean" then
			state.dnd = dnd
		end
	end

	local ok_active, active = pcall(shell.notifications.list_active)
	if ok_active and type(active) == "table" then
		apply_active_list(state, active)
	end

	local ok_hist, hist = pcall(shell.notifications.list_history, HISTORY_FETCH_LIMIT)
	if ok_hist and type(hist) == "table" then
		apply_history_list(state, hist)
	end

	return update_fingerprint(state)
end

local function is_notification_payload(payload: any): boolean
	if type(payload) ~= "table" then
		return false
	end
	return payload.owned_dbus ~= nil
		or payload.dbus_owned ~= nil
		or payload.dnd ~= nil
		or payload.unread_count ~= nil
		or payload.active_count ~= nil
		or type(payload.history) == "table"
		or type(payload.active) == "table"
		or type(payload.active_toasts) == "table"
end

local function apply_event_payload(state: NotificationsState, payload: any): boolean
	if not is_notification_payload(payload) then
		return refresh_all(state)
	end

	apply_status_table(state, payload)

	local has_active = type(payload.active) == "table" or type(payload.active_toasts) == "table"
	if type(payload.active) == "table" then
		apply_active_list(state, payload.active)
	elseif type(payload.active_toasts) == "table" then
		apply_active_list(state, payload.active_toasts)
	end

	local has_history = type(payload.history) == "table"
	if has_history then
		apply_history_list(state, payload.history)
	else
		-- Summary-only status event: pull current lists so Notification Center stays fresh.
		if not has_active then
			local ok_active, active = pcall(shell.notifications.list_active)
			if ok_active and type(active) == "table" then
				apply_active_list(state, active)
			end
		end
		local ok_hist, hist = pcall(shell.notifications.list_history, HISTORY_FETCH_LIMIT)
		if ok_hist and type(hist) == "table" then
			apply_history_list(state, hist)
		end
	end

	return update_fingerprint(state)
end

local function handle_panel_opened(state: NotificationsState)
	state.panel_open = true
	local ok_mark = pcall(shell.notifications.mark_all_read)
	if ok_mark then
		state.unread_count = 0
		for _, item in ipairs(state.history) do
			item.read = true
		end
	end
	refresh_all(state)
end

local function remove_local_history_id(state: NotificationsState, id: number)
	local next_hist: { NotificationEntry } = {}
	local unread = 0
	for _, item in ipairs(state.history) do
		if item.id ~= id then
			table.insert(next_hist, item)
			if not item.read then
				unread += 1
			end
		end
	end
	state.history = next_hist
	state.unread_count = unread
	state.active_ids[id] = nil
end

local function set_dnd_state(state: NotificationsState, desired: boolean?)
	local ok: boolean
	local res: any
	if desired ~= nil then
		ok, res = pcall(shell.notifications.set_dnd, desired)
	else
		ok, res = pcall(shell.notifications.toggle_dnd)
	end
	if ok and type(res) == "boolean" then
		state.dnd = res
		update_fingerprint(state)
	else
		refresh_all(state)
	end
end

function M.init(ctx: any): NotificationsState
	local cfg = if type(ctx) == "table" and type(ctx.config) == "table" then ctx.config else {}
	local group_by_app = cfg.groupByApp ~= false
	local state: NotificationsState = {
		config = cfg,
		show_unread_count = cfg.showUnreadCount == true,
		group_by_app = group_by_app,
		view_mode = if group_by_app then "grouped" else "all",
		view_mode_overridden = false,
		owned_dbus = true,
		owner_name = nil,
		dnd = false,
		active_count = 0,
		unread_count = 0,
		active_ids = {},
		muted_apps = {},
		history = {},
		collapsed_groups = {},
		panel_open = false,
		panel_open_by_monitor = {},
		fingerprint = "",
		destroyed = false,
	}

	pcall(shell.notifications.on_change)
	pcall(shell.ipc.register, EXT_ID)
	refresh_all(state)
	return state
end

function M.render_bar(state: NotificationsState, monitor_ctx: any): any
	if state.destroyed then
		return nil
	end
	if type(monitor_ctx) == "table" then
		local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
			then monitor_ctx.monitor_name
			else "primary"
		state.panel_open_by_monitor[mon] = monitor_ctx.panel_open == true
		local any_open = false
		for _, open in pairs(state.panel_open_by_monitor) do
			if open then
				any_open = true
				break
			end
		end
		state.panel_open = any_open
	end
	return Panel.render_bar(state, monitor_ctx)
end

function M.render_panel(state: NotificationsState, panel_ctx: any): any
	if state.destroyed then
		return nil
	end
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: NotificationsState, action_id: string, payload: any)
	if state.destroyed then
		return
	end

	if action_id == "toggle_panel" then
		local monitor = if type(payload) == "table" then payload.monitor else nil
		local next_open = not state.panel_open
		pcall(shell.ui.toggle_panel, EXT_ID, monitor)
		if next_open then
			handle_panel_opened(state)
		else
			state.panel_open = false
		end
	elseif action_id == "toggle_dnd" then
		local desired: boolean? = nil
		if type(payload) == "boolean" then
			desired = payload
		elseif type(payload) == "table" and type(payload.checked) == "boolean" then
			desired = payload.checked
		end
		set_dnd_state(state, desired)
	elseif action_id == "set_view_mode" then
		local value: string? = nil
		if type(payload) == "string" then
			value = payload
		elseif type(payload) == "table" and type(payload.value) == "string" then
			value = payload.value
		end
		if value == "all" or value == "unread" or value == "grouped" then
			state.view_mode = value
			state.view_mode_overridden = true
		end
	elseif action_id == "toggle_group" then
		local group_key = if type(payload) == "table" and type(payload.group) == "string"
			then payload.group
			elseif type(payload) == "string" then payload
			else nil
		if group_key ~= nil and group_key ~= "" then
			state.collapsed_groups[group_key] = not (state.collapsed_groups[group_key] == true)
		end
	elseif action_id == "dismiss_group" then
		if type(payload) == "table" and type(payload.ids) == "table" then
			for _, raw_id in ipairs(payload.ids) do
				local id = tonumber(raw_id)
				if id ~= nil then
					local nid = math.floor(id)
					local ok = pcall(shell.notifications.remove_history, nid)
					if ok then
						remove_local_history_id(state, nid)
					end
				end
			end
			refresh_all(state)
		end
	elseif action_id == "invoke_notification" then
		local id = if type(payload) == "table" then tonumber(payload.id) else tonumber(payload)
		if id ~= nil then
			pcall(shell.notifications.invoke, math.floor(id))
			refresh_all(state)
		end
	elseif action_id == "invoke_action" then
		if type(payload) == "table" then
			local id = tonumber(payload.id)
			local key = payload.key
			if id ~= nil and type(key) == "string" and key ~= "" then
				pcall(shell.notifications.invoke_action, math.floor(id), key)
				refresh_all(state)
			end
		end
	elseif action_id == "remove_history" then
		local id = if type(payload) == "table" then tonumber(payload.id) else tonumber(payload)
		if id ~= nil then
			local nid = math.floor(id)
			local ok = pcall(shell.notifications.remove_history, nid)
			if ok then
				remove_local_history_id(state, nid)
			end
			refresh_all(state)
		end
	elseif action_id == "clear_history" then
		local ok = pcall(shell.notifications.clear_history)
		if ok then
			state.history = {}
			state.unread_count = 0
		end
		refresh_all(state)
	elseif action_id == "toggle_app_muted" then
		if type(payload) == "table" and type(payload.app_name) == "string" and payload.app_name ~= "" then
			local app_name = payload.app_name
			local app_key = string.lower(app_name)
			local desired = if type(payload.muted) == "boolean"
				then payload.muted
				else not (state.muted_apps[app_key] == true)
			local ok = pcall(shell.notifications.set_app_muted, app_name, desired)
			if ok then
				state.muted_apps[app_key] = if desired then true else nil
			end
			refresh_all(state)
		end
	elseif action_id == "send_test" then
		pcall(shell.notifications.send_test)
		refresh_all(state)
	elseif action_id == "open_settings" then
		pcall(shell.ui.open_settings, "notifications")
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then (payload.key or "") else tostring(payload or "")
		if key == "Escape" then
			state.panel_open = false
			pcall(shell.ui.close_panel, EXT_ID)
		elseif key == "d" or key == "D" then
			set_dnd_state(state, nil)
		elseif key == "r" or key == "R" then
			refresh_all(state)
		end
	end
end

-- Returns `true` ONLY when notification state visually changed; returns `false` on no-ops
-- so ExtensionManager suppresses redundant bar cache invalidation and redraws.
function M.on_event(state: NotificationsState, topic: string, payload: any): boolean
	if state.destroyed then
		return false
	end
	if topic == "notifications.changed" then
		return apply_event_payload(state, payload)
	end
	return false
end

function M.on_ipc(state: NotificationsState, action: string, args: { any }): any
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	if action == "ping" then
		return { ok = true, pong = true }
	elseif action == "status" then
		return {
			ok = true,
			owned_dbus = state.owned_dbus,
			owner_name = state.owner_name,
			dnd = state.dnd,
			active_count = state.active_count,
			history_count = #state.history,
			unread_count = state.unread_count,
			panel_open = state.panel_open,
		}
	elseif action == "open" or action == "show" then
		handle_panel_opened(state)
		pcall(shell.ui.open_panel, EXT_ID)
		return { ok = true, open = true }
	elseif action == "close" or action == "hide" then
		state.panel_open = false
		pcall(shell.ui.close_panel, EXT_ID)
		return { ok = true, open = false }
	elseif action == "toggle" then
		local next_open = not state.panel_open
		if next_open then
			handle_panel_opened(state)
		else
			state.panel_open = false
		end
		pcall(shell.ui.toggle_panel, EXT_ID)
		return { ok = true, open = state.panel_open }
	elseif action == "toggle_dnd" then
		local ok, res = pcall(shell.notifications.toggle_dnd)
		if ok and type(res) == "boolean" then
			state.dnd = res
			update_fingerprint(state)
		else
			refresh_all(state)
		end
		return { ok = ok, dnd = state.dnd }
	elseif action == "clear" then
		local ok = pcall(shell.notifications.clear_history)
		if ok then
			state.history = {}
			state.unread_count = 0
		end
		refresh_all(state)
		return { ok = ok, history_count = #state.history }
	elseif action == "dismiss" then
		local raw_id = if type(args) == "table" then tonumber(args[1]) else nil
		local id: number? = if raw_id ~= nil then math.floor(raw_id) else nil
		local ok, res = pcall(shell.notifications.dismiss, id)
		refresh_all(state)
		return { ok = ok, dismissed = res == true }
	elseif action == "dismiss_all" then
		local ok, res = pcall(shell.notifications.dismiss_all)
		refresh_all(state)
		return {
			ok = ok,
			count = if ok and type(res) == "number" then math.floor(res) else 0,
		}
	end

	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: NotificationsState, new_config: { [string]: any })
	state.config = new_config or {}
	state.show_unread_count = state.config.showUnreadCount == true
	state.group_by_app = state.config.groupByApp ~= false
	if not state.view_mode_overridden then
		state.view_mode = if state.group_by_app then "grouped" else "all"
	end
end

function M.destroy(state: NotificationsState)
	state.destroyed = true
	state.panel_open = false
end

return M
