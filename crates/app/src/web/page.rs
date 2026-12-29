// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the page calls, and what the standard library of the web build (`web/std`) asks for: the
//! time and threads.

#![expect(
    clippy::disallowed_types,
    reason = "std's locks wait in the way the web build's std does, before a worker has a thread"
)]

// Randomness comes from the browser. Each of these versions is in the build and has a feature of
// its own for that.
use getrandom_02 as _;
use getrandom_03 as _;
use getrandom_04 as _;

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = "
export function now() { return performance.timeOrigin + performance.now(); }
export function taken() { self.postMessage('taken'); }
")]
extern "C" {
    fn now() -> f64;
    fn taken();
}

type Job = Box<dyn FnOnce() + Send>;

/// Threads asked for that no worker has taken yet.
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static NEW_JOB: Condvar = Condvar::new();
static PARALLELISM: AtomicUsize = AtomicUsize::new(4);

thread_local! {
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

#[unsafe(no_mangle)]
fn __arke_now_ms() -> f64 {
    now()
}

#[unsafe(no_mangle)]
fn __arke_may_wait() -> bool {
    WORKER.with(Cell::get)
}

#[unsafe(no_mangle)]
fn __arke_parallelism() -> usize {
    PARALLELISM.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
fn __arke_spawn(run: Job) {
    JOBS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push_back(run);
    NEW_JOB.notify_one();
}

/// A worker's life: waits for a thread to be asked for, tells the page it took one (which starts
/// the next worker), runs it and ends.
#[wasm_bindgen]
pub fn arke_worker() {
    WORKER.with(|worker| worker.set(true));
    let job = {
        let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(job) = jobs.pop_front() {
                break job;
            }
            jobs = NEW_JOB.wait(jobs).unwrap_or_else(PoisonError::into_inner);
        }
    };
    taken();
    job();
}

/// Adds a font; before [`arke_start`].
#[wasm_bindgen]
pub fn arke_font(bytes: Vec<u8>) {
    super::add_font(bytes);
}

/// Puts a file there; `size` can be more than its bytes, and `age` is in minutes.
#[wasm_bindgen]
pub fn arke_file(path: &str, bytes: &[u8], size: f64, age: f64) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        let path = Path::new(path);
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(path, bytes)?;
        let file = fs::File::options().write(true).open(path)?;
        if size > bytes.len() as f64 {
            file.set_len(size as u64)?;
        }
        file.set_modified(SystemTime::now() - Duration::from_secs_f64(age * 60.0))
    };
    write().map_err(|error| error.to_string())
}

/// Makes a folder and those around it. Its `age` is in minutes, until something is put into it.
#[wasm_bindgen]
pub fn arke_folder(path: &str, age: f64) -> Result<(), String> {
    let modified = SystemTime::now() - Duration::from_secs_f64(age * 60.0);
    fs::create_dir_all(path)
        .and_then(|()| fs::set_times(path, fs::FileTimes::new().set_modified(modified)))
        .map_err(|error| error.to_string())
}

/// Goes to the folder a file is in and selects it.
#[wasm_bindgen]
pub fn arke_reveal(path: &str) {
    super::reveal(Path::new(path));
}

/// Draws the window in the next frame: only then can the page copy it.
#[wasm_bindgen]
pub fn arke_redraw() {
    super::redraw();
}

/// Whether [`arke_undo`] would do something.
#[wasm_bindgen]
pub fn arke_can_undo() -> bool {
    super::can_undo()
}

unsafe extern "Rust" {
    fn __arke_fs_changes() -> u32;
    fn __arke_fs_id(path: &Path) -> u32;
    fn __arke_fs_ids(path: &Path) -> Vec<(std::ffi::OsString, u32, bool)>;
}

static MANY: Mutex<Option<Vec<u32>>> = Mutex::new(None);

/// Fills `folder` on a thread of its own: `names` has a line for each file, `sizes` are bytes and
/// `times` milliseconds since 1970. [`arke_many_ids`] has their numbers once it is done.
#[wasm_bindgen]
pub fn arke_many(folder: String, names: String, sizes: Vec<f64>, times: Vec<f64>) {
    std::thread::spawn(move || {
        let folder = Path::new(&folder);
        let _ = fs::create_dir_all(folder);
        let ids = names
            .lines()
            .zip(sizes.iter().zip(&times))
            .map(|(name, (size, time))| {
                let path = folder.join(name);
                if let Ok(file) = fs::File::create(&path) {
                    let _ = file.set_len(*size as u64);
                    let at = SystemTime::UNIX_EPOCH + Duration::from_secs_f64(time / 1000.0);
                    let _ = file.set_modified(at);
                }
                // SAFETY: the patched standard library has it with this signature.
                unsafe { __arke_fs_id(&path) }
            })
            .collect();
        *MANY.lock().unwrap_or_else(PoisonError::into_inner) = Some(ids);
    });
}

/// The numbers of the files made by [`arke_many`], in their order; nothing until they are there.
#[wasm_bindgen]
pub fn arke_many_ids() -> Option<Vec<u32>> {
    MANY.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Goes up whenever a file changes, so that the page need not look in vain.
#[wasm_bindgen]
pub fn arke_changes() -> u32 {
    // SAFETY: as above.
    unsafe { __arke_fs_changes() }
}

/// What is in a folder: a line for each with its number, whether it is a folder, and its name.
#[wasm_bindgen]
pub fn arke_list(folder: &str) -> String {
    // SAFETY: as above.
    unsafe { __arke_fs_ids(Path::new(folder)) }
        .into_iter()
        .map(|(name, id, dir)| format!("{id}\t{}\t{}\n", u8::from(dir), name.to_string_lossy()))
        .collect()
}

/// The numbers of what is in a folder.
#[wasm_bindgen]
pub fn arke_ids(folder: &str) -> Vec<u32> {
    // SAFETY: as above.
    unsafe { __arke_fs_ids(Path::new(folder)) }
        .into_iter()
        .map(|(_, id, _)| id)
        .collect()
}

/// The folder shown, then the numbers of what is selected in it, at most `most`, a line for each.
#[wasm_bindgen]
pub fn arke_selected(most: usize) -> String {
    let (folder, paths) = super::selected(most);
    let mut text = folder.map_or_else(String::new, |folder| folder.to_string_lossy().into_owned());
    for path in paths {
        // SAFETY: as above.
        text.push_str(&format!("\n{}", unsafe { __arke_fs_id(&path) }));
    }
    text
}

/// Deletes a file as the visitor would, so that Undo brings it back.
#[wasm_bindgen]
pub fn arke_delete(path: &str) {
    super::delete(vec![path.into()]);
}

/// Takes back the last thing done in the window.
#[wasm_bindgen]
pub fn arke_undo() {
    super::undo();
}

/// `does` is called with `min`, `max` or `close` when one of the window's buttons is pressed.
#[wasm_bindgen]
pub fn arke_on_caption(does: js_sys::Function) {
    super::on_caption(move |name| {
        let _ = does.call1(&JsValue::NULL, &name.into());
    });
}

/// Opens Arke's window in the language `locale`: on `folder`, or where the settings say without one.
#[wasm_bindgen]
pub fn arke_start(folder: &str, locale: &str, utc_offset: i32, parallelism: usize) {
    super::set_utc_offset(utc_offset);
    PARALLELISM.store(parallelism.max(1), Ordering::Relaxed);
    gpui_platform::web_init();
    // The console belongs to the page.
    log::set_max_level(log::LevelFilter::Warn);
    super::start(folder, locale);
}
