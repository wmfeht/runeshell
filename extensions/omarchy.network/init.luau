--!strict
-- omarchy.network extension entrypoint (WI-18)

local Panel = require("panel")

type NetworkState = Panel.NetworkState
type AccessPoint = Panel.AccessPoint

local M = {}

local BAND_RING = { "auto", "2.4ghz", "5ghz", "6ghz" }

local function apply_snapshot(state: NetworkState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if snap.available ~= nil then
		state.available = snap.available == true
	end
	if snap.wireless_enabled ~= nil then
		state.wireless_enabled = snap.wireless_enabled == true
	end
	if type(snap.connectivity) == "string" then
		state.connectivity = string.lower(snap.connectivity)
	end
	if type(snap.devices) == "table" then
		state.devices = snap.devices
	end

	-- Prefer connected Ethernet over connected Wi-Fi
	local eth_dev: any = nil
	local wifi_dev: any = nil
	for _, dev in ipairs(state.devices) do
		if type(dev) == "table" and dev.connected == true then
			if dev.kind == "ethernet" and eth_dev == nil then
				eth_dev = dev
			elseif dev.kind == "wifi" and wifi_dev == nil then
				wifi_dev = dev
			end
		end
	end

	if eth_dev ~= nil then
		state.active_kind = "ethernet"
		state.active_iface = eth_dev.iface or snap.active_iface
		state.ethernet_speed_mbps = eth_dev.speed_mbps or snap.ethernet_speed_mbps
		state.ipv4_address = eth_dev.ipv4_address or snap.ipv4_address
		state.gateway = eth_dev.gateway or snap.gateway
	elseif type(snap.active_kind) == "string" then
		state.active_kind = string.lower(snap.active_kind)
		state.active_iface = snap.active_iface
		state.ethernet_speed_mbps = snap.ethernet_speed_mbps
		state.ipv4_address = snap.ipv4_address
		state.gateway = snap.gateway
	elseif wifi_dev ~= nil then
		state.active_kind = "wifi"
		state.active_iface = wifi_dev.iface
		state.ipv4_address = wifi_dev.ipv4_address
		state.gateway = wifi_dev.gateway
	end

	if snap.active_ssid ~= nil then
		state.active_ssid = snap.active_ssid
	elseif state.active_kind ~= "wifi" then
		state.active_ssid = nil
	end
	if state.active_kind == "disconnected" then
		state.stats = nil
		state.ping_ms = nil
		state.packet_loss_pct = nil
	end
	if type(snap.signal_strength) == "number" then
		state.signal_strength = snap.signal_strength
	end
	if state.active_kind ~= "disconnected" then
		if type(snap.ping_ms) == "number" then
			state.ping_ms = snap.ping_ms
		end
		if type(snap.packet_loss_pct) == "number" then
			state.packet_loss_pct = snap.packet_loss_pct
		end
		if type(snap.stats) == "table" then
			state.stats = snap.stats
		end
	end
	if type(snap.band) == "string" and snap.band ~= "" then
		state.selected_band = string.lower(snap.band)
	end
	if type(snap.dns) == "string" and snap.dns ~= "" then
		state.selected_dns = string.lower(snap.dns)
	end
	if type(snap.access_points) == "table" then
		local list: { AccessPoint } = {}
		for _, ap in ipairs(snap.access_points) do
			if type(ap) == "table" and type(ap.ssid) == "string" and ap.ssid ~= "" then
				if ap.active == true or ap.known == true then
					state.known_ssids[ap.ssid] = true
				end
				table.insert(list, {
					ssid = ap.ssid,
					bssid = ap.bssid or "",
					strength = ap.strength or 0,
					frequency_mhz = ap.frequency_mhz or 0,
					band = ap.band or "",
					secured = ap.secured == true,
					active = ap.active == true,
					known = ap.known == true or state.known_ssids[ap.ssid] == true,
					eap = ap.eap == true,
				})
			end
		end
		state.access_points = list
	end
end

local function refresh_status(state: NetworkState)
	local ok, snap = pcall(shell.network.status)
	if ok and type(snap) == "table" then
		apply_snapshot(state, snap)
	end
end

local function refresh_stats(state: NetworkState)
	if state.active_iface == nil then
		return
	end
	local ok, stats = pcall(shell.network.stats, state.active_iface)
	if ok and type(stats) == "table" then
		state.stats = stats
	end
end

local function start_stats_timer(state: NetworkState)
	if state.stats_timer_id ~= nil then
		return
	end
	local ok, tid = pcall(shell.timer.every_ms, 1500, "network.stats_tick")
	if ok and type(tid) == "string" then
		state.stats_timer_id = tid
	end
end

local function stop_stats_timer(state: NetworkState)
	if state.stats_timer_id ~= nil then
		pcall(shell.timer.cancel, state.stats_timer_id)
		state.stats_timer_id = nil
	end
end

local function cancel_copied_timer(state: NetworkState)
	if state.copied_timer_id ~= nil then
		pcall(shell.timer.cancel, state.copied_timer_id)
		state.copied_timer_id = nil
	end
end

local function close_panel_state(state: NetworkState)
	state.panel_open = false
	state.open_monitor = nil
	stop_stats_timer(state)
end

local function is_stale_timer(expected_id: string?, payload: any): boolean
	if type(payload) == "table" and type(payload.timer_id) == "string" then
		return payload.timer_id ~= expected_id
	end
	return false
end

local function trigger_scan(state: NetworkState)
	state.scanning = true
	pcall(shell.network.scan)
	local ok, conn = pcall(shell.network.call, "check_connectivity")
	if ok and type(conn) == "string" then
		state.connectivity = string.lower(conn)
	end
	refresh_status(state)
	state.scanning = false
end

local function flat_aps(state: NetworkState): { AccessPoint }
	local known, other = Panel.ordered_access_points(state)
	local out: { AccessPoint } = {}
	for _, ap in ipairs(known) do
		table.insert(out, ap)
	end
	for _, ap in ipairs(other) do
		table.insert(out, ap)
	end
	return out
end

local function connect_wifi(state: NetworkState, ssid: string, password: string?, bssid: string?)
	local params: { [string]: any } = {
		ssid = ssid,
	}
	if password ~= nil and password ~= "" then
		params.password = password
	end
	if bssid ~= nil and bssid ~= "" then
		params.bssid = bssid
	end
	if state.selected_band ~= "auto" then
		params.band = state.selected_band
	end
	if state.prompt_eap and state.prompt_identity ~= "" then
		params.identity = state.prompt_identity
	end
	local ok = pcall(shell.network.connect, params)
	if ok then
		state.known_ssids[ssid] = true
		state.status_message = "Connecting to " .. ssid
	else
		state.status_message = "Failed to connect to " .. ssid
	end
	-- Always clear secret passphrase from memory right away
	state.prompt_password = ""
	state.prompt_identity = ""
	state.prompt_ssid = nil
	state.prompt_bssid = nil
	state.prompt_eap = false
	state.show_password = false
	refresh_status(state)
end

function M.init(ctx: any): NetworkState
	local state: NetworkState = {
		config = ctx.config or {},
		available = false,
		wireless_enabled = true,
		connectivity = "unknown",
		active_kind = "disconnected",
		active_iface = nil,
		active_ssid = nil,
		signal_strength = 0,
		ethernet_speed_mbps = nil,
		ipv4_address = nil,
		gateway = nil,
		devices = {},
		access_points = {},
		known_ssids = {},
		stats = nil,
		ping_ms = nil,
		packet_loss_pct = nil,
		selected_band = "auto",
		selected_dns = "dhcp",
		custom_dns = "",
		meta_index = 0,
		copied_field = nil,
		scanning = false,
		panel_open = false,
		open_monitor = nil,
		focused_ap_index = 1,
		prompt_ssid = nil,
		prompt_bssid = nil,
		prompt_eap = false,
		prompt_identity = "",
		prompt_password = "",
		show_password = false,
		status_message = nil,
		stats_timer_id = nil,
		copied_timer_id = nil,
	}

	shell.on("network.*")
	shell.ipc.register("omarchy.network")
	refresh_status(state)
	return state
end

function M.render_bar(state: NetworkState, monitor_ctx: any): any
	-- Track the single active popout monitor so secondary monitor renders never thrash
	-- `stats_timer_id` and hot-unplugged monitors can never leak an open entry.
	local mon_open = false
	if type(monitor_ctx) == "table" and type(monitor_ctx.panel_open) == "boolean" then
		mon_open = monitor_ctx.panel_open
		local mon_key = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
			then monitor_ctx.monitor_name
			else "default"
		if mon_open then
			state.open_monitor = mon_key
			if not state.panel_open then
				state.panel_open = true
				start_stats_timer(state)
			end
		elseif state.panel_open and (state.open_monitor == nil or state.open_monitor == mon_key) then
			close_panel_state(state)
		end
	end
	local glyph, color, opacity = Panel.status_glyph(state)
	return ui.bar_icon_button({
		key = "network_bar_btn",
		glyph = glyph,
		slot = "icon",
		active = mon_open,
		color = color,
		opacity = opacity,
		tooltip = Panel.bar_tooltip(state),
		on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_secondary_press = "scan_wifi",
	})
end

function M.render_panel(state: NetworkState, panel_ctx: any): any
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: NetworkState, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		local monitor = if type(payload) == "table" and type(payload.monitor) == "string" and payload.monitor ~= ""
			then payload.monitor
			else nil
		if state.panel_open and (monitor == nil or state.open_monitor == nil or state.open_monitor == monitor) then
			close_panel_state(state)
			shell.ui.toggle_panel("omarchy.network", monitor)
		else
			state.panel_open = true
			state.open_monitor = monitor
			shell.ui.toggle_panel("omarchy.network", monitor)
			trigger_scan(state)
			refresh_stats(state)
			start_stats_timer(state)
		end
	elseif action_id == "scan_wifi" then
		trigger_scan(state)
	elseif action_id == "cycle_meta" then
		state.meta_index += 1
		state.status_message = nil
	elseif action_id == "toggle_radio" then
		local next_enabled = not state.wireless_enabled
		if type(payload) == "boolean" then
			next_enabled = payload
		elseif type(payload) == "table" and type(payload.checked) == "boolean" then
			next_enabled = payload.checked
		end
		state.wireless_enabled = next_enabled
		pcall(shell.network.set_radio, next_enabled)
		refresh_status(state)
	elseif action_id == "open_captive_portal" then
		pcall(shell.network.call, "open_captive_portal")
	elseif action_id == "open_qr" then
		if state.active_ssid then
			pcall(shell.process.spawn_detached, { "omarchy-network-wifi-qr", state.active_ssid })
		end
	elseif action_id == "speed_test" then
		pcall(shell.process.spawn_detached, { "omarchy-network-speedtest" })
	elseif action_id == "copy_text" then
		if type(payload) == "table" and type(payload.text) == "string" and payload.text ~= "" then
			pcall(shell.clipboard.copy, payload.text)
			state.copied_field = payload.field
			cancel_copied_timer(state)
			local ok, tid = pcall(shell.timer.after_ms, 1500, "network.clear_copied")
			if ok and type(tid) == "string" then
				state.copied_timer_id = tid
			end
		end
	elseif action_id == "set_band" then
		local band = if type(payload) == "table" then payload.band else payload
		if type(band) == "string" and band ~= "" then
			state.selected_band = band
			pcall(shell.network.call, "set_band", { band = band })
		end
	elseif action_id == "set_dns" then
		local mode = if type(payload) == "table" then payload.mode else payload
		if type(mode) == "string" and mode ~= "" then
			state.selected_dns = mode
			if mode ~= "custom" then
				pcall(shell.network.call, "set_dns", { mode = mode })
			end
		end
	elseif action_id == "custom_dns_change" then
		if type(payload) == "string" then
			state.custom_dns = payload
		elseif type(payload) == "table" and type(payload.value) == "string" then
			state.custom_dns = payload.value
		end
	elseif action_id == "custom_dns_apply" then
		local server = state.custom_dns
		if type(payload) == "string" then
			server = payload
			state.custom_dns = server
		elseif type(payload) == "table" and type(payload.value) == "string" then
			server = payload.value
			state.custom_dns = server
		end
		if server ~= "" then
			state.selected_dns = "custom"
			pcall(shell.network.call, "set_dns", { mode = "custom", custom = server })
		end
	elseif action_id == "disconnect" then
		local iface = if type(payload) == "table" then payload.iface else state.active_iface
		pcall(shell.network.disconnect, iface)
		refresh_status(state)
	elseif action_id == "forget_wifi" then
		local ssid = if type(payload) == "table" then payload.ssid else payload
		if type(ssid) == "string" and ssid ~= "" then
			pcall(shell.network.forget, ssid)
			state.known_ssids[ssid] = nil
			refresh_status(state)
		end
	elseif action_id == "select_ap" then
		if type(payload) == "table" and type(payload.ssid) == "string" then
			local secured = payload.secured == true
			local known = payload.known == true or state.known_ssids[payload.ssid] == true
			if secured and not known then
				state.prompt_ssid = payload.ssid
				state.prompt_bssid = payload.bssid
				state.prompt_eap = payload.eap == true
				state.prompt_identity = ""
				state.prompt_password = ""
				state.show_password = false
			else
				connect_wifi(state, payload.ssid, nil, payload.bssid)
			end
		end
	elseif action_id == "toggle_prompt_eap" then
		state.prompt_eap = not state.prompt_eap
	elseif action_id == "identity_change" then
		if type(payload) == "string" then
			state.prompt_identity = payload
		elseif type(payload) == "table" and type(payload.value) == "string" then
			state.prompt_identity = payload.value
		end
	elseif action_id == "password_change" then
		if type(payload) == "string" then
			state.prompt_password = payload
		elseif type(payload) == "table" and type(payload.value) == "string" then
			state.prompt_password = payload.value
		end
	elseif action_id == "toggle_password_visibility" then
		state.show_password = not state.show_password
	elseif action_id == "password_cancel" then
		state.prompt_ssid = nil
		state.prompt_bssid = nil
		state.prompt_password = ""
		state.prompt_identity = ""
		state.show_password = false
	elseif action_id == "password_submit" then
		if type(payload) == "string" then
			state.prompt_password = payload
		elseif type(payload) == "table" and type(payload.value) == "string" then
			state.prompt_password = payload.value
		end
		if state.prompt_ssid ~= nil then
			connect_wifi(state, state.prompt_ssid, state.prompt_password, state.prompt_bssid)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then (payload.key or "") else tostring(payload or "")
		local aps = flat_aps(state)
		if key == "j" or key == "Down" then
			if #aps > 0 then
				state.focused_ap_index = math.min(#aps, state.focused_ap_index + 1)
			end
		elseif key == "k" or key == "Up" then
			if #aps > 0 then
				state.focused_ap_index = math.max(1, state.focused_ap_index - 1)
			end
		elseif key == "h" or key == "Left" then
			local idx = 1
			for i, b in ipairs(BAND_RING) do
				if b == state.selected_band then
					idx = i
					break
				end
			end
			local prev_idx = if idx <= 1 then #BAND_RING else idx - 1
			state.selected_band = BAND_RING[prev_idx]
			pcall(shell.network.call, "set_band", { band = state.selected_band })
		elseif key == "l" or key == "Right" then
			local idx = 1
			for i, b in ipairs(BAND_RING) do
				if b == state.selected_band then
					idx = i
					break
				end
			end
			local next_idx = if idx >= #BAND_RING then 1 else idx + 1
			state.selected_band = BAND_RING[next_idx]
			pcall(shell.network.call, "set_band", { band = state.selected_band })
		elseif key == "r" then
			trigger_scan(state)
		elseif key == "w" then
			state.wireless_enabled = not state.wireless_enabled
			pcall(shell.network.set_radio, state.wireless_enabled)
			refresh_status(state)
		elseif key == "Enter" then
			if state.prompt_ssid ~= nil then
				connect_wifi(state, state.prompt_ssid, state.prompt_password, state.prompt_bssid)
			else
				local ap = aps[state.focused_ap_index]
				if ap ~= nil then
					if ap.secured and not (ap.known == true or state.known_ssids[ap.ssid] == true) then
						state.prompt_ssid = ap.ssid
						state.prompt_bssid = ap.bssid
						state.prompt_eap = ap.eap == true
						state.prompt_password = ""
						state.show_password = false
					else
						connect_wifi(state, ap.ssid, nil, ap.bssid)
					end
				end
			end
		elseif key == "Escape" then
			if state.prompt_ssid ~= nil then
				state.prompt_ssid = nil
				state.prompt_password = ""
				state.show_password = false
			else
				close_panel_state(state)
				shell.ui.close_panel("omarchy.network")
			end
		end
	end
end

function M.on_event(state: NetworkState, topic: string, payload: any)
	if topic == "network.stats_tick" then
		if is_stale_timer(state.stats_timer_id, payload) then
			return
		end
		if not state.panel_open then
			stop_stats_timer(state)
			return
		end
		state.meta_index += 1
		refresh_stats(state)
	elseif topic == "network.clear_copied" then
		if is_stale_timer(state.copied_timer_id, payload) then
			return
		end
		state.copied_timer_id = nil
		state.copied_field = nil
	elseif topic == "network.connectivity" then
		if type(payload) == "string" then
			state.connectivity = string.lower(payload)
		elseif type(payload) == "table" and type(payload.connectivity) == "string" then
			state.connectivity = string.lower(payload.connectivity)
		else
			refresh_status(state)
		end
	elseif string.sub(topic, 1, 7) == "network" then
		if type(payload) == "table" then
			apply_snapshot(state, payload)
		else
			refresh_status(state)
		end
	end
end

function M.on_ipc(state: NetworkState, action: string, args: { any }): any
	if action == "status" then
		return {
			active_kind = state.active_kind,
			active_ssid = state.active_ssid,
			active_iface = state.active_iface,
			connectivity = state.connectivity,
			signal_strength = state.signal_strength,
			wireless_enabled = state.wireless_enabled,
			ipv4_address = state.ipv4_address,
			gateway = state.gateway,
			band = state.selected_band,
			dns = state.selected_dns,
		}
	elseif action == "toggle" then
		if state.panel_open then
			close_panel_state(state)
		else
			state.panel_open = true
			trigger_scan(state)
			refresh_stats(state)
			start_stats_timer(state)
		end
		shell.ui.toggle_panel("omarchy.network")
		return { open = state.panel_open }
	elseif action == "scan" then
		trigger_scan(state)
		return { ok = true, count = #state.access_points }
	elseif action == "refresh" then
		refresh_status(state)
		return { ok = true }
	elseif action == "radio" then
		local desired = not state.wireless_enabled
		if args and type(args[1]) == "boolean" then
			desired = args[1]
		elseif args and args[1] == "on" then
			desired = true
		elseif args and args[1] == "off" then
			desired = false
		end
		state.wireless_enabled = desired
		pcall(shell.network.set_radio, desired)
		return { wireless_enabled = state.wireless_enabled }
	elseif action == "band" and args and type(args[1]) == "string" then
		state.selected_band = args[1]
		pcall(shell.network.call, "set_band", { band = args[1] })
		return { band = state.selected_band }
	elseif action == "dns" and args and type(args[1]) == "string" then
		state.selected_dns = args[1]
		local custom = if type(args[2]) == "string" then args[2] else nil
		pcall(shell.network.call, "set_dns", { mode = args[1], custom = custom })
		return { dns = state.selected_dns }
	elseif action == "disconnect" then
		local iface = if args and type(args[1]) == "string" then args[1] else state.active_iface
		pcall(shell.network.disconnect, iface)
		refresh_status(state)
		return { ok = true }
	elseif action == "captive_portal" then
		pcall(shell.network.call, "open_captive_portal")
		return { ok = true }
	end
	return { error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: NetworkState, new_config: { [string]: any })
	state.config = new_config or {}
end

function M.destroy(state: NetworkState)
	close_panel_state(state)
	cancel_copied_timer(state)
end

return M
