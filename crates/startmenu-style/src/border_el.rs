//! Shared Rune overlay builder for solid and multi-stop angled gradient Hyprland borders.
//!
//! Used by Start Menu (`startmenu-app`), Luau popout panels, and Luau modal surfaces so every
//! RuneShell surface renders identical crisp square (`radius == 0.0`) and smooth rounded
//! (`radius > 0.0`) Hyprland borders.

use rune::{El, LineCap, Shape, el};

use crate::HyprlandBorder;

/// Builds a non-interactive overlay element drawing a live multi-stop gradient (or solid)
/// Hyprland border around a `(w, h)` surface with corner `radius` (`0.0` = crisp square corners).
///
/// Non-finite or non-positive dimensions or border widths return an empty inert element keyed by
/// `key_prefix`.
#[must_use]
pub fn hyprland_border_overlay(
    key_prefix: &str,
    border: &HyprlandBorder,
    w: f32,
    h: f32,
    radius: f32,
) -> El {
    if !w.is_finite()
        || !h.is_finite()
        || w <= 0.0
        || h <= 0.0
        || !border.width.is_finite()
        || border.width <= 0.0
    {
        return el()
            .key(key_prefix.to_owned())
            .absolute(0.0, 0.0)
            .size(0.0, 0.0)
            .inert()
            .a11y_hidden();
    }

    let radius = if radius.is_finite() {
        radius.max(0.0)
    } else {
        0.0
    };

    if !border.is_gradient() {
        return el()
            .key(key_prefix.to_owned())
            .absolute(0.0, 0.0)
            .size(w, h)
            .radius(radius)
            .border(border.width, border.solid_color())
            .inert()
            .a11y_hidden();
    }

    let bw = border.width;
    if radius <= 0.01 {
        let angle = border.css_angle_radians();
        let stops = border.rune_stops();
        let strip_h = bw.min(h);
        let strip_w = bw.min(w);
        let strip = |suffix: &str, x: f32, y: f32, sw: f32, sh: f32| {
            el().key(format!("{key_prefix}-{suffix}"))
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
            .key(key_prefix.to_owned())
            .absolute(0.0, 0.0)
            .size(w, h)
            .inert()
            .a11y_hidden()
            .child(strip("top", 0.0, 0.0, w, strip_h))
            .child(strip("bottom", 0.0, (h - strip_h).max(0.0), w, strip_h))
            .child(strip("left", 0.0, strip_h, strip_w, side_h))
            .child(strip(
                "right",
                (w - strip_w).max(0.0),
                strip_h,
                strip_w,
                side_h,
            ));
    }

    let shape = rounded_gradient_border_shape(border, w, h, radius);
    el().key(key_prefix.to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Rgba8;
    use rune::{Cx, Env, Runtime, col};

    struct Harness {
        prefix: String,
        border: HyprlandBorder,
        w: f32,
        h: f32,
        radius: f32,
        clicked: bool,
    }

    fn harness_view(state: &Harness, _cx: &mut Cx<Harness>) -> El {
        let content = el()
            .key("underlying-btn")
            .size(state.w.max(100.0), state.h.max(100.0))
            .on_press(|s: &mut Harness| s.clicked = true);
        col()
            .size(state.w.max(100.0), state.h.max(100.0))
            .child(content)
            .child(hyprland_border_overlay(
                &state.prefix,
                &state.border,
                state.w,
                state.h,
                state.radius,
            ))
    }

    fn rect_by_key(rt: &Runtime<Harness>, key: &str) -> Option<[f32; 4]> {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .map(|e| e.rect)
    }

    #[test]
    fn square_and_rounded_gradient_borders_render_with_expected_geometry_and_pass_through_input() {
        let gradient = HyprlandBorder::parse_gradient(
            "ff3ee0e8 ff27b2b9 ff108389 ff914208 ffc25c11 fff2751a 45deg",
            3.0,
        )
        .expect("parse multi-stop gradient");

        let mut rt = Runtime::new(
            Harness {
                prefix: "modal-hero-border".to_owned(),
                border: gradient,
                w: 560.0,
                h: 380.0,
                radius: 0.0,
                clicked: false,
            },
            harness_view,
            (600.0, 420.0),
            Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        // Square gradient border emits the container plus 4 crisp edge strips.
        let container = rect_by_key(&rt, "modal-hero-border").expect("container");
        let top = rect_by_key(&rt, "modal-hero-border-top").expect("top strip");
        let bottom = rect_by_key(&rt, "modal-hero-border-bottom").expect("bottom strip");
        let left = rect_by_key(&rt, "modal-hero-border-left").expect("left strip");
        let right = rect_by_key(&rt, "modal-hero-border-right").expect("right strip");

        assert!((container[2] - 560.0).abs() < 0.5 && (container[3] - 380.0).abs() < 0.5);
        assert!((top[2] - 560.0).abs() < 0.5 && (top[3] - 3.0).abs() < 0.1);
        assert!(
            (bottom[1] - 377.0).abs() < 0.5
                && (bottom[2] - 560.0).abs() < 0.5
                && (bottom[3] - 3.0).abs() < 0.1
        );
        assert!(
            (left[1] - 3.0).abs() < 0.5
                && (left[2] - 3.0).abs() < 0.1
                && (left[3] - 374.0).abs() < 0.5
        );
        assert!(
            (right[0] - 557.0).abs() < 0.5
                && (right[1] - 3.0).abs() < 0.5
                && (right[2] - 3.0).abs() < 0.1
                && (right[3] - 374.0).abs() < 0.5
        );

        // Overlay must stay inert so clicks pass through to underlying content.
        rt.pointer_down(280.0, 190.0);
        rt.pointer_up(280.0, 190.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.clicked);

        // Positive radius switches to the smooth rounded gradient Shape (no 4 square strips).
        rt.update(|s, _| s.radius = 12.0);
        rt.frame(1.0 / 60.0);
        let rounded = rect_by_key(&rt, "modal-hero-border").expect("rounded container");
        assert!((rounded[2] - 560.0).abs() < 0.5 && (rounded[3] - 380.0).abs() < 0.5);
        assert!(rect_by_key(&rt, "modal-hero-border-top").is_none());
        assert!(rect_by_key(&rt, "modal-hero-border-bottom").is_none());
        assert!(rect_by_key(&rt, "modal-hero-border-left").is_none());
        assert!(rect_by_key(&rt, "modal-hero-border-right").is_none());
    }

    #[test]
    fn non_finite_and_zero_dimensions_return_inert_empty_overlay_safely() {
        let gradient =
            HyprlandBorder::parse_gradient("#3ee0e8 #f2751a 45deg", 2.0).expect("parse gradient");
        let zero_width_border = HyprlandBorder {
            colors: gradient.colors.clone(),
            angle_deg: 45.0,
            width: 0.0,
        };
        let nan_width_border = HyprlandBorder {
            colors: gradient.colors.clone(),
            angle_deg: 45.0,
            width: f32::NAN,
        };

        let cases = [
            (gradient.clone(), 0.0, 200.0, 12.0),
            (gradient.clone(), 200.0, 0.0, 12.0),
            (gradient.clone(), -10.0, 200.0, 0.0),
            (gradient.clone(), f32::NAN, 200.0, 12.0),
            (gradient.clone(), 200.0, f32::INFINITY, 12.0),
            (zero_width_border, 200.0, 200.0, 12.0),
            (nan_width_border, 200.0, 200.0, 12.0),
        ];

        for (border, w, h, radius) in cases {
            let mut rt = Runtime::new(
                Harness {
                    prefix: "guard-border".to_owned(),
                    border,
                    w,
                    h,
                    radius,
                    clicked: false,
                },
                harness_view,
                (300.0, 300.0),
                Env::new(false, 1.0),
            );
            rt.frame(1.0 / 60.0);

            let rect = rect_by_key(&rt, "guard-border").expect("empty guard element present");
            assert!(
                rect[2].abs() < 0.5 && rect[3].abs() < 0.5,
                "expected empty overlay for ({w}, {h}), got {rect:?}"
            );
            assert!(rect_by_key(&rt, "guard-border-top").is_none());
        }

        // Non-finite radius falls back to crisp square corners (radius = 0.0) without panicking.
        let mut rt = Runtime::new(
            Harness {
                prefix: "nan-radius-border".to_owned(),
                border: gradient,
                w: 240.0,
                h: 160.0,
                radius: f32::NAN,
                clicked: false,
            },
            harness_view,
            (300.0, 300.0),
            Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);
        assert!(rect_by_key(&rt, "nan-radius-border-top").is_some());
        assert!(rect_by_key(&rt, "nan-radius-border-right").is_some());
    }

    #[test]
    fn solid_border_uses_single_overlay_while_gradient_uses_strips_or_shape() {
        let solid = HyprlandBorder::solid(Rgba8::rgb(0x88, 0xc0, 0xd0), 2.0);
        assert!(!solid.is_gradient());

        let mut rt = Runtime::new(
            Harness {
                prefix: "solid-or-grad".to_owned(),
                border: solid,
                w: 320.0,
                h: 180.0,
                radius: 0.0,
                clicked: false,
            },
            harness_view,
            (400.0, 240.0),
            Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        // Solid border renders as a single keyed overlay without 4 gradient edge strips, even at radius = 0.
        let solid_rect = rect_by_key(&rt, "solid-or-grad").expect("solid overlay");
        assert!((solid_rect[2] - 320.0).abs() < 0.5 && (solid_rect[3] - 180.0).abs() < 0.5);
        assert!(rect_by_key(&rt, "solid-or-grad-top").is_none());

        // Switching to a multi-stop gradient at radius = 0 switches to the 4 crisp edge strips.
        rt.update(|s, _| {
            s.border = HyprlandBorder::parse_gradient("#88c0d0 #5e81ac 45deg", 2.0)
                .expect("parse gradient");
        });
        rt.frame(1.0 / 60.0);
        assert!(rect_by_key(&rt, "solid-or-grad").is_some());
        assert!(rect_by_key(&rt, "solid-or-grad-top").is_some());
        assert!(rect_by_key(&rt, "solid-or-grad-bottom").is_some());
        assert!(rect_by_key(&rt, "solid-or-grad-left").is_some());
        assert!(rect_by_key(&rt, "solid-or-grad-right").is_some());
    }
}
