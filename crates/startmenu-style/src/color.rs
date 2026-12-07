use rune::Color;

/// 8-bit sRGB color with alpha, matching Strata's theme storage format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    pub const BLACK: Self = Self::rgb(0, 0, 0);

    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub const fn opaque(self) -> Self {
        Self { a: 255, ..self }
    }

    /// Parses `#rgb`, `#rrggbb`, or `#rrggbbaa`.
    #[must_use]
    pub fn parse_hex(raw: &str) -> Option<Self> {
        let hex = raw.trim().strip_prefix('#')?;
        match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(Self::rgb(r, g, b))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Self::rgb(r, g, b))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some(Self::rgba(r, g, b, a))
            }
            _ => None,
        }
    }

    /// Converts sRGB channels into Rune's linear-light [`Color`].
    #[must_use]
    pub fn color(self) -> Color {
        let decode = |v: u8| {
            let c = f32::from(v) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        Color {
            r: decode(self.r),
            g: decode(self.g),
            b: decode(self.b),
            a: f32::from(self.a) / 255.0,
        }
    }
}

/// Linearly blends `a` toward `b` by `t` in `0.0..=1.0` in sRGB channel space.
#[must_use]
pub fn blend(a: Rgba8, b: Rgba8, t: f32) -> Rgba8 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        let v = f32::from(x) + (f32::from(y) - f32::from(x)) * t;
        v.round().clamp(0.0, 255.0) as u8
    };
    Rgba8 {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        a: mix(a.a, b.a),
    }
}

/// WCAG 2.1 relative luminance in `0.0..=1.0`.
#[must_use]
pub fn luminance(c: Rgba8) -> f32 {
    let lin = c.color();
    0.2126 * lin.r + 0.7152 * lin.g + 0.0722 * lin.b
}

/// WCAG 2.1 contrast ratio between two opaque colors.
#[must_use]
pub fn contrast(a: Rgba8, b: Rgba8) -> f32 {
    let (l1, l2) = (luminance(a), luminance(b));
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Nudges `color` minimally toward `pole` until `predicate` holds (or returns `pole`).
#[must_use]
pub fn toward(color: Rgba8, pole: Rgba8, predicate: impl Fn(Rgba8) -> bool) -> Rgba8 {
    if predicate(color) {
        return color;
    }
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..12 {
        let mid = 0.5 * (lo + hi);
        if predicate(blend(color, pole, mid)) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    blend(color, pole, hi)
}

/// Lifts `fg` toward `pole` until it meets `target` contrast against every surface in `surfaces`.
#[must_use]
pub fn readable(fg: Rgba8, surfaces: &[Rgba8], pole: Rgba8, target: f32) -> Rgba8 {
    toward(fg, pole, |candidate| {
        surfaces.iter().all(|&bg| contrast(candidate, bg) >= target)
    })
}
