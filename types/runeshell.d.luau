--!strict
-- RuneShell Luau Extension API Type Definitions (WI-06)
--
-- Used by `luau-lsp` and `luau-analyze --strict` for all bundled and user extensions
-- under `extensions/**/*.luau` and `~/.config/runeshell/extensions/**/*.luau`.

--------------------------------------------------------------------------------
-- Common JSON & Action Types
--------------------------------------------------------------------------------

export type JsonValue = nil | boolean | number | string | { JsonValue } | { [string]: JsonValue }
export type JsonObject = { [string]: JsonValue }

export type ActionRef = string | {
	handler: string,
	payload: JsonValue?,
}

export type EdgeInsets = number | {
	top: number?,
	right: number?,
	bottom: number?,
	left: number?,
	v: number?,
	h: number?,
	vertical: number?,
	horizontal: number?,
}

export type Align = "start" | "center" | "end" | "stretch"
export type Justify = "start" | "center" | "end" | "space-between" | "space-around" | "space-evenly"
export type ScrollAxis = "vertical" | "horizontal" | "both"
export type FontWeight = "thin" | "light" | "normal" | "medium" | "semibold" | "bold" | "extrabold"
export type TextAlign = "left" | "center" | "right"
export type ImageFit = "contain" | "cover" | "fill" | "none"
export type ImageAnchor =
	"center"
	| "top"
	| "bottom"
	| "left"
	| "right"
	| "top-left"
	| "top-right"
	| "bottom-left"
	| "bottom-right"
	| { "start" | "center" | "end" | "left" | "right" | "top" | "bottom" }
export type BarSlotKind = "icon" | "status"
export type ButtonVariant = "default" | "primary" | "ghost" | "danger" | "pill"
export type OverlayInputMode = "none" | "regions" | "all"
export type SurfaceEffectsRole = "none" | "panel" | "card"

export type SpringPreset =
	"instant"
	| "snap"
	| "settle"
	| "reflow"
	| "glide"
	| "morph"
	| "pop"
	| "drift"
	| "none"

export type SpringSpec = SpringPreset | {
	duration: number,
	bounce: number?,
}

export type TransitionSpec = {
	opacity: number?,
	scale: number?,
	offset_x: number?,
	offset_y: number?,
	blur: number?,
	enter_spring: SpringSpec?,
	exit_spring: SpringSpec?,
	enter_in_instant: boolean?,
}

export type LoopOpacitySpec = {
	period: number,
	low: number?,
	high: number?,
	fps: number?,
}

export type LoopRotateSpec = {
	period: number,
	fps: number?,
}

export type EffectSequencePreset = "shake" | "jitter" | "pop-up" | "none"

export type EffectSequenceSpec =
	EffectSequencePreset
	| {
		preset: EffectSequencePreset,
		amplitude: number?,
		-- Monotonic counter that replays one-shot sequences in-place on the same keyed node
		-- without changing any ancestor key.
		trigger: number?,
	}

export type BoxShadowSpec = {
	x: number?,
	y: number?,
	blur: number?,
	spread: number?,
	color: string,
	inset: boolean?,
}

export type LinearGradientStop = {
	pos: number,
	color: string,
}

export type LinearGradientSpec = {
	angle_deg: number?,
	stops: { LinearGradientStop },
}

export type Origin2D = { number } | { x: number, y: number }

export type ClipFade = number | { number } | {
	left: number?,
	top: number?,
	right: number?,
	bottom: number?,
}

export type NodeStyleBase = {
	width: number?,
	height: number?,
	min_width: number?,
	max_width: number?,
	min_height: number?,
	max_height: number?,
	flex: number?,
	padding: EdgeInsets?,
	margin: EdgeInsets?,
	gap: number?,
	justify: Justify?,
	clip: boolean?,
	opacity: number?,
	bg: string?,
	border_color: string?,
	border_width: number?,
	radius: number?,
	color: string?,
	font_family: string?,
	font_size: number?,
	font_weight: FontWeight?,
	italic: boolean?,
	wrap: boolean?,
	ellipsize: boolean?,
	z_index: number?,
	x: number?,
	y: number?,
	translate_x: number?,
	translate_y: number?,
	scale: number?,
	rotate_deg: number?,
	origin: Origin2D?,
	press_scale: number?,
	motion: SpringSpec?,
	transition: TransitionSpec?,
	matched_id: string?,
	matched_in_place: boolean?,
	enter_delay: number?,
	-- Note: `loop_opacity`, `loop_rotate`, and `effect_sequence` share a single native Rune
	-- animation slot per node and are mutually exclusive on the same element.
	loop_opacity: LoopOpacitySpec?,
	loop_rotate: LoopRotateSpec?,
	effect_sequence: EffectSequenceSpec?,
	clip_fade: ClipFade?,
	backdrop_blur: number?,
	gradient: LinearGradientSpec?,
	shadow: (BoxShadowSpec | { BoxShadowSpec })?,
	surface_effects: SurfaceEffectsRole?,
	hover_bg: string?,
	hover_border: string?,
	raise: boolean?,
	cache: boolean?,
}

export type NodeStyle = NodeStyleBase & {
	align: Align?,
}

export type EventProps = {
	key: string?,
	tooltip: string?,
	hit_region: boolean?,
	on_press: ActionRef?,
	on_secondary_press: ActionRef?,
	on_middle_press: ActionRef?,
	on_double_press: ActionRef?,
	on_wheel: ActionRef?,
	on_hover_change: ActionRef?,
	on_drag: ActionRef?,
	on_key: ActionRef?,
	style: NodeStyle?,
}

--------------------------------------------------------------------------------
-- Declarative ViewNode IR & 2D Canvas Primitives
--------------------------------------------------------------------------------

export type CanvasPoint = { x: number, y: number } | { number }

export type CanvasRectOp = {
	op: "rect",
	x: number?,
	y: number?,
	width: number,
	height: number,
	fill: string?,
	stroke: string?,
	stroke_width: number?,
	radius: number?,
}

export type CanvasCircleOp = {
	op: "circle",
	cx: number?,
	cy: number?,
	x: number?,
	y: number?,
	radius: number,
	fill: string?,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasArcOp = {
	op: "arc",
	cx: number?,
	cy: number?,
	x: number?,
	y: number?,
	radius: number,
	start_angle: number,
	end_angle: number,
	fill: string?,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasLineOp = {
	op: "line",
	x1: number,
	y1: number,
	x2: number,
	y2: number,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasPolylineOp = {
	op: "polyline",
	points: { CanvasPoint },
	stroke: string?,
	stroke_width: number?,
	closed: boolean?,
}

export type CanvasPolygonOp = {
	op: "polygon" | "poly",
	points: { CanvasPoint },
	fill: string?,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasTextOp = {
	op: "text",
	x: number?,
	y: number?,
	text: string,
	color: string?,
	font_size: number?,
	font_family: string?,
	align: TextAlign?,
}

export type CanvasPixelsOp = {
	op: "pixels",
	x: number?,
	y: number?,
	width: number,
	height: number,
	draw_width: number?,
	draw_height: number?,
	rgba: buffer | string | { number },
}

export type CanvasOp =
	CanvasRectOp
	| CanvasCircleOp
	| CanvasArcOp
	| CanvasLineOp
	| CanvasPolylineOp
	| CanvasPolygonOp
	| CanvasTextOp
	| CanvasPixelsOp

export type ChoiceOption = string | {
	value: string,
	label: string?,
	icon: string?,
	disabled: boolean?,
}

export type SliderTick = number | {
	value: number,
	label: string?,
}

export type ViewNode = {
	__node: string,
	[string]: any,
}

export type ContainerProps = NodeStyle & EventProps & {
	children: { ViewNode? }?,
	child: ViewNode?,
}

export type ScrollProps = ContainerProps & {
	axis: ScrollAxis?,
}

export type GridProps = ContainerProps & {
	columns: number?,
	row_gap: number?,
	col_gap: number?,
}

export type BarIconButtonProps = NodeStyle & EventProps & {
	glyph: string?,
	svg: string?,
	font_family: string?,
	slot: BarSlotKind?,
	active: boolean?,
	opacity: number?,
	color: string?,
	label: string?,
}

export type TextProps = NodeStyleBase & EventProps & {
	text: string?,
	align: TextAlign?,
}

export type IconProps = NodeStyle & EventProps & {
	glyph: string?,
	svg: string?,
	name: string?,
	size: number?,
	font_family: string?,
	color: string?,
}

export type MarqueeProps = NodeStyle & EventProps & {
	text: string,
	max_width: number?,
	speed_px_per_sec: number?,
	paused: boolean?,
	gap: number?,
}

export type ImageProps = NodeStyle & EventProps & {
	source: string,
	width: number?,
	height: number?,
	symbolic_tint: boolean?,
	fit: ImageFit?,
	decode_width: number?,
	decode_height: number?,
	placeholder_bg: string?,
	anchor: ImageAnchor?,
}

export type ImageOpts = ImageProps

export type DotProps = NodeStyle & EventProps & {
	diameter: number?,
	fill: string?,
	border_color: string?,
	border_width: number?,
}

export type ButtonProps = NodeStyle & EventProps & {
	label: string,
	icon: string?,
	variant: ButtonVariant?,
	disabled: boolean?,
	active: boolean?,
}

export type ToggleProps = NodeStyle & EventProps & {
	label: string,
	description: string?,
	checked: boolean?,
	disabled: boolean?,
	on_change: ActionRef?,
}

export type SliderProps = NodeStyle & EventProps & {
	label: string?,
	min: number?,
	max: number?,
	step: number?,
	value: number?,
	unit: string?,
	ticks: { SliderTick }?,
	disabled: boolean?,
	on_change: ActionRef?,
	on_commit: ActionRef?,
}

export type DropdownProps = NodeStyle & EventProps & {
	label: string?,
	selected: string?,
	options: { ChoiceOption },
	placeholder: string?,
	disabled: boolean?,
	on_change: ActionRef?,
}

export type SegmentedProps = NodeStyle & EventProps & {
	selected: string?,
	options: { ChoiceOption },
	disabled: boolean?,
	on_change: ActionRef?,
}

export type TextFieldProps = NodeStyle & EventProps & {
	value: string?,
	placeholder: string?,
	secret: boolean?,
	autofocus: boolean?,
	disabled: boolean?,
	on_change: ActionRef?,
	on_submit: ActionRef?,
}

export type NumberFieldProps = NodeStyle & EventProps & {
	label: string?,
	value: number?,
	min: number?,
	max: number?,
	step: number?,
	unit: string?,
	disabled: boolean?,
	on_change: ActionRef?,
	on_commit: ActionRef?,
}

export type ProgressProps = NodeStyle & EventProps & {
	fraction: number,
	tick: number?,
	pulsing: boolean?,
	height: number?,
	color: string?,
	track_color: string?,
}

export type PanelHeroProps = NodeStyle & EventProps & {
	icon: string?,
	icon_font_family: string?,
	icon_size: number?,
	title: string,
	subtitle: string?,
	trailing: ViewNode?,
}

export type SectionHeaderProps = NodeStyle & EventProps & {
	title: string,
	trailing: ViewNode?,
}

export type SeparatorProps = NodeStyle & EventProps & {
	vertical: boolean?,
}

export type MenuRowProps = NodeStyle & EventProps & {
	label: string,
	subtitle: string?,
	icon: string?,
	trailing_text: string?,
	checked: boolean?,
	has_submenu: boolean?,
	disabled: boolean?,
	danger: boolean?,
}

export type CanvasProps = NodeStyle & EventProps & {
	width: number,
	height: number,
	ops: { CanvasOp }?,
	draw: { CanvasOp }?,
}

export type UiDrawModule = {
	rect: (props: {
		x: number?,
		y: number?,
		width: number,
		height: number,
		fill: string?,
		stroke: string?,
		stroke_width: number?,
		radius: number?,
	}) -> CanvasRectOp,
	circle: (props: {
		cx: number?,
		cy: number?,
		x: number?,
		y: number?,
		radius: number,
		fill: string?,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasCircleOp,
	arc: (props: {
		cx: number?,
		cy: number?,
		x: number?,
		y: number?,
		radius: number,
		start_angle: number,
		end_angle: number,
		fill: string?,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasArcOp,
	line: (props: {
		x1: number,
		y1: number,
		x2: number,
		y2: number,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasLineOp,
	polyline: (props: {
		points: { CanvasPoint },
		stroke: string?,
		stroke_width: number?,
		closed: boolean?,
	}) -> CanvasPolylineOp,
	polygon: (props: {
		points: { CanvasPoint },
		fill: string?,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasPolygonOp,
	text: (props: {
		x: number?,
		y: number?,
		text: string,
		color: string?,
		font_size: number?,
		font_family: string?,
		align: TextAlign?,
	}) -> CanvasTextOp,
	pixels: (props: {
		x: number?,
		y: number?,
		width: number,
		height: number,
		draw_width: number?,
		draw_height: number?,
		rgba: buffer | string | { number },
	}) -> CanvasPixelsOp,
}

export type UiModule = {
	row: (props: ContainerProps?, children: { ViewNode? }?) -> ViewNode,
	col: (props: ContainerProps?, children: { ViewNode? }?) -> ViewNode,
	stack: (props: ContainerProps?, children: { ViewNode? }?) -> ViewNode,
	box: (props: ContainerProps?, children: { ViewNode? }?) -> ViewNode,
	scroll: (props: ScrollProps?, children: { ViewNode? }?) -> ViewNode,
	grid: (props: GridProps?, children: { ViewNode? }?) -> ViewNode,
	spacer: (flexOrProps: (number | (NodeStyle & EventProps))?) -> ViewNode,
	bar_icon_button: (props: BarIconButtonProps) -> ViewNode,
	text: (textOrProps: string | TextProps, props: TextProps?) -> ViewNode,
	icon: (props: IconProps) -> ViewNode,
	marquee: (props: MarqueeProps) -> ViewNode,
	image: (props: ImageProps) -> ViewNode,
	dot: (props: DotProps) -> ViewNode,
	button: (props: ButtonProps) -> ViewNode,
	toggle: (props: ToggleProps) -> ViewNode,
	slider: (props: SliderProps) -> ViewNode,
	dropdown: (props: DropdownProps) -> ViewNode,
	segmented: (props: SegmentedProps) -> ViewNode,
	text_field: (props: TextFieldProps) -> ViewNode,
	number_field: (props: NumberFieldProps) -> ViewNode,
	progress: (props: ProgressProps) -> ViewNode,
	panel_hero: (props: PanelHeroProps) -> ViewNode,
	section_header: (props: SectionHeaderProps) -> ViewNode,
	separator: (props: SeparatorProps?) -> ViewNode,
	menu_row: (props: MenuRowProps) -> ViewNode,
	canvas: (props: CanvasProps) -> ViewNode,
	action: (handler: string, payload: JsonValue?) -> { handler: string, payload: JsonValue? },
	draw: UiDrawModule,
}

--------------------------------------------------------------------------------
-- Extension Lifecycle Contexts & Module Interface
--------------------------------------------------------------------------------

export type InitCtx = {
	id: string,
	name: string,
	version: string,
	dir: string,
	config: JsonObject,
}

export type MonitorCtx = {
	monitor_name: string,
	width: number,
	height: number,
	scale: number,
	bar_position: "top" | "bottom" | "left" | "right",
	bar_thickness: number,
	font_scale: number,
	vertical: boolean,
	panel_open: boolean,
	fullscreen: boolean,
	reduce_motion: boolean,
}

export type PanelCtx = {
	monitor_name: string,
	panel_id: string?,
	width: number,
	max_height: number,
	font_scale: number,
	reduce_motion: boolean,
}

export type OverlayCtx = {
	monitor_name: string,
	width: number,
	height: number,
	scale: number,
	font_scale: number,
	reduce_motion: boolean,
}

export type ModalCloseReason = "escape" | "outside-click" | "apply" | "replaced" | "ipc" | string

export type ModalCtx = {
	monitor_name: string,
	monitor_width: number,
	monitor_height: number,
	scale: number,
	font_scale: number,
	corner_radius: number,
	reduce_motion: boolean,
	is_light: boolean,
	open_generation: number,
	args: JsonValue,
}

export type ModalOpenOutcome = {
	cancel: boolean?,
	notify: string?,
}

export type ModalKeyEvent = {
	key: string,
	text: string?,
	shift: boolean,
	ctrl: boolean,
	alt: boolean,
	super: boolean,
	["repeat"]: boolean,
}

export type ExtensionModule<State = any> = {
	init: ((ctx: InitCtx) -> State)?,
	render_bar: ((state: State, monitor_ctx: MonitorCtx) -> ViewNode?)?,
	render_panel: ((state: State, panel_ctx: PanelCtx) -> ViewNode?)?,
	render_overlay: ((state: State, overlay_ctx: OverlayCtx) -> ViewNode?)?,
	on_open: ((state: State, args: JsonValue, modal_ctx: ModalCtx) -> (ModalOpenOutcome | boolean)?)?,
	on_close: ((state: State, reason: ModalCloseReason) -> ())?,
	render_modal: ((state: State, modal_ctx: ModalCtx) -> ViewNode?)?,
	on_key: ((state: State, key_event: ModalKeyEvent) -> boolean?)?,
	on_action: ((state: State, action_id: string, payload: JsonValue) -> ())?,
	on_event: ((state: State, topic: string, payload: JsonValue) -> ())?,
	on_ipc: ((state: State, action: string, args: { JsonValue }) -> JsonValue)?,
	on_config_changed: ((state: State, new_config: JsonObject) -> ())?,
	destroy: ((state: State) -> ())?,
}

--------------------------------------------------------------------------------
-- Host Capability Modules (`shell.*`)
--------------------------------------------------------------------------------

export type TopicCallback = (payload: JsonValue, topic: string, state: any) -> ()
export type IpcCallback = (action: string, args: { JsonValue }, state: any) -> JsonValue

export type XdgPaths = {
	home: string,
	config_home: string,
	state_home: string,
	cache_home: string,
	data_home: string,
	runtime_dir: string?,
}

export type ProcessRunOpts = {
	stdin: string?,
	timeout_ms: number?,
	cwd: string?,
	env: { [string]: string }?,
}

export type ProcessRunOutput = {
	exit_code: number,
	stdout: string,
	stderr: string,
	timed_out: boolean,
}

export type ProcessSpawnOpts = {
	detached: boolean?,
	cwd: string?,
	env: { [string]: string }?,
	topic: string?,
}

export type HttpGetOpts = {
	headers: { [string]: string }?,
	timeout_ms: number?,
}

export type HttpResponse = {
	status: number,
	body: string,
	headers: { [string]: string },
}

export type TcpConnectOpts = {
	nodelay: boolean?,
}

export type ShellLogModule = {
	debug: (msg: string) -> (),
	info: (msg: string) -> (),
	warn: (msg: string) -> (),
	error: (msg: string) -> (),
}

export type ShellConfigModule = {
	get: () -> JsonObject,
	update_self: (patch: JsonObject) -> JsonObject,
}

export type ThemePalette = {
	background: string?,
	foreground: string?,
	accent: string?,
	cursor: string?,
	selection_background: string?,
	selection_foreground: string?,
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
	thumbnail_path: string?,
	background_count: number,
	palette: ThemePalette,
}

export type ThemeCurrent = {
	slug: string,
	name: string,
	is_light: boolean,
	background: string?,
}

export type BackgroundsOpts = {
	theme: string?,
	all_themes: boolean?,
}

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

export type ShellThemeModule = {
	tokens: () -> JsonObject,
	on_change: (cb: TopicCallback?) -> (),
	call: (method: string, params: JsonValue?) -> JsonValue,
	list: () -> { ThemeEntry },
	current: () -> ThemeCurrent,
	backgrounds: (opts: BackgroundsOpts?) -> { BackgroundEntry },
	current_background: () -> string?,
	apply: (slug: string) -> JsonValue,
	preview_colors: (slug: string?) -> JsonValue,
	set_background: (path: string) -> JsonValue,
	next_background: () -> JsonValue,
	remove: (slug: string) -> JsonValue,
	install_prompt: () -> JsonValue,
	prefetch_thumbnails: (paths: { string }, max_px: number?) -> JsonValue,
}

export type ShellUiModule = {
	toggle_panel: (panel_id: string?, monitor: string?) -> JsonValue,
	open_panel: (panel_id: string?, monitor: string?) -> JsonValue,
	close_panel: (panel_id: string?) -> JsonValue,
	toggle_popup: (popup_id: string?, monitor: string?) -> JsonValue,
	open_popup: (popup_id: string?, monitor: string?) -> JsonValue,
	close_popup: (popup_id: string?) -> JsonValue,
	open_modal: (modal_id: string, args: JsonValue?, monitor: string?) -> JsonValue,
	toggle_modal: (modal_id: string, args: JsonValue?, monitor: string?) -> JsonValue,
	close_modal: (modal_id: string?, reason: string?) -> JsonValue,
	set_overlay: (visible: boolean, monitor: string?) -> JsonValue,
	set_input_mode: (mode: OverlayInputMode) -> JsonValue,
	show_tooltip: (text: string) -> JsonValue,
	hide_tooltip: () -> JsonValue,
	open_settings: (page: string?) -> JsonValue,
	command: (name: string, payload: JsonValue?) -> JsonValue,
}

export type ClipboardEntry = {
	id: string,
	type: "text" | "image",
	text: string?,
	path: string?,
	mime: string?,
	capturedAt: string?,
	inode: string?,
	gen: number?,
}

export type ShellClipboardModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	list: () -> { ClipboardEntry },
	copy: (textOrSpec: string | { id: string }) -> JsonValue,
	copy_entry: (id: string) -> JsonValue,
	read: () -> JsonValue,
	delete: (id: string) -> boolean,
	clear: () -> boolean,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellIpcModule = {
	register: (target: string, handler: IpcCallback?) -> (),
	call: (target: string, action: string, args: { JsonValue }?) -> JsonValue,
}

-- Policy bounds: after_ms >= 50 ms, every_ms >= 1000 ms, wall_clock >= 1000 ms,
-- and all durations <= 7 days (604,800,000 ms); out-of-range values are clamped with
-- a host warning. Up to 8 simultaneous active timers per extension; all timers owned
-- by an extension are automatically cancelled on disable, reload, or destroy.
export type ShellTimerModule = {
	after_ms: (delay_ms: number, topic: string, cb: TopicCallback?) -> string,
	every_ms: (interval_ms: number, topic: string, cb: TopicCallback?) -> string,
	wall_clock: (step_ms: number, topic: string?, cb: TopicCallback?) -> string,
	cancel: (timer_id: string) -> boolean,
}

export type ShellFsModule = {
	read: (path: string) -> string,
	read_bytes: (path: string) -> buffer,
	write_atomic: (path: string, data: buffer | string) -> (),
	exists: (path: string) -> boolean,
	watch: (path: string, topic: string?, cb: TopicCallback?) -> string,
	xdg_paths: () -> XdgPaths,
}

export type ShellProcessModule = {
	run: (
		cmdOrTable: string | { string } | ({ program: string, args: { string }? } & ProcessRunOpts),
		args: { string }?,
		opts: ProcessRunOpts?
	) -> ProcessRunOutput,
	spawn: (
		cmdOrTable: string | { string } | ({ program: string, args: { string }? } & ProcessSpawnOpts),
		args: { string }?,
		opts: ProcessSpawnOpts?
	) -> number,
	spawn_detached: (
		cmdOrTable: string | { string } | ({ program: string, args: { string }? } & ProcessSpawnOpts),
		args: { string }?,
		opts: ProcessSpawnOpts?
	) -> number,
	watch_lines: (program: string, args: { string }?, topic: string, cb: TopicCallback?) -> number,
}

export type ShellHttpModule = {
	get: (url: string, opts: HttpGetOpts?) -> HttpResponse,
	download_cached: (url: string, ttl_secs: number?) -> string,
}

export type ShellTcpSocketModule = {
	connect: (host: string, port: number, opts: TcpConnectOpts?) -> string,
	send: (handle: string, data: buffer | string) -> number,
	send_bytes: (handle: string, data: buffer | string) -> number,
	recv: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	recv_bytes: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	close: (handle: string) -> (),
}

export type ShellUnixSocketModule = {
	connect: (path: string) -> string,
	send: (handle: string, data: buffer | string) -> number,
	send_bytes: (handle: string, data: buffer | string) -> number,
	recv: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	recv_bytes: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	close: (handle: string) -> (),
}

export type ShellSocketModule = {
	tcp: ShellTcpSocketModule,
	unix: ShellUnixSocketModule,
	tcp_connect: (host: string, port: number, opts: TcpConnectOpts?) -> string,
	unix_connect: (path: string) -> string,
}

export type ShellTzModule = {
	query: (action: string, params: JsonValue?) -> JsonValue,
	offset: (params: JsonValue?) -> JsonValue,
	list_zones: () -> { string },
	coordinates: (zone: string) -> JsonValue,
	transitions: (params: JsonValue?) -> JsonValue,
	local_zone: () -> string,
}

export type ShellHyprlandModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	workspaces: () -> JsonValue,
	monitors: () -> JsonValue,
	clients: () -> JsonValue,
	devices: () -> JsonValue,
	active_window: () -> JsonValue,
	dispatch: (dispatcher: string, arg: string?) -> JsonValue,
	focus_window: (address: string) -> JsonValue,
	get_option: (key: string) -> JsonValue,
	switch_xkb_layout: (device: string, cmd: string) -> JsonValue,
	eval: (cmd: string) -> JsonValue,
	on_event: (eventOrCb: string | TopicCallback?, cb: TopicCallback?) -> (),
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellLauncherModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	toggle: (route: string?) -> JsonValue,
	summon: (route: string?) -> JsonValue,
	close: () -> JsonValue,
	settings: (page: string?) -> JsonValue,
	is_visible: () -> boolean,
	on_visibility_change: (cb: TopicCallback?) -> (),
	on_change: (cb: TopicCallback?) -> (),
}

export type NotificationStatus = {
	owned_dbus: boolean,
	dbus_owned: boolean?,
	owner_name: string?,
	dnd: boolean,
	fullscreen_quiet_active: boolean?,
	active_count: number,
	history_count: number,
	unread_count: number,
	muted_apps: { string }?,
}

export type NotificationActionItem = {
	key: string,
	label: string,
	icon_name: string?,
}

export type NotificationOverlayHint = {
	value: number?,
	omarchy_glyph: string?,
	omarchy_sticky: boolean?,
	action_icons: boolean?,
	transient: boolean?,
	resident: boolean?,
	sync_tag: string?,
}

export type NotificationItem = {
	id: number,
	app_name: string,
	desktop_entry: string?,
	source_origin: string?,
	category: string?,
	app_icon: string?,
	app_icon_path: string?,
	app_icon_symbolic: boolean?,
	image_path: string?,
	summary: string,
	body_plain: string,
	body: string?,
	urgency: "low" | "normal" | "critical" | string,
	actions: { NotificationActionItem },
	overlay: NotificationOverlayHint?,
	sender_pid: number?,
	created_at_ms: number,
	silenced: boolean,
	read: boolean,
	is_active: boolean?,
}

export type NotificationsApi = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
	status: () -> NotificationStatus,
	list_active: () -> { NotificationItem },
	list_history: (limit: number?) -> { NotificationItem },
	is_dnd: () -> boolean,
	set_dnd: (enabled: boolean) -> boolean,
	toggle_dnd: () -> boolean,
	dismiss: (id: number?) -> boolean,
	dismiss_all: () -> number,
	invoke: (id: number?) -> boolean,
	invoke_action: (id: number, key: string) -> boolean,
	mark_all_read: () -> (),
	remove_history: (id: number) -> boolean,
	clear_history: () -> (),
	set_app_muted: (app_name: string, muted: boolean) -> (),
	send_test: () -> number,
}

export type ShellTrayModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	items: () -> JsonValue,
	activate: (id: string, x: number?, y: number?) -> JsonValue,
	secondary_activate: (id: string, x: number?, y: number?) -> JsonValue,
	scroll: (id: string, delta: number, orientation: string?) -> JsonValue,
	open_dbusmenu: (id: string) -> JsonValue,
	click_menu_item: (id: string, menu_id: number) -> JsonValue,
	context_menu_fallback: (id: string, x: number?, y: number?) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellMprisModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	players: () -> JsonValue,
	active: () -> JsonValue,
	select: (key: string) -> JsonValue,
	play_pause: () -> JsonValue,
	play: () -> JsonValue,
	pause: () -> JsonValue,
	next: () -> JsonValue,
	previous: () -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellNetworkModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> JsonValue,
	wifi_list: () -> JsonValue,
	scan: () -> JsonValue,
	connect: (params: JsonValue) -> JsonValue,
	disconnect: (iface: string?) -> JsonValue,
	forget: (ssid: string) -> JsonValue,
	set_radio: (enabled: boolean) -> JsonValue,
	stats: () -> JsonValue,
	on_connectivity: (cb: TopicCallback?) -> (),
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellUPowerModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	state: () -> JsonValue,
	set_charge_limit: (enabled: boolean, percent: number?) -> JsonValue,
	top_up_once: () -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellPowerProfilesModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	active: () -> string,
	list: () -> { string },
	set: (profile: string) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type AudioDevice = {
	id: number,
	name: string,
	description: string,
	volume: number,
	volume_pct: number,
	muted: boolean,
	is_default: boolean,
	active_port: string?,
	profile: string?,
	state: string,
}

export type AudioStream = {
	id: number,
	name: string,
	description: string,
	app_name: string?,
	direction: "playback" | "record",
	volume: number,
	volume_pct: number,
	muted: boolean,
	state: string,
}

export type ShellPipeWireModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	state: () -> JsonValue,
	snapshot: () -> JsonValue,
	audio_status: () -> JsonValue,
	nodes: () -> JsonValue,
	sinks: () -> { AudioDevice },
	sources: () -> { AudioDevice },
	streams: () -> { AudioStream },
	peak_level: (node_id: number?) -> JsonValue,
	set_default_sink: (id: number) -> JsonValue,
	set_default_source: (id: number) -> JsonValue,
	set_volume: (node_id: number, volume: number) -> JsonValue,
	set_muted: (node_id: number, muted: boolean) -> JsonValue,
	toggle_mute: (node_id: number) -> JsonValue,
	set_stream_volume: (id: number, volume: number) -> JsonValue,
	set_stream_muted: (id: number, muted: boolean) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellIdleModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> JsonValue,
	is_inhibited: () -> boolean,
	set_inhibited: (inhibited: boolean) -> JsonValue,
	set_stay_awake: (inhibited: boolean) -> JsonValue,
	toggle: () -> JsonValue,
	toggle_stay_awake: () -> JsonValue,
	monitor_status: () -> JsonValue,
	set_enabled: (enabled: boolean) -> JsonValue,
	toggle_enabled: () -> JsonValue,
	set_config: (config: JsonObject) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellFcitx5Module = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	state: () -> JsonValue,
	cycle: () -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type BluetoothAdapter = {
	path: string,
	alias: string,
	powered: boolean,
	discovering: boolean,
	discoverable: boolean,
}

export type BluetoothDevice = {
	path: string,
	address: string,
	name: string,
	alias: string,
	icon: string?,
	paired: boolean,
	trusted: boolean,
	connected: boolean,
	blocked: boolean,
	rssi: number?,
	battery_pct: number?,
}

export type BluetoothStatus = {
	available: boolean,
	adapters: { BluetoothAdapter },
	devices: { BluetoothDevice },
}

export type ShellBluetoothModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> BluetoothStatus,
	set_powered: (powered: boolean) -> boolean,
	set_discovery: (discovering: boolean) -> boolean,
	connect: (address: string) -> boolean,
	disconnect: (address: string) -> boolean,
	pair: (address: string) -> boolean,
	remove: (address: string) -> boolean,
	set_trusted: (address: string, trusted: boolean) -> boolean,
	on_change: (cb: TopicCallback?) -> (),
}

export type PolkitIdentity = {
	kind: string,
	uid: number?,
	username: string,
}

export type PolkitPrompt = {
	cookie: string,
	kind: JsonValue,
	action_id: string,
	message: string,
	icon_name: string,
	identities: { PolkitIdentity },
	selected_identity: string,
	status: JsonValue,
	prompt_text: string?,
	echo_on: boolean,
}

export type ShellPolkitModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	active: () -> PolkitPrompt?,
	state: () -> JsonValue,
	status: () -> JsonValue,
	queue: () -> { PolkitPrompt },
	select_identity: (cookie: string, username: string) -> boolean,
	submit: (cookieOrPayload: string | JsonObject, usernameOrPassword: string?, password: string?) -> JsonValue,
	cancel: (cookie: string?) -> boolean,
	unlock_drive: (device: string, label: string?) -> string,
	on_change: (cb: TopicCallback?) -> (),
}

export type BackgroundStatus = {
	current_path: string?,
	suspended: boolean,
	transition_active: boolean,
	generation: number,
}

export type ShellBackgroundModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> BackgroundStatus,
	set: (path: string) -> BackgroundStatus,
	set_instant: (path: string) -> BackgroundStatus,
	refresh: () -> BackgroundStatus,
	set_suspended: (suspended: boolean) -> BackgroundStatus,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellLockModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	lock: () -> string,
	status: () -> JsonValue,
	is_locked: () -> boolean,
	wake: () -> string,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellModule = {
	on: (topic: string, cb: TopicCallback?) -> (),
	log: ShellLogModule,
	config: ShellConfigModule,
	theme: ShellThemeModule,
	ui: ShellUiModule,
	clipboard: ShellClipboardModule,
	ipc: ShellIpcModule,
	timer: ShellTimerModule,
	fs: ShellFsModule,
	process: ShellProcessModule,
	http: ShellHttpModule,
	socket: ShellSocketModule,
	tz: ShellTzModule,
	hyprland: ShellHyprlandModule,
	launcher: ShellLauncherModule,
	notifications: NotificationsApi,
	tray: ShellTrayModule,
	mpris: ShellMprisModule,
	network: ShellNetworkModule,
	upower: ShellUPowerModule,
	power_profiles: ShellPowerProfilesModule,
	pipewire: ShellPipeWireModule,
	idle: ShellIdleModule,
	fcitx5: ShellFcitx5Module,
	bluetooth: ShellBluetoothModule,
	polkit: ShellPolkitModule,
	background: ShellBackgroundModule,
	lock: ShellLockModule,
}

declare ui: UiModule
declare shell: ShellModule
