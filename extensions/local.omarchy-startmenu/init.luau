--!strict
-- local.omarchy-startmenu (WI-07)
-- Bar trigger button for the in-process Omarchy Start Menu.

type State = {
	visible: boolean,
}

local M = {}

local function extract_visible(payload: any): boolean?
	if type(payload) == "boolean" then
		return payload
	end
	if type(payload) == "table" then
		if type(payload.visible) == "boolean" then
			return payload.visible
		end
		if type(payload.is_visible) == "boolean" then
			return payload.is_visible
		end
	end
	return nil
end

local function query_visible(): boolean
	local ok, res = pcall(shell.launcher.is_visible)
	if not ok then
		return false
	end
	local vis = extract_visible(res)
	if vis ~= nil then
		return vis
	end
	return false
end

function M.init(_ctx: any): State
	shell.launcher.on_visibility_change()
	shell.on("launcher.*")

	return {
		visible = query_visible(),
	}
end

function M.render_bar(state: State, _monitor_ctx: any): any
	return ui.bar_icon_button({
		key = "local.omarchy-startmenu.button",
		glyph = "\u{e900}",
		font_family = "omarchy",
		slot = "icon",
		active = state.visible,
		tooltip = "Start Menu",
		on_press = "toggle_launcher",
		on_secondary_press = "open_terminal",
	})
end

function M.on_action(state: State, action_id: string, _payload: any)
	if action_id == "toggle_launcher" then
		local ok, res = pcall(shell.launcher.toggle, "root")
		if ok then
			local vis = extract_visible(res)
			if vis ~= nil then
				state.visible = vis
			else
				state.visible = query_visible()
			end
		end
	elseif action_id == "open_terminal" then
		pcall(shell.process.spawn_detached, { "xdg-terminal-exec" })
	end
end

function M.on_event(state: State, topic: string, payload: any)
	if topic == "launcher" or string.sub(topic, 1, 9) == "launcher." then
		local vis = extract_visible(payload)
		if vis ~= nil then
			state.visible = vis
		else
			state.visible = query_visible()
		end
	end
end

return M
