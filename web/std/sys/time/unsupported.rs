use core::num::niche_types::Nanoseconds;

use crate::time::{Duration, Instant};

unsafe extern "Rust" {
    /// Milliseconds since 1970, never going back, the same in every worker. Given by arke-web.
    safe fn __arke_now_ms() -> f64;
}

pub fn now() -> Instant {
    let since = Duration::from_secs_f64(__arke_now_ms() / 1000.0);
    Instant {
        secs: since.as_secs().cast_signed(),
        nanos: Nanoseconds::new(since.subsec_nanos()).unwrap(),
    }
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct SystemTime(Duration);

pub const UNIX_EPOCH: SystemTime = SystemTime(Duration::from_secs(0));

impl SystemTime {
    pub const MAX: SystemTime = SystemTime(Duration::MAX);

    pub const MIN: SystemTime = SystemTime(Duration::ZERO);

    pub fn now() -> SystemTime {
        SystemTime(Duration::from_secs_f64(__arke_now_ms() / 1000.0))
    }

    pub fn sub_time(&self, other: &SystemTime) -> Result<Duration, Duration> {
        self.0.checked_sub(other.0).ok_or_else(|| other.0 - self.0)
    }

    pub fn checked_add_duration(&self, other: &Duration) -> Option<SystemTime> {
        Some(SystemTime(self.0.checked_add(*other)?))
    }

    pub fn checked_sub_duration(&self, other: &Duration) -> Option<SystemTime> {
        Some(SystemTime(self.0.checked_sub(*other)?))
    }
}
