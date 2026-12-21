use serde::Deserialize;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };

    pub fn from_hex(s: &str) -> Option<Self> {
        let hex = s.trim().trim_start_matches('#');
        if hex.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    pub fn as_f64(self) -> (f64, f64, f64) {
        (
            self.r as f64 / 255.0,
            self.g as f64 / 255.0,
            self.b as f64 / 255.0,
        )
    }

    pub fn lerp(self, other: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            ((a as f64) * (1.0 - t) + (b as f64) * t).round().clamp(0.0, 255.0) as u8
        };
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
        }
    }

    pub fn scale(self, factor: f64) -> Self {
        let f = factor.clamp(0.0, 1.0);
        Self {
            r: ((self.r as f64) * f).round().clamp(0.0, 255.0) as u8,
            g: ((self.g as f64) * f).round().clamp(0.0, 255.0) as u8,
            b: ((self.b as f64) * f).round().clamp(0.0, 255.0) as u8,
        }
    }

    pub fn luma(self) -> f64 {
        (0.2126 * self.r as f64 + 0.7152 * self.g as f64 + 0.0722 * self.b as f64) / 255.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub accent: Rgb,
    pub key_bg: Rgb,
    pub key_border: Rgb,
    pub key_fg: Rgb,
    pub key_active_bg: Rgb,
    pub key_active_fg: Rgb,
    pub muted_fg: Rgb,
    pub gradient_stops: [Rgb; 4],
}

#[derive(Debug, Default, Deserialize)]
struct RawColors {
    accent: Option<String>,
    selection: Option<String>,
    muted: Option<String>,
    background: Option<String>,
    lighter_background: Option<String>,
    foreground: Option<String>,
    dark_foreground: Option<String>,
    green: Option<String>,
    cyan: Option<String>,
    blue: Option<String>,
    magenta: Option<String>,
    yellow: Option<String>,
}

impl Default for Theme {
    fn default() -> Self {
        let accent = Rgb { r: 0x82, g: 0xfb, b: 0x9c };
        let cyan = Rgb { r: 0x7c, g: 0xf8, b: 0xf7 };
        let green = Rgb { r: 0x4f, g: 0xe8, b: 0x8f };
        let fg = Rgb { r: 0xdd, g: 0xf7, b: 0xff };
        Self {
            accent,
            key_bg: Rgb { r: 0x15, g: 0x18, b: 0x28 },
            key_border: Rgb { r: 0x2d, g: 0x34, b: 0x50 },
            key_fg: fg,
            key_active_bg: accent,
            key_active_fg: Rgb { r: 0x06, g: 0x06, b: 0x0c },
            muted_fg: Rgb { r: 0x6a, g: 0x6e, b: 0x95 },
            gradient_stops: [green, accent, cyan, fg],
        }
    }
}

impl Theme {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(raw) = toml::from_str::<RawColors>(&text) else {
            return Self::default();
        };

        let def = Self::default();
        let parse = |opt: Option<String>, fallback: Rgb| -> Rgb {
            opt.as_deref().and_then(Rgb::from_hex).unwrap_or(fallback)
        };

        let accent = parse(raw.accent, def.accent);
        let bg = parse(raw.background, Rgb { r: 0x0b, g: 0x0c, b: 0x16 });
        let lighter_bg = parse(raw.lighter_background, def.key_bg);
        let selection = parse(raw.selection, lighter_bg);
        let muted = parse(raw.muted, def.key_border);
        let fg = parse(raw.foreground, def.key_fg);
        let dark_fg = parse(raw.dark_foreground, def.muted_fg);

        let green = parse(raw.green, accent);
        let cyan = parse(raw.cyan, accent);
        let blue = parse(raw.blue, cyan);
        let magenta = parse(raw.magenta, blue);
        let _yellow = parse(raw.yellow, accent);

        // Keep key caps readable and OLED-friendly (subtle dark surface with crisp border)
        let key_bg = if lighter_bg.luma() > 0.6 {
            // Light theme: still keep Touch Bar sleek dark-tinted so OLED contrast shines
            bg.lerp(Rgb::BLACK, 0.78)
        } else {
            lighter_bg.lerp(selection, 0.35)
        };

        let key_fg = if key_bg.luma() < 0.45 && fg.luma() < 0.45 {
            Rgb { r: 0xee, g: 0xf2, b: 0xf8 }
        } else {
            fg
        };

        let key_active_fg = if accent.luma() > 0.45 {
            Rgb { r: 0x08, g: 0x09, b: 0x10 }
        } else {
            Rgb { r: 0xff, g: 0xff, b: 0xff }
        };

        Self {
            accent,
            key_bg,
            key_border: muted.lerp(accent, 0.12),
            key_fg,
            key_active_bg: accent,
            key_active_fg,
            muted_fg: dark_fg,
            gradient_stops: [
                green.lerp(accent, 0.35),
                accent,
                cyan.lerp(magenta, 0.25),
                key_fg,
            ],
        }
    }

    /// Map an arbitrary ttfx RGB color into the active Omarchy theme palette
    /// while preserving relative brightness and horizontal gradient nuance.
    pub fn remap_ttfx_color(&self, src: Rgb, x_norm: f64) -> Rgb {
        let luma = src.luma();
        if luma < 0.03 {
            return Rgb::BLACK;
        }
        // Blend source hue influence with horizontal gradient position across theme stops
        let hue_bias = ((src.b as f64 - src.r as f64) / 255.0) * 0.25;
        let t = (x_norm + hue_bias).clamp(0.0, 1.0);
        let base = if t < 0.33 {
            self.gradient_stops[0].lerp(self.gradient_stops[1], t / 0.33)
        } else if t < 0.66 {
            self.gradient_stops[1].lerp(self.gradient_stops[2], (t - 0.33) / 0.33)
        } else {
            self.gradient_stops[2].lerp(self.gradient_stops[3], (t - 0.66) / 0.34)
        };
        // Keep bright beam highlights luminous while letting dark trails fade smoothly to OLED black
        let intensity = (luma.powf(0.75) * 1.15).clamp(0.0, 1.0);
        base.scale(intensity)
    }
}
