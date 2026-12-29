use crate::ffi::CStr;
use crate::io;
use crate::num::NonZero;
use crate::sync::Arc;
use crate::sync::atomic::{Atomic, AtomicU32, Ordering};
use crate::sys::sync::futex::{futex_wait, futex_wake_all};
use crate::thread::ThreadInit;

unsafe extern "Rust" {
    /// Runs this in a web worker of its own. Given by arke-web.
    safe fn __arke_spawn(run: Box<dyn FnOnce() + Send>);
    safe fn __arke_parallelism() -> usize;
}

pub struct Thread {
    done: Arc<Atomic<u32>>,
}

pub const DEFAULT_MIN_STACK_SIZE: usize = 2 * 1024 * 1024;

impl Thread {
    // unsafe: see thread::Builder::spawn_unchecked for safety requirements
    pub unsafe fn new(_stack: usize, init: Box<ThreadInit>) -> io::Result<Thread> {
        let done = Arc::new(AtomicU32::new(0));
        let theirs = done.clone();
        __arke_spawn(Box::new(move || {
            init.init()();
            theirs.store(1, Ordering::Release);
            futex_wake_all(&theirs);
        }));
        Ok(Thread { done })
    }

    pub fn join(self) {
        while self.done.load(Ordering::Acquire) == 0 {
            futex_wait(&self.done, 0, None);
        }
    }
}

pub fn available_parallelism() -> io::Result<NonZero<usize>> {
    NonZero::new(__arke_parallelism()).ok_or(io::Error::UNKNOWN_THREAD_COUNT)
}

pub fn current_os_id() -> Option<u64> {
    None
}

pub fn yield_now() {
    // do nothing
}

pub fn set_name(_name: &CStr) {
    // nope
}
