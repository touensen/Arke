// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for quiet updates (`update_quiet.rs`): a found update downloads in the background
//! with nothing popping up, then goes in when Arke quits, or after a while with no window open;
//! never while file operations run. The network, files and processes are a fake [`Host`].

use std::sync::atomic::AtomicBool;

use super::*;
use crate::build_info::Channel;
use crate::op_center::OpCenter;
use crate::settings::SettingsStore;
use crate::shell::OpOutcome;
use crate::update::{Release, Stopped, UpdateError, UpdateState};
use crate::update_quiet::{self, Applied, AsAdmin, Host, Launch, QuitReason, Report};

/// A download the app asked for, which the test finishes.
struct Asked {
    release: Release,
    stop: Arc<AtomicBool>,
    tx: flume::Sender<Report>,
}

#[derive(Default)]
struct FakeHost {
    metered: AtomicBool,
    /// An all-users install: the installer would ask for approval.
    needs_approval: AtomicBool,
    shutting_down: AtomicBool,
    /// The new copy doesn't start when put in place in the background (security software).
    background_blocked: AtomicBool,
    /// The version an installer failed on before Arke started.
    failed_before: Mutex<Option<String>>,
    /// The channels the app asked GitHub about.
    checks: Mutex<Vec<Channel>>,
    downloads: Mutex<Vec<Asked>>,
    applied: Mutex<Vec<(PathBuf, Launch)>>,
    /// Installers run as administrator ("Update as administrator").
    as_admin: Mutex<Vec<PathBuf>>,
    /// The approval prompt for running as administrator is declined.
    admin_refused: AtomicBool,
    discarded: Mutex<Vec<PathBuf>>,
}

impl Host for FakeHost {
    fn check(&self, channel: Channel) -> Result<Option<Release>, UpdateError> {
        self.checks.lock().push(channel);
        Ok(None)
    }

    fn can_update(&self) -> bool {
        true
    }

    fn has_source(&self) -> bool {
        true
    }

    fn download(&self, release: Release, stop: Arc<AtomicBool>, tx: flume::Sender<Report>) {
        if self.metered.load(Ordering::Relaxed) {
            let _ = tx.send(Report::Metered);
            return;
        }
        self.downloads.lock().push(Asked { release, stop, tx });
    }

    fn installs_silently(&self) -> bool {
        !self.needs_approval.load(Ordering::Relaxed)
    }

    fn failed_before(&self, version: &str) -> bool {
        self.failed_before.lock().as_deref() == Some(version)
    }

    fn shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Relaxed)
    }

    fn apply(&self, file: &Path, launch: Launch) -> Result<Applied, UpdateError> {
        self.applied.lock().push((file.to_path_buf(), launch));
        if launch == Launch::Background && self.background_blocked.load(Ordering::Relaxed) {
            return Err(UpdateError::NotStarted(std::io::Error::other("blocked")));
        }
        Ok(Applied::Quit)
    }

    fn apply_as_admin(&self, file: &Path) -> AsAdmin {
        self.as_admin.lock().push(file.to_path_buf());
        if self.admin_refused.load(Ordering::Relaxed) {
            AsAdmin::Declined
        } else {
            AsAdmin::Quit
        }
    }

    fn discard(&self, file: &Path) {
        self.discarded.lock().push(file.to_path_buf());
    }
}

impl FakeHost {
    fn asked(&self) -> Vec<String> {
        self.downloads
            .lock()
            .iter()
            .map(|a| a.release.version.clone())
            .collect()
    }

    /// Reports on the latest download.
    fn report(&self, report: Report) {
        let tx = self
            .downloads
            .lock()
            .last()
            .expect("a download was asked for")
            .tx
            .clone();
        tx.send(report).unwrap();
    }

    fn applied(&self) -> Vec<(PathBuf, Launch)> {
        self.applied.lock().clone()
    }
}

fn release(version: &str) -> Release {
    Release {
        version: version.into(),
        exe_url: format!("https://example.test/arke-{version}.exe"),
        exe_name: format!("arke-{version}.exe"),
        size: 100,
        sha_url: None,
        sig_url: String::new(),
        notes: "### Features\n\n- Something new\n".into(),
        page: String::new(),
    }
}

fn downloaded(version: &str) -> PathBuf {
    PathBuf::from(format!(r"C:\fake\updates\arke-{version}.exe"))
}

fn fake_host(cx: &mut VisualTestContext) -> Arc<FakeHost> {
    let host = Arc::new(FakeHost::default());
    let dyn_host: Arc<dyn Host> = Arc::clone(&host) as Arc<dyn Host>;
    cx.update(|_, cx| update_quiet::set_host_for_test(dyn_host, cx));
    host
}

fn state(cx: &mut VisualTestContext) -> UpdateState {
    cx.update(|_, cx| UpdateState::get(cx))
}

fn channel(cx: &mut VisualTestContext) -> Channel {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.update_channel())
}

/// What the check reports when it finds `version`.
fn check_finds(cx: &mut VisualTestContext, version: &str) {
    let channel = channel(cx);
    let found = release(version);
    cx.update(|_, cx| crate::update::checked(channel, Ok(Some(found)), cx));
    cx.run_until_parked();
}

/// Down to Ready through the fake: found, then downloaded.
fn download_ready(host: &FakeHost, cx: &mut VisualTestContext, version: &str) -> PathBuf {
    check_finds(cx, version);
    let file = downloaded(version);
    host.report(Report::Done(Ok(file.clone())));
    cx.run_until_parked();
    file
}

fn drawn(cx: &mut VisualTestContext, id: &'static str) -> bool {
    cx.debug_bounds(id).is_some()
}

fn quit_as(cx: &mut VisualTestContext, reason: Option<QuitReason>) {
    if let Some(reason) = reason {
        update_quiet::note_quit(reason);
    }
    cx.update(|_, cx| update_quiet::on_quit(cx));
}

/// Found by the check, the update downloads right away with no notice and no badge; once it is
/// ready only the sidebar badge says so, and clicking it restarts into it.
#[gpui::test]
fn a_found_update_downloads_quietly_and_the_badge_restarts(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);

    check_finds(cx, "99.0.0");
    assert_eq!(host.asked(), ["99.0.0"], "the download starts when found");
    assert!(!drawn(cx, "update-notice"), "no notice while it downloads");
    assert!(!cx.update(|_, cx| UpdateState::has_news(cx)), "nor a badge");

    host.report(Report::Progress(40, 100));
    cx.run_until_parked();
    assert!(matches!(state(cx), UpdateState::Downloading(_, 40, 100)));
    assert!(!drawn(cx, "update-notice"));
    assert!(!drawn(cx, "update-badge-restart"));

    let file = downloaded("99.0.0");
    host.report(Report::Done(Ok(file.clone())));
    cx.run_until_parked();
    assert!(matches!(state(cx), UpdateState::Ready(_, ref f) if *f == file));
    assert!(!drawn(cx, "update-notice"), "ready: still no notice");
    assert!(
        drawn(cx, "update-badge-restart"),
        "the badge offers the restart"
    );

    let settings_open =
        |cx: &mut VisualTestContext| shown_page(cx).is_some_and(|p| p == t!("settings.title"));
    let bounds = cx.debug_bounds("update-badge-restart").unwrap();
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Window)]);
    assert!(
        !settings_open(cx),
        "the click restarts; it doesn't open Settings"
    );
}

/// Quitting (tray Exit, last window closed) puts the downloaded update in place; quitting for
/// another program (the installer's `--quit`) or for an update doesn't.
#[gpui::test]
fn quitting_puts_the_downloaded_update_in_place(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    let file = download_ready(&host, cx, "99.0.0");

    quit_as(cx, Some(QuitReason::Other));
    quit_as(cx, Some(QuitReason::Update));
    quit_as(cx, None);
    assert!(
        host.applied().is_empty(),
        "not when asked to by another program"
    );

    quit_as(cx, Some(QuitReason::User));
    assert_eq!(host.applied(), [(file, Launch::Nothing)]);
}

/// When Windows shuts down the single exe is swapped in (a moment's work); an installer could be
/// cut off halfway, so it waits for the next start. One that would ask for approval (installed
/// for all users) doesn't run when quitting either.
#[gpui::test]
fn an_installer_waits_through_a_shutdown(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    host.shutting_down.store(true, Ordering::Relaxed);

    let exe = download_ready(&host, cx, "99.0.0");
    quit_as(cx, None);
    assert_eq!(host.applied(), [(exe, Launch::Nothing)]);
    host.applied.lock().clear();

    check_finds(cx, "99.1.0");
    let setup = PathBuf::from(r"C:\fake\updates\arke-99.1.0-setup.exe");
    host.report(Report::Done(Ok(setup.clone())));
    cx.run_until_parked();
    quit_as(cx, None);
    assert!(host.applied().is_empty(), "the installer waits");

    host.shutting_down.store(false, Ordering::Relaxed);
    host.needs_approval.store(true, Ordering::Relaxed);
    quit_as(cx, Some(QuitReason::User));
    assert!(
        host.applied().is_empty(),
        "no approval prompt out of nowhere"
    );

    host.needs_approval.store(false, Ordering::Relaxed);
    quit_as(cx, Some(QuitReason::User));
    assert_eq!(host.applied(), [(setup, Launch::Nothing)]);
}

/// While a copy runs nothing goes in: not on quit, not by itself; "Restart now" waits for it to
/// finish, and says so on the badge.
#[gpui::test]
fn never_during_file_operations(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    let file = download_ready(&host, cx, "99.0.0");
    let (id, _progress) = cx.update(|_, cx| OpCenter::begin(cx, "copy", None));

    quit_as(cx, Some(QuitReason::User));
    assert!(host.applied().is_empty(), "not on quit");

    cx.update(|_, cx| update_quiet::restart_now(cx));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(host.applied().is_empty(), "the restart waits");
    let label = cx.debug_bounds("update-badge-restart");
    assert!(label.is_some());
    assert!(cx.update(|_, cx| update_quiet::restart_waiting(cx)));

    cx.update(|_, cx| OpCenter::finish::<String>(cx, id, "copy", &Ok(OpOutcome::Done)));
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Window)]);
}

/// On a metered connection nothing downloads: the update is offered by hand as before, and
/// downloads by itself once the connection isn't metered.
#[gpui::test]
fn a_metered_connection_skips_the_download(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    host.metered.store(true, Ordering::Relaxed);

    check_finds(cx, "99.0.0");
    assert!(host.asked().is_empty(), "nothing downloaded");
    assert!(matches!(state(cx), UpdateState::Available(_)));
    assert!(drawn(cx, "update-notice-install"), "offered by hand");

    cx.update(|_, cx| update_quiet::resume(cx));
    cx.run_until_parked();
    assert!(host.asked().is_empty(), "still metered");
    assert!(drawn(cx, "update-notice"), "the offer stays up meanwhile");

    host.metered.store(false, Ordering::Relaxed);
    cx.update(|_, cx| update_quiet::resume(cx));
    cx.run_until_parked();
    assert_eq!(host.asked(), ["99.0.0"]);
}

/// A newer version found while one waits for a restart downloads, then replaces it: the older
/// download is deleted. Until then, quitting puts the older one in.
#[gpui::test]
fn a_newer_version_replaces_the_waiting_download(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    let old = download_ready(&host, cx, "99.0.0");

    check_finds(cx, "99.0.0");
    assert_eq!(
        host.asked(),
        ["99.0.0"],
        "the same one isn't downloaded again"
    );
    assert!(matches!(state(cx), UpdateState::Ready(..)));

    check_finds(cx, "99.1.0");
    assert_eq!(host.asked(), ["99.0.0", "99.1.0"]);
    quit_as(cx, Some(QuitReason::User));
    assert_eq!(host.applied(), [(old.clone(), Launch::Nothing)]);

    let new = downloaded("99.1.0");
    host.report(Report::Done(Ok(new.clone())));
    cx.run_until_parked();
    assert_eq!(*host.discarded.lock(), [old]);
    assert!(matches!(state(cx), UpdateState::Ready(r, f) if r.version == "99.1.0" && f == new));
}

/// A failed download tries again later, continuing what it got (the fake host continues; the
/// real one asks for the rest), and says nothing; after the last try it falls back to the manual
/// flow, the notice with "Download and update".
#[gpui::test]
fn failed_downloads_try_again_then_fall_back(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    check_finds(cx, "99.0.0");
    for try_number in 1..update_quiet::TRIES {
        let err = std::io::Error::other("network");
        host.report(Report::Done(Err(UpdateError::Io(err))));
        cx.run_until_parked();
        assert!(!drawn(cx, "update-notice"), "quiet after try {try_number}");
        assert_eq!(host.asked().len(), try_number as usize);
        cx.executor().advance_clock(Duration::from_mins(61));
        cx.run_until_parked();
        assert_eq!(
            host.asked().len(),
            try_number as usize + 1,
            "tried again after try {try_number}"
        );
    }
    host.report(Report::Done(Err(UpdateError::BadHash)));
    cx.run_until_parked();
    assert!(matches!(state(cx), UpdateState::Available(_)));
    assert!(drawn(cx, "update-notice-install"), "the manual flow");
    cx.executor().advance_clock(Duration::from_hours(2));
    cx.run_until_parked();
    assert_eq!(
        host.asked().len(),
        update_quiet::TRIES as usize,
        "no more tries"
    );
}

/// Switching to a channel that doesn't offer the downloaded version (an RC, then Stable) drops
/// it; one the new channel offers stays.
#[gpui::test]
fn switching_the_channel_drops_a_download_it_doesnt_offer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.update_channel_choice = Some(Channel::Rc), cx);
        });
    });
    let rc = download_ready(&host, cx, "99.0.0-rc.1");

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.update_channel_choice = Some(Channel::Nightly), cx);
        });
        crate::update::channel_changed(Channel::Nightly, cx);
    });
    cx.run_until_parked();
    assert!(host.discarded.lock().is_empty(), "nightly offers RCs too");
    assert!(matches!(state(cx), UpdateState::Ready(..)));

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.update_channel_choice = Some(Channel::Stable), cx);
        });
        crate::update::channel_changed(Channel::Stable, cx);
    });
    cx.run_until_parked();
    assert_eq!(*host.discarded.lock(), [rc]);
    assert!(!matches!(state(cx), UpdateState::Ready(..)));
    quit_as(cx, Some(QuitReason::User));
    assert!(host.applied().is_empty());
}

/// A download left from before a restart waits again, unless the channel no longer offers it or
/// automatic updates were turned off.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_download_from_before_a_restart_waits_again(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.update_channel_choice = Some(Channel::Stable), cx);
        });
    });
    cx.update(|_, cx| update_quiet::restore(downloaded("99.0.0-rc.1"), cx));
    assert_eq!(
        *host.discarded.lock(),
        [downloaded("99.0.0-rc.1")],
        "not on stable"
    );

    let file = downloaded("99.0.0");
    cx.update(|_, cx| update_quiet::restore(file.clone(), cx));
    cx.run_until_parked();
    assert!(
        matches!(state(cx), UpdateState::Ready(ref r, ref f) if r.version == "99.0.0" && *f == file)
    );
    assert!(drawn(cx, "update-badge-restart"));
    quit_as(cx, Some(QuitReason::User));
    assert_eq!(host.applied(), [(file, Launch::Nothing)]);
}

/// Switching to a channel that doesn't offer the version being downloaded stops the download.
#[gpui::test]
fn switching_the_channel_stops_a_download_it_doesnt_offer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.update_channel_choice = Some(Channel::Rc), cx);
        });
    });
    check_finds(cx, "99.0.0-rc.1");
    host.report(Report::Progress(10, 100));
    cx.run_until_parked();
    cx.update(|_, cx| crate::update::channel_changed(Channel::Stable, cx));
    cx.run_until_parked();
    assert!(host.downloads.lock()[0].stop.load(Ordering::Relaxed));
    assert!(matches!(state(cx), UpdateState::Idle));
    // What the stopped download still reports doesn't count.
    host.report(Report::Done(Ok(downloaded("99.0.0-rc.1"))));
    cx.run_until_parked();
    assert!(matches!(state(cx), UpdateState::Idle));
}

/// With automatic updates off nothing downloads by itself: the notice offers it, as before.
#[gpui::test]
fn with_automatic_updates_off_it_is_offered_by_hand(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.update_auto = false, cx));
    });
    check_finds(cx, "99.0.0");
    assert!(host.asked().is_empty());
    assert!(drawn(cx, "update-notice-install"));
}

fn fake_host_app(cx: &mut TestAppContext) -> Arc<FakeHost> {
    let host = Arc::new(FakeHost::default());
    let dyn_host: Arc<dyn Host> = Arc::clone(&host) as Arc<dyn Host>;
    cx.update(|cx| update_quiet::set_host_for_test(dyn_host, cx));
    host
}

fn ready_in_background(cx: &mut TestAppContext, host: &FakeHost) -> PathBuf {
    let channel = cx.update(|cx| SettingsStore::global(cx).read(cx).settings.update_channel());
    cx.update(|cx| crate::update::checked(channel, Ok(Some(release("99.0.0"))), cx));
    cx.run_until_parked();
    let file = downloaded("99.0.0");
    host.report(Report::Done(Ok(file.clone())));
    cx.run_until_parked();
    file
}

/// Running in the background with no window open, a download that finishes goes in at once and
/// Arke starts again in the background: the next window is the new version.
#[gpui::test]
fn in_the_background_it_goes_in_when_the_download_finishes(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, false);
    let host = fake_host_app(cx);
    let file = ready_in_background(cx, &host);
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// With a window open nothing goes in, however long it stays open; once the last window is gone it
/// goes in (when the window closes, or at the latest [`update_quiet::IDLE_MINUTES`] later).
#[gpui::test]
fn an_open_window_keeps_it_waiting(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, false);
    let host = fake_host_app(cx);
    let window = cx.add_empty_window();
    let channel =
        window.update(|_, cx| SettingsStore::global(cx).read(cx).settings.update_channel());
    window.update(|_, cx| crate::update::checked(channel, Ok(Some(release("99.0.0"))), cx));
    window.run_until_parked();
    let file = downloaded("99.0.0");
    host.report(Report::Done(Ok(file.clone())));
    window.run_until_parked();
    assert!(host.applied().is_empty(), "a window is open");
    window.executor().advance_clock(Duration::from_secs(
        u64::from(update_quiet::IDLE_MINUTES + 2) * 60,
    ));
    window.run_until_parked();
    assert!(host.applied().is_empty(), "still open");
    assert!(!window.update(|_, cx| update_quiet::apply_when_idle(cx)));

    window.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(
        cx.update(update_quiet::apply_when_idle),
        "the last window closed"
    );
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// The update downloaded while a window was open, which is closed now, with Arke staying in the
/// background. Nothing has gone in yet.
fn ready_after_the_last_window(cx: &mut TestAppContext, host: &FakeHost) -> PathBuf {
    update_quiet::mark_resident(true, false);
    let window = cx.add_empty_window();
    let channel =
        window.update(|_, cx| SettingsStore::global(cx).read(cx).settings.update_channel());
    window.update(|_, cx| crate::update::checked(channel, Ok(Some(release("99.0.0"))), cx));
    window.run_until_parked();
    let file = downloaded("99.0.0");
    host.report(Report::Done(Ok(file.clone())));
    window.run_until_parked();
    window.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(host.applied().is_empty());
    file
}

/// Checking the download, copying it and starting it take seconds where security software looks at
/// each step: a background thread does it, not the turn of the UI thread that decided it.
#[gpui::test]
fn a_background_update_doesnt_hold_up_the_ui_thread(cx: &mut TestAppContext) {
    let host = fake_host_app(cx);
    let file = ready_after_the_last_window(cx, &host);
    assert!(cx.update(update_quiet::apply_when_idle));
    assert!(
        host.applied().is_empty(),
        "handed over, not done in the same turn"
    );
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// A window asked for once the background thread has the update, before it touched anything: the
/// update stays out of the way and goes in after that window closes.
#[gpui::test]
fn a_window_asked_for_meanwhile_keeps_the_update_waiting(cx: &mut TestAppContext) {
    let host = fake_host_app(cx);
    let file = ready_after_the_last_window(cx, &host);
    assert!(cx.update(update_quiet::apply_when_idle));
    crate::resident::leave();
    cx.run_until_parked();
    assert!(host.applied().is_empty(), "a window is about to open");
    assert!(matches!(
        cx.update(|cx| UpdateState::get(cx)),
        UpdateState::Ready(..)
    ));

    // It opened and closed again.
    cx.update(update_quiet::last_window_closed);
    cx.executor().advance_clock(Duration::from_secs(61));
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// The new copy blocked from starting (security software): the download is kept, nothing is
/// tried again by itself, and it still waits for the next restart.
#[gpui::test]
fn a_blocked_background_update_waits_for_the_next_restart(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, false);
    let host = fake_host_app(cx);
    host.background_blocked.store(true, Ordering::Relaxed);
    let file = ready_in_background(cx, &host);
    assert_eq!(host.applied(), [(file, Launch::Background)], "tried once");
    assert!(host.discarded.lock().is_empty(), "the download is kept");
    cx.executor().advance_clock(Duration::from_secs(
        u64::from(update_quiet::IDLE_MINUTES + 3) * 60,
    ));
    cx.run_until_parked();
    assert!(
        !cx.update(update_quiet::apply_when_idle),
        "not again by itself"
    );
    assert_eq!(host.applied().len(), 1);
    assert!(matches!(
        cx.update(|cx| UpdateState::get(cx)),
        UpdateState::Ready(..)
    ));
}

/// An installer that failed on this version before (#1723; Arke was started again since): it isn't
/// put in by itself again, over and over, and still waits for the next restart.
#[gpui::test]
fn an_update_that_failed_to_install_isnt_tried_again_by_itself(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, false);
    let host = fake_host_app(cx);
    *host.failed_before.lock() = Some("99.0.0".to_owned());
    let file = ready_in_background(cx, &host);
    cx.executor().advance_clock(Duration::from_secs(
        u64::from(update_quiet::IDLE_MINUTES + 3) * 60,
    ));
    cx.run_until_parked();
    assert!(host.applied().is_empty(), "{:?}", host.applied());
    assert!(host.discarded.lock().is_empty(), "the download is kept");
    assert!(matches!(
        cx.update(|cx| UpdateState::get(cx)),
        UpdateState::Ready(_, ref f) if *f == file
    ));

    // A later version goes in.
    *host.failed_before.lock() = Some("98.0.0".to_owned());
    assert!(cx.update(update_quiet::apply_when_idle));
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// Closing the last window puts the update in a minute later, not at once; a window opened and
/// closed again in that minute starts the wait over.
#[gpui::test]
fn it_goes_in_a_minute_after_the_last_window_closes(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, false);
    let host = fake_host_app(cx);
    let window = cx.add_empty_window();
    let channel =
        window.update(|_, cx| SettingsStore::global(cx).read(cx).settings.update_channel());
    window.update(|_, cx| crate::update::checked(channel, Ok(Some(release("99.0.0"))), cx));
    window.run_until_parked();
    let file = downloaded("99.0.0");
    host.report(Report::Done(Ok(file.clone())));
    window.run_until_parked();
    window.update(|window, _| window.remove_window());
    cx.run_until_parked();

    cx.update(update_quiet::last_window_closed);
    cx.run_until_parked();
    assert!(host.applied().is_empty(), "not at once");
    cx.executor().advance_clock(Duration::from_secs(40));
    cx.run_until_parked();
    assert!(host.applied().is_empty(), "40 seconds later");

    // Opened again and closed: the first wait ends without it, the minute starts over.
    let again = cx.add_empty_window();
    again.update(|window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(update_quiet::last_window_closed);
    cx.executor().advance_clock(Duration::from_secs(30));
    cx.run_until_parked();
    assert!(
        host.applied().is_empty(),
        "30 seconds after the second close"
    );
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// A file operation keeps it waiting; when it ends and no window is open the minute clock puts
/// the update in.
#[gpui::test]
fn a_file_operation_keeps_it_waiting(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, false);
    let host = fake_host_app(cx);
    let (id, _progress) = cx.update(|cx| OpCenter::begin(cx, "copy", None));
    let file = ready_in_background(cx, &host);
    assert!(host.applied().is_empty(), "a copy is running");
    assert!(!cx.update(update_quiet::apply_when_idle));
    cx.executor().advance_clock(Duration::from_secs(
        u64::from(update_quiet::IDLE_MINUTES + 2) * 60,
    ));
    cx.run_until_parked();
    assert!(host.applied().is_empty(), "the copy is still running");

    cx.update(|cx| OpCenter::finish::<String>(cx, id, "copy", &Ok(OpOutcome::Done)));
    cx.executor().advance_clock(Duration::from_secs(
        u64::from(update_quiet::IDLE_MINUTES) * 60 + 61,
    ));
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// Nothing downloaded in the background, nothing goes in.
#[gpui::test]
fn nothing_goes_in_without_a_background_download(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, false);
    let host = fake_host_app(cx);
    assert!(!cx.update(update_quiet::apply_when_idle), "nothing waits");
    assert!(host.applied().is_empty());
}

/// Started in the background at sign-in (after Windows restarted), an update waiting from before
/// goes in about a minute later instead of half an hour.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn after_a_background_start_it_goes_in_soon(cx: &mut TestAppContext) {
    update_quiet::mark_resident(true, true);
    let host = fake_host_app(cx);
    let file = downloaded("99.0.0");
    cx.update(|cx| update_quiet::restore(file.clone(), cx));
    cx.executor().advance_clock(Duration::from_secs(61));
    cx.run_until_parked();
    assert_eq!(host.applied(), [(file, Launch::Background)]);
}

/// Not resident (closing the last window quits) or needing approval: it waits for a restart.
#[gpui::test]
fn no_background_update_without_residency_or_with_an_approval_prompt(cx: &mut TestAppContext) {
    update_quiet::mark_resident(false, false);
    let host = fake_host_app(cx);
    ready_in_background(cx, &host);
    assert!(!cx.update(update_quiet::apply_when_idle), "not resident");
    cx.executor().advance_clock(Duration::from_secs(
        u64::from(update_quiet::IDLE_MINUTES + 2) * 60,
    ));
    cx.run_until_parked();
    assert!(host.applied().is_empty(), "not resident");

    update_quiet::mark_resident(true, false);
    host.needs_approval.store(true, Ordering::Relaxed);
    let channel = cx.update(|cx| SettingsStore::global(cx).read(cx).settings.update_channel());
    cx.update(|cx| crate::update::checked(channel, Ok(Some(release("99.1.0"))), cx));
    cx.run_until_parked();
    let setup = PathBuf::from(r"C:\fake\updates\arke-99.1.0-setup.exe");
    host.report(Report::Done(Ok(setup)));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(
        u64::from(update_quiet::IDLE_MINUTES + 2) * 60,
    ));
    cx.run_until_parked();
    assert!(
        host.applied().is_empty(),
        "the installer would ask for approval"
    );
}

/// The states a found update goes through with automatic updates on, in order: downloading
/// (before any progress, too), then ready. It is never "available" with buttons first.
#[gpui::test]
fn a_found_update_is_never_available_with_automatic_updates_on(cx: &mut TestAppContext) {
    let host = fake_host_app(cx);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    cx.update(|cx| {
        cx.observe_global::<UpdateState>(move |cx| log.lock().push(UpdateState::get(cx)))
            .detach();
    });
    let channel = cx.update(|cx| SettingsStore::global(cx).read(cx).settings.update_channel());
    cx.update(|cx| UpdateState::set_for_test(cx, UpdateState::Checking));
    cx.update(|cx| crate::update::checked(channel, Ok(Some(release("99.0.0"))), cx));
    cx.run_until_parked();
    host.report(Report::Progress(43, 100));
    cx.run_until_parked();
    host.report(Report::Done(Ok(downloaded("99.0.0"))));
    cx.run_until_parked();

    let seen = seen.lock().clone();
    assert!(
        !seen.iter().any(|s| matches!(s, UpdateState::Available(_))),
        "{seen:?}"
    );
    let steps: Vec<&str> = seen
        .iter()
        .map(|s| match s {
            UpdateState::Checking => "checking",
            UpdateState::Downloading(_, 0, 100) => "found",
            UpdateState::Downloading(_, 43, 100) => "43%",
            UpdateState::Ready(..) => "ready",
            _ => "other",
        })
        .collect();
    assert_eq!(steps.first(), Some(&"checking"));
    assert!(!steps.contains(&"other"), "{steps:?}");
    let at = |name: &str| steps.iter().position(|s| *s == name);
    assert!(at("checking") < at("found"), "{steps:?}");
    assert!(at("found") < at("43%"), "{steps:?}");
    assert!(at("43%") < at("ready"), "{steps:?}");
}

/// Turning automatic updates on checks right away, on the channel in use; turning them off
/// doesn't.
#[gpui::test]
fn turning_automatic_updates_on_checks_right_away(cx: &mut TestAppContext) {
    let host = fake_host_app(cx);
    let flip = |cx: &mut TestAppContext, on: bool| {
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.update_auto = on, cx));
            crate::update::auto_changed(cx);
        });
    };
    flip(cx, false);
    assert_eq!(cx.update(|cx| UpdateState::get(cx)), UpdateState::Idle);
    flip(cx, true);
    assert_eq!(
        cx.update(|cx| UpdateState::get(cx)),
        UpdateState::Checking,
        "checking at once"
    );
    wait_for_check(&host);
    let channel = cx.update(|cx| SettingsStore::global(cx).read(cx).settings.update_channel());
    assert_eq!(*host.checks.lock(), [channel]);
}

/// Waits for the check thread to reach the fake host.
fn wait_for_check(host: &FakeHost) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.checks.lock().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "no check was asked for"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// In Settings the switch does it: pressing "Update automatically" on starts a check.
#[gpui::test]
fn the_settings_switch_checks_right_away(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.update_auto = false, cx));
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    expand_card(cx, &t!("update.title"));
    press_as(cx, "Switch", &t!("update.auto"));
    assert!(cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.update_auto));
    // The fake's check answers at once on its thread, so it may be over already.
    let now = state(cx);
    assert!(
        matches!(now, UpdateState::Checking | UpdateState::UpToDate),
        "{now:?}"
    );
    wait_for_check(&host);
}

/// One card, changing in place, with automatic updates on: found and downloading with a percent
/// and no buttons, then downloaded with "Restart now".
#[gpui::test]
fn the_card_goes_from_found_to_ready_without_the_available_step(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    expand_card(cx, &t!("update.title"));
    let status = |cx: &mut VisualTestContext| {
        screen::connect(cx);
        screen::Screen::read(cx).labels("Status")
    };
    let buttons = |cx: &mut VisualTestContext| {
        screen::connect(cx);
        screen::Screen::read(cx).labels("Button")
    };
    let found = |percent: u32| {
        t!(
            "update.found_downloading",
            version = "99.0.0",
            percent = percent
        )
        .into_owned()
    };

    check_finds(cx, "99.0.0");
    assert!(status(cx).contains(&found(0)), "{:?}", status(cx));
    for label in [t!("update.install"), t!("update.notes")] {
        assert!(!buttons(cx).contains(&label.into_owned()), "no buttons yet");
    }

    host.report(Report::Progress(43, 100));
    cx.run_until_parked();
    assert!(status(cx).contains(&found(43)), "{:?}", status(cx));

    host.report(Report::Done(Ok(downloaded("99.0.0"))));
    cx.run_until_parked();
    let ready = format!(
        "{}\n{}",
        t!("update.available", version = "99.0.0"),
        t!("update.ready", version = "99.0.0")
    );
    assert!(status(cx).contains(&ready), "{:?}", status(cx));
    assert!(buttons(cx).contains(&t!("update.restart").into_owned()));
}

/// With automatic updates off it is offered by hand: "available" with What's new and "Download
/// and update".
#[gpui::test]
fn with_automatic_updates_off_the_card_offers_the_download(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.update_auto = false, cx));
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    expand_card(cx, &t!("update.title"));

    check_finds(cx, "99.0.0");
    assert!(host.asked().is_empty(), "nothing downloads by itself");
    screen::connect(cx);
    let status = screen::Screen::read(cx).labels("Status");
    let available = t!("update.available", version = "99.0.0").into_owned();
    assert!(status.contains(&available), "{status:?}");
    let buttons = screen::Screen::read(cx).labels("Button");
    assert!(buttons.contains(&t!("update.install").into_owned()));
    assert!(buttons.contains(&t!("update.notes").into_owned()));
}

/// An installer for a folder that can't be written without approval (#2165, a per-user install
/// under a Program Files folder): the card says Windows will ask, offers "Update" instead of
/// "Restart now", and says how to have updates install by themselves when asked. Pressed, the
/// installer runs as administrator through the host; declined, the card says so and that this
/// version stays, and offers to try again; done, Arke quits for the new version. Nothing runs it
/// otherwise, not even quitting.
#[gpui::test]
fn an_installer_needing_approval_is_offered_as_administrator(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let host = fake_host(cx);
    host.needs_approval.store(true, Ordering::Relaxed);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    expand_card(cx, &t!("update.title"));

    check_finds(cx, "99.1.0");
    let setup = PathBuf::from(r"C:\fake\updates\arke-99.1.0-setup.exe");
    host.report(Report::Done(Ok(setup.clone())));
    cx.run_until_parked();
    let shows = |cx: &mut VisualTestContext, title: &str, line: &str| {
        screen::connect(cx);
        let status = screen::Screen::read(cx).labels("Status");
        let expected = format!("{title}\n{line}");
        assert!(status.contains(&expected), "{expected:?}: {status:?}");
    };
    shows(
        cx,
        &t!("update.available", version = "99.1.0"),
        &t!("update.admin_ready"),
    );
    assert!(!drawn(cx, "update-admin-reinstall"), "only when asked");
    press_as(cx, "Link", &t!("update.admin_how"));
    assert!(drawn(cx, "update-admin-reinstall"));
    let buttons = screen::Screen::read(cx).labels("Button");
    assert!(
        buttons.contains(&t!("update.now").into_owned()),
        "{buttons:?}"
    );
    assert!(
        !buttons.contains(&t!("update.restart").into_owned()),
        "{buttons:?}"
    );

    quit_as(cx, Some(QuitReason::User));
    assert!(host.applied().is_empty(), "not as Arke quits");
    assert!(host.as_admin.lock().is_empty(), "not without the button");

    // Declined: nothing changed, and it says so in the same place.
    host.admin_refused.store(true, Ordering::Relaxed);
    let bounds = cx.debug_bounds("update-as-admin").expect("the button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(*host.as_admin.lock(), std::slice::from_ref(&setup));
    assert!(host.applied().is_empty(), "never run without approval");
    assert!(
        matches!(state(cx), UpdateState::Canceled(ref r, ref f, Stopped::Declined) if r.version == "99.1.0" && *f == setup)
    );
    let stays = t!(
        "update.stays",
        why = t!("update.declined"),
        version = crate::build_info::VERSION
    );
    shows(cx, &t!("update.canceled", version = "99.1.0"), &stays);
    assert!(!cx.update(|_, cx| crate::update::admin_setup_running(cx)));

    // Tried again and approved: Arke quits, and the new version starts.
    host.admin_refused.store(false, Ordering::Relaxed);
    press_as(cx, "Button", &t!("update.retry"));
    assert_eq!(*host.as_admin.lock(), [setup.clone(), setup]);
    assert!(update_quiet::quit_noted());
    assert!(!cx.update(|_, cx| crate::update::admin_setup_running(cx)));
}
