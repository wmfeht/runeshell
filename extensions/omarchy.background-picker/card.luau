--!strict
-- omarchy.background-picker/card.luau
-- Full-bleed 16:9 cover-fit wallpaper card with only minimal active (✓) and video (▶) badges.

export type BackgroundEntry = {
	path: string,
	filename: string,
	label: string,
	theme_slug: string,
	is_user: boolean,
	is_video: boolean,
	is_active: boolean,
	thumbnail_path: string?,
	width: number?,
	height: number?,
	file_size: number?,
}

export type BackgroundPickerState = {
	backgrounds: { BackgroundEntry },
	selected: number,
	query_opts: { [string]: any },
	drag_start_index: number?,
	last_hero_w: number,
}

export type CardTransform = {
	x: number,
	y: number,
	translate_x: number,
	translate_y: number,
	scale: number,
	opacity: number,
	z_index: number,
	is_active: boolean,
}

local Card = {}

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

function Card.render(
	entry: BackgroundEntry,
	index: number,
	hero_w: number,
	hero_h: number,
	transform: CardTransform,
	modal_ctx: any
): any
	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = modal_ctx.reduce_motion == true
	local card_radius = resolve_radius(corner_radius, 14)
	local badge_radius = if corner_radius <= 0 then 0 else 999

	local img_source = if type(entry.thumbnail_path) == "string" and entry.thumbnail_path ~= ""
		then entry.thumbnail_path
		else entry.path

	local children: { any } = {
		ui.image({
			key = "bg-img:" .. entry.path,
			source = img_source,
			width = hero_w,
			height = hero_h,
			fit = "cover",
			decode_width = hero_w,
			decode_height = hero_h,
			placeholder_bg = "surface",
		}),
	}

	if entry.is_video == true then
		table.insert(
			children,
			ui.box({
				key = "bg-video-badge:" .. entry.path,
				x = 12,
				y = hero_h - 38,
				width = 26,
				height = 26,
				radius = badge_radius,
				bg = "surface",
				backdrop_blur = 10,
				align = "center",
				justify = "center",
			}, {
				ui.text("▶", {
					font_size = 11,
					font_weight = "bold",
					color = "text.strong",
					align = "center",
				}),
			})
		)
	end

	if entry.is_active == true then
		table.insert(
			children,
			ui.box({
				key = "bg-active-badge:" .. entry.path,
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

	local card_props: { [string]: any } = {
		key = "bg-card:" .. entry.path,
		x = transform.x,
		y = transform.y,
		width = hero_w,
		height = hero_h,
		radius = card_radius,
		clip = true,
		translate_x = transform.translate_x,
		translate_y = transform.translate_y,
		scale = transform.scale,
		opacity = transform.opacity,
		z_index = transform.z_index,
		press_scale = 0.985,
		motion = if reduce_motion then "none" else { duration = 0.34, bounce = 0.10 },
		surface_effects = if transform.is_active then "card" else "none",
		on_press = ui.action("select_card", { index = index, path = entry.path }),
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

	return ui.stack(card_props, children)
end

return Card
