--!strict
-- omarchy.theme-picker/card.luau
-- Theme carousel card: 76% cover-fit preview (or procedural palette poster fallback) +
-- subtle bottom vignette + minimal active checkmark + 24% frosted footer with name and
-- 7-swatch palette strip.

export type ThemePalette = {
	background: string?,
	dark_background: string?,
	darker_background: string?,
	lighter_background: string?,
	foreground: string?,
	accent: string?,
	selection: string?,
	muted: string?,
	red: string?,
	orange: string?,
	yellow: string?,
	green: string?,
	cyan: string?,
	blue: string?,
	magenta: string?,
	[string]: string?,
}

export type ThemeEntry = {
	slug: string,
	name: string,
	dir: string,
	is_user: boolean,
	is_stock: boolean,
	deletable: boolean,
	is_active: boolean,
	is_light: boolean,
	preview_path: string?,
	preview_file_size: number?,
	thumbnail_path: string?,
	background_count: number,
	palette: ThemePalette,
}

export type ThemePickerState = {
	themes: { ThemeEntry },
	filtered: { ThemeEntry },
	selected: number,
	filter: string,
	preview_active: boolean,
	preview_slug: string?,
	confirm_delete: ThemeEntry?,
	confirm_choice: string,
	drag_start_index: number?,
	last_hero_w: number,
	diffuse_backdrop: boolean,
	allow_direct_fallback: { [string]: boolean },
	fallback_timer_id: string?,
}

export type CardTransform = {
	x: number,
	y: number,
	translate_x: number,
	translate_y: number,
	scale: number,
	opacity: number,
	z_index: number,
	abs_delta: number,
	is_active: boolean,
}

local Card = {}

local LARGE_IMAGE_BYTES = 1048576

local DEFAULT_BG = "#1a1b26"
local DEFAULT_LIGHTER_BG = "#24283b"
local DEFAULT_FG = "#c0caf5"
local DEFAULT_ACCENT = "#7aa2f7"

local SWATCH_ORDER: { { key: string, fallback: string } } = {
	{ key = "accent", fallback = "#7aa2f7" },
	{ key = "red", fallback = "#f7768e" },
	{ key = "orange", fallback = "#ff9e64" },
	{ key = "yellow", fallback = "#e0af68" },
	{ key = "green", fallback = "#9ece6a" },
	{ key = "blue", fallback = "#7aa2f7" },
	{ key = "magenta", fallback = "#bb9af7" },
}

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

local function palette_color(palette: ThemePalette?, key: string, fallback: string): string
	if type(palette) == "table" then
		local value = palette[key]
		if type(value) == "string" and value ~= "" then
			return value
		end
	end
	return fallback
end

local function first_utf8_char(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local lead = string.byte(s, 1)
	if lead == nil then
		return ""
	end
	if lead < 0x80 then
		return string.upper(string.sub(s, 1, 1))
	end
	local char_end = 1
	while char_end < len do
		local next_byte = string.byte(s, char_end + 1)
		if next_byte ~= nil and next_byte >= 0x80 and next_byte <= 0xBF then
			char_end += 1
		else
			break
		end
	end
	return string.sub(s, 1, char_end)
end

local function theme_monogram(name: string): string
	local letters: { string } = {}
	for word in string.gmatch(name, "%S+") do
		local first = first_utf8_char(word)
		if first ~= "" then
			table.insert(letters, first)
			if #letters >= 2 then
				break
			end
		end
	end
	if #letters == 0 then
		return "T"
	end
	return table.concat(letters, "")
end

local function render_palette_poster(
	entry: ThemeEntry,
	width: number,
	height: number,
	corner_radius: number
): any
	local pal = entry.palette
	local bg = palette_color(pal, "background", DEFAULT_BG)
	local lighter = palette_color(pal, "lighter_background", DEFAULT_LIGHTER_BG)
	local accent = palette_color(pal, "accent", DEFAULT_ACCENT)
	local fg = palette_color(pal, "foreground", DEFAULT_FG)

	local mono_radius = resolve_radius(corner_radius, 12)
	local bar_radius = resolve_radius(corner_radius, 4)
	local ansi_bars: { any } = {}
	for i, spec in ipairs(SWATCH_ORDER) do
		local swatch = palette_color(pal, spec.key, spec.fallback)
		table.insert(
			ansi_bars,
			ui.box({
				key = string.format("theme-poster-bar:%s:%d", entry.slug, i),
				width = 28,
				height = 10,
				radius = bar_radius,
				bg = swatch,
			})
		)
	end

	return ui.col({
		key = "theme-poster:" .. entry.slug,
		width = width,
		height = height,
		align = "center",
		justify = "center",
		gap = 18,
		gradient = {
			angle_deg = 135,
			stops = {
				{ pos = 0.0, color = bg },
				{ pos = 1.0, color = lighter },
			},
		},
	}, {
		ui.box({
			key = "theme-poster-monogram:" .. entry.slug,
			width = 76,
			height = 76,
			radius = mono_radius,
			bg = accent,
			align = "center",
			justify = "center",
		}, {
			ui.text(theme_monogram(entry.name), {
				font_size = 28,
				font_weight = "bold",
				color = bg,
				align = "center",
			}),
		}),
		ui.text(entry.name, {
			font_size = 14,
			font_weight = "medium",
			color = fg,
			opacity = 0.85,
			ellipsize = true,
		}),
		ui.row({
			key = "theme-poster-bars:" .. entry.slug,
			gap = 8,
			align = "center",
			justify = "center",
		}, ansi_bars),
	})
end

function Card.render(
	entry: ThemeEntry,
	index: number,
	hero_w: number,
	hero_h: number,
	transform: CardTransform,
	modal_ctx: any,
	allow_fallback: boolean?
): any
	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = modal_ctx.reduce_motion == true
	local is_light: boolean = modal_ctx.is_light == true
	local card_radius = resolve_radius(corner_radius, 14)
	local swatch_radius = resolve_radius(corner_radius, 4)
	local badge_radius = if corner_radius <= 0 then 0 else 999

	local media_h = math.floor(hero_h * 0.76)
	local footer_h = hero_h - media_h
	local vignette_h = math.floor(media_h * 0.42)

	local decode_w = if transform.is_active then hero_w else math.floor(hero_w * 0.55)
	local decode_h = if transform.is_active then media_h else math.floor(media_h * 0.55)

	local img_source: string? = nil
	if type(entry.thumbnail_path) == "string" and entry.thumbnail_path ~= "" then
		img_source = entry.thumbnail_path
	elseif type(entry.preview_path) == "string" and entry.preview_path ~= "" then
		if
			allow_fallback == true
			or entry.preview_file_size == nil
			or entry.preview_file_size <= LARGE_IMAGE_BYTES
		then
			img_source = entry.preview_path
		end
	end

	local media_children: { any } = {}
	if img_source ~= nil then
		table.insert(
			media_children,
			ui.image({
				key = "theme-img:" .. entry.slug,
				source = img_source,
				width = hero_w,
				height = media_h,
				fit = "cover",
				decode_width = decode_w,
				decode_height = decode_h,
				placeholder_bg = palette_color(entry.palette, "background", "surface.opaque"),
			})
		)
	else
		table.insert(media_children, render_palette_poster(entry, hero_w, media_h, corner_radius))
	end

	-- Subtle bottom gradient vignette so the transition into the frosted footer stays crisp
	table.insert(
		media_children,
		ui.box({
			key = "theme-vignette:" .. entry.slug,
			x = 0,
			y = media_h - vignette_h,
			width = hero_w,
			height = vignette_h,
			gradient = {
				angle_deg = 180,
				stops = {
					{ pos = 0.0, color = "#00000000" },
					{ pos = 1.0, color = "#00000066" },
				},
			},
		})
	)

	-- Minimal active badge (checkmark) only when this theme is currently active
	if entry.is_active == true then
		table.insert(
			media_children,
			ui.box({
				key = "theme-active-badge:" .. entry.slug,
				x = hero_w - 38,
				y = 12,
				width = 26,
				height = 26,
				radius = badge_radius,
				bg = "accent",
				align = "center",
				justify = "center",
			}, {
				ui.text("✓", {
					font_size = 13,
					font_weight = "bold",
					color = "text.inverse",
					align = "center",
				}),
			})
		)
	end

	-- 7-swatch palette strip in the frosted footer
	local swatches: { any } = {}
	for i, spec in ipairs(SWATCH_ORDER) do
		local hex = palette_color(entry.palette, spec.key, spec.fallback)
		table.insert(
			swatches,
			ui.box({
				key = string.format("theme-swatch:%s:%d", entry.slug, i),
				width = 22,
				height = 8,
				radius = swatch_radius,
				bg = hex,
			})
		)
	end

	local scrim_opacity = 0.0
	if transform.abs_delta == 1 then
		scrim_opacity = if is_light then 0.22 else 0.28
	elseif transform.abs_delta == 2 then
		scrim_opacity = if is_light then 0.38 else 0.48
	elseif transform.abs_delta >= 3 then
		scrim_opacity = if is_light then 0.50 else 0.62
	end

	local card_motion: any = if reduce_motion then "none" else { duration = 0.34, bounce = 0.10 }

	local card_props: { [string]: any } = {
		key = "theme-card:" .. entry.slug,
		x = transform.x,
		y = transform.y,
		width = hero_w,
		height = hero_h,
		radius = card_radius,
		bg = palette_color(entry.palette, "background", DEFAULT_BG),
		clip = true,
		translate_x = transform.translate_x,
		translate_y = transform.translate_y,
		scale = transform.scale,
		opacity = transform.opacity,
		z_index = transform.z_index,
		press_scale = 0.985,
		motion = card_motion,
		surface_effects = if transform.is_active then "card" else "none",
		on_press = ui.action("select_card", { index = index, slug = entry.slug }),
	}

	if not reduce_motion then
		card_props.transition = {
			opacity = 0.0,
			scale = 0.90,
			enter_spring = "glide",
			exit_spring = "snap",
		}
	end

	if not transform.is_active then
		card_props.shadow = {
			x = 0,
			y = 12,
			blur = 28,
			spread = 0,
			color = "#00000055",
		}
	end

	local card_body = ui.col({
		key = "theme-card-body:" .. entry.slug,
		width = hero_w,
		height = hero_h,
	}, {
		ui.stack({
			key = "theme-media:" .. entry.slug,
			width = hero_w,
			height = media_h,
			clip = true,
		}, media_children),
		ui.col({
			key = "theme-footer:" .. entry.slug,
			width = hero_w,
			height = footer_h,
			padding = { v = 10, h = 18 },
			gap = 8,
			justify = "center",
			bg = "surface",
			backdrop_blur = 12,
		}, {
			ui.text(entry.name, {
				key = "theme-name:" .. entry.slug,
				font_size = 15,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
			ui.row({
				key = "theme-swatches:" .. entry.slug,
				gap = 6,
				align = "center",
			}, swatches),
		}),
	})

	local card_scrim = ui.box({
		key = "theme-card-scrim:" .. entry.slug,
		x = 0,
		y = 0,
		width = hero_w,
		height = hero_h,
		radius = card_radius,
		bg = "#000000",
		opacity = scrim_opacity,
		motion = card_motion,
	})

	return ui.stack(card_props, { card_body, card_scrim })
end

return Card
