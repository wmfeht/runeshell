use rune::{
    Color, Cursor, Cx, El, KeyEvent, LineCap, PhysicalInput, PointerEvent, PointerPress,
    ScrollSpec, Shape, TextStyle, Tx, col, el, row, spacer, text, text_input,
};
use rune_kit::{MenuItem as KitMenuItem, TableStyle, context_menu, root};
use startmenu_omarchy::{AppBadge, DisplayRow, MenuKind, OpenWindow, PowerActionKind, RecentFile};
use startmenu_style::{
    HyprlandBorder, IconName, LauncherLayout, Look, PinnedLayout, ScrollBarLook,
    bounded_scroll_with_bar, icons,
};

use crate::state::{
    ContextMenuOrigin, HomeFocus, HostKind, LIST_VIEWPORT_KEY, MENU_VIEWPORT_KEY, MenuState,
    PINNED_VIEWPORT_KEY, PinnedTile, QUERY_FIELD_KEY, RECENT_FOLDER_ID, SearchEntry, TreeRow,
    TreeRowKind, ViewMode, pinned_tile_key, recent_file_launch_key, row_element_key, tree_row_key,
    window_launch_key,
};

pub const PANEL_WIDTH: f32 = 780.0;
pub const PANEL_HEIGHT: f32 = 760.0;
pub const OMACAST_PANEL_WIDTH: f32 = 960.0;
pub const OMACAST_PANEL_HEIGHT: f32 = 600.0;
const MENU_COL_WIDTH: f32 = 347.0;
const OMACAST_MENU_COL_WIDTH: f32 = 391.0;
const FOOTER_HEIGHT: f32 = 58.0;
const OMACAST_FOOTER_HEIGHT: f32 = 48.0;
const PANEL_RADIUS_BASE: f32 = 12.0;
const PIN_TILE_WIDTH: f32 = 126.0;
const PIN_TILE_HEIGHT: f32 = 124.0;
const PIN_TILE_GAP: f32 = 10.0;

/// Logical `(width, height)` of the launcher panel for `layout`.
#[must_use]
pub const fn panel_size(layout: LauncherLayout) -> (f32, f32) {
    match layout {
        LauncherLayout::StartMenu => (PANEL_WIDTH, PANEL_HEIGHT),
        LauncherLayout::Omacast => (OMACAST_PANEL_WIDTH, OMACAST_PANEL_HEIGHT),
    }
}

/// Renders the full Strata-styled Omarchy start menu view.
pub fn view(state: &MenuState, _cx: &mut Cx<MenuState>) -> El {
    let look = &state.look;
    let kit = &look.kit;

    let body = if state.is_searching() {
        search_body(state, look)
    } else {
        match &state.mode {
            ViewMode::Home => home_body(state, look),
            ViewMode::Browse { .. } => browse_body(state, look),
        }
    };

    let (panel_w, panel_h) = panel_size(look.launcher_layout);
    let panel_radius = look.round(PANEL_RADIUS_BASE);
    let mut panel = col()
        .key("startmenu-panel")
        .role("dialog")
        .label("Omarchy Start Menu")
        .w(panel_w)
        .h(panel_h)
        .radius(panel_radius)
        .fill(kit.c.bg_base)
        .child(header_bar(state, look))
        .child(hairline(kit.c.border_muted))
        .child(body)
        .child(hairline(kit.c.border_muted))
        .child(footer_bar(state, look));

    if look.panel_border {
        let border_overlay = match &look.hyprland_border {
            Some(border) if border.is_gradient() => {
                hyprland_gradient_border(border, panel_w, panel_h, panel_radius)
            }
            Some(border) => solid_panel_border(panel_radius, border.width, border.solid_color()),
            None => solid_panel_border(
                panel_radius,
                1.0,
                look.transparency.frosted_border(kit.c.border_base),
            ),
        };
        panel = panel.child(border_overlay);
    }

    if look.transparency.frosted_glass {
        panel = panel.backdrop_blur(look.transparency.backdrop_blur);
    }

    panel = look.effects.apply_to(panel);

    let mut scrim = col()
        .key("startmenu-scrim")
        .w_full()
        .h_full()
        .fill(look.fill.panel_scrim)
        .on_background_press_tx(|s: &mut MenuState, tx: &mut Tx| s.dismiss(tx));

    scrim = match (state.host.as_ref(), look.launcher_layout) {
        (Some(HostKind::Daemon { .. } | HostKind::Embedded { .. }), LauncherLayout::StartMenu) => {
            scrim.pl(14.0).pt(state.top_inset)
        }
        (Some(HostKind::Daemon { .. } | HostKind::Embedded { .. }), LauncherLayout::Omacast)
        | (Some(HostKind::Preview { .. }) | None, _) => scrim.center(),
    };

    let mut layer = Vec::new();
    let wrapped = attach_context_menu(state, look, scrim.child(panel), &mut layer);
    root(wrapped, layer)
}

fn solid_panel_border(radius: f32, width: f32, color: Color) -> El {
    el().key("startmenu-panel-border")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(radius)
        .border(width, color)
        .inert()
        .a11y_hidden()
}

fn hyprland_gradient_border(border: &HyprlandBorder, w: f32, h: f32, radius: f32) -> El {
    let bw = border.width;

    if radius <= 0.01 {
        let angle = border.css_angle_radians();
        let stops = border.rune_stops();
        let strip = |key: &'static str, x: f32, y: f32, sw: f32, sh: f32| {
            el().key(key)
                .absolute(x, y)
                .size(sw, sh)
                .clip_rounded(0.0)
                .child(
                    el().absolute(-x, -y)
                        .size(w, h)
                        .linear_gradient(angle, &stops),
                )
        };
        let side_h = (h - 2.0 * bw).max(0.0);
        return el()
            .key("startmenu-hyprland-border")
            .absolute(0.0, 0.0)
            .size(w, h)
            .inert()
            .a11y_hidden()
            .child(strip("startmenu-hyprland-border-top", 0.0, 0.0, w, bw))
            .child(strip(
                "startmenu-hyprland-border-bottom",
                0.0,
                h - bw,
                w,
                bw,
            ))
            .child(strip("startmenu-hyprland-border-left", 0.0, bw, bw, side_h))
            .child(strip(
                "startmenu-hyprland-border-right",
                w - bw,
                bw,
                bw,
                side_h,
            ));
    }

    let shape = rounded_gradient_border_shape(border, w, h, radius);
    el().key("startmenu-hyprland-border")
        .absolute(0.0, 0.0)
        .size(w, h)
        .inert()
        .a11y_hidden()
        .shape(shape)
}

fn rounded_gradient_border_shape(border: &HyprlandBorder, w: f32, h: f32, radius: f32) -> Shape {
    const EDGE_STEPS: usize = 32;
    const ARC_STEPS: usize = 14;

    let bw = border.width;
    let half = bw * 0.5;
    let x0 = half;
    let y0 = half;
    let x1 = (w - half).max(x0);
    let y1 = (h - half).max(y0);
    let max_r = ((x1 - x0).min(y1 - y0)) * 0.5;
    let cr = (radius - half).clamp(0.0, max_r);

    let mut pts = Vec::with_capacity((EDGE_STEPS + ARC_STEPS) * 4);
    let push_line = |out: &mut Vec<[f32; 2]>, a: [f32; 2], b: [f32; 2], steps: usize| {
        for i in 0..steps {
            let t = i as f32 / steps as f32;
            out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
        }
    };
    let push_arc = |out: &mut Vec<[f32; 2]>, cx: f32, cy: f32, start: f32, end: f32| {
        if cr <= 0.01 {
            return;
        }
        for i in 0..ARC_STEPS {
            let t = i as f32 / ARC_STEPS as f32;
            let theta = start + (end - start) * t;
            let (sin, cos) = theta.sin_cos();
            out.push([cx + cr * cos, cy + cr * sin]);
        }
    };

    let pi = std::f32::consts::PI;
    let frac_pi_2 = std::f32::consts::FRAC_PI_2;
    push_line(&mut pts, [x0 + cr, y0], [x1 - cr, y0], EDGE_STEPS);
    push_arc(&mut pts, x1 - cr, y0 + cr, -frac_pi_2, 0.0);
    push_line(&mut pts, [x1, y0 + cr], [x1, y1 - cr], EDGE_STEPS);
    push_arc(&mut pts, x1 - cr, y1 - cr, 0.0, frac_pi_2);
    push_line(&mut pts, [x1 - cr, y1], [x0 + cr, y1], EDGE_STEPS);
    push_arc(&mut pts, x0 + cr, y1 - cr, frac_pi_2, pi);
    push_line(&mut pts, [x0, y1 - cr], [x0, y0 + cr], EDGE_STEPS);
    push_arc(&mut pts, x0 + cr, y0 + cr, pi, pi + frac_pi_2);

    let mut shape = Shape::new();
    let count = pts.len();
    for i in 0..count {
        let a = pts[i];
        let b = pts[(i + 1) % count];
        let mid_x = (a[0] + b[0]) * 0.5;
        let mid_y = (a[1] + b[1]) * 0.5;
        let color = border.sample_color(mid_x, mid_y, w, h);
        shape = shape.line(a, b, bw, LineCap::Butt, color);
    }
    shape
}

fn attach_context_menu(state: &MenuState, look: &Look, trigger: El, layer: &mut Vec<El>) -> El {
    let kit = &look.kit;
    let point = state.context_menu.as_ref().map(|m| m.point);
    let mut menu = context_menu("startmenu-ctx", trigger, point)
        .label("Item actions")
        .standard()
        .min_width(184.0)
        .modal_secondary_repost(true)
        .on_close_tx(|s: &mut MenuState, tx: &mut Tx| {
            s.close_context_menu();
            tx.focus(QUERY_FIELD_KEY, true);
        });

    if let Some(ctx) = &state.context_menu {
        let item_id = ctx.item_id.clone();
        let label = ctx.label.clone();
        let is_pinned = state.pins.is_pinned(&item_id);
        let open_label = if ctx.is_container { "Open" } else { "Launch" };

        match ctx.origin {
            ContextMenuOrigin::MenuItem => {
                if is_pinned {
                    let unpin_id = item_id.clone();
                    let unpin_label = label.clone();
                    menu = menu.item(
                        KitMenuItem::new("Unpin from Start Menu")
                            .key("ctx-unpin")
                            .icon(&icons::PIN_OFF)
                            .danger(true)
                            .on_select_tx(move |s: &mut MenuState, tx: &mut Tx| {
                                s.close_context_menu();
                                if s.unpin_item(&unpin_id) {
                                    s.status_hint = Some(format!("Unpinned {unpin_label}"));
                                }
                                tx.focus(QUERY_FIELD_KEY, true);
                            }),
                    );
                } else {
                    let pin_id = item_id.clone();
                    let pin_label = label.clone();
                    menu = menu.item(
                        KitMenuItem::new("Pin to Start Menu")
                            .key("ctx-pin")
                            .icon(look.icon(IconName::Pin))
                            .on_select_tx(move |s: &mut MenuState, tx: &mut Tx| {
                                s.close_context_menu();
                                if s.pin_item(&pin_id) {
                                    s.status_hint = Some(format!("Pinned {pin_label}"));
                                }
                                tx.focus(QUERY_FIELD_KEY, true);
                            }),
                    );
                }

                if !ctx.disabled {
                    let launch_id = item_id;
                    menu = menu.separator().item(
                        KitMenuItem::new(open_label)
                            .key("ctx-launch")
                            .icon(look.icon(IconName::ChevronRight))
                            .on_select_tx(move |s: &mut MenuState, tx: &mut Tx| {
                                s.close_context_menu();
                                s.activate_item_by_id(&launch_id, tx);
                            }),
                    );
                }
            }
            ContextMenuOrigin::PinnedTile { index } => {
                let total = state.pinned_tiles.len();

                if !ctx.disabled {
                    let launch_id = item_id.clone();
                    menu = menu
                        .item(
                            KitMenuItem::new(open_label)
                                .key("ctx-launch")
                                .icon(look.icon(IconName::ChevronRight))
                                .on_select_tx(move |s: &mut MenuState, tx: &mut Tx| {
                                    s.close_context_menu();
                                    s.activate_item_by_id(&launch_id, tx);
                                }),
                        )
                        .separator();
                }

                let (earlier_label, later_label, earlier_icon, later_icon) =
                    match look.pinned_layout {
                        PinnedLayout::Tiles => (
                            "Move earlier",
                            "Move later",
                            IconName::ChevronLeft,
                            IconName::ChevronRight,
                        ),
                        PinnedLayout::List => (
                            "Move up",
                            "Move down",
                            IconName::ChevronUp,
                            IconName::ChevronDown,
                        ),
                    };

                let earlier_id = item_id.clone();
                menu = menu.item(
                    KitMenuItem::new(earlier_label)
                        .key("ctx-move-earlier")
                        .icon(look.icon(earlier_icon))
                        .disabled(index == 0)
                        .on_select_tx(move |s: &mut MenuState, tx: &mut Tx| {
                            s.close_context_menu();
                            s.move_pin_earlier(&earlier_id);
                            tx.focus(QUERY_FIELD_KEY, true);
                        }),
                );

                let later_id = item_id.clone();
                menu = menu.item(
                    KitMenuItem::new(later_label)
                        .key("ctx-move-later")
                        .icon(look.icon(later_icon))
                        .disabled(index + 1 >= total)
                        .on_select_tx(move |s: &mut MenuState, tx: &mut Tx| {
                            s.close_context_menu();
                            s.move_pin_later(&later_id);
                            tx.focus(QUERY_FIELD_KEY, true);
                        }),
                );

                let unpin_id = item_id;
                let unpin_label = label;
                menu = menu.separator().item(
                    KitMenuItem::new("Unpin")
                        .key("ctx-unpin")
                        .icon(&icons::PIN_OFF)
                        .danger(true)
                        .on_select_tx(move |s: &mut MenuState, tx: &mut Tx| {
                            s.close_context_menu();
                            if s.unpin_item(&unpin_id) {
                                s.status_hint = Some(format!("Unpinned {unpin_label}"));
                            }
                            tx.focus(QUERY_FIELD_KEY, true);
                        }),
                );
            }
        }
    }

    menu.build(kit, layer)
}

fn hairline(color: Color) -> El {
    el().w_full().h(1.0).fill(color)
}

fn v_hairline(color: Color) -> El {
    el().w(1.0).h_full().fill(color)
}

fn header_bar(state: &MenuState, look: &Look) -> El {
    let kit = &look.kit;
    let is_omacast = look.launcher_layout == LauncherLayout::Omacast;
    let placeholder = match &state.mode {
        ViewMode::Home => "Type to search apps, files, windows".to_owned(),
        ViewMode::Browse { .. } => format!("Search {}...", state.header_title()),
    };

    let search_icon = look.icon_el(
        IconName::Search,
        if is_omacast { 17.0 } else { 15.0 },
        kit.c.icon_accent,
    );

    let input_font = if is_omacast {
        TextStyle {
            size: 15.5,
            ..kit.ty.ui
        }
        .lh(22.0)
    } else {
        kit.ty.ui
    };

    let field = text_input(&state.query, input_font)
        .single_line()
        .key(QUERY_FIELD_KEY)
        .label("Type to search apps, files, windows")
        .placeholder(placeholder, kit.c.text_weak)
        .color(kit.c.text_base)
        .caret(kit.c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut MenuState| &mut s.query)
        .on_input_change(|s: &mut MenuState, _tx: &mut Tx| s.on_query_changed())
        .on_input_key(|s: &mut MenuState, ev: &KeyEvent, tx: &mut Tx| s.handle_key(ev, tx))
        .on_physical_input(|s: &mut MenuState, ev: &PhysicalInput, tx: &mut Tx| {
            s.handle_physical_input(ev, tx)
        });

    let right_adornment = if !matches!(state.mode, ViewMode::Home) {
        row()
            .px(8.0)
            .py(3.0)
            .gap(4.0)
            .items_center()
            .radius(kit.radius.xs)
            .fill(look.fill.muted)
            .border(1.0, kit.c.border_muted)
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press_tx(|s: &mut MenuState, tx: &mut Tx| s.return_home(tx))
            .child(look.icon_el(IconName::ChevronLeft, 12.0, kit.c.text_muted))
            .child(
                text("Menu")
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_muted),
            )
    } else if !state.query.text.is_empty() {
        row()
            .px(6.0)
            .py(2.0)
            .items_center()
            .radius(kit.radius.xs)
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press_tx(|s: &mut MenuState, tx: &mut Tx| s.go_back_or_dismiss(tx))
            .child(look.icon_el(IconName::Close, 13.0, kit.c.icon_muted))
    } else if is_omacast {
        row()
            .px(7.0)
            .py(3.0)
            .items_center()
            .radius(look.round(4.0))
            .fill(kit.c.layer_01)
            .border(1.0, kit.c.border_muted)
            .child(
                text("Super Space")
                    .font(kit.ty.small)
                    .color(kit.c.text_weak),
            )
    } else {
        row().items_center().child(
            text("Super Space")
                .font(kit.ty.small)
                .color(kit.c.text_weak),
        )
    };

    if is_omacast {
        return row()
            .key("startmenu-header")
            .w_full()
            .h(56.0)
            .px(20.0)
            .gap(12.0)
            .items_center()
            .child(search_icon)
            .child(field)
            .child(right_adornment);
    }

    let search_box = row()
        .key("startmenu-search-box")
        .w_full()
        .h(42.0)
        .px(12.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .child(search_icon)
        .child(field)
        .child(right_adornment);

    row()
        .key("startmenu-header")
        .w_full()
        .px(16.0)
        .py(14.0)
        .child(search_box)
}

fn home_body(state: &MenuState, look: &Look) -> El {
    row()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(omarchy_menu_column(state, look))
        .child(v_hairline(look.kit.c.border_muted))
        .child(pinned_column(state, look))
}

fn omarchy_menu_column(state: &MenuState, look: &Look) -> El {
    let kit = &look.kit;

    let col_header = if state.is_in_subfolder() {
        let title = state.menu_folder_title();
        let back_btn = row()
            .key("startmenu-menu-back")
            .role("button")
            .label(format!("Back from {title}"))
            .px(6.0)
            .py(3.0)
            .gap(4.0)
            .items_center()
            .radius(look.round(4.0))
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .shrink()
            .min_w(0.0)
            .on_press_tx(|s: &mut MenuState, tx: &mut Tx| {
                s.leave_menu_folder(Some(tx));
            })
            .child(look.icon_el(IconName::ChevronLeft, 13.0, kit.c.icon_accent))
            .child(
                text(title.to_uppercase())
                    .font(look.ty.heading)
                    .color(kit.c.text_base)
                    .truncate()
                    .min_w(0.0),
            );

        let count_label = if state.menu_folder_is_loading() {
            "Loading...".to_owned()
        } else if state.menu_folder == RECENT_FOLDER_ID {
            let count = state.visible_recent_files().len();
            if count == 1 {
                "1 file".to_owned()
            } else {
                format!("{count} files")
            }
        } else {
            let count = state.tree_rows.len();
            if count == 1 {
                "1 item".to_owned()
            } else {
                format!("{count} items")
            }
        };

        row()
            .w_full()
            .pl(10.0)
            .pr(16.0)
            .pt(12.0)
            .pb(9.0)
            .gap(8.0)
            .items_center()
            .child(back_btn)
            .child(spacer())
            .child(text(count_label).font(kit.ty.small).color(kit.c.text_weak))
    } else {
        let all_apps_btn = row()
            .key("startmenu-all-apps-btn")
            .role("button")
            .label("All apps")
            .px(10.0)
            .py(4.0)
            .gap(4.0)
            .items_center()
            .radius(look.round(4.0))
            .fill(kit.c.layer_01)
            .border(1.0, kit.c.border_base)
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press_tx(|s: &mut MenuState, tx: &mut Tx| s.open_all_apps(tx))
            .child(
                text("All apps")
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_base),
            )
            .child(look.icon_el(IconName::ChevronRight, 12.0, kit.c.icon_muted));

        row()
            .w_full()
            .px(16.0)
            .pt(14.0)
            .pb(10.0)
            .items_center()
            .child(text("OMARCHY").font(look.ty.heading).color(kit.c.text_weak))
            .child(spacer())
            .child(all_apps_btn)
    };

    let mut list_col = col()
        .key("startmenu-menu-rows")
        .w_full()
        .px(8.0)
        .pb(12.0)
        .gap(2.0);

    if state.tree_rows.is_empty() {
        let empty_msg = if state.menu_folder_is_loading() {
            "Loading items..."
        } else if state.is_in_subfolder() {
            "No items in this folder"
        } else {
            "No Omarchy menu entries found"
        };
        list_col = list_col.child(
            row()
                .px(10.0)
                .py(12.0)
                .child(text(empty_msg).font(kit.ty.small).color(kit.c.text_weak)),
        );
    } else {
        for (idx, item) in state.tree_rows.iter().enumerate() {
            let selected =
                state.home_focus == HomeFocus::Menu && idx == state.tree_selected && !item.disabled;
            let feedback = ItemLaunchFeedback::for_key(state, &item.item_id);
            list_col = list_col.child(tree_row(item, idx, selected, feedback, look));
        }
    }

    let viewport = col()
        .key(MENU_VIEWPORT_KEY)
        .role("listbox")
        .label("Omarchy menu")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.menu_bar.watch())
        .preserve_focus_on_press(true)
        .child(list_col);

    let scrolled = bounded_scroll_with_bar::<MenuState>(
        viewport,
        &state.menu_bar,
        "startmenu-menu-scrollbar",
        MENU_VIEWPORT_KEY,
        startmenu_bar_look(look),
    )
    .grow(1.0);

    let col_width = match look.launcher_layout {
        LauncherLayout::StartMenu => MENU_COL_WIDTH,
        LauncherLayout::Omacast => OMACAST_MENU_COL_WIDTH,
    };

    col()
        .key("startmenu-menu-col")
        .w(col_width)
        .h_full()
        .child(col_header)
        .child(scrolled)
}

#[derive(Clone, Copy)]
struct ItemLaunchFeedback {
    count: u32,
    flashing: bool,
}

impl ItemLaunchFeedback {
    fn for_key(state: &MenuState, launch_key: &str) -> Self {
        Self {
            count: state.launch_count(launch_key),
            flashing: state.is_launch_flashing(launch_key),
        }
    }

    const fn launched(self) -> bool {
        self.count > 0
    }
}

fn launched_row_pill(feedback: ItemLaunchFeedback, look: &Look) -> El {
    let kit = &look.kit;
    let label = if feedback.count > 1 {
        format!("Launched ×{}", feedback.count)
    } else {
        "Launched".to_owned()
    };
    let (fill, fg, icon_fg) = if feedback.flashing {
        (kit.c.bg_accent, kit.c.text_inverse, kit.c.icon_inverse)
    } else {
        (kit.c.info.bg, kit.c.info.fg, kit.c.info.icon)
    };
    let mut pill = row()
        .h(20.0)
        .px(6.0)
        .gap(4.0)
        .items_center()
        .radius(look.round(4.0))
        .fill(fill)
        .a11y_hidden()
        .child(look.icon_el(IconName::Check, 11.0, icon_fg))
        .child(
            text(label)
                .font(TextStyle {
                    size: 10.5,
                    weight: 600.0,
                    ..kit.ty.small_medium
                })
                .color(fg),
        );
    if !feedback.flashing {
        pill = pill.border(1.0, kit.c.info.border);
    }
    pill
}

fn launched_tile_badge(feedback: ItemLaunchFeedback, look: &Look) -> El {
    let kit = &look.kit;
    let mut badge = row()
        .pin(None, None, Some(6.0), Some(6.0))
        .h(18.0)
        .min_w(18.0)
        .px(if feedback.count > 1 { 5.0 } else { 0.0 })
        .gap(2.0)
        .center()
        .radius(look.round(4.0))
        .fill(kit.c.bg_accent)
        .inert()
        .a11y_hidden()
        .child(look.icon_el(IconName::Check, 10.5, kit.c.icon_inverse));
    if feedback.count > 1 {
        badge = badge.child(
            text(format!("×{}", feedback.count))
                .font(TextStyle {
                    size: 10.0,
                    weight: 700.0,
                    ..kit.ty.small_medium
                })
                .color(kit.c.text_inverse),
        );
    }
    badge
}

fn apply_row_selection_and_flash(
    mut row_el: El,
    selected: bool,
    feedback: ItemLaunchFeedback,
    look: &Look,
) -> El {
    let kit = &look.kit;
    if feedback.flashing {
        row_el =
            row_el
                .fill(kit.alpha(kit.c.bg_accent, 0.26))
                .outline(1.5, -1.5, kit.c.border_active);
    } else if selected {
        let selected_fill = TableStyle::from_kit(kit).selected;
        row_el = row_el
            .fill(selected_fill)
            .outline(1.0, -1.0, kit.c.border_focus);
    } else if feedback.launched() {
        row_el = row_el
            .fill(kit.c.info.bg)
            .outline(1.0, -1.0, kit.c.info.border);
    }
    row_el
}

fn tree_row(
    item: &TreeRow,
    idx: usize,
    selected: bool,
    feedback: ItemLaunchFeedback,
    look: &Look,
) -> El {
    let kit = &look.kit;

    let row_height = match &item.row_kind {
        TreeRowKind::RecentFile(_) => 44.0,
        TreeRowKind::RecentOpenFiles => 34.0,
        TreeRowKind::Menu | TreeRowKind::RecentFolder => 38.0,
    };

    let mut row_el = row()
        .key(tree_row_key(&item.item_id))
        .role("option")
        .label(item.label.clone())
        .w_full()
        .h(row_height)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(4.0));

    match &item.row_kind {
        TreeRowKind::RecentFolder => {
            let recent_icon = look.icon_el(IconName::Recent, 16.0, kit.c.icon_accent);
            let chevron_color = if selected {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            };

            row_el = row_el
                .child(
                    row()
                        .w(26.0)
                        .h(26.0)
                        .center()
                        .a11y_hidden()
                        .child(recent_icon),
                )
                .child(
                    text(item.label.clone())
                        .font(TextStyle {
                            weight: kit.ty.ui_medium.weight,
                            ..kit.ty.ui_compact
                        })
                        .color(kit.c.text_base)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(item.child_count.to_string())
                        .font(kit.ty.small)
                        .color(kit.c.text_weak),
                )
                .child(look.icon_el(IconName::ChevronRight, 12.0, chevron_color));
        }
        TreeRowKind::RecentFile(file) => {
            let file_icon = row()
                .w(26.0)
                .h(26.0)
                .center()
                .radius(look.round(4.0))
                .fill(look.fill.tile)
                .a11y_hidden()
                .child(look.file_icon_el(&file.name, file.is_dir, 15.0));

            let meta_col = col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(file.name.clone())
                        .font(TextStyle {
                            weight: if selected {
                                kit.ty.ui_medium.weight
                            } else {
                                kit.ty.ui.weight
                            },
                            ..kit.ty.ui_compact
                        })
                        .color(kit.c.text_base)
                        .truncate(),
                )
                .child(
                    text(file.subtitle())
                        .font(kit.ty.small)
                        .color(kit.c.text_weak)
                        .truncate_middle(),
                );

            row_el = row_el.child(file_icon).child(meta_col);
        }
        TreeRowKind::RecentOpenFiles => {
            row_el = row_el
                .child(
                    text(item.label.clone())
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_accent),
                )
                .child(look.icon_el(IconName::ChevronRight, 12.0, kit.c.text_accent));
        }
        TreeRowKind::Menu => {
            let icon_spec = icons::resolve_app_icon(
                look.icons,
                &item.item_id,
                &item.app_id,
                &item.label,
                item.is_folder,
                item.badge == AppBadge::Tui,
                item.badge == AppBadge::WebApp,
            );

            if item.is_folder {
                let folder_icon_color = if item.disabled {
                    kit.c.text_faint
                } else {
                    kit.c.icon_accent
                };
                let folder_icon = if item.parent_id == "root" {
                    icons::render_icon(icon_spec.art, 16.0, folder_icon_color)
                } else {
                    look.icon_el(IconName::Folder, 15.0, folder_icon_color)
                };
                let count_label = if item.child_count == 0 && !item.provider.is_empty() {
                    "⋯".to_owned()
                } else {
                    item.child_count.to_string()
                };
                let chevron_color = if item.disabled {
                    kit.c.text_faint
                } else if selected {
                    kit.c.icon_accent
                } else {
                    kit.c.icon_muted
                };

                row_el = row_el
                    .child(
                        row()
                            .w(26.0)
                            .h(26.0)
                            .center()
                            .a11y_hidden()
                            .child(folder_icon),
                    )
                    .child(
                        text(item.label.clone())
                            .font(TextStyle {
                                weight: kit.ty.ui_medium.weight,
                                ..kit.ty.ui_compact
                            })
                            .color(if item.disabled {
                                kit.c.text_faint
                            } else {
                                kit.c.text_base
                            })
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                if item.pinned {
                    row_el = row_el.child(look.icon_el(IconName::Pin, 11.0, kit.c.icon_accent));
                }
                row_el = row_el
                    .child(text(count_label).font(kit.ty.small).color(kit.c.text_weak))
                    .child(look.icon_el(IconName::ChevronRight, 12.0, chevron_color));
            } else {
                let icon_el = app_icon_tile(look, icon_spec, selected || item.checked);

                row_el = row_el.child(icon_el).child(
                    text(item.label.clone())
                        .font(TextStyle {
                            weight: if selected {
                                kit.ty.ui_medium.weight
                            } else {
                                kit.ty.ui.weight
                            },
                            ..kit.ty.ui_compact
                        })
                        .color(if item.disabled {
                            kit.c.text_faint
                        } else {
                            kit.c.text_base
                        })
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );

                if item.checked {
                    row_el = row_el.child(look.icon_el(IconName::Check, 13.0, kit.c.icon_accent));
                }
                if item.pinned {
                    row_el = row_el.child(look.icon_el(IconName::Pin, 11.0, kit.c.icon_accent));
                }
                if let Some(badge) = item.badge.label() {
                    row_el = row_el.child(text(badge).font(kit.ty.small).color(kit.c.text_weak));
                }
            }
        }
    }

    if feedback.launched() {
        row_el = row_el.child(launched_row_pill(feedback, look));
    }

    row_el = apply_row_selection_and_flash(row_el, selected, feedback, look);

    if !item.disabled {
        row_el = row_el
            .cursor(Cursor::Pointer)
            .press_fill(kit.c.pressed)
            .on_pointer_move_local(move |s: &mut MenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_tree_row(idx, ev.window()) {
                    tx.live_only();
                }
            })
            .on_press_tx(move |s: &mut MenuState, tx: &mut Tx| {
                s.home_focus = HomeFocus::Menu;
                s.tree_selected = idx;
                s.activate_tree_row(idx, tx);
            });
    }

    if matches!(item.row_kind, TreeRowKind::Menu) {
        let ctx_id = item.item_id.clone();
        let ctx_label = item.label.clone();
        let is_container = item.is_folder;
        let disabled = item.disabled;
        row_el = row_el.on_secondary_press(
            move |s: &mut MenuState, point: PointerPress, _tx: &mut Tx| {
                s.home_focus = HomeFocus::Menu;
                s.tree_selected = idx;
                s.open_context_menu(
                    ctx_id.clone(),
                    ctx_label.clone(),
                    is_container,
                    disabled,
                    ContextMenuOrigin::MenuItem,
                    point,
                );
            },
        );
    }

    row_el
}

fn app_icon_tile(look: &Look, spec: icons::AppIconSpec, selected: bool) -> El {
    let kit = &look.kit;
    if spec.branded_tile {
        return row()
            .w(26.0)
            .h(26.0)
            .center()
            .radius(look.round(4.0))
            .fill(kit.c.text_base)
            .a11y_hidden()
            .child(icons::render_icon(spec.art, 16.0, kit.c.bg_base));
    }

    let icon_color = if selected {
        kit.c.icon_accent
    } else {
        kit.c.icon_base
    };
    let mut tile = row()
        .w(26.0)
        .h(26.0)
        .center()
        .radius(look.round(4.0))
        .fill(look.fill.tile)
        .a11y_hidden()
        .child(icons::render_icon(spec.art, 15.0, icon_color));
    if selected {
        tile = tile.border(1.0, kit.c.border_focus);
    }
    tile
}

fn pinned_column(state: &MenuState, look: &Look) -> El {
    let kit = &look.kit;
    let pin_count = state.pinned_tiles.len();

    let header_meta = if pin_count == 0 {
        "Optional".to_owned()
    } else {
        format!("{pin_count} · Alt 1-0")
    };

    let col_header = row()
        .w_full()
        .px(16.0)
        .pt(14.0)
        .pb(10.0)
        .items_center()
        .child(text("PINNED").font(look.ty.heading).color(kit.c.text_weak))
        .child(spacer())
        .child(text(header_meta).font(kit.ty.small).color(kit.c.text_weak));

    let body_area = if state.pinned_tiles.is_empty() {
        col()
            .key("startmenu-pinned-empty")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .px(24.0)
            .gap(8.0)
            .center()
            .child(
                row()
                    .w(40.0)
                    .h(40.0)
                    .center()
                    .radius(look.round(6.0))
                    .fill(look.fill.tile)
                    .child(look.icon_el(IconName::Pin, 18.0, kit.c.icon_muted)),
            )
            .child(
                text("No pinned shortcuts yet")
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_muted),
            )
            .child(
                text("Right-click any menu item or app to pin it here. The top 10 map to Alt+1–0.")
                    .font(kit.ty.small)
                    .color(kit.c.text_weak),
            )
    } else {
        match look.pinned_layout {
            PinnedLayout::Tiles => {
                let mut grid_col = col()
                    .key("startmenu-pinned-rows")
                    .w_full()
                    .px(16.0)
                    .pb(8.0)
                    .gap(PIN_TILE_GAP);

                let cols = state.pinned_cols();
                for (row_idx, chunk) in state.pinned_tiles.chunks(cols).enumerate() {
                    let mut tile_row = row()
                        .key(format!("startmenu-pinned-row-{row_idx}"))
                        .w_full()
                        .gap(PIN_TILE_GAP);

                    for (col_idx, tile) in chunk.iter().enumerate() {
                        let idx = row_idx * cols + col_idx;
                        let selected = state.home_focus == HomeFocus::Pinned
                            && idx == state.pinned_selected
                            && !tile.disabled;
                        let feedback = ItemLaunchFeedback::for_key(state, &tile.item_id);
                        tile_row = tile_row.child(pinned_tile(tile, idx, selected, feedback, look));
                    }
                    grid_col = grid_col.child(tile_row);
                }

                let viewport = col()
                    .key(PINNED_VIEWPORT_KEY)
                    .role("grid")
                    .label("Pinned applications and shortcuts")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .on_scroll_offset(state.pinned_bar.watch())
                    .preserve_focus_on_press(true)
                    .child(grid_col);
                bounded_scroll_with_bar::<MenuState>(
                    viewport,
                    &state.pinned_bar,
                    "startmenu-pinned-scrollbar",
                    PINNED_VIEWPORT_KEY,
                    startmenu_bar_look(look),
                )
                .grow(1.0)
            }
            PinnedLayout::List => {
                let mut list_col = col()
                    .key("startmenu-pinned-list-rows")
                    .w_full()
                    .px(10.0)
                    .pb(12.0)
                    .gap(2.0);

                for (idx, tile) in state.pinned_tiles.iter().enumerate() {
                    let selected = state.home_focus == HomeFocus::Pinned
                        && idx == state.pinned_selected
                        && !tile.disabled;
                    let feedback = ItemLaunchFeedback::for_key(state, &tile.item_id);
                    list_col = list_col.child(pinned_list_row(tile, idx, selected, feedback, look));
                }

                let viewport = col()
                    .key(PINNED_VIEWPORT_KEY)
                    .role("listbox")
                    .label("Pinned applications and shortcuts")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .on_scroll_offset(state.pinned_bar.watch())
                    .preserve_focus_on_press(true)
                    .child(list_col);
                bounded_scroll_with_bar::<MenuState>(
                    viewport,
                    &state.pinned_bar,
                    "startmenu-pinned-scrollbar",
                    PINNED_VIEWPORT_KEY,
                    startmenu_bar_look(look),
                )
                .grow(1.0)
            }
        }
    };

    let mut column = col()
        .key("startmenu-pinned-col")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .child(col_header)
        .child(body_area);

    if look.pinned_layout == PinnedLayout::Tiles {
        column = column.child(pinned_preview_strip(state, look));
    }

    column
}

fn pinned_list_row(
    tile: &PinnedTile,
    idx: usize,
    selected: bool,
    feedback: ItemLaunchFeedback,
    look: &Look,
) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let has_detail = !tile.detail.is_empty();
    let height = if has_detail { 44.0 } else { 38.0 };

    let icon_spec = icons::resolve_app_icon(
        look.icons,
        &tile.item_id,
        &tile.app_id,
        &tile.label,
        is_container,
        tile.badge == AppBadge::Tui,
        tile.badge == AppBadge::WebApp,
    );
    let icon_tile = app_icon_tile(look, icon_spec, selected);

    let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
        text(tile.label.clone())
            .font(TextStyle {
                weight: if selected {
                    kit.ty.ui_medium.weight
                } else {
                    kit.ty.ui.weight
                },
                ..kit.ty.ui_compact
            })
            .color(if tile.disabled {
                kit.c.text_faint
            } else {
                kit.c.text_base
            })
            .truncate(),
    );

    if has_detail {
        text_col = text_col.child(
            text(tile.detail.clone())
                .font(kit.ty.small)
                .color(kit.c.text_weak)
                .truncate(),
        );
    }

    let label = match tile.shortcut {
        Some(key) => format!("{} (Alt+{key})", tile.label),
        None => tile.label.clone(),
    };

    let mut row_el = row()
        .key(pinned_tile_key(&tile.item_id))
        .role("option")
        .label(label)
        .w_full()
        .h(height)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(4.0))
        .child(icon_tile)
        .child(text_col);

    if feedback.launched() {
        row_el = row_el.child(launched_row_pill(feedback, look));
    }

    if let Some(digit) = tile.shortcut {
        row_el = row_el.child(
            text(format!("Alt+{digit}"))
                .font(kit.ty.small_medium)
                .color(if selected {
                    kit.c.text_accent
                } else {
                    kit.c.text_weak
                })
                .a11y_hidden(),
        );
    }

    if is_container {
        row_el = row_el.child(look.icon_el(
            IconName::ChevronRight,
            13.0,
            if selected {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            },
        ));
    }

    row_el = apply_row_selection_and_flash(row_el, selected, feedback, look);

    if !tile.disabled {
        row_el = row_el
            .cursor(Cursor::Pointer)
            .press_fill(kit.c.pressed)
            .on_pointer_move_local(move |s: &mut MenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_pinned_tile(idx, ev.window()) {
                    tx.live_only();
                }
            })
            .on_press_tx(move |s: &mut MenuState, tx: &mut Tx| {
                s.home_focus = HomeFocus::Pinned;
                s.pinned_selected = idx;
                s.activate_pinned_tile(idx, tx);
            });
    }

    let ctx_id = tile.item_id.clone();
    let ctx_label = tile.label.clone();
    let disabled = tile.disabled;
    row_el.on_secondary_press(
        move |s: &mut MenuState, point: PointerPress, _tx: &mut Tx| {
            s.home_focus = HomeFocus::Pinned;
            s.pinned_selected = idx;
            s.open_context_menu(
                ctx_id.clone(),
                ctx_label.clone(),
                is_container,
                disabled,
                ContextMenuOrigin::PinnedTile { index: idx },
                point,
            );
        },
    )
}

fn pinned_tile(
    tile: &PinnedTile,
    idx: usize,
    selected: bool,
    feedback: ItemLaunchFeedback,
    look: &Look,
) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let icon_spec = icons::resolve_app_icon(
        look.icons,
        &tile.item_id,
        &tile.app_id,
        &tile.label,
        is_container,
        tile.badge == AppBadge::Tui,
        tile.badge == AppBadge::WebApp,
    );

    let tooltip = match tile.shortcut {
        Some(key) => format!("{} (Alt+{key})", tile.label),
        None => tile.label.clone(),
    };

    let (tile_fill, title_color, icon_color, shortcut_color) = if feedback.flashing {
        (
            kit.alpha(kit.c.bg_accent, 0.28),
            kit.c.text_base,
            kit.c.icon_accent,
            kit.c.text_accent,
        )
    } else if selected {
        (
            TableStyle::from_kit(kit).selected,
            kit.c.text_base,
            kit.c.icon_accent,
            kit.c.text_accent,
        )
    } else if tile.disabled {
        (
            kit.c.surface_disabled,
            kit.c.text_faint,
            kit.c.text_faint,
            kit.c.text_faint,
        )
    } else if feedback.launched() {
        (
            kit.c.info.bg,
            kit.c.text_base,
            kit.c.icon_accent,
            kit.c.text_accent,
        )
    } else {
        (
            look.fill.tile,
            kit.c.text_base,
            kit.c.icon_base,
            kit.c.text_weak,
        )
    };

    let top_label = row().w_full().h(16.0).center().child(
        text(tile.label.clone())
            .font(TextStyle {
                size: 11.5,
                weight: if selected {
                    kit.ty.ui_medium.weight
                } else {
                    kit.ty.small_medium.weight
                },
                ..kit.ty.small_medium
            })
            .color(title_color)
            .truncate()
            .min_w(0.0),
    );

    let center_icon = if icon_spec.branded_tile {
        row()
            .w(38.0)
            .h(38.0)
            .center()
            .radius(look.round(6.0))
            .fill(kit.c.text_base)
            .a11y_hidden()
            .child(icons::render_icon(icon_spec.art, 22.0, kit.c.bg_base))
    } else {
        icons::render_icon(icon_spec.art, 28.0, icon_color)
    };

    let icon_slot = row()
        .w_full()
        .grow(1.0)
        .center()
        .a11y_hidden()
        .child(center_icon);

    let bottom_hint = if let Some(digit) = tile.shortcut {
        row().w_full().h(16.0).center().a11y_hidden().child(
            text(format!("Alt+{digit}"))
                .font(TextStyle {
                    size: 10.5,
                    weight: 600.0,
                    ..kit.ty.small
                })
                .color(shortcut_color),
        )
    } else {
        row().w_full().h(16.0).a11y_hidden()
    };

    let mut cell = col()
        .key(pinned_tile_key(&tile.item_id))
        .role("gridcell")
        .label(tooltip.clone())
        .help(tooltip)
        .w(PIN_TILE_WIDTH)
        .h(PIN_TILE_HEIGHT)
        .px(10.0)
        .py(9.0)
        .gap(4.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(tile_fill)
        .child(top_label)
        .child(icon_slot)
        .child(bottom_hint);

    if feedback.launched() {
        cell = cell.child(launched_tile_badge(feedback, look));
    }

    if feedback.flashing {
        cell = cell.outline(1.5, -1.5, kit.c.border_active);
    } else if selected {
        cell = cell.outline(1.0, -1.0, kit.c.border_focus);
    } else if feedback.launched() {
        cell = cell.border(1.0, kit.c.info.border);
    } else {
        cell = cell.border(1.0, kit.c.border_muted);
    }

    if !tile.disabled {
        cell = cell
            .cursor(Cursor::Pointer)
            .press_fill(kit.c.pressed)
            .press_scale(0.97)
            .on_pointer_move_local(move |s: &mut MenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_pinned_tile(idx, ev.window()) {
                    tx.live_only();
                }
            })
            .on_press_tx(move |s: &mut MenuState, tx: &mut Tx| {
                s.home_focus = HomeFocus::Pinned;
                s.pinned_selected = idx;
                s.activate_pinned_tile(idx, tx);
            });
    }

    let ctx_id = tile.item_id.clone();
    let ctx_label = tile.label.clone();
    let disabled = tile.disabled;
    cell.on_secondary_press(
        move |s: &mut MenuState, point: PointerPress, _tx: &mut Tx| {
            s.home_focus = HomeFocus::Pinned;
            s.pinned_selected = idx;
            s.open_context_menu(
                ctx_id.clone(),
                ctx_label.clone(),
                is_container,
                disabled,
                ContextMenuOrigin::PinnedTile { index: idx },
                point,
            );
        },
    )
}

fn pinned_preview_strip(state: &MenuState, look: &Look) -> El {
    let kit = &look.kit;

    let mut strip = row()
        .key("startmenu-pinned-preview")
        .w_full()
        .h(34.0)
        .px(16.0)
        .pb(6.0)
        .gap(6.0)
        .items_center();

    if let Some(tile) = state.previewed_pin() {
        strip = strip.child(
            text(tile.label.clone())
                .font(kit.ty.small_medium)
                .color(kit.c.text_base)
                .truncate(),
        );
        if !tile.detail.is_empty() {
            strip = strip.child(
                text(format!("· {}", tile.detail))
                    .font(kit.ty.small)
                    .color(kit.c.text_weak)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        } else {
            strip = strip.child(spacer());
        }
        if let Some(digit) = tile.shortcut {
            strip = strip.child(
                text(format!("Alt+{digit}"))
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_accent),
            );
        }
    } else if !state.pinned_tiles.is_empty() {
        strip = strip.child(
            text("Right-click tiles to reorder or unpin")
                .font(kit.ty.small)
                .color(kit.c.text_weak),
        );
    }

    strip
}

fn search_body(state: &MenuState, look: &Look) -> El {
    let kit = &look.kit;
    if state.search_entries.is_empty() {
        return col()
            .key("startmenu-search-empty")
            .w_full()
            .grow(1.0)
            .center()
            .child(
                text("No matching apps, files, or windows")
                    .font(kit.ty.ui)
                    .color(kit.c.text_weak),
            );
    }

    let mut list_col = col()
        .key("startmenu-search-rows")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(2.0);

    let mut last_section: Option<&'static str> = None;
    for (idx, entry) in state.search_entries.iter().enumerate() {
        let section = entry.section_title();
        if last_section != Some(section) {
            list_col = list_col.child(section_label(section, look));
            last_section = Some(section);
        }
        let active = idx == state.search_selected && !entry.disabled();
        let row_el = match entry {
            SearchEntry::Menu(item) => {
                let feedback = ItemLaunchFeedback::for_key(state, &item.item_id);
                menu_list_row(item, idx, active, feedback, look, MenuRowTarget::Search)
            }
            SearchEntry::Window(win) => {
                let key = window_launch_key(&win.address);
                let feedback = ItemLaunchFeedback::for_key(state, &key);
                window_search_row(win, idx, active, feedback, look)
            }
            SearchEntry::RecentFile(file) => {
                let key = recent_file_launch_key(&file.path);
                let feedback = ItemLaunchFeedback::for_key(state, &key);
                file_search_row(file, idx, active, feedback, look)
            }
        };
        list_col = list_col.child(row_el);
    }

    scroll_viewport(state, look, LIST_VIEWPORT_KEY, "Search results", list_col)
}

fn browse_body(state: &MenuState, look: &Look) -> El {
    let kit = &look.kit;
    let route_header = row()
        .w_full()
        .px(16.0)
        .pt(12.0)
        .pb(6.0)
        .items_center()
        .child(
            text(state.header_title().to_uppercase())
                .font(look.ty.heading)
                .color(kit.c.text_weak),
        )
        .child(spacer())
        .child(
            text(format!("{} items", state.browse_rows.len()))
                .font(kit.ty.small)
                .color(kit.c.text_weak),
        );

    if state.browse_rows.is_empty() {
        return col().w_full().grow(1.0).child(route_header).child(
            col().w_full().grow(1.0).center().child(
                text("Loading items...")
                    .font(kit.ty.ui)
                    .color(kit.c.text_weak),
            ),
        );
    }

    let mut list_col = col()
        .key("startmenu-browse-rows")
        .w_full()
        .px(12.0)
        .pb(12.0)
        .gap(2.0);

    for (idx, item) in state.browse_rows.iter().enumerate() {
        let active = idx == state.browse_selected && !item.disabled;
        let feedback = ItemLaunchFeedback::for_key(state, &item.item_id);
        list_col = list_col.child(menu_list_row(
            item,
            idx,
            active,
            feedback,
            look,
            MenuRowTarget::Browse,
        ));
    }

    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(route_header)
        .child(scroll_viewport(
            state,
            look,
            LIST_VIEWPORT_KEY,
            "Menu items",
            list_col,
        ))
}

fn startmenu_bar_look(look: &Look) -> ScrollBarLook {
    ScrollBarLook::from_startmenu_look(look).with_insets(2.0, 4.0)
}

fn scroll_viewport(
    state: &MenuState,
    look: &Look,
    key: &'static str,
    label: &'static str,
    content: El,
) -> El {
    let viewport = col()
        .key(key)
        .role("listbox")
        .label(label)
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.list_bar.watch())
        .preserve_focus_on_press(true)
        .child(content);
    bounded_scroll_with_bar::<MenuState>(
        viewport,
        &state.list_bar,
        "startmenu-list-scrollbar",
        key,
        startmenu_bar_look(look),
    )
    .grow(1.0)
}

fn section_label(label: &str, look: &Look) -> El {
    row().w_full().px(10.0).pt(8.0).pb(4.0).child(
        text(label.to_owned())
            .font(look.ty.heading)
            .color(look.kit.c.text_weak),
    )
}

#[derive(Clone, Copy)]
enum MenuRowTarget {
    Search,
    Browse,
}

fn menu_list_row(
    item: &DisplayRow,
    idx: usize,
    active: bool,
    feedback: ItemLaunchFeedback,
    look: &Look,
    target: MenuRowTarget,
) -> El {
    let kit = &look.kit;
    let has_detail = !item.detail.is_empty();
    let height = if has_detail { 46.0 } else { 38.0 };
    let is_container = matches!(item.kind, MenuKind::Menu | MenuKind::Link);

    let icon_spec = icons::resolve_app_icon(
        look.icons,
        &item.item_id,
        &item.app_id,
        &item.label,
        is_container,
        item.badge == AppBadge::Tui,
        item.badge == AppBadge::WebApp,
    );
    let tile = app_icon_tile(look, icon_spec, active);

    let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
        text(item.label.clone())
            .font(TextStyle {
                weight: if active {
                    kit.ty.ui_medium.weight
                } else {
                    kit.ty.ui.weight
                },
                ..kit.ty.ui_compact
            })
            .color(if item.disabled {
                kit.c.text_faint
            } else {
                kit.c.text_base
            })
            .truncate(),
    );

    if has_detail {
        text_col = text_col.child(
            text(item.detail.clone())
                .font(kit.ty.small)
                .color(kit.c.text_weak)
                .truncate(),
        );
    }

    let mut row_el = row()
        .key(row_element_key(idx))
        .role("option")
        .label(item.label.clone())
        .w_full()
        .h(height)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(4.0))
        .child(tile)
        .child(text_col);

    if item.pinned {
        row_el = row_el.child(look.icon_el(IconName::Pin, 12.0, kit.c.icon_accent));
    }

    if let Some(badge_text) = item.badge.label() {
        row_el = row_el.child(text(badge_text).font(kit.ty.small).color(kit.c.text_weak));
    }

    if feedback.launched() {
        row_el = row_el.child(launched_row_pill(feedback, look));
    }

    if is_container {
        row_el = row_el.child(look.icon_el(
            IconName::ChevronRight,
            13.0,
            if active {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            },
        ));
    }

    row_el = apply_row_selection_and_flash(row_el, active, feedback, look);

    if !item.disabled {
        row_el = row_el
            .cursor(Cursor::Pointer)
            .press_fill(kit.c.pressed)
            .on_pointer_move_local(move |s: &mut MenuState, ev: PointerEvent, tx: &mut Tx| {
                let changed = match target {
                    MenuRowTarget::Search => s.hover_search_row(idx, ev.window()),
                    MenuRowTarget::Browse => s.hover_browse_row(idx, ev.window()),
                };
                if !changed {
                    tx.live_only();
                }
            })
            .on_press_tx(move |s: &mut MenuState, tx: &mut Tx| match target {
                MenuRowTarget::Search => {
                    s.search_selected = idx;
                    s.activate_search_index(idx, tx);
                }
                MenuRowTarget::Browse => {
                    s.browse_selected = idx;
                    s.activate_browse_index(idx, tx);
                }
            });
    }

    let ctx_id = item.item_id.clone();
    let ctx_label = item.label.clone();
    let disabled = item.disabled;
    row_el.on_secondary_press(
        move |s: &mut MenuState, point: PointerPress, _tx: &mut Tx| {
            match target {
                MenuRowTarget::Search => s.search_selected = idx,
                MenuRowTarget::Browse => s.browse_selected = idx,
            }
            s.open_context_menu(
                ctx_id.clone(),
                ctx_label.clone(),
                is_container,
                disabled,
                ContextMenuOrigin::MenuItem,
                point,
            );
        },
    )
}

fn window_search_row(
    win: &OpenWindow,
    idx: usize,
    active: bool,
    feedback: ItemLaunchFeedback,
    look: &Look,
) -> El {
    let kit = &look.kit;
    let icon_spec = icons::resolve_app_icon(
        look.icons, &win.class, &win.class, &win.title, false, false, false,
    );
    let tile = app_icon_tile(look, icon_spec, active);

    let text_col = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(win.title.clone())
                .font(kit.ty.ui_compact)
                .color(kit.c.text_base)
                .truncate(),
        )
        .child(
            text(win.class.clone())
                .font(kit.ty.small)
                .color(kit.c.text_weak)
                .truncate(),
        );

    let mut row_el = row()
        .key(row_element_key(idx))
        .role("option")
        .label(win.title.clone())
        .w_full()
        .h(46.0)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(4.0))
        .cursor(Cursor::Pointer)
        .child(tile)
        .child(text_col);

    if feedback.launched() {
        row_el = row_el.child(launched_row_pill(feedback, look));
    }

    if !win.workspace.is_empty() {
        row_el = row_el.child(
            text(format!("WS {}", win.workspace))
                .font(kit.ty.small)
                .color(kit.c.text_weak),
        );
    }

    row_el = apply_row_selection_and_flash(row_el, active, feedback, look);

    row_el
        .press_fill(kit.c.pressed)
        .on_pointer_move_local(move |s: &mut MenuState, ev: PointerEvent, tx: &mut Tx| {
            if !s.hover_search_row(idx, ev.window()) {
                tx.live_only();
            }
        })
        .on_press_tx(move |s: &mut MenuState, tx: &mut Tx| {
            s.search_selected = idx;
            s.activate_search_index(idx, tx);
        })
}

fn file_search_row(
    file: &RecentFile,
    idx: usize,
    active: bool,
    feedback: ItemLaunchFeedback,
    look: &Look,
) -> El {
    let kit = &look.kit;

    let icon_tile = row()
        .w(28.0)
        .h(28.0)
        .center()
        .radius(look.round(4.0))
        .fill(look.fill.tile)
        .a11y_hidden()
        .child(look.file_icon_el(&file.name, file.is_dir, 18.0));

    let text_col = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(file.name.clone())
                .font(kit.ty.ui_compact)
                .color(kit.c.text_base)
                .truncate(),
        )
        .child(
            text(file.subtitle())
                .font(kit.ty.small)
                .color(kit.c.text_weak)
                .truncate_middle(),
        );

    let mut row_el = row()
        .key(row_element_key(idx))
        .role("option")
        .label(file.name.clone())
        .w_full()
        .h(46.0)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(4.0))
        .cursor(Cursor::Pointer)
        .child(icon_tile)
        .child(text_col);

    if feedback.launched() {
        row_el = row_el.child(launched_row_pill(feedback, look));
    }

    row_el = apply_row_selection_and_flash(row_el, active, feedback, look);

    row_el
        .press_fill(kit.c.pressed)
        .on_pointer_move_local(move |s: &mut MenuState, ev: PointerEvent, tx: &mut Tx| {
            if !s.hover_search_row(idx, ev.window()) {
                tx.live_only();
            }
        })
        .on_press_tx(move |s: &mut MenuState, tx: &mut Tx| {
            s.search_selected = idx;
            s.activate_search_index(idx, tx);
        })
}

fn footer_bar(state: &MenuState, look: &Look) -> El {
    let kit = &look.kit;
    let is_omacast = look.launcher_layout == LauncherLayout::Omacast;
    let avatar_size = if is_omacast { 28.0 } else { 32.0 };
    let action_size = if is_omacast { 30.0 } else { 32.0 };
    let footer_h = if is_omacast {
        OMACAST_FOOTER_HEIGHT
    } else {
        FOOTER_HEIGHT
    };

    let avatar = row()
        .w(avatar_size)
        .h(avatar_size)
        .center()
        .radius(look.round(4.0))
        .fill(kit.c.bg_accent)
        .a11y_hidden()
        .child(
            text(state.session.initial.clone())
                .font(TextStyle {
                    size: if is_omacast { 12.0 } else { 13.0 },
                    weight: 700.0,
                    ..kit.ty.ui
                })
                .color(kit.c.text_inverse),
        );

    let show_launch_pill = state.close_on_shift_release && state.launched_total > 0;
    let subtitle = if show_launch_pill {
        state.session.subtitle()
    } else {
        state
            .status_hint
            .clone()
            .unwrap_or_else(|| state.session.subtitle())
    };

    let user_block = row().gap(10.0).items_center().child(avatar).child(
        col()
            .gap(1.0)
            .child(
                text(state.session.username.clone())
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            )
            .child(text(subtitle).font(kit.ty.small).color(kit.c.text_weak)),
    );

    let settings_btn = row()
        .key("startmenu-settings-btn")
        .role("button")
        .label("Settings (Ctrl+,)")
        .help("Settings (Ctrl+,)")
        .w(action_size)
        .h(action_size)
        .center()
        .radius(look.round(4.0))
        .hover(kit.c.hover)
        .cursor(Cursor::Pointer)
        .on_press_tx(|s: &mut MenuState, tx: &mut Tx| {
            s.open_settings(tx);
        })
        .child(look.icon_el(IconName::Settings, 16.0, kit.c.icon_muted));

    let mut actions_row = row()
        .gap(4.0)
        .items_center()
        .child(settings_btn)
        .child(el().w(1.0).h(18.0).mx(4.0).fill(kit.c.border_muted));
    for (idx, action) in state.power_actions.iter().enumerate() {
        let icon_art = match action.kind {
            PowerActionKind::Lock => look.icon(IconName::Lock),
            PowerActionKind::Suspend => &icons::MOON,
            PowerActionKind::Logout => &icons::LOG_OUT,
            PowerActionKind::Reboot => look.icon(IconName::Refresh),
            PowerActionKind::Shutdown => &icons::POWER,
        };
        let (icon_color, hover_bg) = if action.danger {
            (kit.c.danger.icon, kit.c.danger.bg)
        } else {
            (kit.c.icon_muted, kit.c.hover)
        };
        let btn = row()
            .key(format!("startmenu-power-{idx}"))
            .role("button")
            .label(action.label)
            .w(action_size)
            .h(action_size)
            .center()
            .radius(look.round(4.0))
            .hover(hover_bg)
            .cursor(Cursor::Pointer)
            .on_press_tx(move |s: &mut MenuState, tx: &mut Tx| {
                s.trigger_power_action(idx, tx);
            })
            .child(icons::render_icon(icon_art, 16.0, icon_color));
        actions_row = actions_row.child(btn);
    }

    let mut bar = row()
        .key("startmenu-footer")
        .w_full()
        .h(footer_h)
        .px(16.0)
        .gap(12.0)
        .items_center()
        .child(user_block)
        .child(spacer());

    if show_launch_pill {
        let launched_text = match state.last_launched_label.as_deref() {
            Some(label) if state.launched_total > 1 => {
                format!("Launched {label} ({})", state.launched_total)
            }
            Some(label) => format!("Launched {label}"),
            None => format!("Launched {}", state.launched_total),
        };
        let is_flashing = state.launch_flash.is_some();
        let (pill_fill, pill_border, icon_color, title_color, hint_color) = if is_flashing {
            (
                kit.alpha(kit.c.bg_accent, 0.24),
                kit.c.border_active,
                kit.c.icon_accent,
                kit.c.text_base,
                kit.c.text_muted,
            )
        } else {
            (
                kit.c.info.bg,
                kit.c.info.border,
                kit.c.info.icon,
                kit.c.text_base,
                kit.c.text_weak,
            )
        };
        let pill = row()
            .key("startmenu-launch-feedback")
            .px(10.0)
            .py(5.0)
            .gap(6.0)
            .items_center()
            .shrink()
            .min_w(0.0)
            .radius(look.round(4.0))
            .fill(pill_fill)
            .border(1.0, pill_border)
            .child(look.icon_el(IconName::Check, 13.0, icon_color))
            .child(
                text(launched_text)
                    .font(kit.ty.small_medium)
                    .color(title_color)
                    .truncate()
                    .min_w(0.0),
            )
            .child(
                text("· Release Shift to close")
                    .font(kit.ty.small)
                    .color(hint_color),
            );
        bar = bar.child(pill).child(spacer());
    }

    bar = bar.child(actions_row);

    if is_omacast {
        let r = look.round(PANEL_RADIUS_BASE);
        bar = bar.fill(kit.c.layer_01).corners([0.0, 0.0, r, r]);
    }

    bar
}
