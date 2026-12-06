//! Hyprland active border parsing and live IPC querying.
//!
//! Reads `general:col.active_border` and `general:border_size` directly from Hyprland's local
//! Unix IPC socket (`$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`) without
//! spawning `hyprctl`, and parses both Hyprland's live gradient syntax (`AARRGGBB ... 45deg`)
//! and Omarchy theme syntax (`#rrggbb`, `rgb(...)`, `rgba(...)`, `0xAARRGGBB`, `<angle>deg`).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use rune::Color;
use serde::Deserialize;

use crate::color::Rgba8;

/// Minimum rendered Hyprland border thickness in logical points when enabled.
pub const MIN_HYPRLAND_BORDER_WIDTH: f32 = 1.0;
/// Maximum rendered Hyprland border thickness in logical points.
pub const MAX_HYPRLAND_BORDER_WIDTH: f32 = 8.0;
/// Maximum color stops supported by Rune's linear gradient shader.
const MAX_GRADIENT_STOPS: usize = 16;
const HYPRLAND_SOCKET_TIMEOUT: Duration = Duration::from_millis(100);

/// Resolved Hyprland active window border style (solid color or angled multi-stop gradient).
#[derive(Clone, Debug, PartialEq)]
pub struct HyprlandBorder {
    /// One or more color stops (`1` = solid border, `2..=16` = linear gradient across the panel).
    pub colors: Vec<Rgba8>,
    /// Gradient angle in degrees using Hyprland/Omarchy convention (`0` = left-to-right,
    /// `45` = top-left to bottom-right, `90` = top-to-bottom).
    pub angle_deg: f32,
    /// Border thickness in logical points (`1.0..=8.0`).
    pub width: f32,
}

impl HyprlandBorder {
    /// Creates a solid-color border with clamped width.
    #[must_use]
    pub fn solid(color: Rgba8, width: f32) -> Self {
        Self {
            colors: vec![color],
            angle_deg: 0.0,
            width: clamp_border_width(width),
        }
    }

    /// Parses a Hyprland or Omarchy border color/gradient string such as:
    /// - `"#3ee0e8 #27b2b9 #108389 #914208 #c25c11 #f2751a 45deg"`
    /// - `"ff3ee0e8 ff27b2b9 fff2751a 45deg"`
    /// - `"rgba(26a269ee) rgba(2ec27eee) 45deg"`
    /// - `"rgb(33ccff)"`
    #[must_use]
    pub fn parse_gradient(raw: &str, width: f32) -> Option<Self> {
        let mut colors = Vec::new();
        let mut angle_deg = 0.0_f32;

        for token in raw.split_whitespace() {
            if let Some(deg_str) = token
                .strip_suffix("deg")
                .or_else(|| token.strip_suffix("DEG"))
                && let Ok(parsed) = deg_str.parse::<f32>()
                && parsed.is_finite()
            {
                angle_deg = parsed;
                continue;
            }
            if let Some(color) = parse_hyprland_color(token)
                && colors.len() < MAX_GRADIENT_STOPS
            {
                colors.push(color);
            }
        }

        if colors.is_empty() {
            return None;
        }

        Some(Self {
            colors,
            angle_deg,
            width: clamp_border_width(width),
        })
    }

    /// Returns a copy with an updated, clamped width.
    #[must_use]
    pub fn with_width(mut self, width: f32) -> Self {
        self.width = clamp_border_width(width);
        self
    }

    /// True when this border uses a multi-stop gradient rather than a single solid color.
    #[must_use]
    pub fn is_gradient(&self) -> bool {
        self.colors.len() > 1
    }

    /// Primary solid color (first stop, or opaque white if empty).
    #[must_use]
    pub fn solid_color(&self) -> Color {
        self.colors.first().copied().unwrap_or(Rgba8::WHITE).color()
    }

    /// Converts Hyprland/Omarchy gradient degrees (`0deg` = left-to-right, `45deg` = top-left to
    /// bottom-right) into Rune's CSS linear-gradient radians (`0` = bottom-to-top, `PI/2` =
    /// left-to-right, `PI` = top-to-bottom).
    #[must_use]
    pub fn css_angle_radians(&self) -> f32 {
        (self.angle_deg + 90.0).to_radians()
    }

    /// Evenly spaced `(position, Color)` stops ready for `rune::El::linear_gradient`.
    #[must_use]
    pub fn rune_stops(&self) -> Vec<(f32, Color)> {
        let len = self.colors.len();
        if len <= 1 {
            let c = self.solid_color();
            return vec![(0.0, c), (1.0, c)];
        }
        let denom = (len - 1) as f32;
        self.colors
            .iter()
            .enumerate()
            .map(|(idx, rgba)| (idx as f32 / denom, rgba.color()))
            .collect()
    }

    /// Samples the border gradient at local point `(x, y)` inside a box of size `(w, h)`,
    /// matching Rune's linear-gradient shader interpolation.
    #[must_use]
    pub fn sample_color(&self, x: f32, y: f32, w: f32, h: f32) -> Color {
        let len = self.colors.len();
        if len <= 1 {
            return self.solid_color();
        }
        let (sin, cos) = self.css_angle_radians().sin_cos();
        let (dx, dy) = (sin, -cos);
        let span = (dx.abs() * w + dy.abs() * h).max(1e-3);
        let t = (0.5 + ((x - w * 0.5) * dx + (y - h * 0.5) * dy) / span).clamp(0.0, 1.0);

        let scaled = t * (len - 1) as f32;
        let idx = (scaled.floor() as usize).min(len - 2);
        let frac = (scaled - idx as f32).clamp(0.0, 1.0);
        let a = self.colors[idx].color();
        let b = self.colors[idx + 1].color();
        Color {
            r: a.r + (b.r - a.r) * frac,
            g: a.g + (b.g - a.g) * frac,
            b: a.b + (b.b - a.b) * frac,
            a: a.a + (b.a - a.a) * frac,
        }
    }
}

/// Raw active border snapshot queried from Hyprland's local IPC socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveHyprlandBorder {
    /// Raw `gradient` string from `j/getoption general:col.active_border`.
    pub gradient: Option<String>,
    /// Raw `int` AARRGGBB color when Hyprland reports a scalar color option.
    pub int_color: Option<u32>,
    /// Raw `int` width from `j/getoption general:border_size`.
    pub border_size: Option<u16>,
}

impl LiveHyprlandBorder {
    /// Resolves this live Hyprland IPC snapshot into a [`HyprlandBorder`], using `fallback`
    /// when a field is absent.
    #[must_use]
    pub fn resolve(&self, fallback: Option<&HyprlandBorder>) -> Option<HyprlandBorder> {
        let width = self
            .border_size
            .map(f32::from)
            .or_else(|| fallback.map(|b| b.width))
            .unwrap_or(MIN_HYPRLAND_BORDER_WIDTH);

        if let Some(raw) = self.gradient.as_deref()
            && let Some(border) = HyprlandBorder::parse_gradient(raw, width)
        {
            return Some(border);
        }
        if let Some(argb) = self.int_color {
            return Some(HyprlandBorder::solid(rgba_from_argb_u32(argb), width));
        }
        fallback.cloned().map(|b| b.with_width(width))
    }
}

#[derive(Deserialize)]
struct HyprOptionJson {
    gradient: Option<String>,
    int: Option<i64>,
}

/// Queries live Hyprland border options directly over Hyprland's Unix IPC socket.
///
/// Returns `None` when not running under Hyprland (e.g. headless tests where
/// `XDG_RUNTIME_DIR` or `HYPRLAND_INSTANCE_SIGNATURE` is unset).
#[must_use]
pub fn read_live_hyprland_border_raw() -> Option<LiveHyprlandBorder> {
    let sock_path = hyprland_socket_path()?;
    if !sock_path.exists() {
        return None;
    }

    let active_json = query_hyprland_socket(&sock_path, "j/getoption general:col.active_border");
    let size_json = query_hyprland_socket(&sock_path, "j/getoption general:border_size");

    let active = active_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<HyprOptionJson>(raw).ok());
    let size = size_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<HyprOptionJson>(raw).ok());

    let gradient = active
        .as_ref()
        .and_then(|opt| opt.gradient.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let int_color = if gradient.is_none() {
        active
            .as_ref()
            .and_then(|opt| opt.int)
            .and_then(|v| u32::try_from(v).ok())
    } else {
        None
    };
    let border_size = size
        .as_ref()
        .and_then(|opt| opt.int)
        .map(|v| v.clamp(0, i64::from(u16::MAX)) as u16);

    if gradient.is_none() && int_color.is_none() && border_size.is_none() {
        return None;
    }

    Some(LiveHyprlandBorder {
        gradient,
        int_color,
        border_size,
    })
}

fn hyprland_socket_path() -> Option<PathBuf> {
    let sig = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").filter(|v| !v.is_empty())?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(runtime)
            .join("hypr")
            .join(sig)
            .join(".socket.sock"),
    )
}

fn query_hyprland_socket(path: &std::path::Path, command: &str) -> Option<String> {
    let mut stream = UnixStream::connect(path).ok()?;
    let _ = stream.set_read_timeout(Some(HYPRLAND_SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HYPRLAND_SOCKET_TIMEOUT));
    stream.write_all(command.as_bytes()).ok()?;
    let mut out = String::new();
    stream.read_to_string(&mut out).ok()?;
    Some(out)
}

const fn clamp_border_width(width: f32) -> f32 {
    if !width.is_finite() || width < MIN_HYPRLAND_BORDER_WIDTH {
        MIN_HYPRLAND_BORDER_WIDTH
    } else if width > MAX_HYPRLAND_BORDER_WIDTH {
        MAX_HYPRLAND_BORDER_WIDTH
    } else {
        width
    }
}

const fn rgba_from_argb_u32(argb: u32) -> Rgba8 {
    let a = ((argb >> 24) & 0xff) as u8;
    let r = ((argb >> 16) & 0xff) as u8;
    let g = ((argb >> 8) & 0xff) as u8;
    let b = (argb & 0xff) as u8;
    Rgba8::rgba(r, g, b, a)
}

/// Parses a single color token from Hyprland IPC or Omarchy theme files.
///
/// Supported forms:
/// - `#rgb`, `#rrggbb`, `#rrggbbaa`
/// - `rgb(rrggbb)` / `rgba(rrggbbaa)`
/// - `rgb(r,g,b)` / `rgba(r,g,b,a)`
/// - `0xAARRGGBB` or bare 8-hex-digit `AARRGGBB` (Hyprland `col.active_border` format)
#[must_use]
pub fn parse_hyprland_color(raw: &str) -> Option<Rgba8> {
    let s = raw.trim().trim_matches(|c| c == ',' || c == ';');
    if s.is_empty() {
        return None;
    }
    if s.starts_with('#') {
        return Rgba8::parse_hex(s);
    }

    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
        && hex.len() == 8
        && let Ok(argb) = u32::from_str_radix(hex, 16)
    {
        return Some(rgba_from_argb_u32(argb));
    }

    if s.len() == 8
        && s.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(argb) = u32::from_str_radix(s, 16)
    {
        return Some(rgba_from_argb_u32(argb));
    }

    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return parse_rgba_inner(inner);
    }
    if let Some(inner) = lower
        .strip_prefix("rgb(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return parse_rgb_inner(inner);
    }

    None
}

fn parse_rgb_inner(inner: &str) -> Option<Rgba8> {
    let trimmed = inner.trim();
    if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
        let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
        let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
        return Some(Rgba8::rgb(r, g, b));
    }
    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    if parts.len() == 3 {
        let r = parts[0].parse::<u8>().ok()?;
        let g = parts[1].parse::<u8>().ok()?;
        let b = parts[2].parse::<u8>().ok()?;
        return Some(Rgba8::rgb(r, g, b));
    }
    None
}

fn parse_rgba_inner(inner: &str) -> Option<Rgba8> {
    let trimmed = inner.trim();
    if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
        let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
        let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
        let a = u8::from_str_radix(&trimmed[6..8], 16).ok()?;
        return Some(Rgba8::rgba(r, g, b, a));
    }
    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    if parts.len() == 4 {
        let r = parts[0].parse::<u8>().ok()?;
        let g = parts[1].parse::<u8>().ok()?;
        let b = parts[2].parse::<u8>().ok()?;
        let alpha_f = parts[3].parse::<f32>().ok()?;
        if !alpha_f.is_finite() {
            return None;
        }
        let a = (alpha_f.clamp(0.0, 1.0) * 255.0).round() as u8;
        return Some(Rgba8::rgba(r, g, b, a));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hyprctl_argb_gradient_and_angle() {
        let border = HyprlandBorder::parse_gradient(
            "ff3ee0e8 ff27b2b9 ff108389 ff914208 ffc25c11 fff2751a 45deg",
            2.0,
        )
        .expect("parse hyprctl gradient");

        assert!(border.is_gradient());
        assert_eq!(border.colors.len(), 6);
        assert_eq!(border.colors[0], Rgba8::rgb(0x3e, 0xe0, 0xe8));
        assert_eq!(border.colors[5], Rgba8::rgb(0xf2, 0x75, 0x1a));
        assert!((border.angle_deg - 45.0).abs() < 0.001);
        assert!((border.width - 2.0).abs() < 0.001);
        assert!((border.css_angle_radians().to_degrees() - 135.0).abs() < 0.001);
    }

    #[test]
    fn parses_omarchy_theme_color_formats() {
        let hex_grad = HyprlandBorder::parse_gradient("#3ee0e8 #f2751a 45deg", 1.0)
            .expect("parse hex gradient");
        assert_eq!(
            hex_grad.colors,
            vec![Rgba8::rgb(0x3e, 0xe0, 0xe8), Rgba8::rgb(0xf2, 0x75, 0x1a)]
        );

        let rgba_grad = HyprlandBorder::parse_gradient("rgba(26a269ee) rgba(2ec27eee) 45deg", 2.0)
            .expect("parse rgba gradient");
        assert_eq!(rgba_grad.colors[0], Rgba8::rgba(0x26, 0xa2, 0x69, 0xee));
        assert_eq!(rgba_grad.colors[1], Rgba8::rgba(0x2e, 0xc2, 0x7e, 0xee));

        let solid = HyprlandBorder::parse_gradient("rgb(33ccff)", 1.0).expect("parse solid rgb");
        assert!(!solid.is_gradient());
        assert_eq!(solid.colors, vec![Rgba8::rgb(0x33, 0xcc, 0xff)]);

        let hex_0x = HyprlandBorder::parse_gradient("0xee33ccff", 1.0).expect("parse 0x argb");
        assert_eq!(hex_0x.colors, vec![Rgba8::rgba(0x33, 0xcc, 0xff, 0xee)]);
    }

    #[test]
    fn samples_linear_gradient_matching_hyprland_direction() {
        let border = HyprlandBorder::parse_gradient("#ff0000 #0000ff 45deg", 2.0).expect("parse");
        // At 45deg (top-left -> bottom-right), top-left should be stop 0 (red) and bottom-right stop 1 (blue).
        let tl = border.sample_color(0.0, 0.0, 200.0, 200.0);
        let br = border.sample_color(200.0, 200.0, 200.0, 200.0);
        assert!(tl.r > 0.95 && tl.b < 0.05, "expected red at TL: {tl:?}");
        assert!(br.b > 0.95 && br.r < 0.05, "expected blue at BR: {br:?}");
    }
}
