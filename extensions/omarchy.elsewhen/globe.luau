--!strict
-- 3D Orthographic Globe & 24h Astronomical DaylightStrip Canvas Renderer (`ui.canvas`).

local Globe = {}

local DEG = math.pi / 180
local TWO_PI = math.pi * 2

export type ProjectedPoint = {
	x: number,
	y: number,
	visible: boolean,
	cosc: number,
}

export type SubsolarPoint = {
	lat: number,
	lon: number,
}

export type GlobeCityMarker = {
	name: string,
	zone: string,
	lat: number,
	lon: number,
	kind: string, -- "home" | "tracked" | "session" | "catalog"
	rank: number,
	selected: boolean,
	index: number?,
}

export type LabelCandidate = {
	index: number,
	name: string,
	x: number,
	y: number,
	rank: number,
	cosc: number,
}

export type DaylightStripInput = {
	key: string,
	index: number,
	progress: number, -- 0..1 of local 24h day
	kind: string, -- "normal" | "polar-day" | "polar-night"
	sunrise_frac: number?,
	sunset_frac: number?,
	dawn_frac: number?,
	dusk_frac: number?,
	is_day: boolean,
	hovered: boolean,
	sunrise_label: string?,
	sunset_label: string?,
	moon_phase: number,
}

-- Pure-Luau fallback subsolar point when shell.tz does not provide one.
function Globe.fallback_subsolar(unix_secs: number): SubsolarPoint
	local jd = unix_secs / 86400.0 + 2440587.5
	local n = jd - 2451545.0
	local mean_lon = (280.460 + 0.9856474 * n) % 360.0
	local mean_anom = ((357.528 + 0.9856003 * n) % 360.0) * DEG
	local ecliptic_lon = (mean_lon + 1.915 * math.sin(mean_anom) + 0.020 * math.sin(2.0 * mean_anom)) * DEG
	local obliquity = (23.439 - 0.0000004 * n) * DEG
	local decl = math.asin(math.clamp(math.sin(obliquity) * math.sin(ecliptic_lon), -1, 1)) / DEG
	local ra = math.atan2(math.cos(obliquity) * math.sin(ecliptic_lon), math.cos(ecliptic_lon)) / DEG
	local gmst = (280.46061837 + 360.98564736629 * n) % 360.0
	local lon = ((ra - gmst + 540.0) % 360.0) - 180.0
	return { lat = decl, lon = lon }
end

-- Orthographic projection of (lat, lon) onto a disc of radius r centered at (0, 0).
function Globe.project(lat: number, lon: number, spin: number, view_lat: number, r: number): ProjectedPoint
	local phi = lat * DEG
	local lam = (lon - spin) * DEG
	local p0 = view_lat * DEG
	local sin_p0 = math.sin(p0)
	local cos_p0 = math.cos(p0)
	local sin_phi = math.sin(phi)
	local cos_phi = math.cos(phi)
	local cos_lam = math.cos(lam)
	local cosc = sin_p0 * sin_phi + cos_p0 * cos_phi * cos_lam
	return {
		x = r * cos_phi * math.sin(lam),
		y = -r * (cos_p0 * sin_phi - sin_p0 * cos_phi * cos_lam),
		visible = cosc > 0,
		cosc = cosc,
	}
end

function Globe.shortest_turn(from_lon: number, to_lon: number): number
	local d = ((to_lon - from_lon) % 360 + 360) % 360
	return if d > 180 then d - 360 else d
end

function Globe.solar_elevation(lat: number, lon: number, sub: SubsolarPoint): number
	local cosz = math.sin(lat * DEG) * math.sin(sub.lat * DEG)
		+ math.cos(lat * DEG) * math.cos(sub.lat * DEG) * math.cos((lon - sub.lon) * DEG)
	return math.asin(math.clamp(cosz, -1, 1)) / DEG
end

function Globe.is_daylight(lat: number, lon: number, sub: SubsolarPoint): boolean
	return Globe.solar_elevation(lat, lon, sub) > -0.833
end

local function cross(u: { number }, v: { number }): { number }
	return {
		u[2] * v[3] - u[3] * v[2],
		u[3] * v[1] - u[1] * v[3],
		u[1] * v[2] - u[2] * v[1],
	}
end

local function norm(v: { number }): { number }
	local m = math.sqrt(v[1] * v[1] + v[2] * v[2] + v[3] * v[3])
	if m < 1e-12 then
		return { 1, 0, 0 }
	end
	return { v[1] / m, v[2] / m, v[3] / m }
end

-- Great circle 90 degrees from subsolar point: day/night terminator in {lat, lon} pairs.
function Globe.terminator(sub: SubsolarPoint, steps: number?): { { number } }
	local n = steps or 72
	local out: { { number } } = {}
	local slat = sub.lat * DEG
	local slon = sub.lon * DEG
	local s = { math.cos(slat) * math.cos(slon), math.cos(slat) * math.sin(slon), math.sin(slat) }
	local up = if math.abs(s[3]) < 0.9 then { 0, 0, 1 } else { 1, 0, 0 }
	local a = norm(cross(up, s))
	local b = norm(cross(s, a))
	for i = 0, n do
		local t = (i / n) * TWO_PI
		local ct = math.cos(t)
		local st = math.sin(t)
		local vx = a[1] * ct + b[1] * st
		local vy = a[2] * ct + b[2] * st
		local vz = a[3] * ct + b[3] * st
		table.insert(out, {
			math.asin(math.clamp(vz, -1, 1)) / DEG,
			math.atan2(vy, vx) / DEG,
		})
	end
	return out
end

-- Bisects a [lat, lon] segment to locate its horizon crossing.
local function limb_crossing(
	a: { number },
	b: { number },
	spin: number,
	view_lat: number,
	r: number
): ProjectedPoint?
	if math.abs(b[2] - a[2]) > 180 then
		return nil
	end
	local lo = 0.0
	local hi = 1.0
	for _ = 1, 7 do
		local m = (lo + hi) * 0.5
		local p = Globe.project(a[1] + (b[1] - a[1]) * m, a[2] + (b[2] - a[2]) * m, spin, view_lat, r)
		if p.visible then
			lo = m
		else
			hi = m
		end
	end
	return Globe.project(a[1] + (b[1] - a[1]) * lo, a[2] + (b[2] - a[2]) * lo, spin, view_lat, r)
end

-- Extracts visible runs of a [lat, lon] polyline clipped cleanly to the orthographic horizon.
function Globe.visible_segments(
	pts: { { number } },
	spin: number,
	view_lat: number,
	r: number
): { { ProjectedPoint } }
	local out: { { ProjectedPoint } } = {}
	local run: { ProjectedPoint } = {}
	local prev: { number }? = nil
	local prev_vis = false

	local function flush()
		if #run > 1 then
			table.insert(out, run)
		end
		run = {}
	end

	for i = 1, #pts do
		local pt = pts[i]
		local p = Globe.project(pt[1], pt[2], spin, view_lat, r)
		if p.visible then
			if #run == 0 and prev ~= nil and not prev_vis then
				local enter = limb_crossing(pt, prev, spin, view_lat, r)
				if enter then
					table.insert(run, enter)
				end
			end
			table.insert(run, p)
		else
			if #run > 0 and prev ~= nil then
				local exit_pt = limb_crossing(prev, pt, spin, view_lat, r)
				if exit_pt then
					table.insert(run, exit_pt)
				end
			end
			flush()
		end
		prev = pt
		prev_vis = p.visible
	end
	flush()
	return out
end

-- Decimates a flat [lon, lat, ...] ring for smooth drag rendering.
function Globe.decimate_ring(ring: { number }, keep_every: number, min_points: number?): { number }
	local floor_pts = min_points or 8
	local n = math.floor(#ring / 2)
	if keep_every < 2 or n <= floor_pts then
		return ring
	end
	local out: { number } = {}
	for i = 0, n - 1, keep_every do
		table.insert(out, ring[i * 2 + 1])
		table.insert(out, ring[i * 2 + 2])
	end
	local last_lon = ring[(n - 1) * 2 + 1]
	local last_lat = ring[(n - 1) * 2 + 2]
	if out[#out - 1] ~= last_lon or out[#out] ~= last_lat then
		table.insert(out, last_lon)
		table.insert(out, last_lat)
	end
	return out
end

-- Clips a flat [lon, lat, ...] coastline ring to the visible hemisphere disc.
function Globe.clip_ring_to_disc(
	ring: { number },
	spin: number,
	view_lat: number,
	r: number,
	cx: number,
	cy: number
): { { x: number, y: number } }
	local count = math.floor(#ring / 2)
	if count < 3 then
		return {}
	end
	local pts: { { number } } = table.create(count)
	for i = 0, count - 1 do
		pts[i + 1] = { ring[i * 2 + 2], ring[i * 2 + 1] } -- { lat, lon }
	end

	local clipped: { { p: ProjectedPoint, limb: boolean } } = {}
	for i = 1, count do
		local a = pts[i]
		local b = pts[(i % count) + 1]
		local pa = Globe.project(a[1], a[2], spin, view_lat, r)
		local pb = Globe.project(b[1], b[2], spin, view_lat, r)
		if pa.visible and pb.visible then
			table.insert(clipped, { p = pb, limb = false })
		elseif pa.visible then
			local ex = limb_crossing(a, b, spin, view_lat, r)
			if ex then
				table.insert(clipped, { p = ex, limb = true })
			end
		elseif pb.visible then
			local en = limb_crossing(b, a, spin, view_lat, r)
			if en then
				table.insert(clipped, { p = en, limb = true })
			end
			table.insert(clipped, { p = pb, limb = false })
		end
	end

	if #clipped < 3 then
		return {}
	end

	local res: { { x: number, y: number } } = {}
	for j = 1, #clipped do
		local cur = clipped[j]
		table.insert(res, { x = cx + cur.p.x, y = cy + cur.p.y })
		local nx = clipped[(j % #clipped) + 1]
		if cur.limb and nx.limb then
			local a0 = math.atan2(cur.p.y, cur.p.x)
			local a1 = math.atan2(nx.p.y, nx.p.x)
			local d = a1 - a0
			while d > math.pi do
				d -= TWO_PI
			end
			while d < -math.pi do
				d += TWO_PI
			end
			local steps = math.max(1, math.floor(math.abs(d) / 0.2 + 0.5))
			for t = 1, steps - 1 do
				local a = a0 + d * (t / steps)
				table.insert(res, { x = cx + r * math.cos(a), y = cy + r * math.sin(a) })
			end
		end
	end
	return res
end

-- Greedy priority-ordered non-overlapping label decluttering.
function Globe.declutter_labels(
	candidates: { LabelCandidate },
	char_w: number,
	line_h: number,
	limit: number,
	max_x: number,
	gap: number
): { { index: number, x: number, y: number, w: number, h: number } }
	local sorted = table.clone(candidates)
	table.sort(sorted, function(a: LabelCandidate, b: LabelCandidate): boolean
		if a.rank ~= b.rank then
			return a.rank < b.rank
		end
		return a.cosc > b.cosc
	end)

	local placed: { { index: number, x: number, y: number, w: number, h: number } } = {}
	for _, c in ipairs(sorted) do
		local w = #c.name * char_w
		local x = c.x + gap
		if x + w > max_x then
			x = c.x - gap - w
		end
		x = math.clamp(x, 4, math.max(4, max_x - w))
		local y = c.y - line_h * 0.5
		local clash = false
		for _, o in ipairs(placed) do
			if x < o.x + o.w and x + w > o.x and y < o.y + o.h and y + line_h > o.y then
				clash = true
				break
			end
		end
		if not clash then
			table.insert(placed, { index = c.index, x = x, y = y, w = w, h = line_h })
			if #placed >= limit then
				break
			end
		end
	end
	return placed
end

-- Builds a compact lit lunar crescent polygon around (cx, cy) of radius r.
local function moon_lit_polygon(
	phase: number,
	cx: number,
	cy: number,
	r: number,
	steps: number?
): { { x: number, y: number } }
	local n = steps or 12
	local theta = TWO_PI * phase
	local squash = math.cos(theta)
	local side = if phase > 0.5 then -1 else 1
	local pts: { { x: number, y: number } } = {}
	for i = 0, n do
		local t = math.pi * (i / n)
		table.insert(pts, {
			x = cx + side * r * math.sin(t),
			y = cy - r * math.cos(t),
		})
	end
	for i = n, 0, -1 do
		local t = math.pi * (i / n)
		table.insert(pts, {
			x = cx + side * r * squash * math.sin(t),
			y = cy - r * math.cos(t),
		})
	end
	return pts
end

-- Rotates a closed great-circle polyline (pts[1] == pts[#pts]) to start/end at an invisible vertex
-- so `visible_segments` emits at most one unbroken limb-to-limb visible arc.
local function rotate_ring_to_invisible(
	pts: { { number } },
	spin: number,
	view_lat: number,
	r: number
): ({ { number } }, boolean)
	local unique_n = #pts - 1
	if unique_n < 3 then
		return pts, false
	end
	local start_idx: number? = nil
	for i = 1, unique_n do
		local p = Globe.project(pts[i][1], pts[i][2], spin, view_lat, r)
		if not p.visible then
			start_idx = i
			break
		end
	end
	if start_idx == nil then
		return pts, false
	end
	local rotated: { { number } } = table.create(unique_n + 1)
	for offset = 0, unique_n do
		local idx = ((start_idx - 1 + offset) % unique_n) + 1
		rotated[offset + 1] = pts[idx]
	end
	return rotated, true
end

-- Emits one rect when end_f > start_f, or two midnight-wrapping rects [start_f, 1] + [0, end_f]
-- when end_f < start_f (e.g. high-latitude summer sunset past 00:00).
local function emit_wrapped_span(
	ops: { any },
	w: number,
	track_y: number,
	track_h: number,
	start_f: number,
	end_f: number,
	fill: string
)
	local s = math.clamp(start_f, 0, 1)
	local e = math.clamp(end_f, 0, 1)
	if e > s then
		table.insert(
			ops,
			ui.draw.rect({
				x = w * s,
				y = track_y,
				width = math.max(1, w * (e - s)),
				height = track_h,
				radius = track_h * 0.5,
				fill = fill,
			})
		)
	elseif e < s then
		if s < 1 then
			table.insert(
				ops,
				ui.draw.rect({
					x = w * s,
					y = track_y,
					width = math.max(1, w * (1 - s)),
					height = track_h,
					radius = track_h * 0.5,
					fill = fill,
				})
			)
		end
		if e > 0 then
			table.insert(
				ops,
				ui.draw.rect({
					x = 0,
					y = track_y,
					width = math.max(1, w * e),
					height = track_h,
					radius = track_h * 0.5,
					fill = fill,
				})
			)
		end
	end
end

-- Renders the clickable header MiniGlobe (`ui.canvas`) inside "World [MiniGlobe] Clock".
function Globe.render_mini_globe(
	spin: number,
	view_lat: number,
	subsolar: SubsolarPoint,
	active: boolean,
	size: number?
): any
	local sz = size or 24
	local cx = sz * 0.5
	local cy = sz * 0.5
	local r = sz * 0.44
	local ops: { any } = {
		ui.draw.circle({
			cx = cx,
			cy = cy,
			radius = r,
			fill = if active then "#25344f" else "#182235",
			stroke = if active then "accent" else "bar.fg",
			stroke_width = 1.2,
		}),
	}

	-- Equator & central meridian hints
	local eq_pts: { { number } } = {}
	for lon = -180, 180, 20 do
		table.insert(eq_pts, { 0, lon })
	end
	for _, seg in ipairs(Globe.visible_segments(eq_pts, spin, view_lat, r)) do
		local pts: { { x: number, y: number } } = {}
		for _, p in ipairs(seg) do
			table.insert(pts, { x = cx + p.x, y = cy + p.y })
		end
		if #pts >= 2 then
			table.insert(ops, ui.draw.polyline({ points = pts, stroke = "#7aa2f766", stroke_width = 0.8 }))
		end
	end

	-- Mini terminator line
	local mini_term_raw = Globe.terminator(subsolar, 36)
	local mini_term_rot, mini_has_invis = rotate_ring_to_invisible(mini_term_raw, spin, view_lat, r)
	local mini_term_segs = if mini_has_invis then Globe.visible_segments(mini_term_rot, spin, view_lat, r) else {}
	for _, seg in ipairs(mini_term_segs) do
		local pts: { { x: number, y: number } } = {}
		for _, p in ipairs(seg) do
			table.insert(pts, { x = cx + p.x, y = cy + p.y })
		end
		if #pts >= 2 then
			table.insert(ops, ui.draw.polyline({ points = pts, stroke = "#e5c736aa", stroke_width = 0.9 }))
		end
	end

	return ui.canvas({
		key = "elsewhen-mini-globe",
		width = sz,
		height = sz,
		ops = ops,
		tooltip = if active then "Return to World Clock list" else "Open 3D Globe (Shift-click for slow motion)",
		on_press = "toggle_globe",
	})
end

-- Renders the 24-hour astronomical DaylightStrip on `ui.canvas`.
function Globe.render_daylight_strip(strip: DaylightStripInput, width: number, height: number?): any
	local w = width
	local h = height or 18
	local track_h = 3
	local track_y = (h - track_h) * 0.5
	local cy = h * 0.5

	local ops: { any } = {
		-- Base 24h midnight-to-midnight track
		ui.draw.rect({
			x = 0,
			y = track_y,
			width = w,
			height = track_h,
			radius = track_h * 0.5,
			fill = "#ffffff1a",
		}),
	}

	-- Daylight lit band
	if strip.kind == "polar-day" then
		table.insert(
			ops,
			ui.draw.rect({
				x = 0,
				y = track_y,
				width = w,
				height = track_h,
				radius = track_h * 0.5,
				fill = "#e5c73655",
			})
		)
	elseif strip.kind == "normal" then
		-- Civil twilight shoulder (supports midnight wrap at high latitudes)
		if strip.dawn_frac and strip.dusk_frac then
			emit_wrapped_span(ops, w, track_y, track_h, strip.dawn_frac, strip.dusk_frac, "#7aa2f733")
		end
		-- Official daylight span (supports midnight wrap at high latitudes)
		local rise_f = math.clamp(strip.sunrise_frac or 0.25, 0, 1)
		local set_f = math.clamp(strip.sunset_frac or 0.75, 0, 1)
		emit_wrapped_span(ops, w, track_y, track_h, rise_f, set_f, "#e5c73666")
		-- Hover sunrise/sunset ticks
		if strip.hovered then
			local rx = w * rise_f
			local sx = w * set_f
			table.insert(ops, ui.draw.line({ x1 = rx, y1 = 2, x2 = rx, y2 = h - 2, stroke = "#e5c736aa", stroke_width = 1 }))
			table.insert(ops, ui.draw.line({ x1 = sx, y1 = 2, x2 = sx, y2 = h - 2, stroke = "#f7768eaa", stroke_width = 1 }))
		end
	end

	-- Current/scrubbed time marker (sun in daylight, lunar phase disc at night)
	local marker_x = math.clamp(strip.progress, 0, 1) * w
	if strip.is_day then
		table.insert(
			ops,
			ui.draw.circle({
				cx = marker_x,
				cy = cy,
				radius = 4.5,
				fill = "#e5c736",
				stroke = "#ffffffaa",
				stroke_width = 0.8,
			})
		)
	else
		table.insert(
			ops,
			ui.draw.circle({
				cx = marker_x,
				cy = cy,
				radius = 4.5,
				fill = "#1a1f36",
				stroke = "#c0caf599",
				stroke_width = 0.9,
			})
		)
		local lit_pts = moon_lit_polygon(strip.moon_phase, marker_x, cy, 4.0, 10)
		if #lit_pts >= 3 then
			table.insert(ops, ui.draw.polygon({ points = lit_pts, fill = "#dce6ff" }))
		end
	end

	return ui.canvas({
		key = strip.key,
		width = w,
		height = h,
		ops = ops,
		tooltip = "Drag to scrub time across all cities",
		on_press = ui.action("scrub_press", { index = strip.index, width = w }),
		on_drag = ui.action("scrub_drag", { index = strip.index, width = w }),
	})
end

-- Renders the full interactive 3D Orthographic Globe on `ui.canvas`.
function Globe.render_globe(
	world_rings: { { number } },
	markers: { GlobeCityMarker },
	spin: number,
	view_lat: number,
	subsolar: SubsolarPoint,
	dragging: boolean,
	smooth_motion: boolean,
	width: number,
	height: number
): any
	local cx = width * 0.5
	local cy = height * 0.5
	local r = math.min(width, height) * 0.42
	local ops: { any } = {}

	-- 1. Ocean sphere disc & rim
	table.insert(
		ops,
		ui.draw.circle({
			cx = cx,
			cy = cy,
			radius = r,
			fill = "#141d2e",
			stroke = "#7aa2f755",
			stroke_width = 1.4,
		})
	)

	-- 2. Graticule lines (meridians every 30°, parallels -60..60)
	local grat_step = if dragging and smooth_motion then 20 else 10
	for lon = -150, 180, 30 do
		local pts: { { number } } = {}
		for lat = -80, 80, grat_step do
			table.insert(pts, { lat, lon })
		end
		for _, seg in ipairs(Globe.visible_segments(pts, spin, view_lat, r)) do
			local poly: { { x: number, y: number } } = {}
			for _, p in ipairs(seg) do
				table.insert(poly, { x = cx + p.x, y = cy + p.y })
			end
			if #poly >= 2 then
				table.insert(ops, ui.draw.polyline({ points = poly, stroke = "#ffffff18", stroke_width = 0.7 }))
			end
		end
	end
	for _, lat in ipairs({ -60, -30, 0, 30, 60 }) do
		local pts: { { number } } = {}
		for lon = -180, 180, grat_step do
			table.insert(pts, { lat, lon })
		end
		for _, seg in ipairs(Globe.visible_segments(pts, spin, view_lat, r)) do
			local poly: { { x: number, y: number } } = {}
			for _, p in ipairs(seg) do
				table.insert(poly, { x = cx + p.x, y = cy + p.y })
			end
			if #poly >= 2 then
				local stroke_col = if lat == 0 then "#ffffff30" else "#ffffff18"
				table.insert(ops, ui.draw.polyline({ points = poly, stroke = stroke_col, stroke_width = 0.7 }))
			end
		end
	end

	-- 3. Coastline polygons from world.json clipped to visible hemisphere
	local decimate = if dragging and smooth_motion then 3 else 1
	for _, ring in ipairs(world_rings) do
		local r_data = if decimate > 1 then Globe.decimate_ring(ring, decimate, 8) else ring
		local poly = Globe.clip_ring_to_disc(r_data, spin, view_lat, r, cx, cy)
		if #poly >= 3 then
			table.insert(
				ops,
				ui.draw.polygon({
					points = poly,
					fill = "#2a3b55",
					stroke = "#7aa2f766",
					stroke_width = 0.8,
				})
			)
		end
	end

	-- 4. Solar day/night terminator + translucent night-side shading polygon
	local center_elev = Globe.solar_elevation(view_lat, spin, subsolar)
	if center_elev <= -89.0 then
		table.insert(
			ops,
			ui.draw.circle({
				cx = cx,
				cy = cy,
				radius = r,
				fill = "#080c1878",
			})
		)
	elseif center_elev < 89.0 then
		local term_raw = Globe.terminator(subsolar, 72)
		local term_rot, has_invisible = rotate_ring_to_invisible(term_raw, spin, view_lat, r)
		local term_segs = if has_invisible then Globe.visible_segments(term_rot, spin, view_lat, r) else {}
		-- Antisolar center tells us which side of the disc is night
		local anti_lat = -subsolar.lat
		local anti_lon = ((subsolar.lon + 360) % 360) - 180
		local anti_proj = Globe.project(anti_lat, anti_lon, spin, view_lat, r)

		if #term_segs == 0 then
			if not Globe.is_daylight(view_lat, spin, subsolar) then
				table.insert(
					ops,
					ui.draw.circle({
						cx = cx,
						cy = cy,
						radius = r,
						fill = "#080c1878",
					})
				)
			end
		else
			for _, seg in ipairs(term_segs) do
				local line_pts: { { x: number, y: number } } = {}
				for _, p in ipairs(seg) do
					table.insert(line_pts, { x = cx + p.x, y = cy + p.y })
				end
				if #line_pts >= 2 then
					-- Build night hemisphere shading polygon by closing along the antisolar limb arc
					local first_p = seg[1]
					local last_p = seg[#seg]
					local a_end = math.atan2(last_p.y, last_p.x)
					local a_start = math.atan2(first_p.y, first_p.x)
					local ccw = ((a_start - a_end) % TWO_PI + TWO_PI) % TWO_PI
					local mid_ccw = a_end + ccw * 0.5
					local mid_cw = a_end - (TWO_PI - ccw) * 0.5
					-- Choose whichever limb arc midpoint is closer to the antisolar point
					local d_ccw = (r * math.cos(mid_ccw) - anti_proj.x) ^ 2 + (r * math.sin(mid_ccw) - anti_proj.y) ^ 2
					local d_cw = (r * math.cos(mid_cw) - anti_proj.x) ^ 2 + (r * math.sin(mid_cw) - anti_proj.y) ^ 2
					local sweep = if d_ccw <= d_cw then ccw else -(TWO_PI - ccw)

					local night_poly: { { x: number, y: number } } = table.clone(line_pts)
					local arc_steps = math.max(6, math.floor(math.abs(sweep) / 0.18 + 0.5))
					for s_idx = 1, arc_steps - 1 do
						local ang = a_end + sweep * (s_idx / arc_steps)
						table.insert(night_poly, { x = cx + r * math.cos(ang), y = cy + r * math.sin(ang) })
					end
					if #night_poly >= 3 then
						table.insert(ops, ui.draw.polygon({ points = night_poly, fill = "#080c1878" }))
					end

					table.insert(
						ops,
						ui.draw.polyline({
							points = line_pts,
							stroke = "#e5c736aa",
							stroke_width = 1.4,
						})
					)
				end
			end
		end
	end

	-- 5. City markers & decluttered labels
	local label_candidates: { LabelCandidate } = {}
	local visible_markers: { { marker: GlobeCityMarker, x: number, y: number } } = {}

	for idx, m in ipairs(markers) do
		local proj = Globe.project(m.lat, m.lon, spin, view_lat, r)
		if proj.visible then
			local sx = cx + proj.x
			local sy = cy + proj.y
			local lit = Globe.is_daylight(m.lat, m.lon, subsolar)
			local dot_r = if m.selected
				then 4.5
				elseif m.kind == "home" then 4.0
				elseif m.kind == "tracked" then 3.5
				elseif m.kind == "session" then 3.0
				else 2.0
			local fill_col = if m.selected
				then "#f7768e"
				elseif m.kind == "home" then "#7aa2f7"
				elseif m.kind == "tracked" then (if lit then "#e5c736" else "#9ece6a")
				elseif m.kind == "session" then "#bb9af7"
				else (if lit then "#c0caf599" else "#737aa288")
			table.insert(
				ops,
				ui.draw.circle({
					cx = sx,
					cy = sy,
					radius = dot_r,
					fill = fill_col,
					stroke = if m.selected or m.kind == "home" then "#ffffffdd" else nil,
					stroke_width = if m.selected or m.kind == "home" then 1.2 else nil,
				})
			)
			visible_markers[idx] = { marker = m, x = sx, y = sy }
			if m.selected or m.kind == "home" or m.kind == "tracked" or proj.cosc >= 0.14 then
				table.insert(label_candidates, {
					index = idx,
					name = m.name,
					x = sx,
					y = sy,
					rank = if m.selected then 0 elseif m.kind == "home" then 1 elseif m.kind == "tracked" then 2 elseif m.kind == "session" then 3 else (3 + m.rank),
					cosc = proj.cosc,
				})
			end
		end
	end

	if not (dragging and smooth_motion) then
		local placed = Globe.declutter_labels(label_candidates, 7.0, 12, 16, width - 8, 6)
		for _, pl in ipairs(placed) do
			local vm = visible_markers[pl.index]
			if vm then
				local col = if vm.marker.selected
					then "#ffffff"
					elseif vm.marker.kind == "home" or vm.marker.kind == "tracked" then "#e0e8ff"
					else "#a9b1d6cc"
				local clamped_y = math.clamp(pl.y, 4, math.max(4, height - 14))
				table.insert(
					ops,
					ui.draw.text({
						x = pl.x,
						y = clamped_y,
						text = vm.marker.name,
						color = col,
						font_size = if vm.marker.kind == "tracked" or vm.marker.kind == "home" then 11 else 9.5,
					})
				)
			end
		end
	end

	return ui.canvas({
		key = "elsewhen-globe-canvas",
		width = width,
		height = height,
		ops = ops,
		on_drag = "globe_drag",
		on_press = "globe_click",
		on_wheel = "globe_wheel",
	})
end

-- Finds the closest visible city marker within `hit_radius` px of (px, py) on the globe.
function Globe.hit_test_marker(
	markers: { GlobeCityMarker },
	spin: number,
	view_lat: number,
	width: number,
	height: number,
	px: number,
	py: number,
	hit_radius: number?
): GlobeCityMarker?
	local cx = width * 0.5
	local cy = height * 0.5
	local r = math.min(width, height) * 0.42
	local best_dist = (hit_radius or 18) ^ 2
	local best: GlobeCityMarker? = nil
	for _, m in ipairs(markers) do
		local proj = Globe.project(m.lat, m.lon, spin, view_lat, r)
		if proj.visible then
			local dx = (cx + proj.x) - px
			local dy = (cy + proj.y) - py
			local d2 = dx * dx + dy * dy
			if d2 < best_dist then
				best_dist = d2
				best = m
			end
		end
	end
	return best
end

return Globe
