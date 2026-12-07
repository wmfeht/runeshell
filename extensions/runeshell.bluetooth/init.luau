--!strict
-- runeshell.bluetooth first-party extension entrypoint.
-- Native BlueZ Bluetooth bar widget and popup panel with zero idle polling.

local Panel = require("panel")

type BluetoothAdapter = Panel.BluetoothAdapter
type BluetoothDevice = Panel.BluetoothDevice
type BluetoothState = Panel.BluetoothState

local M = {}

local EXT_ID = "runeshell.bluetooth"

local function normalize_adapter(raw: any): BluetoothAdapter?
	if type(raw) ~= "table" then
		return nil
	end
	local path = if type(raw.path) == "string" then raw.path else ""
	return {
		path = path,
		alias = if type(raw.alias) == "string" then raw.alias else "",
		powered = raw.powered == true,
		discovering = raw.discovering == true,
		discoverable = raw.discoverable == true,
	}
end

local function normalize_device(raw: any): BluetoothDevice?
	if type(raw) ~= "table" or type(raw.address) ~= "string" or raw.address == "" then
		return nil
	end
	return {
		path = if type(raw.path) == "string" then raw.path else "",
		address = raw.address,
		name = if type(raw.name) == "string" then raw.name else "",
		alias = if type(raw.alias) == "string" then raw.alias else "",
		icon = if type(raw.icon) == "string" and raw.icon ~= "" then raw.icon else nil,
		paired = raw.paired == true,
		trusted = raw.trusted == true,
		connected = raw.connected == true,
		blocked = raw.blocked == true,
		rssi = if type(raw.rssi) == "number" then raw.rssi else nil,
		battery_pct = if type(raw.battery_pct) == "number" then raw.battery_pct else nil,
	}
end

local function compute_fingerprint(state: BluetoothState): string
	local parts: { string } = {
		if state.available then "1" else "0",
		"A:" .. tostring(#state.adapters),
	}

	for _, a in ipairs(state.adapters) do
		table.insert(
			parts,
			string.format(
				"%s|%s|%s|%s|%s",
				a.path,
				a.alias,
				if a.powered then "1" else "0",
				if a.discovering then "1" else "0",
				if a.discoverable then "1" else "0"
			)
		)
	end

	table.insert(parts, "D:" .. tostring(#state.devices))
	for _, d in ipairs(state.devices) do
		table.insert(
			parts,
			string.format(
				"%s|%s|%s|%s|%s|%s|%s|%s|%s|%s|%s",
				d.path,
				d.address,
				d.name,
				d.alias,
				d.icon or "",
				if d.paired then "1" else "0",
				if d.trusted then "1" else "0",
				if d.connected then "1" else "0",
				if d.blocked then "1" else "0",
				if d.rssi ~= nil then tostring(d.rssi) else "",
				if d.battery_pct ~= nil then tostring(d.battery_pct) else ""
			)
		)
	end

	return table.concat(parts, ";")
end

local function is_bluetooth_snapshot(snap: any): boolean
	if type(snap) ~= "table" then
		return false
	end
	return snap.available ~= nil or type(snap.adapters) == "table" or type(snap.devices) == "table"
end

local function apply_snapshot(state: BluetoothState, snap: any): boolean
	if not is_bluetooth_snapshot(snap) then
		return false
	end

	if snap.available ~= nil then
		state.available = snap.available == true
	end

	if type(snap.adapters) == "table" then
		local adapters: { BluetoothAdapter } = {}
		for _, item in ipairs(snap.adapters) do
			local a = normalize_adapter(item)
			if a ~= nil then
				table.insert(adapters, a)
			end
		end
		state.adapters = adapters
	end

	if type(snap.devices) == "table" then
		local devices: { BluetoothDevice } = {}
		for _, item in ipairs(snap.devices) do
			local d = normalize_device(item)
			if d ~= nil then
				table.insert(devices, d)
			end
		end
		state.devices = devices
	end

	local adapter = Panel.default_adapter(state)
	if adapter == nil or not adapter.powered then
		state.owns_discovery = false
		state.discovery_confirmed = false
	elseif adapter.discovering then
		state.discovery_confirmed = true
	else
		-- Only clear owns_discovery once BlueZ transitions discovering from true back to false.
		if state.discovery_confirmed then
			state.owns_discovery = false
		end
		state.discovery_confirmed = false
	end

	local next_fp = compute_fingerprint(state)
	local changed = next_fp ~= state.fingerprint
	state.fingerprint = next_fp
	return changed
end

local function device_name_for(state: BluetoothState, address: string): string
	for _, dev in ipairs(state.devices) do
		if dev.address == address then
			return Panel.device_display_name(dev)
		end
	end
	return address
end

local function refresh_status(state: BluetoothState): boolean
	local ok, snap = pcall(shell.bluetooth.status)
	if ok and is_bluetooth_snapshot(snap) then
		return apply_snapshot(state, snap)
	end
	return false
end

local function set_discovery(state: BluetoothState, enable: boolean): boolean
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil or not adapter.powered then
		state.owns_discovery = false
		state.discovery_confirmed = false
		return false
	end
	local ok = pcall(shell.bluetooth.set_discovery, enable)
	if ok then
		-- Keep optimistic state; BlueZ updates Discovering asynchronously via bluetooth.changed.
		adapter.discovering = enable
		state.owns_discovery = enable
		state.discovery_confirmed = false
		state.status_message = nil
		state.fingerprint = compute_fingerprint(state)
		return true
	end
	state.status_message = if enable then "Failed to start Bluetooth scan" else "Failed to stop Bluetooth scan"
	return false
end

local function stop_owned_discovery(state: BluetoothState)
	if not state.owns_discovery then
		return
	end
	state.owns_discovery = false
	state.discovery_confirmed = false
	local adapter = Panel.default_adapter(state)
	if state.available and adapter ~= nil and adapter.powered then
		pcall(shell.bluetooth.set_discovery, false)
		adapter.discovering = false
		state.fingerprint = compute_fingerprint(state)
	end
end

local function handle_panel_opened(state: BluetoothState)
	state.panel_open = true
	state.status_message = nil
	refresh_status(state)
	local adapter = Panel.default_adapter(state)
	if state.auto_scan_on_open and state.available and adapter ~= nil and adapter.powered and not adapter.discovering then
		set_discovery(state, true)
	end
end

local function handle_panel_closed(state: BluetoothState)
	state.panel_open = false
	state.panel_open_by_monitor = {}
	state.status_message = nil
	stop_owned_discovery(state)
end

local function set_powered(state: BluetoothState, desired: boolean): boolean
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil then
		return false
	end
	local ok = pcall(shell.bluetooth.set_powered, desired)
	if ok then
		-- Keep optimistic state; BlueZ updates Powered asynchronously via bluetooth.changed.
		adapter.powered = desired
		if not desired then
			adapter.discovering = false
			state.owns_discovery = false
			state.discovery_confirmed = false
		end
		state.status_message = nil
		state.fingerprint = compute_fingerprint(state)
		return true
	end
	state.status_message = if desired then "Failed to turn on Bluetooth" else "Failed to turn off Bluetooth"
	return false
end

local function parse_bool_arg(val: any): boolean?
	if type(val) == "boolean" then
		return val
	elseif type(val) == "string" then
		local lower = string.lower(val)
		if lower == "on" or lower == "true" or lower == "start" or lower == "1" then
			return true
		elseif lower == "off" or lower == "false" or lower == "stop" or lower == "0" then
			return false
		end
	end
	return nil
end

function M.init(ctx: any): BluetoothState
	local cfg = if type(ctx) == "table" and type(ctx.config) == "table" then ctx.config else {}
	local state: BluetoothState = {
		config = cfg,
		auto_scan_on_open = cfg.autoScanOnOpen ~= false,
		show_badge = cfg.showBadge ~= false,
		available = false,
		adapters = {},
		devices = {},
		panel_open = false,
		panel_open_by_monitor = {},
		owns_discovery = false,
		discovery_confirmed = false,
		status_message = nil,
		fingerprint = "",
		destroyed = false,
	}

	shell.bluetooth.on_change()
	shell.ipc.register(EXT_ID)
	refresh_status(state)
	return state
end

function M.render_bar(state: BluetoothState, monitor_ctx: any): any
	if state.destroyed then
		return nil
	end
	if type(monitor_ctx) == "table" then
		local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
			then monitor_ctx.monitor_name
			else "primary"
		-- Compute previous open state strictly from observed monitor_ctx.panel_open values
		-- so a render_bar call before the host opens the popout never prematurely stops discovery.
		local was_any_open = false
		for _, open in pairs(state.panel_open_by_monitor) do
			if open then
				was_any_open = true
				break
			end
		end
		state.panel_open_by_monitor[mon] = monitor_ctx.panel_open == true
		local any_open = false
		for _, open in pairs(state.panel_open_by_monitor) do
			if open then
				any_open = true
				break
			end
		end
		if any_open then
			state.panel_open = true
		elseif was_any_open then
			handle_panel_closed(state)
		end
	end
	return Panel.render_bar(state, monitor_ctx)
end

function M.render_panel(state: BluetoothState, panel_ctx: any): any
	if state.destroyed then
		return nil
	end
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: BluetoothState, action_id: string, payload: any)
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
			handle_panel_closed(state)
		end
	elseif action_id == "toggle_power" then
		local adapter = Panel.default_adapter(state)
		if adapter == nil then
			return
		end
		local desired = not adapter.powered
		if type(payload) == "boolean" then
			desired = payload
		elseif type(payload) == "table" and type(payload.checked) == "boolean" then
			desired = payload.checked
		end
		set_powered(state, desired)
	elseif action_id == "toggle_scan" then
		local adapter = Panel.default_adapter(state)
		if adapter == nil or not adapter.powered then
			return
		end
		set_discovery(state, not adapter.discovering)
	elseif action_id == "connect_device" then
		local address = if type(payload) == "table" then payload.address else payload
		if type(address) == "string" and address ~= "" then
			local ok, res = pcall(shell.bluetooth.connect, address)
			if not ok or res == false then
				state.status_message = "Failed to connect to " .. device_name_for(state, address)
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "disconnect_device" then
		local address = if type(payload) == "table" then payload.address else payload
		if type(address) == "string" and address ~= "" then
			local ok, res = pcall(shell.bluetooth.disconnect, address)
			if not ok or res == false then
				state.status_message = "Failed to disconnect " .. device_name_for(state, address)
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "pair_device" then
		local address = if type(payload) == "table" then payload.address else payload
		if type(address) == "string" and address ~= "" then
			local name = device_name_for(state, address)
			local ok_pair, pair_res = pcall(shell.bluetooth.pair, address)
			if not ok_pair or pair_res == false then
				state.status_message = "Failed to pair with " .. name
				refresh_status(state)
				return
			end
			local ok_trust, trust_res = pcall(shell.bluetooth.set_trusted, address, true)
			if not ok_trust or trust_res == false then
				state.status_message = "Paired " .. name .. ", but failed to trust device"
				refresh_status(state)
				return
			end
			local ok_conn, conn_res = pcall(shell.bluetooth.connect, address)
			if not ok_conn or conn_res == false then
				state.status_message = "Paired " .. name .. ", but failed to connect"
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "remove_device" then
		local address = if type(payload) == "table" then payload.address else payload
		if type(address) == "string" and address ~= "" then
			local name = device_name_for(state, address)
			local ok, res = pcall(shell.bluetooth.remove, address)
			if not ok or res == false then
				state.status_message = "Failed to forget " .. name
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then (payload.key or "") else tostring(payload or "")
		if key == "Escape" then
			handle_panel_closed(state)
			pcall(shell.ui.close_panel, EXT_ID)
		elseif key == "b" or key == "B" then
			local adapter = Panel.default_adapter(state)
			if adapter ~= nil then
				set_powered(state, not adapter.powered)
			end
		elseif key == "s" or key == "S" or key == "r" or key == "R" then
			local adapter = Panel.default_adapter(state)
			if adapter ~= nil and adapter.powered then
				set_discovery(state, not adapter.discovering)
			end
		end
	end
end

-- Returns `true` ONLY when Bluetooth state visually changed; returns `false` on no-ops
-- so ExtensionManager suppresses redundant bar cache invalidation and redraws.
function M.on_event(state: BluetoothState, topic: string, payload: any): boolean
	if state.destroyed then
		return false
	end
	if topic == "bluetooth.changed" then
		if is_bluetooth_snapshot(payload) then
			return apply_snapshot(state, payload)
		end
		return refresh_status(state)
	end
	return false
end

function M.on_ipc(state: BluetoothState, action: string, args: { any }): any
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	if action == "open" or action == "show" then
		handle_panel_opened(state)
		pcall(shell.ui.open_panel, EXT_ID)
		return { ok = true, open = true }
	elseif action == "close" or action == "hide" then
		handle_panel_closed(state)
		pcall(shell.ui.close_panel, EXT_ID)
		return { ok = true, open = false }
	elseif action == "toggle" then
		local next_open = not state.panel_open
		if next_open then
			handle_panel_opened(state)
		else
			handle_panel_closed(state)
		end
		pcall(shell.ui.toggle_panel, EXT_ID)
		return { ok = true, open = state.panel_open }
	elseif action == "power" then
		local adapter = Panel.default_adapter(state)
		if not state.available or adapter == nil then
			return { ok = false, error = "bluetooth unavailable" }
		end
		local explicit = if args then parse_bool_arg(args[1]) else nil
		local desired = if explicit ~= nil then explicit else not adapter.powered
		local ok = set_powered(state, desired)
		local updated = Panel.default_adapter(state)
		return {
			ok = ok,
			powered = if updated ~= nil then updated.powered else desired,
		}
	elseif action == "scan" then
		local adapter = Panel.default_adapter(state)
		if not state.available or adapter == nil then
			return { ok = false, error = "bluetooth unavailable" }
		end
		if not adapter.powered then
			return { ok = false, error = "bluetooth is off" }
		end
		local explicit = if args then parse_bool_arg(args[1]) else nil
		local desired = if explicit ~= nil then explicit else not adapter.discovering
		local ok = set_discovery(state, desired)
		local updated = Panel.default_adapter(state)
		return {
			ok = ok,
			discovering = if updated ~= nil then updated.discovering else desired,
		}
	elseif action == "refresh" then
		refresh_status(state)
		local adapter = Panel.default_adapter(state)
		return {
			ok = true,
			available = state.available,
			powered = adapter ~= nil and adapter.powered,
			discovering = adapter ~= nil and adapter.discovering,
			devices = #state.devices,
		}
	elseif action == "status" then
		local adapter = Panel.default_adapter(state)
		local connected, paired, available = Panel.categorize_devices(state)
		return {
			available = state.available,
			powered = adapter ~= nil and adapter.powered,
			discovering = adapter ~= nil and adapter.discovering,
			connected_count = #connected,
			paired_count = #paired,
			available_count = #available,
		}
	end

	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: BluetoothState, new_config: { [string]: any })
	state.config = new_config or {}
	state.auto_scan_on_open = state.config.autoScanOnOpen ~= false
	state.show_badge = state.config.showBadge ~= false
end

function M.destroy(state: BluetoothState)
	stop_owned_discovery(state)
	state.destroyed = true
	state.panel_open = false
end

return M
