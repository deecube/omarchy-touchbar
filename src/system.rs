use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify, WatchDescriptor};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::io::{AsFd, AsRawFd, RawFd};
use std::path::{Path, PathBuf};

pub struct Backlight {
    brightness_path: Option<PathBuf>,
    max_brightness: u8,
    last_written: Option<u8>,
}

impl Backlight {
    pub fn open() -> Self {
        let dir = find_backlight_dir();
        let (brightness_path, max_brightness) = if let Some(d) = dir {
            let max = fs::read_to_string(d.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<u8>().ok())
                .unwrap_or(2);
            (Some(d.join("brightness")), max)
        } else {
            (None, 2)
        };
        Self {
            brightness_path,
            max_brightness,
            last_written: None,
        }
    }

    pub fn set(&mut self, level: u8) {
        let Some(path) = &self.brightness_path else {
            return;
        };
        let clamped = level.min(self.max_brightness);
        if self.last_written == Some(clamped) {
            return;
        }
        if let Err(err) = fs::write(path, format!("{clamped}\n")) {
            eprintln!(
                "omarchy-touchbar: failed to write brightness {clamped} to {}: {err}",
                path.display()
            );
        } else {
            self.last_written = Some(clamped);
        }
    }
}

fn find_backlight_dir() -> Option<PathBuf> {
    let preferred = Path::new("/sys/class/backlight/appletb_backlight");
    if preferred.exists() {
        return Some(preferred.to_path_buf());
    }
    let entries = fs::read_dir("/sys/class/backlight").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.contains("appletb") || name.contains("touchbar") || name.contains("dfr") {
            return Some(entry.path());
        }
    }
    None
}

/// Fast `/proc` scan to check lock & desktop screensaver state.
pub struct ProcessFlags {
    pub hyprlock_running: bool,
    pub omarchy_screensaver_running: bool,
}

pub fn scan_processes() -> ProcessFlags {
    let mut flags = ProcessFlags {
        hyprlock_running: false,
        omarchy_screensaver_running: false,
    };

    let Ok(entries) = fs::read_dir("/proc") else {
        return flags;
    };

    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(s) = fname.to_str() else { continue };
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let comm_path = entry.path().join("comm");
        if let Ok(comm) = fs::read_to_string(comm_path) {
            match comm.trim() {
                "hyprlock" => flags.hyprlock_running = true,
                "omarchy-screens" | "omarchy-screensaver" => {
                    flags.omarchy_screensaver_running = true;
                }
                _ => {}
            }
        }
        if flags.hyprlock_running && flags.omarchy_screensaver_running {
            break;
        }
    }

    flags
}

pub fn is_session_locked() -> bool {
    let Ok(entries) = fs::read_dir("/run/systemd/sessions") else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Ok(content) = fs::read_to_string(&path) {
                let is_seat0 = content.lines().any(|l| l == "SEAT=seat0");
                let is_locked = content.lines().any(|l| l == "LOCKED=1");
                if is_seat0 && is_locked {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchTarget {
    ConfigFile(PathBuf),
    SessionsDir(PathBuf),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WatchEvents {
    pub config_or_theme_changed: bool,
    pub sessions_changed: bool,
}

#[derive(Debug, Clone)]
struct DirWatchRule {
    watch_sessions: bool,
    /// Specific filenames of interest inside this directory; if `watch_any_config` is true
    /// (because we fell back to a higher ancestor dir), any entry creation triggers a rearm.
    config_filenames: Vec<OsString>,
    watch_any_config: bool,
}

/// Event-driven Linux inotify watcher over config, theme, branding, and logind session dirs.
/// Filters filenames and avoids unnecessary watch re-creation to prevent reload storms.
pub struct PathWatcher {
    inotify: Option<Inotify>,
    targets: Vec<WatchTarget>,
    rules_by_wd: HashMap<WatchDescriptor, DirWatchRule>,
}

impl PathWatcher {
    pub fn new(targets: Vec<WatchTarget>) -> Self {
        let mut w = Self {
            inotify: None,
            targets,
            rules_by_wd: HashMap::new(),
        };
        w.rearm();
        w
    }

    pub fn set_targets(&mut self, targets: Vec<WatchTarget>) {
        if self.targets != targets {
            self.targets = targets;
            self.rearm();
        }
    }

    pub fn rearm(&mut self) {
        self.rules_by_wd.clear();
        let Ok(ino) = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC) else {
            self.inotify = None;
            return;
        };

        let mut rules_by_dir: HashMap<PathBuf, DirWatchRule> = HashMap::new();

        for target in &self.targets {
            match target {
                WatchTarget::SessionsDir(dir) => {
                    if let Some(existing) = nearest_existing_dir(dir) {
                        let entry = rules_by_dir.entry(existing).or_insert_with(|| DirWatchRule {
                            watch_sessions: false,
                            config_filenames: Vec::new(),
                            watch_any_config: false,
                        });
                        entry.watch_sessions = true;
                    }
                }
                WatchTarget::ConfigFile(file_path) => {
                    let exact_parent = file_path.parent();
                    let Some(existing) = nearest_existing_dir(file_path) else {
                        continue;
                    };
                    let is_exact_parent = exact_parent == Some(existing.as_path());
                    let entry = rules_by_dir.entry(existing).or_insert_with(|| DirWatchRule {
                        watch_sessions: false,
                        config_filenames: Vec::new(),
                        watch_any_config: false,
                    });
                    if is_exact_parent {
                        if let Some(fname) = file_path.file_name() {
                            let os = fname.to_os_string();
                            if !entry.config_filenames.contains(&os) {
                                entry.config_filenames.push(os);
                            }
                        } else {
                            entry.watch_any_config = true;
                        }
                    } else {
                        // Parent dir doesn't exist yet; watch the ancestor until it appears
                        entry.watch_any_config = true;
                    }
                }
            }
        }

        let mask = AddWatchFlags::IN_CLOSE_WRITE
            | AddWatchFlags::IN_MOVED_TO
            | AddWatchFlags::IN_CREATE
            | AddWatchFlags::IN_DELETE
            | AddWatchFlags::IN_DELETE_SELF
            | AddWatchFlags::IN_MOVE_SELF;

        for (dir, rule) in rules_by_dir {
            if let Ok(wd) = ino.add_watch(&dir, mask) {
                self.rules_by_wd.insert(wd, rule);
            }
        }
        self.inotify = Some(ino);
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.inotify.as_ref().map(|i| i.as_fd().as_raw_fd())
    }

    /// Drain pending inotify events, filtering by watched filenames and only rearming
    /// when a watched directory itself was replaced or removed.
    pub fn drain(&mut self) -> WatchEvents {
        let mut out = WatchEvents::default();
        let mut need_rearm = false;

        if let Some(ino) = &self.inotify {
            while let Ok(events) = ino.read_events() {
                if events.is_empty() {
                    break;
                }
                for ev in events {
                    if ev.mask.intersects(
                        AddWatchFlags::IN_DELETE_SELF
                            | AddWatchFlags::IN_MOVE_SELF
                            | AddWatchFlags::IN_IGNORED,
                    ) {
                        need_rearm = true;
                    }
                    let Some(rule) = self.rules_by_wd.get(&ev.wd) else {
                        continue;
                    };
                    if rule.watch_sessions {
                        out.sessions_changed = true;
                    }
                    if rule.watch_any_config {
                        out.config_or_theme_changed = true;
                        need_rearm = true;
                    } else if let Some(name) = &ev.name {
                        if rule.config_filenames.iter().any(|f| f == name) {
                            out.config_or_theme_changed = true;
                        }
                    }
                }
            }
        }

        if need_rearm {
            self.rearm();
        }
        out
    }
}

fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut cur = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };
    while let Some(p) = cur {
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
        cur = p.parent();
    }
    None
}
