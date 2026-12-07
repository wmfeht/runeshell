--!strict
-- omarchy.indicators/remote_session.luau (WI-13)
-- Urgent active-only, non-clickable remote session indicator (gliff-server + SSH peers).

export type SubState = {
	active: boolean,
	gliff_active: boolean,
	ssh_peers: { string },
}

local M = {
	id = "remote_session",
	glyph = "󰢹",
	urgent = true,
	reveal_when_inactive = false,
	clickable = false,
}

local function trim(s: string): string
	local matched = string.match(s, "^%s*(.-)%s*$")
	return matched or ""
end

local function is_remote_host(host: string): boolean
	if host == "" or string.sub(host, 1, 1) == ":" then
		return false
	end
	local lower = string.lower(host)
	if lower == "localhost" or lower == "127.0.0.1" or lower == "::1" or lower == "0.0.0.0" then
		return false
	end
	return string.find(host, "[%.:]") ~= nil
end

local function parse_ssh_peers(stdout: string): { string }
	local peers: { string } = {}
	local seen: { [string]: boolean } = {}
	for line in string.gmatch(stdout, "[^\r\n]+") do
		-- Match SSH_CONNECTION=<ip> ... or `who` parenthesized remote host/IP (1.2.3.4)
		local ssh_ip = string.match(line, "SSH_CONNECTION=([%d%a%.:%-]+)")
		if ssh_ip == nil then
			local paren = string.match(line, "%(([%d%a%.:%-]+)%)")
			if paren ~= nil and is_remote_host(paren) then
				ssh_ip = paren
			end
		elseif not is_remote_host(ssh_ip) then
			ssh_ip = nil
		end
		if ssh_ip ~= nil and ssh_ip ~= "" and not seen[ssh_ip] then
			seen[ssh_ip] = true
			table.insert(peers, ssh_ip)
		end
	end
	return peers
end

function M.init(): SubState
	local sub: SubState = {
		active = false,
		gliff_active = false,
		ssh_peers = {},
	}
	pcall(shell.hyprland.on_event, "screencast")
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local gliff = false
	local ok_gliff, out_gliff = pcall(shell.process.run, "pgrep", { "-x", "gliff-server" })
	if ok_gliff and type(out_gliff) == "table" and out_gliff.exit_code == 0 and trim(out_gliff.stdout or "") ~= "" then
		gliff = true
	end

	local peers: { string } = {}
	local ok_who, out_who = pcall(shell.process.run, "who", { "--ips" })
	if ok_who and type(out_who) == "table" and out_who.exit_code == 0 and type(out_who.stdout) == "string" then
		peers = parse_ssh_peers(out_who.stdout)
	end

	sub.gliff_active = gliff
	sub.ssh_peers = peers
	sub.active = gliff or (#peers > 0)
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

local function build_tooltip(sub: SubState): string
	local parts: { string } = {}
	if sub.gliff_active then
		table.insert(parts, "gliff-server")
	end
	for _, peer in ipairs(sub.ssh_peers) do
		table.insert(parts, "SSH " .. peer)
	end
	if #parts == 0 then
		return "Remote session active"
	end
	return "Remote session: " .. table.concat(parts, ", ")
end

function M.render(sub: SubState, opacity: number): any
	return ui.bar_icon_button({
		key = "indicator.remote_session",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		color = "urgent",
		opacity = opacity,
		tooltip = build_tooltip(sub),
	})
end

function M.on_event(sub: SubState, topic: string, _payload: any)
	if topic == "hyprland.screencast" then
		M.refresh(sub)
		if sub.active then
			pcall(shell.hyprland.eval, "keyword windowrule no_screen_share false")
		end
	end
end

return M
