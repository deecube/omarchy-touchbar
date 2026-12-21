use crate::config::{MAX_SAFE_SCREENSAVER_FPS, MIN_SCREENSAVER_FPS};
use std::time::{Duration, Instant};

/// Normal `appletbdrm` USB bulk transfers complete in ~3–25 ms.
/// Anything above 80 ms indicates congestion on the shared T2 VHCI bus
/// (which also carries the internal keyboard, trackpad, and T2 audio).
pub const CONGESTION_THRESHOLD: Duration = Duration::from_millis(80);

/// A single present taking >= 350 ms means USB retries or stalls are occurring.
pub const STALL_THRESHOLD: Duration = Duration::from_millis(350);

/// `appletbdrm`'s kernel bulk timeout is ~1000 ms (and multiple messages can push
/// a wedged `dirty_framebuffer` ioctl to 5–6 seconds while still returning `Ok(())`).
/// Any single present >= 1500 ms is treated as an immediate USB stall.
pub const CATASTROPHIC_STALL_THRESHOLD: Duration = Duration::from_millis(1500);

/// Number of consecutive moderate stalls before tripping the circuit breaker.
pub const MAX_CONSECUTIVE_STALLS: u32 = 2;

/// Consecutive healthy frames needed before AIMD steps adaptive FPS back up by 1.
const RECOVERY_STREAK_FRAMES: u32 = 45;

/// Escalating screensaver suspension windows when the USB health guard trips:
/// 5 min -> 30 min -> suspended until daemon restart / system resume.
const SUSPEND_STAGE_1: Duration = Duration::from_secs(300);
const SUSPEND_STAGE_2: Duration = Duration::from_secs(1800);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthAction {
    Healthy,
    Throttled {
        adaptive_fps: u32,
        elapsed: Duration,
    },
    SuspendScreensaver {
        reason: &'static str,
        elapsed: Duration,
        cooldown: Option<Duration>,
        trip_count: u32,
    },
}

/// Apple-style display cadence pacer and T2 VHCI bus health guard.
///
/// Guarantees three invariants on the shared T2 virtual USB bus:
/// 1. Animation flushes are strictly rate-limited to `1000 / adaptive_fps` ms
///    (clamped within `MIN_SCREENSAVER_FPS..=MAX_SAFE_SCREENSAVER_FPS`),
///    regardless of how `ttfx` chunks its stdout writes.
/// 2. Adaptive AIMD backoff yields USB bandwidth immediately when flush latency
///    rises above `CONGESTION_THRESHOLD`, protecting keyboard and trackpad input.
/// 3. Repeated or catastrophic USB stalls trip a circuit breaker that stops the
///    screensaver and falls back to static keys (0 idle USB traffic), making it
///    impossible to wedge `t2bce_vhci`.
pub struct DisplayPacer {
    target_fps: u32,
    adaptive_fps: u32,
    next_animation_at: Instant,
    bus_quiet_until: Instant,
    healthy_streak: u32,
    consecutive_stalls: u32,
    trip_count: u32,
    screensaver_suspended_until: Option<Instant>,
    screensaver_permanently_suspended: bool,
}

impl DisplayPacer {
    pub fn new(target_fps: u32, now: Instant) -> Self {
        let clamped = target_fps.clamp(MIN_SCREENSAVER_FPS, MAX_SAFE_SCREENSAVER_FPS);
        Self {
            target_fps: clamped,
            adaptive_fps: clamped,
            next_animation_at: now,
            bus_quiet_until: now,
            healthy_streak: 0,
            consecutive_stalls: 0,
            trip_count: 0,
            screensaver_suspended_until: None,
            screensaver_permanently_suspended: false,
        }
    }

    pub fn set_target_fps(&mut self, target_fps: u32) {
        let clamped = target_fps.clamp(MIN_SCREENSAVER_FPS, MAX_SAFE_SCREENSAVER_FPS);
        self.target_fps = clamped;
        if self.adaptive_fps > clamped {
            self.adaptive_fps = clamped;
        }
    }

    pub fn adaptive_fps(&self) -> u32 {
        self.adaptive_fps
    }

    pub fn is_screensaver_allowed(&mut self, now: Instant) -> bool {
        if self.screensaver_permanently_suspended {
            return false;
        }
        if let Some(until) = self.screensaver_suspended_until {
            if now < until {
                return false;
            }
            // Cooldown expired: allow screensaver to resume conservatively at MIN_SCREENSAVER_FPS.
            self.screensaver_suspended_until = None;
            self.adaptive_fps = MIN_SCREENSAVER_FPS;
            self.consecutive_stalls = 0;
            self.healthy_streak = 0;
        }
        true
    }

    pub fn can_present_animation(&self, now: Instant) -> bool {
        now >= self.next_animation_at && now >= self.bus_quiet_until
    }

    pub fn can_present_urgent(&self, now: Instant) -> bool {
        now >= self.bus_quiet_until
    }

    pub fn time_until_animation_slot(&self, now: Instant) -> Duration {
        let target = self.next_animation_at.max(self.bus_quiet_until);
        target.saturating_duration_since(now)
    }

    pub fn time_until_urgent_slot(&self, now: Instant) -> Duration {
        self.bus_quiet_until.saturating_duration_since(now)
    }

    pub fn is_bus_compromised(&self) -> bool {
        self.screensaver_permanently_suspended || self.consecutive_stalls >= MAX_CONSECUTIVE_STALLS
    }

    /// Record the outcome and kernel ioctl duration of a real DRM flush.
    /// `now` should be captured *after* `display.present()` returns.
    pub fn record_present(
        &mut self,
        now: Instant,
        elapsed: Duration,
        failed: bool,
    ) -> HealthAction {
        if failed || elapsed >= CATASTROPHIC_STALL_THRESHOLD {
            let reason = if failed {
                "DRM present ioctl failed"
            } else {
                "USB flush timeout stall"
            };
            return self.trip_breaker(now, reason, elapsed, Duration::from_secs(2));
        }

        if elapsed >= STALL_THRESHOLD {
            self.consecutive_stalls += 1;
            self.healthy_streak = 0;
            self.adaptive_fps = (self.adaptive_fps / 2).max(MIN_SCREENSAVER_FPS);

            if self.consecutive_stalls >= MAX_CONSECUTIVE_STALLS {
                return self.trip_breaker(
                    now,
                    "repeated slow USB flushes",
                    elapsed,
                    Duration::from_millis(750),
                );
            }

            let backoff = (elapsed * 3).max(Duration::from_millis(500));
            self.next_animation_at = now + backoff;
            return HealthAction::Throttled {
                adaptive_fps: self.adaptive_fps,
                elapsed,
            };
        }

        if elapsed >= CONGESTION_THRESHOLD {
            self.consecutive_stalls = 0;
            self.healthy_streak = 0;
            self.adaptive_fps = self
                .adaptive_fps
                .saturating_sub(2)
                .max(MIN_SCREENSAVER_FPS);
            let frame_interval = self.frame_interval();
            let paced = frame_interval.max(elapsed * 2);
            self.next_animation_at = now + paced;
            return HealthAction::Throttled {
                adaptive_fps: self.adaptive_fps,
                elapsed,
            };
        }

        // Healthy fast USB flush
        self.consecutive_stalls = 0;
        self.healthy_streak += 1;
        if self.adaptive_fps < self.target_fps && self.healthy_streak >= RECOVERY_STREAK_FRAMES {
            self.adaptive_fps = (self.adaptive_fps + 1).min(self.target_fps);
            self.healthy_streak = 0;
        }
        self.next_animation_at = now + self.frame_interval();
        HealthAction::Healthy
    }

    fn frame_interval(&self) -> Duration {
        let fps = self.adaptive_fps.clamp(MIN_SCREENSAVER_FPS, MAX_SAFE_SCREENSAVER_FPS) as u64;
        Duration::from_millis((1000 / fps).max(1))
    }

    fn trip_breaker(
        &mut self,
        now: Instant,
        reason: &'static str,
        elapsed: Duration,
        bus_quiet: Duration,
    ) -> HealthAction {
        self.trip_count += 1;
        self.consecutive_stalls = 0;
        self.healthy_streak = 0;
        self.adaptive_fps = MIN_SCREENSAVER_FPS;
        self.bus_quiet_until = now + bus_quiet;
        self.next_animation_at = self.bus_quiet_until;

        let cooldown = match self.trip_count {
            1 => {
                self.screensaver_suspended_until = Some(now + SUSPEND_STAGE_1);
                Some(SUSPEND_STAGE_1)
            }
            2 => {
                self.screensaver_suspended_until = Some(now + SUSPEND_STAGE_2);
                Some(SUSPEND_STAGE_2)
            }
            _ => {
                self.screensaver_suspended_until = None;
                self.screensaver_permanently_suspended = true;
                None
            }
        };

        HealthAction::SuspendScreensaver {
            reason,
            elapsed,
            cooldown,
            trip_count: self.trip_count,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_target_fps_to_safe_t2_envelope() {
        let t0 = Instant::now();
        let p = DisplayPacer::new(60, t0);
        assert_eq!(p.adaptive_fps(), MAX_SAFE_SCREENSAVER_FPS);

        let p_low = DisplayPacer::new(2, t0);
        assert_eq!(p_low.adaptive_fps(), MIN_SCREENSAVER_FPS);
    }

    #[test]
    fn enforces_strict_animation_cadence() {
        let t0 = Instant::now();
        let mut p = DisplayPacer::new(15, t0);
        assert!(p.can_present_animation(t0));

        let action = p.record_present(t0, Duration::from_millis(8), false);
        assert_eq!(action, HealthAction::Healthy);
        // At 15 FPS, frame interval is 66 ms
        assert!(!p.can_present_animation(t0 + Duration::from_millis(20)));
        assert!(!p.can_present_animation(t0 + Duration::from_millis(65)));
        assert!(p.can_present_animation(t0 + Duration::from_millis(66)));
    }

    #[test]
    fn congestion_throttles_then_aimd_recovers() {
        let t0 = Instant::now();
        let mut p = DisplayPacer::new(18, t0);

        let action = p.record_present(t0, Duration::from_millis(120), false);
        assert!(matches!(action, HealthAction::Throttled { adaptive_fps: 16, .. }));
        // Backoff is at least 2 * elapsed = 240 ms
        assert!(!p.can_present_animation(t0 + Duration::from_millis(200)));
        assert!(p.can_present_animation(t0 + Duration::from_millis(240)));

        // 45 consecutive healthy frames step FPS up by 1
        let mut t = t0 + Duration::from_millis(300);
        for _ in 0..RECOVERY_STREAK_FRAMES {
            assert_eq!(p.record_present(t, Duration::from_millis(10), false), HealthAction::Healthy);
            t += Duration::from_millis(70);
        }
        assert_eq!(p.adaptive_fps(), 17);
    }

    #[test]
    fn catastrophic_stall_trips_circuit_breaker_and_escalates() {
        let t0 = Instant::now();
        let mut p = DisplayPacer::new(15, t0);
        assert!(p.is_screensaver_allowed(t0));

        // 1st trip: 5 min cooldown
        let a1 = p.record_present(t0, Duration::from_millis(5200), false);
        assert!(matches!(
            a1,
            HealthAction::SuspendScreensaver {
                cooldown: Some(d),
                trip_count: 1,
                ..
            } if d == SUSPEND_STAGE_1
        ));
        assert!(!p.is_screensaver_allowed(t0 + Duration::from_secs(60)));
        // After cooldown, allowed again at MIN_SCREENSAVER_FPS
        let t1 = t0 + SUSPEND_STAGE_1 + Duration::from_secs(1);
        assert!(p.is_screensaver_allowed(t1));
        assert_eq!(p.adaptive_fps(), MIN_SCREENSAVER_FPS);

        // 2nd trip (via 2 consecutive moderate stalls): 30 min cooldown
        let m1 = p.record_present(t1, Duration::from_millis(450), false);
        assert!(matches!(m1, HealthAction::Throttled { .. }));
        let m2 = p.record_present(t1 + Duration::from_secs(2), Duration::from_millis(500), false);
        assert!(matches!(
            m2,
            HealthAction::SuspendScreensaver {
                cooldown: Some(d),
                trip_count: 2,
                ..
            } if d == SUSPEND_STAGE_2
        ));

        // 3rd trip (ioctl error): permanent until restart
        let t2 = t1 + SUSPEND_STAGE_2 + Duration::from_secs(5);
        assert!(p.is_screensaver_allowed(t2));
        let a3 = p.record_present(t2, Duration::from_millis(10), true);
        assert!(matches!(
            a3,
            HealthAction::SuspendScreensaver {
                cooldown: None,
                trip_count: 3,
                ..
            }
        ));
        assert!(!p.is_screensaver_allowed(t2 + Duration::from_secs(86400)));
    }
}
