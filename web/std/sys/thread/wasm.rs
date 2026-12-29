use crate::sync::atomic::AtomicU32;
use crate::sys::sync::futex::futex_wait;
use crate::time::Duration;

/// Nobody wakes this one, so only the time ends the wait.
pub fn sleep(dur: Duration) {
    let nobody = AtomicU32::new(0);
    while futex_wait(&nobody, 0, Some(dur)) {}
}
