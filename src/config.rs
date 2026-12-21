use anyhow::Result;
use nix::unistd::User;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    TouchbarIdle,
    DesktopScreensaver,
}

impl Default for TriggerMode {
    fn default() -> Self {
        Self::TouchbarIdle
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMode {
    Theme,
    Ttfx,
}

impl Default for ColorMode {
    fn default() -> Self {
        Self::Theme
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RotationOverride {
    Auto,
    RightUp,
    LeftUp,
    Normal,
    UpsideDown,
}

impl Default for RotationOverride {
    fn default() -> Self {
        Self::Auto
    }
}

pub const MIN_SCREENSAVER_FPS: u32 = 10;
pub const DEFAULT_SCREENSAVER_FPS: u32 = 15;
pub const MAX_SAFE_SCREENSAVER_FPS: u32 = 20;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Optional explicit user; if omitted, auto-detects the active seat0 session user.
    pub user: Option<String>,
    pub trigger: TriggerMode,
    pub screensaver_timeout_sec: u64,
    pub off_timeout_sec: u64,
    pub active_brightness: u8,
    pub screensaver_brightness: u8,
    pub color_mode: ColorMode,
    pub hold_between_effects_sec: f64,
    pub screensaver_fps: u32,
    /// Optional override; if omitted, auto-detects from Touch Bar width (2170px -> true, 2008px -> false).
    pub show_escape: Option<bool>,
    pub fn_layer_default: bool,
    pub swallow_wake_tap: bool,
    pub rotation: RotationOverride,
    pub font_family: Option<String>,
    pub screensaver_text_path: Option<PathBuf>,
    pub theme_colors_path: Option<PathBuf>,
    pub effects: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            user: None,
            trigger: TriggerMode::TouchbarIdle,
            screensaver_timeout_sec: 15,
            off_timeout_sec: 300,
            active_brightness: 2,
            screensaver_brightness: 1,
            color_mode: ColorMode::Theme,
            hold_between_effects_sec: 2.5,
            screensaver_fps: DEFAULT_SCREENSAVER_FPS,
            show_escape: None,
            fn_layer_default: false,
            swallow_wake_tap: true,
            rotation: RotationOverride::Auto,
            font_family: None,
            screensaver_text_path: None,
            theme_colors_path: None,
            effects: vec![
                "beams",
                "waves",
                "wipe",
                "sweep",
                "laseretch",
                "decrypt",
                "matrix",
                "rain",
                "burn",
                "colorshift",
                "highlight",
                "middleout",
                "slice",
                "slide",
                "pour",
                "synthgrid",
                "vhstape",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUser {
    pub username: String,
    pub home: PathBuf,
}

impl ResolvedUser {
    pub fn detect(override_user: Option<&str>) -> Option<Self> {
        if let Some(name) = override_user.filter(|s| !s.trim().is_empty()) {
            return Self::from_username(name);
        }
        if let Some(name) = detect_active_seat0_user() {
            if let Some(u) = Self::from_username(&name) {
                return Some(u);
            }
        }
        for env_key in ["SUDO_USER", "USER"] {
            if let Ok(name) = std::env::var(env_key) {
                if !name.is_empty() && name != "root" {
                    if let Some(u) = Self::from_username(&name) {
                        return Some(u);
                    }
                }
            }
        }
        None
    }

    fn from_username(name: &str) -> Option<Self> {
        if let Ok(Some(u)) = User::from_name(name) {
            return Some(Self {
                username: name.to_string(),
                home: u.dir,
            });
        }
        let fallback = PathBuf::from(format!("/home/{name}"));
        if fallback.exists() {
            Some(Self {
                username: name.to_string(),
                home: fallback,
            })
        } else {
            None
        }
    }

    pub fn default_config_path(&self) -> PathBuf {
        self.home.join(".config/omarchy-touchbar/config.toml")
    }
}

/// Inspect systemd-logind session files to locate the active desktop user on seat0.
pub fn detect_active_seat0_user() -> Option<String> {
    let entries = fs::read_dir("/run/systemd/sessions").ok()?;
    let mut fallback: Option<String> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let mut seat = None;
        let mut user = None;
        let mut state = None;
        let mut class = None;
        for line in content.lines() {
            if let Some(v) = line.strip_prefix("SEAT=") {
                seat = Some(v.trim());
            } else if let Some(v) = line.strip_prefix("USER=") {
                user = Some(v.trim());
            } else if let Some(v) = line.strip_prefix("STATE=") {
                state = Some(v.trim());
            } else if let Some(v) = line.strip_prefix("CLASS=") {
                class = Some(v.trim());
            }
        }
        if seat == Some("seat0") {
            if let Some(u) = user {
                if u != "root" && class != Some("greeter") {
                    if state == Some("active") {
                        return Some(u.to_string());
                    }
                    if fallback.is_none() {
                        fallback = Some(u.to_string());
                    }
                }
            }
        }
    }

    fallback
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&text)?;
        Ok(cfg)
    }

    pub fn effective_show_escape(&self, logical_width: u32) -> bool {
        // 2170px Touch Bars (2016–2019 MBPs) lack a physical Esc key;
        // 2008px Touch Bars (MacBookPro16,1 / 16,2) have a physical Esc key.
        self.show_escape.unwrap_or(logical_width >= 2100)
    }

    pub fn effective_screensaver_fps(&self) -> u32 {
        self.screensaver_fps
            .clamp(MIN_SCREENSAVER_FPS, MAX_SAFE_SCREENSAVER_FPS)
    }

    pub fn resolved_user(&self) -> Option<ResolvedUser> {
        ResolvedUser::detect(self.user.as_deref())
    }

    pub fn screensaver_text_file(&self, user: Option<&ResolvedUser>) -> PathBuf {
        if let Some(p) = &self.screensaver_text_path {
            return p.clone();
        }
        if let Some(u) = user {
            let user_path = u.home.join(".config/omarchy/branding/screensaver.txt");
            if user_path.exists() {
                return user_path;
            }
        }
        PathBuf::from("/usr/share/omarchy/branding/screensaver.txt")
    }

    pub fn theme_colors_file(&self, user: Option<&ResolvedUser>) -> PathBuf {
        if let Some(p) = &self.theme_colors_path {
            return p.clone();
        }
        if let Some(u) = user {
            return u
                .home
                .join(".local/state/omarchy/current/theme/colors.toml");
        }
        PathBuf::from("/usr/share/omarchy/themes/tokyo-night/colors.toml")
    }

    pub fn font_name(&self, user: Option<&ResolvedUser>) -> String {
        if let Some(f) = &self.font_family {
            if !f.trim().is_empty() {
                return f.clone();
            }
        }
        if let Some(u) = user {
            let font_file = u.home.join(".local/state/omarchy/current/font.name");
            if let Ok(name) = fs::read_to_string(font_file) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        "JetBrainsMono Nerd Font".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_escape_detects_2008_vs_2170() {
        let cfg = Config::default();
        assert!(!cfg.effective_show_escape(2008));
        assert!(cfg.effective_show_escape(2170));

        let forced = Config {
            show_escape: Some(true),
            ..Default::default()
        };
        assert!(forced.effective_show_escape(2008));
    }

    #[test]
    fn parses_partial_toml() {
        let cfg: Config = toml::from_str(
            r#"
            trigger = "desktop_screensaver"
            screensaver_timeout_sec = 30
            color_mode = "ttfx"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.trigger, TriggerMode::DesktopScreensaver);
        assert_eq!(cfg.screensaver_timeout_sec, 30);
        assert_eq!(cfg.color_mode, ColorMode::Ttfx);
        assert_eq!(cfg.off_timeout_sec, 300);
        assert_eq!(cfg.active_brightness, 2);
        assert_eq!(cfg.screensaver_brightness, 1);
        assert_eq!(cfg.screensaver_fps, DEFAULT_SCREENSAVER_FPS);
    }

    #[test]
    fn clamps_unsafe_screensaver_fps() {
        let high = Config {
            screensaver_fps: 60,
            ..Default::default()
        };
        assert_eq!(high.effective_screensaver_fps(), MAX_SAFE_SCREENSAVER_FPS);

        let low = Config {
            screensaver_fps: 1,
            ..Default::default()
        };
        assert_eq!(low.effective_screensaver_fps(), MIN_SCREENSAVER_FPS);
    }
}
