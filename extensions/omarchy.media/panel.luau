--!strict
-- Media Player `320px` PopupCard builder (`omarchy.media`, `WI-12`).

export type MprisPlayer = {
	bus_name: string?,
	key: string,
	identity: string?,
	playback_status: string?,
	title: string?,
	artist: string?,
	album: string?,
	art_url: string?,
	can_play: boolean?,
	can_pause: boolean?,
	can_go_next: boolean?,
	can_go_previous: boolean?,
	can_control: boolean?,
	is_proxy: boolean?,
	has_active_audio_stream: boolean?,
}

local Panel = {}

local function trim(value: string?): string
	if type(value) ~= "string" then
		return ""
	end
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

local function is_playing_status(status: string?): boolean
	return string.lower(tostring(status or "")) == "playing"
end

local function status_label(status: string?): string?
	local lower = string.lower(tostring(status or ""))
	if lower == "playing" then
		return "Playing"
	elseif lower == "paused" then
		return "Paused"
	end
	return nil
end

local function render_album_art(art_url: string?): ViewNode
	local cleaned = trim(art_url)
	if cleaned ~= "" then
		return ui.image({
			key = "media-album-art",
			source = cleaned,
			width = 64,
			height = 64,
			fit = "cover",
			radius = 6,
			placeholder_bg = "surface.raised",
		})
	end

	return ui.box({
		key = "media-album-art-fallback",
		width = 64,
		height = 64,
		align = "center",
		justify = "center",
		bg = "surface.raised",
		radius = 6,
	}, {
		ui.icon({
			glyph = "󰝚",
			size = 28,
			color = "bar.fg",
			opacity = 0.6,
		}),
	})
end

--- Renders the Media PopupCard body (`64×64` album art, metadata, LTR transport, source switcher).
--- Outer card chrome (background, border, shadow, and `14px` padding) is provided by `LuauPanelSurface`.
function Panel.render(active: MprisPlayer?, players: { MprisPlayer }, panel_ctx: PanelCtx?): ViewNode?
	if active == nil then
		return nil
	end

	local title = trim(active.title)
	local artist = trim(active.artist)
	local album = trim(active.album)
	if title == "" and artist == "" then
		return nil
	end

	local inner_w = if panel_ctx ~= nil and type(panel_ctx.width) == "number" and panel_ctx.width > 0
		then math.floor(panel_ctx.width)
		else 290

	local is_playing = is_playing_status(active.playback_status)
	local can_control = active.can_control ~= false
	local can_prev = can_control and (active.can_go_previous ~= false)
	local can_next = can_control and (active.can_go_next ~= false)
	local can_toggle = can_control
		and (if is_playing then (active.can_pause ~= false) else (active.can_play ~= false))

	local meta_children: { ViewNode } = {}
	if title ~= "" then
		table.insert(
			meta_children,
			ui.text(title, {
				key = "media-panel-title",
				font_weight = "semibold",
				ellipsize = true,
			})
		)
	end
	if artist ~= "" then
		table.insert(
			meta_children,
			ui.text(artist, {
				key = "media-panel-artist",
				opacity = 0.8,
				ellipsize = true,
			})
		)
	end
	if album ~= "" then
		table.insert(
			meta_children,
			ui.text(album, {
				key = "media-panel-album",
				font_size = 11,
				opacity = 0.6,
				ellipsize = true,
			})
		)
	end

	local children: { ViewNode } = {
		ui.row({
			key = "media-panel-hero",
			width = inner_w,
			align = "center",
			gap = 12,
		}, {
			render_album_art(active.art_url),
			ui.col({
				flex = 1,
				min_width = 0,
				gap = 3,
				justify = "center",
			}, meta_children),
		}),
		ui.row({
			key = "media-transport",
			width = inner_w,
			align = "center",
			justify = "center",
			gap = 12,
		}, {
			ui.button({
				key = "media-btn-previous",
				label = "",
				icon = "󰒮",
				width = 36,
				height = 36,
				variant = "ghost",
				disabled = not can_prev,
				opacity = if can_prev then 1.0 else 0.4,
				tooltip = "Previous",
				on_press = if can_prev then ui.action("previous") else nil,
			}),
			ui.button({
				key = "media-btn-play-pause",
				label = "",
				icon = if is_playing then "󰏤" else "󰐊",
				width = 40,
				height = 36,
				variant = "primary",
				active = is_playing,
				disabled = not can_toggle,
				opacity = if can_toggle then 1.0 else 0.4,
				tooltip = if is_playing then "Pause" else "Play",
				on_press = if can_toggle then ui.action("play_pause") else nil,
			}),
			ui.button({
				key = "media-btn-next",
				label = "",
				icon = "󰒭",
				width = 36,
				height = 36,
				variant = "ghost",
				disabled = not can_next,
				opacity = if can_next then 1.0 else 0.4,
				tooltip = "Next",
				on_press = if can_next then ui.action("next") else nil,
			}),
		}),
	}

	if #players > 1 then
		table.insert(children, ui.separator({ key = "media-sources-sep" }))
		table.insert(
			children,
			ui.section_header({
				key = "media-sources-header",
				title = "Sources",
			})
		)

		local source_rows: { ViewNode } = {}
		for _, player in ipairs(players) do
			local ident = trim(player.identity)
			local label = if ident ~= "" then ident else player.key
			local p_title = trim(player.title)
			local is_active = player.key == active.key

			table.insert(
				source_rows,
				ui.menu_row({
					key = "media-source:" .. player.key,
					label = label,
					subtitle = if p_title ~= "" then p_title else nil,
					trailing_text = status_label(player.playback_status),
					icon = if is_active then nil else "󰝚",
					checked = is_active,
					on_press = ui.action("select_source", { key = player.key }),
				})
			)
		end

		table.insert(
			children,
			ui.col({
				key = "media-sources",
				width = inner_w,
				gap = 2,
			}, source_rows)
		)
	end

	return ui.col({
		key = "media-popup",
		width = inner_w,
		gap = 12,
	}, children)
end

return Panel
