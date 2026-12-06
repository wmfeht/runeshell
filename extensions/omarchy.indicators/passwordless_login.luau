--!strict
-- omarchy.indicators/passwordless_login.luau (WI-13)
-- Urgent active-only indicator for passwordless login.

export type SubState = {
	active: boolean,
}

local M = {
	id = "passwordless_login",
	glyph = "",
	urgent = true,
	reveal_when_inactive = false,
	clickable = true,
}

function M.init(): SubState
	local sub: SubState = { active = false }
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, out = pcall(shell.process.run, "omarchy-setup-security-passwordless-login", { "--active" })
	sub.active = ok and type(out) == "table" and out.exit_code == 0 and not out.timed_out
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number): any
	return ui.bar_icon_button({
		key = "indicator.passwordless_login",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		color = "urgent",
		opacity = opacity,
		tooltip = "Passwordless login active (click to disable)",
		on_press = ui.action("indicator_click", { id = M.id }),
	})
end

function M.on_click(_sub: SubState)
	pcall(shell.process.spawn_detached, {
		"omarchy-launch-floating-terminal-with-presentation",
		"omarchy-setup-security-passwordless-login",
		"--disable",
	})
end

return M
