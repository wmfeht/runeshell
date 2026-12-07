--!strict
-- omarchy.background-picker/carousel.luau
-- Pure widescreen 16:9 depth coverflow carousel + matched dot rail.
-- Zero header toolbar, zero caption bar, zero keyboard-shortcut legend.

local Card = require("card")

type BackgroundPickerState = Card.BackgroundPickerState
type CardTransform = Card.CardTransform

local Carousel = {}

local VISIBLE_RADIUS = 4
local MAX_DOTS = 15

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

function Carousel.compute_metrics(modal_ctx: any): (number, number, number, number)
	local mon_w: number = if type(modal_ctx.monitor_width) == "number" and modal_ctx.monitor_width > 0
		then modal_ctx.monitor_width
		else 1920
	local hero_w = math.clamp(math.floor(mon_w * 0.40), 440, 660)
	local hero_h = math.floor(hero_w * 9 / 16)
	local stage_w = math.floor(math.min(mon_w * 0.94, hero_w * 2.55))
	local stage_h = hero_h + 72
	return hero_w, hero_h, stage_w, stage_h
end

local function card_transform(
	delta: number,
	hero_w: number,
	stage_w: number
): CardTransform
	local abs_d = math.abs(delta)
	local sign = if delta < 0 then -1 elseif delta > 0 then 1 else 0

	local tx = 0
	if abs_d == 1 then
		tx = sign * hero_w * 0.64
	elseif abs_d >= 2 then
		tx = sign * (hero_w * 0.64 + (abs_d - 1) * hero_w * 0.44)
	end

	local ty = 0
	if abs_d == 1 then
		ty = 10
	elseif abs_d == 2 then
		ty = 20
	elseif abs_d >= 3 then
		ty = 28
	end

	local scale = 1.0
	if abs_d == 1 then
		scale = 0.84
	elseif abs_d == 2 then
		scale = 0.72
	elseif abs_d >= 3 then
		scale = 0.62
	end

	local opacity = 1.0
	if abs_d == 1 then
		opacity = 0.72
	elseif abs_d == 2 then
		opacity = 0.45
	elseif abs_d >= 3 then
		opacity = 0.20
	end

	return {
		x = math.floor((stage_w - hero_w) * 0.5),
		y = 24,
		translate_x = tx,
		translate_y = ty,
		scale = scale,
		opacity = opacity,
		z_index = 100 - abs_d * 10,
		is_active = abs_d == 0,
	}
end

local function render_dot_rail(count: number, selected: number, modal_ctx: any): any?
	if count <= 1 then
		return nil
	end
	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = modal_ctx.reduce_motion == true
	local dot_radius = if corner_radius <= 0 then 0 else 999

	local win_start = 1
	local win_end = count
	if count > MAX_DOTS then
		local half = math.floor(MAX_DOTS / 2)
		win_start = math.clamp(selected - half, 1, count - MAX_DOTS + 1)
		win_end = win_start + MAX_DOTS - 1
	end

	local dots: { any } = {}
	for i = win_start, win_end do
		if i == selected then
			table.insert(
				dots,
				ui.box({
					key = "bg-dot-active",
					width = 22,
					height = 6,
					radius = dot_radius,
					bg = "accent",
					matched_id = "bg-carousel-dot",
					matched_in_place = true,
					motion = if reduce_motion then "none" else "reflow",
				})
			)
		else
			table.insert(
				dots,
				ui.box({
					key = "bg-dot:" .. tostring(i),
					width = 6,
					height = 6,
					radius = dot_radius,
					bg = "text.muted",
					opacity = 0.45,
					on_press = ui.action("select_dot", { index = i }),
				})
			)
		end
	end

	return ui.row({
		key = "bg-dot-rail",
		gap = 6,
		align = "center",
		justify = "center",
		padding = { v = 4, h = 8 },
	}, dots)
end

function Carousel.render(state: BackgroundPickerState, modal_ctx: any): any
	local hero_w, hero_h, stage_w, stage_h = Carousel.compute_metrics(modal_ctx)
	state.last_hero_w = hero_w

	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local total = #state.backgrounds

	if total == 0 then
		return ui.col({
			key = "bg-empty-state",
			padding = { v = 22, h = 28 },
			gap = 12,
			align = "center",
			justify = "center",
			bg = "surface",
			backdrop_blur = 14,
			radius = resolve_radius(corner_radius, 12),
			surface_effects = "panel",
		}, {
			ui.text("No backgrounds found", {
				key = "bg-empty-label",
				font_size = 15,
				font_weight = "semibold",
				color = "text.strong",
				align = "center",
			}),
			ui.button({
				key = "bg-empty-close",
				label = "Close",
				variant = "ghost",
				on_press = "close_picker",
			}),
		})
	end

	local selected = math.clamp(state.selected, 1, total)
	local first_idx = math.max(1, selected - VISIBLE_RADIUS)
	local last_idx = math.min(total, selected + VISIBLE_RADIUS)

	local stage_children: { any } = {}
	for idx = first_idx, last_idx do
		local entry = state.backgrounds[idx]
		local delta = idx - selected
		local transform = card_transform(delta, hero_w, stage_w)
		table.insert(stage_children, Card.render(entry, idx, hero_w, hero_h, transform, modal_ctx))
	end

	local column_children: { any } = {
		ui.stack({
			key = "bg-carousel-stage",
			width = stage_w,
			height = stage_h,
			clip = true,
			clip_fade = { 96, 0, 96, 0 },
			on_wheel = "carousel_wheel",
			on_drag = "carousel_drag",
		}, stage_children),
	}

	local dot_rail = render_dot_rail(total, selected, modal_ctx)
	if dot_rail ~= nil then
		table.insert(column_children, dot_rail)
	end

	return ui.col({
		key = "bg-picker-root",
		align = "center",
		justify = "center",
		gap = 12,
	}, column_children)
end

return Carousel
