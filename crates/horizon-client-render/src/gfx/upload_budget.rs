//! Frame-local terrain transfer scheduling. This does not change view distance,
//! simulation rate or mesh quality. One oversized section may always advance.
use std::time::Duration;

const DEFAULT_MOBILE_BYTE_LIMIT: u64 = 8 << 20;
const EXPLICIT_BOOST_THRESHOLD: u64 = 4 << 20;
const LOW_RAM_THRESHOLD_MIB: u32 = 4608;

/// Section copies are submitted early past this many staged bytes, which
/// bounds the staging memory frames that are not drawn can hold.
const SECTION_COPY_LIMIT: u64 = 64 << 20;

/// The submit threshold for the section-copy encoder, adaptive in the frame
/// time: the fixed 64 MiB steady-state limit holds staged copies back until
/// the frame ends, which turns a burst of chunk uploads after heavy loading
/// into one oversized submission on top of an already slow frame. While
/// frames are severe (>28 ms) or elevated (>20 ms) — the same thresholds
/// `with_frame_state` budgets by — the copies go out earlier and
/// progressively instead. `None` (first frame) keeps the steady limit.
pub fn section_submit_limit(frame_dt: Option<Duration>) -> u64 {
    match frame_dt {
        Some(dt) if dt > SEVERE_FRAME_DT => 8 << 20,
        Some(dt) if dt > ELEVATED_FRAME_DT => 16 << 20,
        _ => SECTION_COPY_LIMIT,
    }
}

/// Frame-time thresholds aligned to real mobile 60 FPS pacing (16.67 ms).
/// Treating normal 60 FPS frames (>10–14 ms) as "elevated" or "severe" starves
/// `pending_uploads`, traps `SectionMesh` buffers out of `MeshPool`, and causes
/// a walking death spiral on mobile GPUs (e.g. Helio G85 / Mali-G52 MC2).
const ELEVATED_FRAME_DT: Duration = Duration::from_millis(20);
const SEVERE_FRAME_DT: Duration = Duration::from_millis(28);

pub struct UploadBudget {
    count_limit: usize,
    byte_limit: u64,
    time_limit: Option<Duration>,
    count: usize,
    bytes: u64,
}
impl UploadBudget {
    /// Use a little of the previous frame's GPU/display wait when there is
    /// headroom, without turning a slow frame into an unlimited upload batch.
    pub fn with_wait(count_limit: usize, byte_limit: u64, mobile: bool, wait: Duration) -> Self {
        let mut budget = Self::new(count_limit, byte_limit, mobile);
        if mobile {
            budget.time_limit =
                Some((wait / 4).clamp(Duration::from_millis(2), Duration::from_millis(8)));
        }
        budget
    }
    /// Frame-state aware budget for Android: keeps per-frame GPU transfers bounded
    /// during hitches and active movement without starving `pending_uploads` or
    /// trapping `SectionMesh` allocations out of `MeshPool`.
    pub fn with_frame_state(
        count_limit: usize,
        byte_limit: u64,
        mobile: bool,
        wait: Duration,
        frame_dt: Duration,
        interactive: bool,
    ) -> Self {
        let mut budget = Self::new(count_limit, byte_limit, mobile);
        if mobile {
            // Check caller-requested boost BEFORE `Self::new` defaults `0` to 8 MiB,
            // so Auto mode (`byte_limit == 0`) never accidentally bypasses throttling.
            let explicit_boost = byte_limit >= EXPLICIT_BOOST_THRESHOLD;
            let batched = crate::android_runtime::gpu_batching();
            let device_ram_mib = crate::android_runtime::device_memory_mib();
            let low_ram = device_ram_mib > 0 && device_ram_mib <= LOW_RAM_THRESHOLD_MIB;

            let (byte_cap, time_cap, count_cap) = if frame_dt > SEVERE_FRAME_DT {
                // Severe hitch recovery (>28 ms, <36 FPS): stay tightly bounded
                // (~1.2–1.8 ms) while still draining enough sections to prevent
                // `pending_uploads` from backing up and starving `MeshPool`.
                if explicit_boost {
                    (1536 << 10, Duration::from_micros(1800), 24)
                } else {
                    (1 << 20, Duration::from_micros(1200), 16)
                }
            } else if frame_dt > ELEVATED_FRAME_DT {
                // Elevated frame time (>20 ms, <50 FPS): moderate drain so walking
                // across chunk borders never accumulates a multi-hundred-section queue.
                match (explicit_boost, batched) {
                    (true, true) => (2560 << 10, Duration::from_micros(2500), 40),
                    (true, false) => (2 << 20, Duration::from_micros(2200), 32),
                    (false, true) => (2 << 20, Duration::from_micros(2000), 32),
                    (false, false) => (1536 << 10, Duration::from_micros(1600), 24),
                }
            } else if interactive {
                // Active touch movement / camera panning at healthy frame times (<=20 ms):
                // walking continuously refreshes `interactive`, so allow solid throughput
                // to keep `pending_uploads` shallow and `MeshPool` warm.
                let interactive_bytes = match (explicit_boost, batched, low_ram) {
                    (true, true, false) => 4 << 20,
                    (true, _, _) => 3 << 20,
                    (false, true, false) => 3 << 20,
                    (false, true, true) => 2 << 20,
                    (false, false, false) => 2 << 20,
                    (false, false, true) => 1536 << 10,
                };
                let base_time = match (explicit_boost, batched) {
                    (true, true) => Duration::from_micros(3000),
                    (true, false) => Duration::from_micros(2500),
                    (false, true) => Duration::from_micros(2500),
                    (false, false) => Duration::from_micros(2000),
                };
                let max_time = base_time.saturating_add(Duration::from_millis(1));
                let interactive_time = base_time.saturating_add(wait / 6).min(max_time);
                let interactive_count = match (explicit_boost, batched) {
                    (true, true) => 64,
                    (true, false) => 48,
                    (false, true) => 48,
                    (false, false) => 32,
                };
                (interactive_bytes, interactive_time, interactive_count)
            } else {
                // Calm steady-state frame (<=20 ms, non-interactive): drain quickly using
                // GPU batching and bounded previous-frame VSync/GPU wait headroom.
                let steady_bytes = match (explicit_boost, batched, low_ram) {
                    (true, true, false) => 6 << 20,
                    (true, _, _) => 4 << 20,
                    (false, true, false) => 4 << 20,
                    (false, true, true) => 3 << 20,
                    (false, false, false) => 3 << 20,
                    (false, false, true) => 2 << 20,
                };
                let base_time = if batched {
                    Duration::from_micros(3500)
                } else {
                    Duration::from_micros(2500)
                };
                let max_time = match (explicit_boost, batched, low_ram) {
                    (true, true, false) => Duration::from_micros(6000),
                    (true, _, _) => Duration::from_micros(5000),
                    (false, true, false) => Duration::from_micros(5000),
                    (false, true, true) => Duration::from_micros(4500),
                    (false, false, _) => Duration::from_micros(4000),
                };
                let steady_time = base_time.saturating_add(wait / 4).min(max_time);
                let steady_count = match (explicit_boost, batched) {
                    (true, true) => 96,
                    (true, false) => 64,
                    (false, true) => 64,
                    (false, false) => 48,
                };
                (steady_bytes, steady_time, steady_count)
            };

            budget.byte_limit = budget.byte_limit.min(byte_cap);
            budget.time_limit = Some(time_cap);
            budget.count_limit = if count_limit == 0 {
                count_cap
            } else {
                count_limit.min(count_cap)
            };
        }
        budget
    }
    #[inline]
    pub fn new(count_limit: usize, byte_limit: u64, mobile: bool) -> Self {
        Self {
            count_limit,
            byte_limit: match (byte_limit, mobile) {
                (0, true) => DEFAULT_MOBILE_BYTE_LIMIT,
                (bytes, true) => bytes.min(DEFAULT_MOBILE_BYTE_LIMIT),
                (bytes, false) => bytes,
            },
            time_limit: mobile.then_some(Duration::from_millis(2)),
            count: 0,
            bytes: 0,
        }
    }
    #[inline]
    pub fn allows(&self, bytes: u64, elapsed: Duration) -> bool {
        self.count == 0
            || ((self.count_limit == 0 || self.count < self.count_limit)
                && (self.byte_limit == 0 || self.bytes.saturating_add(bytes) <= self.byte_limit)
                && self.time_limit.is_none_or(|limit| elapsed < limit))
    }
    #[inline]
    pub fn record(&mut self, bytes: u64) {
        self.count += 1;
        self.bytes = self.bytes.saturating_add(bytes);
    }
    #[inline]
    pub fn count_limit(&self) -> usize {
        self.count_limit
    }
    #[inline]
    pub fn byte_limit(&self) -> u64 {
        self.byte_limit
    }
    #[inline]
    pub fn time_limit(&self) -> Option<Duration> {
        self.time_limit
    }
    #[inline]
    pub fn uploaded_count(&self) -> usize {
        self.count
    }
    #[inline]
    pub fn uploaded_bytes(&self) -> u64 {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn steady_frames_keep_the_fixed_submit_limit() {
        assert_eq!(section_submit_limit(None), 64 << 20);
        assert_eq!(section_submit_limit(Some(Duration::from_millis(16))), 64 << 20);
        assert_eq!(section_submit_limit(Some(Duration::from_millis(20))), 64 << 20);
    }
    #[test]
    fn slow_frames_submit_the_staged_copies_earlier() {
        assert_eq!(section_submit_limit(Some(Duration::from_millis(21))), 16 << 20);
        assert_eq!(section_submit_limit(Some(Duration::from_millis(28))), 16 << 20);
        assert_eq!(section_submit_limit(Some(Duration::from_millis(29))), 8 << 20);
        assert_eq!(section_submit_limit(Some(Duration::from_millis(500))), 8 << 20);
    }
    #[test]
    fn mobile_stops_a_backlog_without_starving_large_sections() {
        let mut budget = UploadBudget::new(0, 0, true);
        assert!(budget.allows(20 << 20, Duration::from_secs(1)));
        budget.record(20 << 20);
        assert!(!budget.allows(1, Duration::ZERO));
        let next_frame = UploadBudget::new(0, 0, true);
        assert!(next_frame.allows(20 << 20, Duration::ZERO));
    }
    #[test]
    fn elapsed_work_yields_even_with_small_meshes() {
        let mut budget = UploadBudget::new(0, 0, true);
        budget.record(32);
        assert!(budget.allows(32, Duration::from_millis(1)));
        assert!(!budget.allows(32, Duration::from_millis(2)));
    }
    #[test]
    fn gpu_wait_adds_bounded_headroom() {
        let mut budget = UploadBudget::with_wait(0, 0, true, Duration::from_millis(40));
        budget.record(32);
        assert!(budget.allows(32, Duration::from_millis(6)));
        assert!(!budget.allows(32, Duration::from_millis(8)));
    }
    #[test]
    fn user_limits_remain_stricter_and_desktop_unlimited_is_unchanged() {
        let mut count = UploadBudget::new(1, 0, true);
        count.record(8);
        assert!(!count.allows(8, Duration::ZERO));
        let mut bytes = UploadBudget::new(0, 64, true);
        bytes.record(32);
        assert!(!bytes.allows(33, Duration::ZERO));
        let mut desktop = UploadBudget::new(0, 0, false);
        desktop.record(1 << 30);
        assert!(desktop.allows(1 << 30, Duration::from_secs(30)));
    }
    #[test]
    fn auto_mode_does_not_falsely_trigger_boost_bypass_and_does_not_starve_hitch_drain() {
        let auto_hitch = UploadBudget::with_frame_state(
            0,
            0,
            true,
            Duration::ZERO,
            Duration::from_millis(32),
            true,
        );
        let boost_hitch = UploadBudget::with_frame_state(
            0,
            4 << 20,
            true,
            Duration::ZERO,
            Duration::from_millis(32),
            true,
        );
        assert!(auto_hitch.byte_limit() < boost_hitch.byte_limit());
        assert!(auto_hitch.time_limit().unwrap() < boost_hitch.time_limit().unwrap());
        assert!(auto_hitch.count_limit() < boost_hitch.count_limit());
        // Non-starving floor: enough drainage to break a pending_uploads backlog.
        assert!(auto_hitch.byte_limit() >= (1 << 20));
        assert!(auto_hitch.time_limit().unwrap() >= Duration::from_millis(1));
        assert!(auto_hitch.count_limit() >= 16);
    }
    #[test]
    fn walking_at_60fps_drains_chunks_without_starvation() {
        let walking_60fps = UploadBudget::with_frame_state(
            0,
            0,
            true,
            Duration::ZERO,
            Duration::from_millis(16),
            true,
        );
        assert!(walking_60fps.byte_limit() >= (1536 << 10));
        assert!(walking_60fps.time_limit().unwrap() >= Duration::from_millis(2));
        assert!(walking_60fps.count_limit() >= 32);
    }
    #[test]
    fn wait_headroom_scales_calm_and_interactive_frames() {
        let no_wait = UploadBudget::with_frame_state(
            0,
            2048 << 10,
            true,
            Duration::ZERO,
            Duration::from_millis(16),
            false,
        );
        let with_wait = UploadBudget::with_frame_state(
            0,
            2048 << 10,
            true,
            Duration::from_millis(8),
            Duration::from_millis(16),
            false,
        );
        assert!(with_wait.time_limit().unwrap() > no_wait.time_limit().unwrap());
    }
}
