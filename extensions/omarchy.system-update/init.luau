--!strict
-- omarchy.system-update (WI-14)
-- Conditional bar indicator for pending Omarchy system updates.

type State = {
	pending: boolean,
	timer_id: string?,
}

local CHECK_INTERVAL_MS = 21600000 -- 6 hours
local POLL_TOPIC = "system_update.poll"

local M = {}

local function probe_updates(state: State): boolean
	local ok, out = pcall(shell.process.run, "omarchy-update-available", {})
	if ok and type(out) == "table" and out.exit_code == 0 and not out.timed_out then
		state.pending = true
	else
		state.pending = false
	end
	return state.pending
end

local function extract_connectivity(payload: any): string?
	if type(payload) == "string" then
		return payload
	end
	if type(payload) == "table" then
		if type(payload.connectivity) == "string" then
			return payload.connectivity
		end
		if type(payload.state) == "string" then
			return payload.state
		end
	end
	return nil
end

function M.init(_ctx: any): State
	local state: State = {
		pending = false,
		timer_id = nil,
	}

	local ok_timer, timer_id = pcall(shell.timer.every_ms, CHECK_INTERVAL_MS, POLL_TOPIC)
	if ok_timer and type(timer_id) == "string" then
		state.timer_id = timer_id
	end

	pcall(shell.network.on_connectivity)
	pcall(shell.ipc.register, "omarchy.system-update")

	probe_updates(state)
	return state
end

function M.render_bar(state: State, _monitor_ctx: any): any
	if not state.pending then
		return nil
	end

	return ui.bar_icon_button({
		key = "omarchy.system-update.button",
		glyph = "",
		slot = "status",
		active = true,
		tooltip = "Pending updates",
		on_press = "launch_update",
	})
end

function M.on_action(_state: State, action_id: string, _payload: any)
	if action_id == "launch_update" then
		pcall(shell.process.spawn_detached, {
			"omarchy-launch-floating-terminal-with-presentation",
			"omarchy-update",
		})
	end
end

function M.on_event(state: State, topic: string, payload: any)
	if topic == POLL_TOPIC then
		probe_updates(state)
	elseif topic == "network.connectivity" then
		local conn = extract_connectivity(payload)
		if conn ~= nil and string.lower(conn) == "full" then
			probe_updates(state)
		end
	end
end

function M.on_ipc(state: State, action: string, _args: { any }): any
	if action == "refresh" then
		probe_updates(state)
		return { pending = state.pending }
	elseif action == "clear" then
		state.pending = false
		return { pending = false }
	elseif action == "status" then
		return { pending = state.pending }
	end
	return { error = "unknown action: " .. tostring(action) }
end

function M.destroy(state: State)
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
end

return M
