// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the Recycle Bin page: restoring, purging and emptying.

use super::screen::{self, Node, Screen};
use super::*;

/// Sizes the window to show the page and connects a screen reader to it.
pub(super) fn read_bin(cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
}

/// The Recycle Bin page, which a screen reader finds as a list named after it.
fn bin_list(screen: &Screen) -> Node<'_> {
    let title = t!("recycle.title");
    screen
        .with_role("ListBox")
        .find(|l| l.label() == title)
        .expect("the Recycle Bin is shown")
}

/// The item's name a row is read with, before its details.
fn row_name(row: &Node<'_>) -> String {
    row.label()
        .split(", ")
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The page's nodes with `role`, in order.
fn bin_nodes(cx: &mut VisualTestContext, role: &str) -> Vec<(String, Option<bool>)> {
    let screen = Screen::read(cx);
    bin_list(&screen)
        .descendants()
        .iter()
        .filter(|n| n.role() == role)
        .map(|n| (n.label().to_owned(), n.selected()))
        .collect()
}

/// The names in the rows shown, top to bottom.
pub(super) fn bin_rows(cx: &mut VisualTestContext) -> Vec<String> {
    let screen = Screen::read(cx);
    bin_list(&screen)
        .descendants()
        .iter()
        .filter(|n| n.role() == "ListBoxOption")
        .map(row_name)
        .collect()
}

/// The names of the rows selected, top to bottom.
pub(super) fn bin_selected(cx: &mut VisualTestContext) -> Vec<String> {
    let screen = Screen::read(cx);
    bin_list(&screen)
        .descendants()
        .iter()
        .filter(|n| n.role() == "ListBoxOption" && n.selected() == Some(true))
        .map(row_name)
        .collect()
}

/// How many rows the list has, drawn or not.
pub(super) fn bin_count(cx: &mut VisualTestContext) -> u64 {
    let screen = Screen::read(cx);
    bin_list(&screen).json()["aria"]["size_of_set"]
        .as_u64()
        .unwrap_or_default()
}

/// Whether the list (or a row in it) has the keyboard.
pub(super) fn bin_focused(cx: &mut VisualTestContext) -> bool {
    let screen = Screen::read(cx);
    let list = bin_list(&screen);
    screen
        .focused()
        .is_some_and(|f| f.id() == list.id() || list.descendants().iter().any(|n| n.id() == f.id()))
}

/// The command bar's status line.
pub(super) fn bin_status(cx: &mut VisualTestContext) -> String {
    bin_nodes(cx, "Label")
        .into_iter()
        .next()
        .map_or_default(|(label, _)| label)
}

/// The message shown in place of the rows (loading, empty, unreadable), if any.
fn bin_message(cx: &mut VisualTestContext) -> Option<String> {
    bin_nodes(cx, "Label")
        .into_iter()
        .nth(1)
        .map(|(label, _)| label)
}

/// The page's error toasts.
fn bin_alerts(cx: &mut VisualTestContext) -> Vec<String> {
    bin_nodes(cx, "Alert")
        .into_iter()
        .map(|(label, _)| label)
        .collect()
}

/// Whether a permanent delete runs: the status says so.
fn purging(cx: &mut VisualTestContext) -> bool {
    bin_status(cx) == t!("recycle.purging")
}

/// Presses the page's control labelled `name`, as a screen reader's "click" does.
fn press_in_bin(cx: &mut VisualTestContext, role: &str, name: &str) {
    let id = {
        let screen = Screen::read(cx);
        bin_list(&screen)
            .descendants()
            .into_iter()
            .find(|n| n.role() == role && (n.label() == name || row_name(n) == name))
            .unwrap_or_else(|| panic!("no {role} {name:?} on the page"))
            .id()
    };
    cx.simulate_a11y_action(id, gpui::AccessibleAction::Click);
    cx.run_until_parked();
}

/// Presses the command bar button labelled `name`; whether a confirmation opened.
fn press(cx: &mut VisualTestContext, name: &str) -> bool {
    press_in_bin(cx, "Button", name);
    asking(cx)
}

/// Clicks the row of `name`, which selects it alone.
fn click_row(cx: &mut VisualTestContext, name: &str) {
    press_in_bin(cx, "ListBoxOption", name);
}

/// Whether a confirmation is open.
fn asking(cx: &mut VisualTestContext) -> bool {
    Screen::read(cx).with_role("AlertDialog").next().is_some()
}

/// Answers the open confirmation: its OK button, or Cancel.
fn answer(cx: &mut VisualTestContext, yes: bool) {
    let cancel = t!("confirm.cancel");
    let id = {
        let screen = Screen::read(cx);
        let dialog = screen
            .with_role("AlertDialog")
            .next()
            .expect("a confirmation is open");
        dialog
            .descendants()
            .into_iter()
            .find(|n| n.role() == "Button" && (n.label() == cancel) != yes)
            .expect("the confirmation's buttons")
            .id()
    };
    cx.simulate_a11y_action(id, gpui::AccessibleAction::Click);
    cx.run_until_parked();
}

/// Whether Restore all and Empty are offered: Empty asks (and is cancelled here).
fn offers_whole_bin(cx: &mut VisualTestContext) -> bool {
    let asks = press(cx, &t!("recycle.empty_bin"));
    if asks {
        answer(cx, false);
    }
    asks
}

/// #285: the Recycle Bin the early path opened is where a File Explorer window on it that comes
/// anyway shows, while that page is open; a folder window doesn't go there, and once the page
/// closed nothing is marked.
#[gpui::test]
fn a_late_recycle_bin_window_shows_in_the_page_opened_early(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\home");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\home"));
    let merge = |cx: &mut VisualTestContext, target: &Target| {
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.merge_early(target, Vec::new(), window, cx))
        })
    };
    assert!(!merge(cx, &Target::RecycleBin), "nothing marked yet");
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_external(Target::RecycleBin, Vec::new(), window, cx);
            ws.mark_early(&Target::RecycleBin, cx);
        });
    });
    cx.run_until_parked();
    let tabs = ws.update(cx, |ws, _| ws.tab_views().count());
    assert_eq!(tabs, 2, "the page has a tab of its own");
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
    assert!(merge(cx, &Target::RecycleBin));
    ws.update(cx, |ws, _| {
        assert_eq!(ws.tab_views().count(), tabs, "no other tab");
        assert_eq!(ws.active, 1, "the page's tab comes forward");
    });
    assert!(!merge(cx, &Target::RecycleBin), "used once");
    assert!(!merge(cx, &Target::Folder(PathBuf::from(r"C:\home"))));
    // Marked again (another launch), then the page closes: the mark goes with it.
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.mark_early(&Target::RecycleBin, cx)));
    // The page has a tab of its own and nothing before it: Back closes it.
    click_drawn(cx, "back");
    cx.run_until_parked();
    assert!(
        !merge(cx, &Target::RecycleBin),
        "the mark went with the page"
    );
}

/// #285: two tabs of one window marked for the same folder (two quick launches): a late File
/// Explorer window goes to the newest mark, the next to the other, then none is left.
#[gpui::test]
fn the_newest_early_mark_takes_the_late_window(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    fs.insert_many(r"C:\work", 2);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\home");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\home"));
    let work = Target::Folder(PathBuf::from(r"C:\work"));
    let mut views = Vec::new();
    for at in [1, 2] {
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.open_tab(PathBuf::from(r"C:\work"), at, true, window, cx);
                ws.mark_early(&work, cx);
            });
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "work", loaded(r"C:\work"));
        views.push(view);
    }
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
    let merge = |cx: &mut VisualTestContext| {
        let select = vec![Arc::from("file_000001.txt")];
        cx.update(|window, cx| ws.update(cx, |ws, cx| ws.merge_early(&work, select, window, cx)))
    };
    assert!(merge(cx));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 2, "the newer tab");
    assert_eq!(
        views[1].update(cx, |v, _| selected_names(v)),
        ["file_000001.txt"]
    );
    assert!(views[0].update(cx, |v, _| selected_names(v)).is_empty());
    assert!(merge(cx));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1, "then the older one");
    assert!(!merge(cx), "both used");
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 3);
}

/// Ctrl+Z undoes the last file operation where no file list has the keyboard too: right after a
/// restore on the Recycle Bin page, on Home and in the sidebar, whose folders can be deleted.
#[gpui::test]
fn ctrl_z_undoes_on_the_pages_and_in_the_sidebar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    let undoes = |cx: &mut VisualTestContext, name: &str| {
        let op = crate::shell::FileOp::NewFolder {
            parent: PathBuf::from(r"C:\o"),
            name: name.to_owned(),
        };
        view.update(cx, |v, cx| {
            v.run_op(op, crate::explorer::ops::OpFollowUp::default(), cx);
        });
        wait_until(cx, &view, "the folder made", |v| v.running.count() == 0);
        cx.simulate_keystrokes("ctrl-z");
        wait_until(cx, &view, "undone", |v| v.running.count() == 0);
        let made = Path::new(r"C:\o").join(name);
        assert_eq!(
            std::mem::take(&mut *shell.undone.lock()),
            [crate::shell::Undo::Remove(vec![made])],
            "{name}"
        );
    };
    undoes(cx, "in the list");
    cx.simulate_keystrokes("f6");
    undoes(cx, "in the sidebar");
    // Nothing left to undo: every page says so, as the list does.
    let says_so = |cx: &mut VisualTestContext, place: &str| {
        view.update(cx, |v, _| v.notice.text = None);
        cx.simulate_keystrokes("ctrl-z");
        let said = t!("undo.nothing");
        assert!(
            screen::Screen::read(cx)
                .with_role("Status")
                .any(|n| n.label().contains(&*said)),
            "{place}"
        );
    };
    open_recycle(cx);
    undoes(cx, "on the Recycle Bin page");
    says_so(cx, "on the Recycle Bin page");
    open_home(cx, false);
    undoes(cx, "on Home");
    says_so(cx, "on Home");
}

/// Recycle bin page lists items newest first. Restore doesn't ask; permanent delete and empty
/// confirm first and cancel does nothing. The list refreshes afterwards, and neither listing nor
/// operations run on the UI thread.
#[gpui::test]
fn recycle_bin_page_restores_and_purges(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let item = |name: &str, secs: u64, size: u64| crate::shell::RecycledItem {
        now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
        name: name.to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size,
        is_dir: false,
    };
    *shell.recycled.lock() = vec![
        item("old.txt", 100, 1),
        item("new.txt", 300, 2),
        item("mid.txt", 200, 3),
    ];
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    open_recycle(cx);
    assert!(
        ws.update(cx, |ws, _| ws.recycle_for_test()).is_some(),
        "page should be open"
    );
    let wait_for = |cx: &mut VisualTestContext, what: &str, want: &[&str]| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            let now = bin_rows(cx);
            if now == want {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {now:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for(cx, "items not listed", &["new.txt", "mid.txt", "old.txt"]);
    let (restore, purge) = (t!("recycle.restore"), t!("recycle.purge"));

    // Permanent delete asks first; cancel does nothing.
    click_row(cx, "mid.txt");
    assert!(press(cx, &purge));
    answer(cx, false);
    assert!(shell.purged.lock().is_empty());
    assert_eq!(bin_rows(cx).len(), 3);

    // Confirm: only the selected item is deleted.
    assert!(press(cx, &purge));
    answer(cx, true);
    wait_for(cx, "item not deleted", &["new.txt", "old.txt"]);
    assert_eq!(*shell.purged.lock(), ["mid.txt"]);

    // Restore doesn't ask: back to the original folder.
    click_row(cx, "old.txt");
    assert!(!press(cx, &restore));
    wait_for(cx, "item not restored", &["new.txt"]);
    assert_eq!(
        *shell.undone.lock(),
        [crate::shell::Undo::PutBack(vec![crate::shell::PutBack {
            now: r"C:\$Recycle.Bin\S-1\$Rold.txt".to_owned(),
            parent: PathBuf::from(r"C:\o"),
            name: "old.txt".to_owned(),
        }])]
    );

    // Nothing selected: restore and permanent delete do nothing.
    assert!(bin_selected(cx).is_empty());
    assert!(!press(cx, &purge));
    assert!(!press(cx, &restore));
    cx.run_until_parked();
    assert_eq!(shell.purged.lock().len(), 1);
    assert_eq!(shell.undone.lock().len(), 1);

    // Empty: asks first, then deletes everything.
    assert!(press(cx, &t!("recycle.empty_bin")));
    answer(cx, true);
    wait_for(cx, "bin not emptied", &[]);
    assert_eq!(*shell.purged.lock(), ["mid.txt", "new.txt"]);
}

/// Emptying the bin is Arke's own operation: after Arke's confirmation it runs in the background
/// with a progress toast and an operation center entry, and Cancel in the toast stops it before
/// the next item. What was already deleted is gone; the rest stays listed.
#[gpui::test]
fn emptying_the_bin_shows_progress_and_can_be_cancelled(cx: &mut TestAppContext) {
    use crate::op_center::JobState;
    let shell = Arc::new(FakeShell::default());
    let (gate_tx, gate) = flume::unbounded();
    *shell.purge_gate.lock() = Some(gate);
    let (_, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt", "c.txt"]);

    assert!(press(cx, &t!("recycle.empty_bin")));
    answer(cx, true);
    assert!(purging(cx));
    assert_eq!(
        purge_job(cx).map(|(state, ..)| state),
        Some(JobState::Running)
    );
    // The progress toast waits a couple of seconds; a short delete is only in the operation center.
    assert!(cx.debug_bounds("toast-ops-action-0").is_none(), "not yet");
    cx.executor().advance_clock(crate::op_center::TOAST_DELAY);
    cx.run_until_parked();
    assert!(cx.debug_bounds("toast-ops-action-0").is_some(), "Cancel");

    // One item goes; the bar moves (1 of 3).
    gate_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while purge_job(cx).map(|(_, _, done, total)| (done, total)) != Some((1, 3)) {
        assert!(Instant::now() < deadline, "first item: {:?}", purge_job(cx));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*shell.purged.lock(), ["a.txt"]);

    // Cancel: stops before the next item.
    click_drawn(cx, "toast-ops-action-0");
    for _ in 0..3 {
        gate_tx.send(()).unwrap();
    }
    wait_screen(cx, "stopped", |cx| {
        !purging(cx) && bin_rows(cx) == ["b.txt", "c.txt"]
    });
    assert_eq!(*shell.purged.lock(), ["a.txt"]);
    assert_eq!(
        purge_job(cx).map(|(state, ..)| state),
        Some(JobState::Cancelled)
    );
    let cancelled = t!("ops.cancelled", op = t!("op.delete_permanently")).into_owned();
    assert_eq!(bin_status(cx), cancelled);
    assert_eq!(bin_alerts(cx), Vec::<String>::new());
    assert!(
        cx.debug_bounds("toast-ops-action-0").is_none(),
        "toast gone"
    );
}

/// Items that can't be deleted (a file in use) don't stop the others. The error toast names them
/// and the program holding them, the operation center records the failure, the failed item stays
/// in the bin, and Close dismisses the toast.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn deleting_from_the_bin_reports_items_that_failed(cx: &mut TestAppContext) {
    use crate::op_center::JobState;
    let shell = Arc::new(FakeShell::default());
    shell.fail_delete.lock().push((
        PathBuf::from(r"C:\o\held.docx"),
        FailReason::InUse,
        vec![crate::shell::Holder {
            app: "Microsoft Word".into(),
            pid: 4242,
        }],
    ));
    let (_, cx) = open_recycle_page(cx, &shell, &["a.txt", "held.docx", "c.txt"]);

    // All three, by Ctrl+A in the list.
    click_row(cx, "a.txt");
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(bin_selected(cx), ["a.txt", "held.docx", "c.txt"]);
    assert!(press(cx, &t!("recycle.purge")));
    answer(cx, true);
    wait_screen(cx, "deleted the rest", |cx| {
        !purging(cx) && bin_rows(cx) == ["held.docx"]
    });
    assert_eq!(*shell.purged.lock(), ["a.txt", "c.txt"]);
    let failure = bin_alerts(cx).into_iter().next().expect("an error toast");
    assert!(
        failure.contains("held.docx") && failure.contains("Microsoft Word"),
        "{failure}"
    );
    assert!(
        matches!(purge_job(cx), Some((JobState::Failed(why), ..)) if why.contains("held.docx")),
        "{:?}",
        purge_job(cx)
    );

    click_drawn(cx, "recycle-error-action-0");
    assert_eq!(bin_alerts(cx), Vec::<String>::new());
    assert!(cx.debug_bounds("recycle-error-action-0").is_none());
}

/// Closing and reopening the page while the bin empties doesn't forget that it is emptying: the
/// new page shows it running and can't start emptying the same items again, and it shows what is
/// left once it ends.
#[gpui::test]
fn reopening_the_bin_while_it_empties_keeps_it_busy(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (gate_tx, gate) = flume::unbounded();
    *shell.purge_gate.lock() = Some(gate);
    let (ws, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    assert!(press(cx, &t!("recycle.empty_bin")));
    answer(cx, true);

    // Back leaves the bin for the folder it was opened over, which closes the page.
    click_drawn(cx, "back");
    cx.run_until_parked();
    open_recycle(cx);
    assert!(
        ws.update(cx, |ws, _| ws.recycle_for_test()).is_some(),
        "page should be open again"
    );
    wait_screen(cx, "listed again", |cx| bin_rows(cx) == ["a.txt", "b.txt"]);
    assert!(purging(cx));
    assert!(!offers_whole_bin(cx), "Empty is not offered while emptying");
    assert_eq!(bin_status(cx), t!("recycle.purging"));
    cx.executor().advance_clock(crate::op_center::TOAST_DELAY);
    cx.run_until_parked();
    assert!(cx.debug_bounds("toast-ops-action-0").is_some(), "Cancel");

    for _ in 0..2 {
        gate_tx.send(()).unwrap();
    }
    wait_screen(cx, "emptied", |cx| !purging(cx) && bin_rows(cx).is_empty());
    assert_eq!(*shell.purged.lock(), ["a.txt", "b.txt"], "each item once");
}

/// A drive pulled out under a tab showing the Recycle Bin: the tab's folder moves off the drive,
/// but the Recycle Bin stays open (it used to close, as if the user had navigated away).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_recycle_bin_stays_open_when_its_tabs_drive_is_removed(cx: &mut TestAppContext) {
    let home = std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from);
    let fs = FakeFs::new();
    fs.insert_dir(r"E:\photos", vec![file("a.jpg", 1)]);
    fs.insert_dir(home.clone(), vec![file("b.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"E:\photos");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"E:\photos"));
    open_recycle(cx);
    cx.run_until_parked();
    let shown = shown_page;
    let bin = shown(cx);
    assert!(bin.is_some(), "the Recycle Bin shows");

    cx.cx
        .update(|cx| crate::workspace::leave_drive_everywhere(Path::new(r"E:\"), cx));
    let home_str = home.to_string_lossy().into_owned();
    wait_until(cx, &view, "moved off the drive", loaded(&home_str));
    assert_eq!(shown(cx), bin, "the Recycle Bin is still open");
}

/// The folder the Recycle Bin returns to after its tab's drive is removed is the user folder
/// with a clean history: nothing of the drive comes along (Back would open a folder that is gone).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_recycle_bin_tab_keeps_nothing_of_a_removed_drive(cx: &mut TestAppContext) {
    let home = std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from);
    let fs = FakeFs::new();
    fs.insert_dir(r"E:\photos", vec![dir("trip")]);
    fs.insert_dir(r"E:\photos\trip", vec![file("a.jpg", 1)]);
    fs.insert_dir(home.clone(), vec![file("b.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"E:\photos");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"E:\photos"));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"E:\photos\trip"), NavKind::New, cx);
    });
    wait_until(cx, &view, "trip", loaded(r"E:\photos\trip"));
    assert!(
        view.update(cx, |v, _| v.history.can_go_back()),
        "it has a way back"
    );
    open_recycle(cx);
    cx.run_until_parked();

    cx.cx
        .update(|cx| crate::workspace::leave_drive_everywhere(Path::new(r"E:\"), cx));
    let home_str = home.to_string_lossy().into_owned();
    wait_until(cx, &view, "moved off the drive", loaded(&home_str));
    assert!(shown_page(cx).is_some(), "the Recycle Bin is still open");
    view.update(cx, |v, _| {
        assert!(!v.history.can_go_back(), "no way back to the drive");
        assert!(!v.history.can_go_forward());
    });
}

/// Opens the Recycle Bin page over `C:\o` with `shell`'s fake bin, without waiting for a listing.
fn open_bin_page<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
) -> (
    Entity<crate::recycle_bin::RecycleBin>,
    &'a mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    open_recycle(cx);
    let page = ws
        .update(cx, |ws, _| ws.recycle_for_test())
        .expect("page should be open");
    (page, cx)
}

/// Dragging the divider before a column of the bin sizes it, as the Details view's dividers do:
/// the columns are against the right edge, so dragging left widens the column. The width is the
/// one the Details view and the search results keep, and it is saved with the others.
#[gpui::test]
fn the_bins_columns_can_be_resized(cx: &mut TestAppContext) {
    use crate::prefs::Col;
    use crate::settings::SettingsStore;
    use gpui::{Modifiers, MouseButton, point, px};
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = vec![crate::shell::RecycledItem {
        now: r"C:\$Recycle.Bin\S-1\$R000001".to_owned(),
        name: "a.txt".to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1)),
        size: 1,
        is_dir: false,
    }];
    let (_page, cx) = open_bin_page(cx, &shell);
    // Wide enough for the Original location column.
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    // The bin is read on a thread of its own, and its columns show once it is listed: a busy CI
    // runner took longer than one `run_until_parked` for that.
    wait_screen(cx, "the Original location header", |cx| {
        cx.update(|window, _| window.refresh());
        cx.debug_bounds("recycle-header-From").is_some()
    });
    let header = cx
        .debug_bounds("recycle-header-From")
        .expect("the Original location header is drawn");
    let start = crate::prefs::width(Col::Location);
    assert!(
        f32::from(header.size.width - start).abs() < 1.,
        "{header:?} {start:?}"
    );

    // The divider is in the gap before the column, half a gap from its left edge.
    let (x, y) = (header.left() - crate::theme::s_12() / 2., header.center().y);
    cx.simulate_mouse_down(point(x, y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(x - px(30.), y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(x - px(60.), y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point(x - px(60.), y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let wider = crate::prefs::width(Col::Location);
    assert!(
        f32::from(wider - (start + px(60.))).abs() < 1.,
        "{start:?} -> {wider:?}"
    );
    let header = cx.debug_bounds("recycle-header-From").expect("drawn");
    assert!(
        f32::from(header.size.width - wider).abs() < 1.,
        "{header:?}"
    );
    let saved = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .column_widths
            .get(Col::Location)
    });
    assert_eq!(saved, Some(f32::from(wider).round() as u16));
    cx.update(|_, cx| crate::prefs::set_width(Col::Location, None, cx));
}

/// A double-click on a divider fits the bin's column to what the rows show in it, and Ctrl+numpad
/// plus fits them all, as in a folder's Details view. A text longer than the room there is leaves
/// Name its own.
#[gpui::test]
fn the_bins_columns_fit_their_content(cx: &mut TestAppContext) {
    use crate::prefs::Col;
    use gpui::{Modifiers, MouseButton, Pixels, point, px};
    let shell = Arc::new(FakeShell::default());
    let mut from = [
        "C:/a-folder-with-a-name-long-enough-to-need-a-wider-column",
        "C:/o",
    ];
    let fill = |shell: &FakeShell, names: &str, from: [&str; 2]| {
        *shell.recycled.lock() = from
            .iter()
            .zip(1u64..)
            .map(|(from, n)| crate::shell::RecycledItem {
                now: format!("C:/$Recycle.Bin/S-1/$R{n}"),
                name: format!("{names}{n}.txt"),
                from: PathBuf::from(from),
                deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(n)),
                size: n,
                is_dir: false,
            })
            .collect();
    };
    fill(&shell, "a", from);
    let (page, cx) = open_bin_page(cx, &shell);
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    wait_screen(cx, "the Original location", |cx| {
        cx.update(|window, _| window.refresh());
        cx.debug_bounds("recycle-from-0").is_some()
    });
    let fitted = |text: &str| -> Pixels {
        // The test text system draws every character 0.6 em wide; a little air after it.
        let chars = f32::from(u16::try_from(text.chars().count()).expect("a short text"));
        (px(chars * 12. * 0.6) + px(4.)).ceil()
    };
    let double_click = |cx: &mut VisualTestContext, column: &'static str| {
        let header = cx.debug_bounds(column).expect("the header is drawn");
        let at = point(header.left() - crate::theme::s_12() / 2., header.center().y);
        for click_count in [1, 2] {
            cx.simulate_event(gpui::MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(gpui::MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::none(),
                click_count,
            });
        }
        cx.run_until_parked();
    };

    double_click(cx, "recycle-header-From");
    let width = crate::prefs::width(Col::Location);
    assert_eq!(width, fitted(from[0]));
    let saved = cx.update(|_, cx| {
        let store = crate::settings::SettingsStore::global(cx).read(cx);
        store.settings.column_widths.get(Col::Location)
    });
    assert_eq!(saved, Some(f32::from(width) as u16));
    assert_eq!(crate::prefs::user_width(Col::Size), None, "it alone");

    // All at once, to a path the list has no room for.
    let long = format!("C:/{}", "x".repeat(300));
    from[0] = &long;
    fill(&shell, "b", from);
    page.update(cx, crate::recycle_bin::RecycleBin::reload);
    wait_screen(cx, "the new items", |cx| {
        bin_rows(cx) == ["b2.txt", "b1.txt"]
    });
    cx.simulate_resize(gpui::size(px(1300.), px(900.)));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    cx.dispatch_action(crate::explorer::FitColumns);
    cx.run_until_parked();
    assert!(crate::prefs::width(Col::Size) < Col::Size.default_width());
    let name = cx.debug_bounds("recycle-header-Name").expect("drawn");
    assert!(name.size.width >= px(199.), "{name:?}");
    let drawn = cx.debug_bounds("recycle-header-From").expect("still there");
    assert!(
        (drawn.size.width - crate::prefs::width(Col::Location)).abs() <= px(1.),
        "as wide as it can be: {drawn:?}"
    );

    // Tiles have no columns.
    cx.update(|_, cx| {
        for col in [Col::Location, Col::Modified, Col::Size] {
            crate::prefs::set_width(col, None, cx);
        }
    });
    cx.dispatch_action(crate::explorer::ViewIcons);
    cx.run_until_parked();
    cx.dispatch_action(crate::explorer::FitColumns);
    cx.run_until_parked();
    assert_eq!(crate::prefs::user_width(Col::Size), None);
}

/// #2752: the bin's sizes are written as large as its dates and its locations.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_bins_sizes_are_as_large_as_its_dates(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = open_recycle_page(cx, &shell, &["a.txt"]);
    // Wide enough for the Original location column.
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    wait_screen(cx, "the Original location", |cx| {
        cx.update(|window, _| window.refresh());
        cx.debug_bounds("recycle-from-0").is_some()
    });
    // No cell is given a height: each is its line of text.
    let mut line = |cell| cx.debug_bounds(cell).expect("drawn").size.height;
    let date = line("recycle-deleted-0");
    assert_eq!([line("recycle-size-0"), line("recycle-from-0")], [date; 2]);
}

/// Dragged as far left as it goes, in a window whose width isn't a whole number of pixels too, the
/// Original location column stays, and so does its divider; made wide in a big window it is cut to
/// the room a smaller one has. Both ways it can be dragged narrower again (#2669).
#[gpui::test]
fn the_bins_original_location_column_never_drags_itself_away(cx: &mut TestAppContext) {
    use crate::prefs::Col;
    use gpui::{Modifiers, MouseButton, point, px};
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = vec![crate::shell::RecycledItem {
        now: r"C:\$Recycle.Bin\S-1\$R000001".to_owned(),
        name: "a.txt".to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1)),
        size: 1,
        is_dir: false,
    }];
    let (_page, cx) = open_bin_page(cx, &shell);
    let settled = |cx: &mut VisualTestContext| {
        // The list's width is measured while drawing, and the columns follow in the next frame.
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    let drag = |cx: &mut VisualTestContext, column: &'static str, by: f32| {
        let header = cx.debug_bounds(column).expect("the header is drawn");
        let (x, y) = (header.left() - crate::theme::s_12() / 2., header.center().y);
        cx.simulate_mouse_down(point(x, y), MouseButton::Left, Modifiers::none());
        for part in [0.5, 1.] {
            let to = point(x + px(by * part), y);
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        }
        cx.simulate_mouse_up(point(x + px(by), y), MouseButton::Left, Modifiers::none());
        settled(cx);
    };
    let from = |cx: &mut VisualTestContext| cx.debug_bounds("recycle-header-From");

    for width in [1300., 1300.4, 1300.6, 1300.8] {
        cx.simulate_resize(gpui::size(px(width), px(900.)));
        wait_screen(cx, "the Original location header", |cx| {
            cx.update(|window, _| window.refresh());
            cx.debug_bounds("recycle-header-From").is_some()
        });
        settled(cx);
        drag(cx, "recycle-header-From", -1500.);
        assert!(from(cx).is_some(), "{width}: gone after dragging it wide");
        // The columns after it take only what is left, too.
        drag(cx, "recycle-header-Deleted", -1500.);
        assert!(from(cx).is_some(), "{width}: gone after dragging Deleted");
        cx.update(|_, cx| {
            for col in [Col::Location, Col::Modified] {
                crate::prefs::set_width(col, None, cx);
            }
        });
    }

    cx.simulate_resize(gpui::size(px(1800.), px(900.)));
    settled(cx);
    drag(cx, "recycle-header-From", -1500.);
    let wide = from(cx).expect("shown").size.width;
    cx.simulate_resize(gpui::size(px(1300.), px(900.)));
    settled(cx);
    let cut = from(cx).expect("cut to the room, not gone").size.width;
    assert!(cut < wide, "{cut:?} {wide:?}");
    let name = cx.debug_bounds("recycle-header-Name").expect("Name");
    assert!(name.size.width >= px(199.), "{name:?}");
    drag(cx, "recycle-header-From", 40.);
    let now = from(cx).expect("shown").size.width;
    assert!(
        f32::from(cut - px(40.) - now).abs() < 1.5,
        "it follows the pointer from where it was: {cut:?} -> {now:?}"
    );
    cx.update(|_, cx| crate::prefs::set_width(Col::Location, None, cx));
}

/// Scrolls the Recycle Bin's list to its end with the wheel.
fn scroll_bin_to_end(cx: &mut VisualTestContext) {
    let list = cx
        .debug_bounds("recycle-list")
        .expect("the list is drawn")
        .center();
    cx.simulate_event(gpui::ScrollEvent {
        position: list,
        delta: gpui::ScrollDelta::Lines(gpui::point(0., -1_000_000.)),
        ..gpui::ScrollEvent::default()
    });
    cx.run_until_parked();
}

/// #660: a bin of 20,000 items, big folders among them, read slowly. The first items show as
/// soon as they are read, without waiting for the rest; Restore all and Empty wait for the whole
/// bin; window activation meanwhile doesn't start the listing over (it used to, so a slow bin
/// never showed); and the listing ends with every item, newest first, and no "Loading" left.
#[gpui::test]
fn a_big_bin_shows_its_first_items_while_the_rest_is_read(cx: &mut TestAppContext) {
    const TOTAL: usize = 20_000;
    const CHUNK: usize = 500;
    const FOLDER: u64 = 5 << 30;
    let shell = Arc::new(FakeShell::default());
    let (gate_tx, gate) = flume::unbounded();
    *shell.recycle_gate.lock() = Some(gate);
    shell.recycle_chunk.store(CHUNK, Ordering::Relaxed);
    *shell.recycled.lock() = (0..TOTAL)
        .map(|ix| {
            let folder = ix % 10 == 0;
            crate::shell::RecycledItem {
                now: format!(r"C:\$Recycle.Bin\S-1\$R{ix:06}"),
                name: if folder {
                    format!("folder {ix}")
                } else {
                    format!("file {ix}.txt")
                },
                from: PathBuf::from(r"C:\o"),
                deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(ix as u64)),
                size: if folder { FOLDER } else { 1 },
                is_dir: folder,
            }
        })
        .collect();
    let (page, cx) = open_bin_page(cx, &shell);

    // The first batch shows while the rest waits on the slow bin.
    wait_screen(cx, "the first batch", |cx| bin_count(cx) == CHUNK as u64);
    assert_eq!(bin_message(cx), None, "the items show, not Loading");
    assert_eq!(
        bin_status(cx),
        tn!("recycle.listing", CHUNK).into_owned(),
        "the rest is still read"
    );
    assert!(!offers_whole_bin(cx), "Restore all and Empty wait");

    // Window activation goes on with the listing running, rather than starting over.
    for _ in 0..3 {
        page.update(cx, crate::recycle_bin::RecycleBin::refresh);
        cx.run_until_parked();
    }
    assert_eq!(shell.recycle_listings.load(Ordering::Relaxed), 1);

    for _ in 1..TOTAL / CHUNK {
        gate_tx.send(()).unwrap();
    }
    // The listing ends: the status gives the whole bin's count and size.
    let folders = (TOTAL / 10) as u64;
    let size = folders * FOLDER + (TOTAL as u64 - folders);
    let summary = tn!(
        "recycle.summary",
        TOTAL,
        size = arke_core::format::format_size(size)
    )
    .into_owned();
    wait_screen(cx, "the whole bin", |cx| bin_status(cx) == summary);
    assert_eq!(bin_count(cx), TOTAL as u64);
    assert_eq!(
        bin_rows(cx).first().map(String::as_str),
        Some("file 19999.txt"),
        "newest first"
    );
    scroll_bin_to_end(cx);
    assert_eq!(bin_rows(cx).last().map(String::as_str), Some("folder 0"));
    assert_eq!(bin_message(cx), None);
    assert!(offers_whole_bin(cx));
    assert_eq!(shell.recycle_listings.load(Ordering::Relaxed), 1);
}

/// #660: a bin that can't be listed says why instead of staying on "Loading": with nothing read,
/// the reason shows in place of the list; with a part read, those items show and the reason is in
/// a toast, and Restore all and Empty wait for a whole listing.
#[gpui::test]
fn a_bin_that_cant_be_listed_says_why_instead_of_loading(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.recycle_error.lock() = Some("The bin can't be read".to_owned());
    let (page, cx) = open_bin_page(cx, &shell);
    // The reason shows in place of the list, not "Loading".
    wait_screen(cx, "the listing ends", |cx| {
        bin_message(cx).as_deref() == Some("The bin can't be read")
    });

    // Part of it read.
    let item = |name: &str, secs: u64| crate::shell::RecycledItem {
        now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
        name: name.to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size: 1,
        is_dir: false,
    };
    *shell.recycled.lock() = vec![item("a.txt", 100), item("b.txt", 200)];
    page.update(cx, crate::recycle_bin::RecycleBin::reload);
    // The listing ends with the reason in a toast.
    wait_screen(cx, "partly listed", |cx| {
        bin_alerts(cx) == ["The bin can't be read"]
    });
    assert_eq!(bin_rows(cx), ["b.txt", "a.txt"]);
    assert_eq!(
        bin_message(cx),
        None,
        "the items show, not Loading or the reason"
    );
    assert!(!offers_whole_bin(cx), "only part of the bin is listed");

    // Readable again: the whole bin.
    *shell.recycle_error.lock() = None;
    page.update(cx, crate::recycle_bin::RecycleBin::reload);
    wait_screen(cx, "listed whole", offers_whole_bin);
    assert_eq!(bin_rows(cx), ["b.txt", "a.txt"]);
}

/// What a screen reader reads as focused now, as (role, label).
fn bin_reads(cx: &mut VisualTestContext) -> (String, String) {
    let screen = Screen::read(cx);
    let on = screen.focused().expect("something has the focus");
    (on.role().to_owned(), on.label().to_owned())
}

/// The bin's menu from the keyboard (#795): the menu key, Shift+F10 and Shift with the menu key
/// open the menu of the item the cursor is on, which takes the keyboard; Esc gives it back to the
/// list. The arrows walk the menu's rows, read as focused, and Enter runs one as its click does.
/// Enter on a row opens that menu too: the bin has no default command, and Enter doing nothing
/// left a screen reader user stuck (#795).
#[gpui::test]
fn the_bin_menu_works_from_the_keyboard(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let item = |name: &str, secs: u64| crate::shell::RecycledItem {
        now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
        name: name.to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size: 1,
        is_dir: false,
    };
    *shell.recycled.lock() = vec![item("old.txt", 100), item("new.txt", 300)];
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    open_recycle(cx);
    wait_screen(cx, "listed", |cx| bin_rows(cx) == ["new.txt", "old.txt"]);
    let (restore, origin, purge) = (
        t!("recycle.restore").into_owned(),
        t!("recycle.open_from").into_owned(),
        t!("recycle.purge").into_owned(),
    );

    cx.simulate_keystrokes("down");
    assert_eq!(bin_selected(cx), ["new.txt"]);
    assert!(bin_focused(cx));
    for keys in ["menu", "shift-f10", "shift-menu"] {
        cx.simulate_keystrokes(keys);
        let (role, _) = bin_reads(cx);
        assert_eq!(role, "Menu", "{keys} opens the menu, which has the keys");
        let rows = Screen::read(cx).labels("MenuItem");
        let all = [&restore, &origin, &t!("menu.cut").into_owned(), &purge].map(String::clone);
        for row in &all {
            assert!(rows.contains(row), "{keys}: {row} in {rows:?}");
        }
        assert_eq!(
            super::side_menus::labels(cx),
            Some(all.to_vec()),
            "{keys}: every row the arrows walk is drawn"
        );
        cx.simulate_keystrokes("escape");
        let (role, name) = bin_reads(cx);
        assert_eq!(
            role, "ListBoxOption",
            "{keys}: Esc gives the keys back to the list"
        );
        assert!(name.starts_with("new.txt"), "{keys}: on the item: {name}");
        assert_eq!(bin_selected(cx), ["new.txt"], "{keys}");
    }

    // Enter on the row opens its menu, and runs nothing by itself.
    cx.simulate_keystrokes("enter");
    let (role, _) = bin_reads(cx);
    assert_eq!(
        role, "Menu",
        "Enter opens the item's menu, which has the keys"
    );
    assert!(!asking(cx));
    assert!(shell.undone.lock().is_empty());
    cx.simulate_keystrokes("escape");
    assert_eq!(bin_reads(cx).0, "ListBoxOption", "Esc gives the keys back");
    assert_eq!(bin_rows(cx), ["new.txt", "old.txt"]);

    // The arrows walk the rows, round the ends.
    cx.simulate_keystrokes("shift-f10");
    bin_reads(cx);
    cx.simulate_keystrokes("down");
    assert_eq!(bin_reads(cx), ("MenuItem".to_owned(), restore.clone()));
    cx.simulate_keystrokes("down");
    assert_eq!(bin_reads(cx), ("MenuItem".to_owned(), origin));
    cx.simulate_keystrokes("end");
    assert_eq!(bin_reads(cx), ("MenuItem".to_owned(), purge.clone()));
    cx.simulate_keystrokes("down");
    assert_eq!(bin_reads(cx), ("MenuItem".to_owned(), restore));
    cx.simulate_keystrokes("up");
    assert_eq!(bin_reads(cx), ("MenuItem".to_owned(), purge));

    // Enter on Delete permanently asks first, as its click does.
    cx.simulate_keystrokes("enter");
    assert!(asking(cx), "Delete permanently asks");
    answer(cx, false);
    assert!(shell.purged.lock().is_empty());

    // Enter on Restore restores.
    cx.simulate_keystrokes("shift-f10");
    bin_reads(cx);
    cx.simulate_keystrokes("down enter");
    wait_screen(cx, "restored", |cx| bin_rows(cx) == ["old.txt"]);
    assert_eq!(shell.undone.lock().len(), 1);
}

/// Opened from another program (shell:RecycleBinFolder, a new tab of the window used last), the
/// Recycle Bin page has the keyboard once its items are in, and keeps it while the tab's folder
/// underneath is listed: Down then reaches its first item.
#[gpui::test]
fn the_bin_opened_from_outside_has_the_keyboard(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = vec![crate::shell::RecycledItem {
        now: r"C:\$Recycle.Bin\S-1\$Rold.txt".to_owned(),
        name: "old.txt".to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(100)),
        size: 1,
        is_dir: false,
    }];
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    ws.update_in(cx, |ws, window, cx| {
        ws.open_external(
            arke_core::takeover::Target::RecycleBin,
            Vec::new(),
            window,
            cx,
        );
    });
    wait_screen(cx, "listed", |cx| bin_rows(cx) == ["old.txt"]);
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(bin_focused(cx), "{:?}", bin_reads(cx));
    cx.simulate_keystrokes("down");
    assert_eq!(bin_selected(cx), ["old.txt"]);
}

/// #795: a delete that fails while the keyboard is on the items puts it on the error message's
/// Close, where a screen reader reads the message; Escape goes back to the items and leaves the
/// message, and Enter on Close closes it and gives the keyboard back to the items.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_bin_error_message_takes_the_keyboard(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    shell.fail_delete.lock().push((
        PathBuf::from(r"C:\o\held.docx"),
        FailReason::InUse,
        Vec::new(),
    ));
    let (_, cx) = open_recycle_page(cx, &shell, &["a.txt", "held.docx"]);
    click_row(cx, "held.docx");
    assert!(bin_focused(cx));
    cx.simulate_keystrokes("delete");
    answer(cx, true);
    wait_screen(cx, "the failure", |cx| !bin_alerts(cx).is_empty());
    cx.run_until_parked();
    let close = t!("toast.close").into_owned();
    assert_eq!(bin_reads(cx), ("Button".to_owned(), close.clone()));

    cx.simulate_keystrokes("escape");
    assert!(
        bin_focused(cx),
        "Esc: back to the items: {:?}",
        bin_reads(cx)
    );
    assert!(!bin_alerts(cx).is_empty(), "the message stays");

    // The next failure takes it again; Enter on Close closes the message.
    click_row(cx, "held.docx");
    cx.simulate_keystrokes("delete");
    answer(cx, true);
    cx.run_until_parked();
    wait_screen(cx, "on Close", |cx| {
        bin_reads(cx) == ("Button".to_owned(), close.clone())
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(bin_alerts(cx), Vec::<String>::new());
    assert!(bin_focused(cx), "{:?}", bin_reads(cx));
}

/// Far down a long bin a rectangle takes the row under it at every interface and display scale, as
/// in a folder (#1449): rows are drawn in whole device pixels, and a computed height is off by a
/// row there.
#[gpui::test]
fn a_marquee_takes_the_bin_rows_under_it(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    const ITEMS: u64 = 400;
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = (1..=ITEMS)
        .map(|n| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{n}"),
            name: format!("f{n:03}.txt"),
            from: PathBuf::from(r"C:\o"),
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(n)),
            size: n,
            is_dir: false,
        })
        .collect();
    let (_page, cx) = open_bin_page(cx, &shell);
    wait_screen(cx, "the bin is listed", |cx| !bin_rows(cx).is_empty());
    let looks = crate::theme::SCALES
        .into_iter()
        .flat_map(|pct| [1., 1.25, 1.5, 1.75, 2.25].map(|scale| (pct, scale)));
    for (pct, scale) in looks {
        crate::theme::set_scale(pct);
        cx.simulate_scale_factor_change(scale);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        scroll_bin_to_end(cx);
        let list = cx.debug_bounds("recycle-list").expect("the list is drawn");
        let mut checked = 0;
        for row in (300..ITEMS).step_by(3) {
            let id: &'static str = format!("recycle-deleted-{row}").leak();
            let Some(at) = cx
                .debug_bounds(id)
                .filter(|at| at.top() > list.top() && at.bottom() < list.bottom())
            else {
                continue;
            };
            // From the empty space left of the rows into this one only.
            let y = at.center().y;
            let from = point(list.left() + px(6.), y - px(2.));
            let to = point(list.left() + px(60.), y + px(2.));
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            // The newest first.
            let name = format!("f{:03}.txt", ITEMS - row);
            assert_eq!(bin_selected(cx), [name], "{pct}% at {scale}");
            checked += 1;
        }
        assert!(checked > 2, "{pct}% at {scale}: {checked}");
    }
    crate::theme::set_scale(100);
}

/// #812: a rectangle dragged from the list's empty space selects the rows it reaches into, with
/// Ctrl it flips them, and a press on empty space clears the selection.
#[gpui::test]
fn the_recycle_bin_selects_with_a_marquee(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = (1..=5u64)
        .map(|n| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{n}"),
            name: format!("f{n}.txt"),
            from: PathBuf::from(r"C:\o"),
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(n)),
            size: n,
            is_dir: false,
        })
        .collect();
    let (_page, cx) = open_bin_page(cx, &shell);
    let want = ["f5.txt", "f4.txt", "f3.txt", "f2.txt", "f1.txt"];
    let deadline = Instant::now() + Duration::from_secs(20);
    while bin_rows(cx) != want {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "{:?}", bin_rows(cx));
        std::thread::sleep(Duration::from_millis(5));
    }
    let none = Modifiers::none();
    let list = cx.debug_bounds("recycle-list").expect("the list is drawn");
    let row = crate::theme::h_row();
    let top = list.top() + crate::theme::s_4();
    let x = list.center().x;
    // From empty space below the five rows up to the middle of the second: rows 2 to 5.
    let start = point(x, top + row * 7.5);
    let end = point(x + px(20.), top + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(end, MouseButton::Left, none);
    assert_eq!(bin_selected(cx), ["f4.txt", "f3.txt", "f2.txt", "f1.txt"]);
    // Dragging up to the first row takes all five.
    let first = point(x, top + row * 0.5);
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(first, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(first, MouseButton::Left, none);
    assert_eq!(bin_selected(cx).len(), 5);
    // A press on empty space clears the selection.
    cx.simulate_click(start, none);
    assert!(bin_selected(cx).is_empty());
    // With Ctrl the selection stays and the rectangle flips what it reaches, as in a folder.
    let lower = point(x, top + row * 3.5);
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(lower, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(lower, MouseButton::Left, none);
    assert_eq!(bin_selected(cx), ["f2.txt", "f1.txt"]);
    let ctrl = Modifiers::control();
    let to = point(x, top + row * 2.5);
    cx.simulate_mouse_down(start, MouseButton::Left, ctrl);
    assert_eq!(bin_selected(cx).len(), 2, "Ctrl keeps the selection");
    cx.simulate_mouse_move(to, Some(MouseButton::Left), ctrl);
    cx.simulate_mouse_up(to, MouseButton::Left, ctrl);
    assert_eq!(bin_selected(cx), ["f3.txt"], "row 3 in, 4 and 5 out");
    // A press on a row is a click, not a rectangle.
    cx.simulate_click(point(x, top + row * 0.5), none);
    assert_eq!(bin_selected(cx), ["f5.txt"]);
}

/// The rows of the bin that are selected, counted from the top.
fn bin_rows_selected(cx: &mut VisualTestContext) -> Vec<usize> {
    bin_nodes(cx, "ListBoxOption")
        .into_iter()
        .enumerate()
        .filter(|(_, (_, selected))| *selected == Some(true))
        .map(|(row, _)| row)
        .collect()
}

/// Selecting in the bin goes by the item, not by its row or its name. Four files of one name are
/// in it, and the two read last sort in between a press and its release and move the rows: what
/// was pressed stays what is selected, and is what a restore takes. A filter that leaves a
/// selected item out leaves it out of a restore too, and selects nothing in its place.
#[gpui::test]
fn the_bin_selects_items_not_rows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let shell = Arc::new(FakeShell::default());
    let (gate_tx, gate) = flume::unbounded();
    *shell.recycle_gate.lock() = Some(gate);
    shell.recycle_chunk.store(2, Ordering::Relaxed);
    let at = |id: u64| format!(r"C:\$Recycle.Bin\S-1\$R{id}");
    // Newest first, the rows are 1, 2 to begin with and 3, 1, 4, 2 in the end.
    *shell.recycled.lock() = [
        (1, 100, "first"),
        (2, 50, "first"),
        (3, 300, "last"),
        (4, 75, "last"),
    ]
    .map(|(id, secs, dir)| crate::shell::RecycledItem {
        now: at(id),
        name: "same.txt".to_owned(),
        from: PathBuf::from(r"C:\o").join(dir),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size: 1,
        is_dir: false,
    })
    .to_vec();
    let (_page, cx) = open_bin_page(cx, &shell);
    wait_screen(cx, "the first two", |cx| bin_count(cx) == 2);
    let restored = |n: usize| match &shell.undone.lock()[n] {
        crate::shell::Undo::PutBack(items) => {
            items.iter().map(|i| i.now.clone()).collect::<Vec<_>>()
        }
        crate::shell::Undo::Remove(_) => panic!("not a restore"),
    };

    let (none, ctrl, shift) = (Modifiers::none(), Modifiers::control(), Modifiers::shift());
    let list = cx.debug_bounds("recycle-list").expect("the list is drawn");
    let icon = |row: usize| {
        let y = crate::theme::h_row() * (row as f32 + 0.5) + crate::theme::s_4();
        list.origin + point(crate::theme::s_8() + crate::theme::s_12() + px(4.), y)
    };
    cx.simulate_mouse_down(icon(0), MouseButton::Left, none);
    assert_eq!(bin_rows_selected(cx), [0], "the press selects");
    // Enough for the listings the restores below start too.
    for _ in 0..10 {
        gate_tx.send(()).unwrap();
    }
    wait_screen(cx, "all four", |cx| bin_count(cx) == 4);
    assert_eq!(bin_rows_selected(cx), [1], "the selection went with it");
    cx.simulate_mouse_up(icon(0), MouseButton::Left, none);
    assert_eq!(bin_rows_selected(cx), [1], "let go on another item's row");
    wait_screen(cx, "the listing's end", offers_whole_bin);

    // A press in a selection of several keeps it, as it may be dragged; its release narrows it.
    cx.simulate_click(icon(3), shift);
    assert_eq!(bin_rows_selected(cx), [1, 2, 3], "from the first one");
    cx.simulate_mouse_down(icon(2), MouseButton::Left, none);
    assert_eq!(bin_rows_selected(cx), [1, 2, 3]);
    cx.simulate_mouse_up(icon(2), MouseButton::Left, none);
    assert_eq!(bin_rows_selected(cx), [2]);
    cx.simulate_click(icon(1), ctrl);
    assert_eq!(bin_rows_selected(cx), [1, 2], "Ctrl adds");
    cx.simulate_click(icon(2), ctrl);
    assert_eq!(bin_rows_selected(cx), [1], "and takes out");

    assert!(!press(cx, &t!("recycle.restore")));
    wait_screen(cx, "restored", |cx| bin_count(cx) == 3);
    assert_eq!(restored(0), [at(1)], "the one pressed at first");
    wait_screen(cx, "the listing's end", offers_whole_bin);

    // Left are 3, 4, 2; the filter shows 3 and 4, both selected, and then 2 alone.
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(bin_rows_selected(cx), [0, 1, 2]);
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("last");
    wait_screen(cx, "filtered", |cx| bin_count(cx) == 2);
    assert_eq!(bin_rows_selected(cx), [0, 1]);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("first");
    wait_screen(cx, "filtered again", |cx| bin_count(cx) == 1);
    assert!(bin_rows_selected(cx).is_empty(), "not the row's new item");
    cx.simulate_click(icon(0), none);
    assert!(!press(cx, &t!("recycle.restore")));
    wait_shell_in(cx, "restored", || shell.undone.lock().len() == 2);
    assert_eq!(restored(1), [at(2)]);
}

/// The status says how large what is selected is, wherever it is around the cursor, and how large
/// the items shown are.
#[gpui::test]
fn the_bin_says_how_large_the_selection_is(cx: &mut TestAppContext) {
    use arke_core::format::{format_count, format_size};
    let shell = Arc::new(FakeShell::default());
    // Newest first, the rows are 0 to 5, each twice as large as the one before.
    *shell.recycled.lock() = (0..6u64)
        .map(|row| crate::shell::RecycledItem {
            now: format!("C:/$Recycle.Bin/S-1/$R{row}"),
            name: format!("{} {row}.txt", if row < 2 { "one" } else { "two" }),
            from: PathBuf::from("C:/o"),
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(100 - row)),
            size: 1 << row,
            is_dir: false,
        })
        .collect();
    let (_page, cx) = open_bin_page(cx, &shell);
    wait_screen(cx, "the listing's end", offers_whole_bin);
    let all = |count: usize, size: u64| {
        tn!("recycle.summary", count, size = format_size(size)).into_owned()
    };
    let selected = |rows: &[u64]| {
        let size = rows.iter().map(|row| 1 << row).sum();
        let (count, size) = (format_count(rows.len()), format_size(size));
        t!("recycle.selected", count = count, size = size).into_owned()
    };
    assert_eq!(bin_status(cx), all(6, 63));
    for (keys, rows) in [
        ("end", &[5][..]),
        ("home", &[0]),
        ("down down", &[2]),
        ("shift-down shift-down", &[2, 3, 4]),
        ("shift-home", &[0, 1, 2]),
        // The cursor goes away from what is selected, to both ends of the list.
        ("ctrl-end ctrl-space", &[0, 1, 2, 5]),
        ("ctrl-home ctrl-space", &[1, 2, 5]),
        ("ctrl-a", &[0, 1, 2, 3, 4, 5]),
        ("ctrl-space", &[1, 2, 3, 4, 5]),
    ] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert_eq!(bin_status(cx), selected(rows), "after {keys}");
    }
    // Filtered, what is left of the selection counts, and then the rows there are.
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("one");
    wait_screen(cx, "filtered", |cx| bin_count(cx) == 2);
    assert_eq!(bin_status(cx), selected(&[1]));
    cx.simulate_keystrokes("down home");
    assert_eq!(bin_status(cx), selected(&[0]));
    cx.simulate_keystrokes("escape");
    assert_eq!(bin_count(cx), 2, "still filtered");
    assert_eq!(bin_status(cx), all(2, 3));
}

/// Typing in the bin goes to the item of that name, as in a folder: one of several of the name
/// after another, among those the filter shows, and what an input method composes when it is
/// committed. Space selects.
#[gpui::test]
fn typing_in_the_bin_goes_to_a_name(cx: &mut TestAppContext) {
    use crate::explorer::TypedList as _;
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = [
        "same.txt",
        "alpha.txt",
        "same.txt",
        "\u{6587}\u{6863}.txt",
        "a b.txt",
    ]
    .iter()
    .zip(1u64..)
    .map(|(name, n)| crate::shell::RecycledItem {
        now: format!(r"C:\$Recycle.Bin\S-1\$R{n}"),
        name: (*name).to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1000 - n)),
        size: 1,
        is_dir: false,
    })
    .collect();
    let (page, cx) = open_bin_page(cx, &shell);
    wait_screen(cx, "the listing's end", offers_whole_bin);

    cx.simulate_keystrokes("space");
    assert_eq!(bin_rows_selected(cx), [0], "Space selects the first one");
    cx.simulate_keystrokes("s");
    assert_eq!(bin_rows_selected(cx), [0], "it is one of the name");
    cx.simulate_keystrokes("s");
    assert_eq!(bin_rows_selected(cx), [2], "the next of the name");
    cx.simulate_keystrokes("s");
    assert_eq!(bin_rows_selected(cx), [0], "and around");

    // Composed: a box under the row, and nothing selected until it is committed. After a pause: a
    // name of its own.
    page.update(cx, |page, cx| {
        page.typing_mut().reset();
        page.compose("wendang", cx);
    });
    cx.run_until_parked();
    assert_eq!(bin_rows_selected(cx), [0], "nothing yet");
    let list = cx.debug_bounds("recycle-list").expect("the list is drawn");
    let shown = cx
        .debug_bounds("list-ime-composition")
        .expect("the composition is shown");
    let under = list.top() + crate::theme::s_4() + crate::theme::h_row();
    assert!(
        (shown.top() - under).abs() <= gpui::px(1.),
        "under the first row, at {under:?}: {shown:?}"
    );
    cx.simulate_input_method_text("\u{6587}\u{6863}", false);
    assert_eq!(bin_rows_selected(cx), [3], "committed");
    assert!(cx.debug_bounds("list-ime-composition").is_none());

    // Leaving the list gives up what is being composed. Its search box takes what is typed there.
    page.update(cx, |page, cx| page.compose("zhao", cx));
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    assert!(cx.debug_bounds("list-ime-composition").is_none());
    let beeps = shell.beeps.load(Ordering::Relaxed);
    cx.simulate_input("a");
    wait_screen(cx, "filtered", |cx| {
        bin_rows(cx) == ["same.txt", "alpha.txt", "same.txt", "a b.txt"]
    });
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("a space b");
    assert_eq!(
        bin_rows_selected(cx),
        [3],
        "a space is a letter of a name, and the rows are those shown"
    );
    assert_eq!(shell.beeps.load(Ordering::Relaxed), beeps);
}

/// #1362: a press and drag on a row does what it does in a folder's Details view. From the row's
/// blank space (after a short name, left of the size) it draws a rectangle and lets go without
/// changing what it selected; from the icon, a text or a row already selected it drags the item.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drag_from_a_bin_rows_blank_space_draws_a_marquee(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, Pixels, Point, point, px};
    let shell = Arc::new(FakeShell::default());
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    let (_ws, cx) = open_recycle_page(cx, &shell, &names);
    // Wide enough for the Original location column.
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    wait_screen(cx, "the Original location", |cx| {
        cx.update(|window, _| window.refresh());
        cx.debug_bounds("recycle-from-0").is_some()
    });
    let none = Modifiers::none();
    let row = crate::theme::h_row();
    let first = cx.debug_bounds("recycle-size-0").expect("drawn");
    let name = cx.debug_bounds("recycle-header-Name").expect("drawn");
    let from = cx.debug_bounds("recycle-from-0").expect("drawn");
    let on_row = |x: Pixels, row_ix: f32| point(x, first.center().y + row * row_ix);
    // Presses at `at`, drags two rows down and lets go: whether that dragged the item.
    let drag = |cx: &mut VisualTestContext, at: Point<Pixels>| {
        let end = at + point(px(6.), row * 2.);
        cx.simulate_mouse_down(at, MouseButton::Left, none);
        cx.simulate_mouse_move(at + point(px(6.), px(4.)), Some(MouseButton::Left), none);
        cx.simulate_mouse_move(end, Some(MouseButton::Left), none);
        cx.run_until_parked();
        let dragged = cx.update(|_, cx| cx.has_active_drag());
        cx.simulate_mouse_up(end, MouseButton::Left, none);
        cx.run_until_parked();
        dragged
    };

    let blank = name.right() - px(10.);
    assert!(!drag(cx, on_row(blank, 0.)), "from beside the name");
    assert_eq!(bin_selected(cx), names[..3]);
    assert!(drag(cx, on_row(blank, 1.)), "from a selected row");
    assert_eq!(bin_selected(cx), names[..3], "still selected");

    let icon = name.left() - crate::theme::s_12() - crate::theme::icon() / 2.;
    for (x, what) in [
        (icon, "the icon"),
        (name.left() + px(4.), "the name"),
        (from.left() + px(4.), "the location"),
        (first.right() - px(4.), "the size"),
    ] {
        assert!(drag(cx, on_row(x, 3.)), "from {what}");
        assert_eq!(bin_selected(cx), names[3..4], "the press selected it");
    }

    cx.simulate_click(on_row(icon, 0.), none);
    assert!(
        !drag(cx, on_row(first.left() + px(2.), 3.)),
        "left of the size"
    );
    assert_eq!(bin_selected(cx), names[3..]);

    // A rectangle that comes back to its row is no click on it either.
    let at = on_row(blank, 0.);
    let below = at + point(px(6.), row);
    cx.simulate_mouse_down(at, MouseButton::Left, none);
    for to in [at + point(px(6.), px(4.)), below, at] {
        cx.simulate_mouse_move(to, Some(MouseButton::Left), none);
    }
    cx.simulate_mouse_move(
        at + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::control(),
    );
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::control());
    cx.run_until_parked();
    assert_eq!(bin_selected(cx), names[..1], "the click would unselect it");

    // Without a drag it is a click.
    cx.simulate_click(on_row(blank, 1.), none);
    assert_eq!(bin_selected(cx), names[1..2]);
}

/// #1042: the Recycle Bin changes its view as a folder does. Icons from its view switcher lays the
/// items out as tiles across the list; the arrows go across and down the grid and a rectangle
/// selects the tiles it reaches; Ctrl+wheel makes them larger and a folder's keys go back to
/// Details and to large icons. Closed and opened again, the bin is the way it was left.
#[gpui::test]
fn the_bin_shows_icons_and_keeps_its_view(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    const TOTAL: usize = 30;
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = (1..=TOTAL as u64)
        .map(|n| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{n:02}"),
            name: format!("f{n:02}.txt"),
            from: PathBuf::from(r"C:\o"),
            // Newest first: f30 is the first item.
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(n)),
            size: n,
            is_dir: false,
        })
        .collect();
    let (_page, cx) = open_bin_page(cx, &shell);
    wait_screen(cx, "listed", |cx| bin_count(cx) == TOTAL as u64);
    assert!(
        cx.debug_bounds("recycle-tile-0").is_none(),
        "Details at first"
    );

    press_in_bin(
        cx,
        "RadioButton",
        &format!("{} (Ctrl+Shift+2)", t!("ctx.view_icons")),
    );
    let tile = |cx: &mut VisualTestContext, selector| {
        cx.debug_bounds(selector).expect("the tile is drawn")
    };
    let (first, second) = (tile(cx, "recycle-tile-0"), tile(cx, "recycle-tile-1"));
    assert_eq!(
        first.top(),
        second.top(),
        "side by side: {first:?} {second:?}"
    );
    assert!(second.left() >= first.right(), "{first:?} {second:?}");

    // Down from the first item goes a line of tiles down: how many a line holds.
    let number = |name: &str| name[1..3].parse::<usize>().expect("an item's number");
    let picked = |cx: &mut VisualTestContext| {
        let selected = bin_selected(cx);
        let [one] = selected.as_slice() else {
            panic!("one item is selected: {selected:?}");
        };
        number(one)
    };
    cx.simulate_keystrokes("down");
    assert_eq!(picked(cx), TOTAL);
    cx.simulate_keystrokes("down");
    let across = TOTAL - picked(cx);
    assert!(across > 1 && across < TOTAL / 2, "{across} across");
    cx.simulate_keystrokes("right");
    assert_eq!(picked(cx), TOTAL - across - 1, "Right: the next item");
    cx.simulate_keystrokes("up");
    assert_eq!(picked(cx), TOTAL - 1, "Up: a line up");
    cx.simulate_keystrokes("left left");
    assert_eq!(
        picked(cx),
        TOTAL,
        "Left: back to the first item, and no further"
    );
    // From over the end of a short last line, Down goes to the last item, as in a folder.
    cx.simulate_keystrokes("end up right down");
    assert_eq!(picked(cx), 1);
    cx.simulate_keystrokes("home");
    assert_eq!(picked(cx), TOTAL);

    // From the empty space under the tiles to the middle of the second: the first two columns.
    let list = cx.debug_bounds("recycle-list").expect("the list is drawn");
    let none = Modifiers::none();
    let start = point(first.left() + px(2.), list.bottom() - px(8.));
    let end = second.center();
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(end, MouseButton::Left, none);
    let lines = TOTAL.div_ceil(across);
    assert_eq!(bin_selected(cx).len(), 2 * lines, "{:?}", bin_selected(cx));

    // Ctrl+wheel up: a size larger.
    cx.simulate_keystrokes("home");
    cx.simulate_event(gpui::ScrollEvent {
        position: list.center(),
        delta: gpui::ScrollDelta::Lines(point(0., 1.)),
        modifiers: Modifiers::control(),
        ..gpui::ScrollEvent::default()
    });
    cx.run_until_parked();
    let larger = tile(cx, "recycle-tile-0");
    assert!(larger.size.width > first.size.width, "{first:?} {larger:?}");

    cx.simulate_keystrokes("ctrl-shift-6");
    assert!(cx.debug_bounds("recycle-tile-0").is_none(), "Details");
    assert_eq!(bin_rows(cx).first().map(String::as_str), Some("f30.txt"));
    cx.simulate_keystrokes("ctrl-shift-2");
    assert_eq!(tile(cx, "recycle-tile-0").size, first.size, "large icons");

    // Esc clears the selection, then closes the page; opened again, it shows large icons.
    cx.simulate_keystrokes("escape escape");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("recycle-views").is_none(),
        "the page closed"
    );
    open_recycle(cx);
    wait_screen(cx, "listed again", |cx| bin_count(cx) == TOTAL as u64);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(tile(cx, "recycle-tile-0").size, first.size, "kept");
}

/// #1042: the bin's icons have no column headers, as a folder's have none; the Sort button beside
/// the view switcher sorts them, by the bin's own columns, with the mouse and from the keyboard.
/// Details keeps its headers.
#[gpui::test]
fn the_bins_icons_are_sorted_from_the_sort_button(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    // Newest first b, a, c; by name a, b, c; largest first a, c, b.
    *shell.recycled.lock() = [("a.txt", 2, 9), ("b.txt", 3, 1), ("c.txt", 1, 5)]
        .map(|(name, deleted, size)| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
            name: name.to_owned(),
            from: PathBuf::from(r"C:\o"),
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(deleted)),
            size,
            is_dir: false,
        })
        .to_vec();
    let (_page, cx) = open_bin_page(cx, &shell);
    let redraw = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    };
    let shows = |cx: &mut VisualTestContext, selector| {
        redraw(cx);
        cx.debug_bounds(selector).is_some()
    };
    let sort = t!("view.sort").into_owned();
    wait_screen(cx, "listed", |cx| bin_count(cx) == 3);
    assert!(shows(cx, "recycle-header-Name"), "Details has headers");
    assert_eq!(bin_rows(cx), ["b.txt", "a.txt", "c.txt"], "newest first");

    cx.simulate_keystrokes("ctrl-shift-2");
    assert!(shows(cx, "recycle-tile-0"), "icons");
    assert!(!shows(cx, "recycle-header-Name"), "no headers over tiles");

    // With the mouse: a column, then a direction, in the flyout that stays open.
    click_drawn(cx, "sort-options");
    for column in [
        "sort-by-name",
        "sort-by-from",
        "sort-by-deleted",
        "sort-by-size",
    ] {
        assert!(shows(cx, column), "{column} is offered");
    }
    click_drawn(cx, "sort-by-name");
    assert_eq!(bin_rows(cx), ["a.txt", "b.txt", "c.txt"], "by name");
    redraw(cx);
    click_drawn(cx, "sort-descending");
    assert_eq!(bin_rows(cx), ["c.txt", "b.txt", "a.txt"], "the other way");
    // The keyboard stayed with the items: Esc closes the flyout, not the page.
    cx.simulate_keystrokes("escape");
    wait_screen(cx, "the flyout closed", |cx| !shows(cx, "sort-flyout"));
    assert!(bin_focused(cx));

    // From the keyboard: F6 to the command bar, Enter on Sort, and the flyout has the keyboard on
    // the column in use, with Size under it.
    super::keyboard_reach::to_bar_button(cx, &sort);
    let press = |cx: &mut VisualTestContext, key: &'static str| {
        cx.simulate_keystrokes(key);
        super::dialog_keys::release(cx, key);
    };
    press(cx, "enter");
    assert_eq!(
        bin_reads(cx),
        ("RadioButton".to_owned(), t!("col.name").into_owned())
    );
    cx.simulate_keystrokes("down right");
    assert_eq!(
        bin_reads(cx),
        ("RadioButton".to_owned(), t!("col.size").into_owned())
    );
    press(cx, "enter");
    assert_eq!(bin_rows(cx), ["a.txt", "c.txt", "b.txt"], "largest first");
    press(cx, "space");
    assert_eq!(bin_rows(cx), ["b.txt", "c.txt", "a.txt"], "smallest first");
    assert!(bin_selected(cx).is_empty(), "the keys were the flyout's");

    // Esc goes back a step at a time: to the button, then to the items.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(bin_reads(cx), ("Button".to_owned(), sort));
    cx.simulate_keystrokes("escape down");
    assert_eq!(bin_selected(cx), ["b.txt"], "the arrows are the items'");

    cx.simulate_keystrokes("ctrl-shift-6");
    assert!(shows(cx, "recycle-header-Name"), "Details has them again");
}

/// #795: Home, End, Page Up and Page Down move the cursor over the bin's items as in the file
/// list, the item they land on selected and scrolled into view.
#[gpui::test]
fn home_end_and_page_keys_move_through_the_bin(cx: &mut TestAppContext) {
    const TOTAL: usize = 80;
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = (0..TOTAL)
        .map(|ix| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{ix:02}"),
            name: format!("f{ix:02}.txt"),
            from: PathBuf::from(r"C:\o"),
            // Newest first: f00 at the top.
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1000 - ix as u64)),
            size: 1,
            is_dir: false,
        })
        .collect();
    let (_, cx) = open_bin_page(cx, &shell);
    wait_screen(cx, "listed", |cx| bin_count(cx) == TOTAL as u64);
    let last = format!("f{:02}.txt", TOTAL - 1);
    let row = |name: &str| name[1..3].parse::<usize>().expect("a row's number");

    cx.simulate_keystrokes("down");
    assert_eq!(bin_selected(cx), ["f00.txt"]);
    cx.simulate_keystrokes("end");
    assert_eq!(
        bin_selected(cx),
        std::slice::from_ref(&last),
        "End: the last item"
    );
    assert!(bin_rows(cx).contains(&last), "in view");
    cx.simulate_keystrokes("home");
    assert_eq!(bin_selected(cx), ["f00.txt"], "Home: the first item");
    assert!(bin_rows(cx).contains(&"f00.txt".to_owned()), "in view");

    cx.simulate_keystrokes("pagedown");
    let page = bin_selected(cx);
    let [one] = page.as_slice() else {
        panic!("Page Down selects one item: {page:?}");
    };
    let down = row(one);
    assert!(down > 1 && down < TOTAL - 1, "a page down: {one}");
    assert!(bin_rows(cx).contains(one), "in view");
    cx.simulate_keystrokes("pagedown");
    let further = bin_selected(cx);
    assert_eq!(
        further.iter().map(|n| row(n.as_str())).collect::<Vec<_>>(),
        [(2 * down).min(TOTAL - 1)],
        "another page"
    );
    cx.simulate_keystrokes("pageup pageup");
    assert_eq!(bin_selected(cx), ["f00.txt"], "Page Up: back up");
    assert!(bin_focused(cx));
}

/// #844: the Recycle Bin answers the keys a folder does. Shift+Delete deletes permanently after
/// the same confirmation as Delete; in it Left and Right go from button to button, as Tab does,
/// and Y confirms and N cancels wherever the keyboard is.
#[gpui::test]
fn the_bin_confirmation_answers_a_folders_keys(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    let (ok, cancel) = (
        t!("recycle.purge").into_owned(),
        t!("confirm.cancel").into_owned(),
    );
    click_row(cx, "a.txt");

    cx.simulate_keystrokes("shift-delete");
    assert!(asking(cx), "Shift+Delete asks");
    assert_eq!(bin_reads(cx), ("Button".to_owned(), ok.clone()));
    cx.simulate_keystrokes("right");
    assert_eq!(
        bin_reads(cx),
        ("Button".to_owned(), cancel.clone()),
        "Right goes to Cancel"
    );
    cx.simulate_keystrokes("left");
    assert_eq!(bin_reads(cx), ("Button".to_owned(), ok), "Left goes back");
    cx.simulate_keystrokes("n");
    cx.run_until_parked();
    assert!(!asking(cx), "N cancels");
    assert!(shell.purged.lock().is_empty());
    assert!(bin_focused(cx), "back on the items: {:?}", bin_reads(cx));

    cx.simulate_keystrokes("shift-delete");
    assert!(asking(cx));
    cx.simulate_keystrokes("right");
    assert_eq!(bin_reads(cx), ("Button".to_owned(), cancel));
    cx.simulate_keystrokes("y");
    wait_screen(cx, "deleted", |cx| bin_rows(cx) == ["b.txt"]);
    assert_eq!(
        *shell.purged.lock(),
        ["a.txt"],
        "Y confirms, even on Cancel"
    );
}

/// #2997: the bin takes the keys Delete has in a folder, Ctrl+D too, and a key the user gave it
/// instead; each asks as Delete does.
#[gpui::test]
fn the_keys_of_delete_ask_in_the_bin(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    click_row(cx, "a.txt");
    for key in ["delete", "ctrl-d"] {
        cx.simulate_keystrokes(key);
        assert!(asking(cx), "{key} asks");
        answer(cx, false);
        assert!(shell.purged.lock().is_empty(), "{key}");
    }

    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.shortcuts
                        .insert("delete".to_owned(), vec!["ctrl-alt-d".to_owned()]);
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-d");
    assert!(!asking(cx), "Ctrl+D was taken from Delete");
    cx.simulate_keystrokes("ctrl-alt-d");
    assert!(asking(cx), "the user's key asks");
    answer(cx, true);
    wait_screen(cx, "deleted", |cx| bin_rows(cx) == ["b.txt"]);
    assert_eq!(*shell.purged.lock(), ["a.txt"]);
}

/// #844: the bin's item menu has access keys like a folder's: each row tells its own, and the
/// key of Delete permanently (a folder's Delete key), with Shift or not, asks as the row does.
#[gpui::test]
fn the_bin_menu_has_access_keys(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    click_row(cx, "a.txt");
    let rows = [
        t!("recycle.restore").into_owned(),
        t!("recycle.open_from").into_owned(),
        t!("recycle.purge").into_owned(),
    ];
    let purge_key = t!("access.purge").to_lowercase();
    for keys in [purge_key.clone(), format!("shift-{purge_key}")] {
        cx.simulate_keystrokes("shift-f10");
        let told: Vec<String> = {
            let screen = Screen::read(cx);
            rows.iter()
                .map(|row| {
                    let item = screen
                        .with_role("MenuItem")
                        .find(|n| n.label() == row.as_str())
                        .unwrap_or_else(|| panic!("no {row} in the menu"));
                    item.json()["aria"]["access_key"]
                        .as_str()
                        .unwrap_or_else(|| panic!("{row} tells no access key"))
                        .to_lowercase()
                })
                .collect()
        };
        assert_eq!(
            told,
            [
                t!("access.restore").to_lowercase(),
                t!("access.open_from").to_lowercase(),
                purge_key.clone(),
            ]
        );
        cx.simulate_keystrokes(&keys);
        assert!(asking(cx), "{keys} asks as Delete permanently does");
        answer(cx, false);
    }
    assert!(shell.purged.lock().is_empty());
    assert!(shell.undone.lock().is_empty(), "nothing restored");
}

/// The bin's menu is for the items it was opened on: one that comes in above them while it is open
/// moves the rows, not what it acts on. It goes with the page.
#[gpui::test]
fn the_bin_menu_acts_on_what_it_was_opened_for(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    let page = ws.update(cx, |ws, _| ws.recycle_for_test()).unwrap();
    let list = cx.debug_bounds("recycle-list").expect("the list is drawn");
    let second = list.origin + gpui::point(gpui::px(60.), crate::theme::h_row() * 1.5);
    kit::right_click_at(cx, second);
    assert_eq!(bin_selected(cx), ["b.txt"]);
    let rows = super::side_menus::labels(cx).expect("the menu is open");

    let newer = crate::shell::RecycledItem {
        now: r"C:\$Recycle.Bin\S-1\$Rnew.txt".to_owned(),
        name: "new.txt".to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(2000)),
        size: 1,
        is_dir: false,
    };
    shell.recycled.lock().push(newer);
    page.update(cx, crate::recycle_bin::RecycleBin::reload);
    wait_screen(cx, "the new item is listed", |cx| {
        bin_rows(cx) == ["new.txt", "a.txt", "b.txt"]
    });
    assert_eq!(super::side_menus::labels(cx), Some(rows), "still open");
    super::side_menus::pick(cx, &t!("recycle.restore"));
    wait_screen(cx, "restored", |cx| bin_rows(cx) == ["new.txt", "a.txt"]);
    assert_eq!(*shell.undone.lock(), [put_back(&["b.txt"], r"C:\o")]);

    kit::right_click_at(cx, second);
    assert!(super::side_menus::labels(cx).is_some());
    page.update(cx, |_, cx| {
        cx.emit(crate::recycle_bin::RecycleEvent::Close);
    });
    drop(page);
    cx.run_until_parked();
    assert_eq!(super::side_menus::labels(cx), None, "gone with the page");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(!view.update(cx, |v, _| v.page_menu_open()));
}

/// What restoring `names` into `parent` is, as the fake shell records it (items listed from
/// `open_recycle_page`).
fn put_back(names: &[&str], parent: &str) -> crate::shell::Undo {
    crate::shell::Undo::PutBack(
        names
            .iter()
            .map(|name| crate::shell::PutBack {
                now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
                parent: PathBuf::from(parent),
                name: (*name).to_owned(),
            })
            .collect(),
    )
}

/// A drag that starts on the item `name` of the open Recycle Bin page (`open_recycle_page`).
fn bin_drag(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    name: &str,
) -> crate::explorer::DraggedFiles {
    cx.update(|_, cx| bin_drag_now(ws, cx, name))
}

/// #739: items dragged from the bin onto a folder are moved out of it there, as File Explorer
/// does: restored into that folder, not where they were deleted from. The selection goes along
/// when the row dragged is in it; a row that isn't goes alone. Folders of a server, and the
/// places that take files in other ways (the bin, the shelf), take none.
#[gpui::test]
fn bin_items_dragged_onto_a_folder_are_moved_out_of_the_bin_there(cx: &mut TestAppContext) {
    use crate::explorer::drop_policy::{Op, Role, Target, Transfer};
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt", "c.txt"]);
    let row = Target::Folder(Role::ListRow);

    cx.update(|window, cx| {
        let drag = bin_drag_now(&ws, cx, "a.txt");
        let takes = |target, dest: Option<&str>| {
            crate::explorer::decide_for_test(&drag, target, dest.map(Path::new), window, cx)
                .expect("a drag of the bin's items")
        };
        let local = takes(row, Some(r"C:\dest"));
        assert!(local.accepts);
        assert_eq!(
            local.op,
            Op::Transfer(Transfer::Move),
            "a move, never a copy"
        );
        assert!(takes(row, Some(r"D:\other")).accepts, "another drive too");
        assert!(
            !takes(row, Some("sftp://u@h/dir")).accepts,
            "not to a server"
        );
        assert!(
            !takes(Target::RecycleBin, None).accepts,
            "not onto the bin itself"
        );
        assert!(!takes(Target::Shelf, None).accepts, "not onto the shelf");
    });

    // A row that isn't selected is dragged alone.
    click_row(cx, "b.txt");
    let drag = bin_drag(&ws, cx, "a.txt");
    cx.update(|window, cx| {
        crate::explorer::drop_for_test(&drag, row, Some(PathBuf::from(r"C:\dest")), window, cx);
    });
    wait_shell_in(cx, "a.txt restored", || !shell.undone.lock().is_empty());
    assert_eq!(*shell.undone.lock(), [put_back(&["a.txt"], r"C:\dest")]);
    wait_screen(cx, "a.txt left the list", |cx| {
        bin_rows(cx) == ["b.txt", "c.txt"]
    });

    // A row in the selection takes the whole selection.
    cx.simulate_keystrokes("ctrl-a");
    let drag = bin_drag(&ws, cx, "b.txt");
    cx.update(|window, cx| {
        crate::explorer::drop_for_test(&drag, row, Some(PathBuf::from(r"D:\other")), window, cx);
    });
    wait_shell_in(cx, "both restored", || shell.undone.lock().len() == 2);
    assert_eq!(
        shell.undone.lock()[1],
        put_back(&["b.txt", "c.txt"], r"D:\other")
    );
    wait_screen(cx, "the bin is empty", |cx| bin_rows(cx).is_empty());
    assert!(shell.purged.lock().is_empty());
}

/// The drag's items, read for a drag that is not started from a row.
fn bin_drag_now(ws: &Entity<Workspace>, cx: &mut App, name: &str) -> crate::explorer::DraggedFiles {
    let page = ws.read(cx).recycle_for_test().expect("the page is open");
    let source = ws.read(cx).active_view().downgrade();
    crate::explorer::DraggedFiles::from_recycled(
        source,
        crate::explorer::RecycledDrag {
            page: page.downgrade(),
            item: format!(r"C:\$Recycle.Bin\S-1\$R{name}").into(),
        },
    )
}

/// #739: dragging bin items starts reading the shell's IDs of them in the background (what lets
/// the drag leave the window to the desktop or File Explorer), for the selection when the row
/// is in it.
#[gpui::test]
fn dragging_bin_items_reads_their_shell_ids_in_the_background(cx: &mut TestAppContext) {
    use crate::explorer::{DragPreview, PendingDragOut};
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    click_row(cx, "b.txt");
    let drag = bin_drag(&ws, cx, "b.txt");
    cx.update(|_, cx| {
        let _card = DragPreview::start(&drag, gpui::point(gpui::px(4.), gpui::px(4.)), cx);
        let carried = cx
            .global::<PendingDragOut>()
            .recycled
            .as_ref()
            .map(|r| r.items.iter().map(|i| i.name.clone()).collect::<Vec<_>>());
        assert_eq!(carried, Some(vec!["b.txt".to_owned()]));
    });
    wait_shell_in(cx, "the IDs are read", || {
        !shell.recycle_ids_read.lock().is_empty()
    });
    assert_eq!(
        *shell.recycle_ids_read.lock(),
        [vec![r"C:\$Recycle.Bin\S-1\$Rb.txt".to_owned()]]
    );
    // The bin lists what is left however the drag ended.
    cx.update(|_, cx| {
        crate::explorer::end_list_drag(cx);
        let _ = cx.remove_global::<PendingDragOut>();
    });
}

/// #739: Cut on bin items, then Paste in a folder, restores them there (File Explorer's way),
/// not where they were deleted from; the clipboard holds only their names as text, so another
/// program can't paste the bin's files under their bin names.
#[gpui::test]
fn bin_items_cut_and_pasted_into_a_folder_are_restored_there(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    fs.insert_dir(r"C:\dest", vec![]);
    let shell = Arc::new(FakeShell::default());
    let items: Vec<crate::shell::RecycledItem> = ["a.txt", "b.txt"]
        .iter()
        .enumerate()
        .map(|(ix, name)| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
            name: (*name).to_owned(),
            from: PathBuf::from(r"C:\o"),
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1000 - ix as u64)),
            size: 1,
            is_dir: false,
        })
        .collect();
    *shell.recycled.lock() = items;
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    open_recycle(cx);
    wait_screen(cx, "listed", |cx| bin_rows(cx) == ["a.txt", "b.txt"]);

    // Nothing selected: Cut does nothing.
    cx.simulate_keystrokes("ctrl-x");
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_global::<crate::recycle_bin::BinCut>()));

    click_row(cx, "a.txt");
    cx.simulate_keystrokes("ctrl-x");
    wait_screen(cx, "cut", |cx| {
        cx.update(|_, cx| cx.has_global::<crate::recycle_bin::BinCut>())
    });
    assert_eq!(
        shell.clipboard_text.lock().as_deref(),
        Some("a.txt"),
        "only the names, as text"
    );
    assert!(
        shell.clipboard().is_none(),
        "no file for another program to move"
    );
    assert!(shell.undone.lock().is_empty(), "nothing moved by cutting");

    // Into a folder: Esc clears the selection and then leaves the page.
    cx.simulate_keystrokes("escape escape");
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\dest"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load dest", loaded(r"C:\dest"));
    cx.simulate_keystrokes("ctrl-v");
    wait_shell_in(cx, "pasted", || !shell.undone.lock().is_empty());
    assert_eq!(*shell.undone.lock(), [put_back(&["a.txt"], r"C:\dest")]);
    assert!(
        shell
            .recycled
            .lock()
            .iter()
            .all(|item| item.name != "a.txt"),
        "gone from the bin"
    );
    assert_eq!(shell.recycled.lock().len(), 1);
}

/// #679: the sidebar's Recycle Bin row has Restore all and Empty Recycle Bin in its menu; each
/// asks first, as the page's buttons do (nothing is deleted or restored before the answer, and
/// Cancel leaves the bin alone), over the folder, which stays, with the keyboard back in it
/// after (#1057).
#[gpui::test]
fn the_sidebars_recycle_bin_menu_empties_and_restores_all_after_asking(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    *shell.recycled.lock() = ["a.txt", "b.txt"]
        .iter()
        .enumerate()
        .map(|(ix, name)| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
            name: (*name).to_owned(),
            from: PathBuf::from(r"C:\o"),
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1000 - ix as u64)),
            size: 1,
            is_dir: false,
        })
        .collect();
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    let (empty, restore_all) = (
        t!("recycle.empty_bin").into_owned(),
        t!("recycle.restore_all").into_owned(),
    );

    // Empty asks, without the page; Cancel deletes nothing.
    view.update_in(cx, |v, window, cx| {
        let list = gpui::Focusable::focus_handle(v, cx);
        window.focus(&list, cx);
    });
    super::side_menus::right_click(cx, "open-recycle");
    let rows = super::side_menus::labels(cx).expect("the row's menu opens");
    assert!(
        rows.contains(&empty) && rows.contains(&restore_all),
        "{rows:?}"
    );
    super::side_menus::pick(cx, &empty);
    wait_screen(cx, "asks before emptying", asking);
    let page = |cx: &mut VisualTestContext| ws.update(cx, |ws, _| ws.recycle_for_test()).is_some();
    let in_list = |cx: &mut VisualTestContext| {
        view.update_in(cx, |v, window, cx| {
            gpui::Focusable::focus_handle(v, cx).is_focused(window)
        })
    };
    assert!(!page(cx), "the folder stays");
    assert!(!in_list(cx), "the question has the keyboard");
    assert!(shell.purged.lock().is_empty());
    answer(cx, false);
    assert!(shell.purged.lock().is_empty());
    assert_eq!(shell.recycled.lock().len(), 2);
    assert!(in_list(cx), "the keyboard is back");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    // Restore all asks too, puts everything back where it was and says so in the folder.
    super::side_menus::right_click(cx, "open-recycle");
    super::side_menus::pick(cx, &restore_all);
    wait_screen(cx, "asks before restoring", asking);
    assert!(shell.undone.lock().is_empty());
    answer(cx, true);
    let said = tn!("recycle.restored", 2).into_owned();
    wait_until(cx, &view, "restored", |v| {
        v.notice.text.as_ref() == Some(&said)
    });
    assert_eq!(
        *shell.undone.lock(),
        [put_back(&["a.txt", "b.txt"], r"C:\o")]
    );
    assert!(!page(cx));

    // Nothing left: said, not asked.
    super::side_menus::right_click(cx, "open-recycle");
    if super::side_menus::labels(cx).is_some_and(|rows| rows.contains(&empty)) {
        super::side_menus::pick(cx, &empty);
        let none = t!("recycle.empty").into_owned();
        wait_until(cx, &view, "empty", |v| {
            v.notice.text.as_ref() == Some(&none)
        });
        assert!(!asking(cx) && !page(cx));
    }
}

/// A bin too long to sort within a frame is sorted in the background, and the page goes on with
/// the list it has: what is pressed meanwhile is that list's item, and stays the one selected and
/// deleted once the new list is there with another item in its row. So it does when the bin is
/// listed again while it sorts, and what a filter shows stays the items it found.
#[gpui::test]
fn a_big_bin_sorts_in_the_background_without_mixing_up_items(cx: &mut TestAppContext) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, Point, point, px};
    const TOTAL: u64 = 3_000;
    /// A press and its release at `at`, with nothing in the background done after them.
    fn press_now(cx: &mut VisualTestContext, at: Point<gpui::Pixels>) {
        cx.update(|window, cx| {
            let down = MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                click_count: 1,
                ..MouseDownEvent::default()
            };
            let up = MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                click_count: 1,
                ..MouseUpEvent::default()
            };
            window.dispatch_event(PlatformInput::MouseDown(down), cx);
            window.dispatch_event(PlatformInput::MouseUp(up), cx);
        });
    }
    let shell = Arc::new(FakeShell::default());
    // Named the other way round than they were deleted.
    *shell.recycled.lock() = (0..TOTAL)
        .map(|id| bin_item('C', &format!("{:04}.txt", TOTAL - id), id + 1))
        .collect();
    let (page, cx) = open_bin_page(cx, &shell);
    wait_screen(cx, "the whole bin", offers_whole_bin);
    assert_eq!(bin_rows(cx)[..3], ["0001.txt", "0002.txt", "0003.txt"]);
    let list = kit::bounds(cx, "recycle-list");
    let row = |ix: usize| {
        let y = crate::theme::h_row() * (ix as f32 + 0.5) + crate::theme::s_4();
        list.origin + point(px(24.), y)
    };
    let by_size = kit::bounds(cx, "recycle-header-Size").center();
    let by_name = kit::bounds(cx, "recycle-header-Name").center();

    // The other way round, the first rows are other items.
    cx.simulate_click(by_name, gpui::Modifiers::none());
    assert_eq!(bin_rows(cx)[0], "0001.txt", "ascending");
    press_now(cx, by_name);
    press_now(cx, row(1));
    page.update(cx, crate::recycle_bin::RecycleBin::reload);
    cx.run_until_parked();
    wait_screen(cx, "listed again", |cx| bin_rows(cx)[0] == "3000.txt");
    wait_screen(cx, "the whole bin again", offers_whole_bin);
    assert!(bin_selected(cx).is_empty(), "far down the list now");
    assert!(!asking(cx));
    cx.simulate_keystrokes("delete");
    assert!(asking(cx), "it is still selected");
    answer(cx, true);
    wait_shell_in(cx, "deleted", || !shell.purged.lock().is_empty());
    assert_eq!(*shell.purged.lock(), ["0002.txt"]);
    wait_screen(cx, "gone", |cx| bin_count(cx) == TOTAL - 1);
    wait_screen(cx, "the bin without it", offers_whole_bin);

    // Filtered: 0001, 0010 to 0019, 1001 and 2001, the last name first.
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("'001");
    wait_screen(cx, "filtered", |cx| bin_count(cx) == 13);
    let found = bin_rows(cx);
    press_now(cx, by_size);
    press_now(cx, by_name);
    press_now(cx, row(0));
    cx.run_until_parked();
    wait_screen(cx, "sorted by name", |cx| bin_rows(cx)[0] == "0001.txt");
    let mut turned = bin_rows(cx);
    turned.reverse();
    assert_eq!(turned, found, "the same items");
    assert_eq!(bin_selected(cx), [found[0].as_str()]);
}

/// The words in the search box are marked in the names they are found in, as in a folder, and an
/// item cut is drawn faded in either view.
#[gpui::test]
fn the_bin_marks_what_is_searched_for_and_what_is_cut(cx: &mut TestAppContext) {
    use crate::explorer::drawn;
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = open_recycle_page(cx, &shell, &["plan a.txt", "plan b.txt", "notes.txt"]);
    let frame = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        drawn::take();
        kit::draw(cx);
        drawn::take()
    };
    let with = |marks: &drawn::Drawn, mark: &str| -> Vec<String> {
        let items = marks.iter().filter(|(_, drawn)| drawn.contains(mark));
        items.map(|(item, _)| item.clone()).collect()
    };
    click_row(cx, "notes.txt");
    cx.simulate_keystrokes("ctrl-x");
    for view in ["ctrl-shift-2", "ctrl-shift-6"] {
        cx.simulate_keystrokes(view);
        wait_screen(cx, view, |cx| with(&frame(cx), "cut") == ["notes.txt"]);
    }
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("plan");
    wait_screen(cx, "filtered", |cx| bin_count(cx) == 2);
    let marks = frame(cx);
    assert_eq!(with(&marks, "found: plan"), ["plan a.txt", "plan b.txt"]);
}

/// The tip on an item says what the view leaves out: where it was and when it was deleted.
#[gpui::test]
fn the_tip_on_a_bin_item_says_where_it_was(cx: &mut TestAppContext) {
    use crate::explorer::HoverList as _;
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    let page = ws.update(cx, |ws, _| ws.recycle_for_test()).unwrap();
    cx.simulate_keystrokes("ctrl-shift-2");
    let tile = wait_tile(cx);
    cx.simulate_mouse_move(tile, None, gpui::Modifiers::none());
    cx.executor().advance_clock(Duration::from_secs(1));
    kit::draw(cx);
    assert!(cx.debug_bounds("hover-tip").is_some());
    let said = page.update(cx, |page, _| page.hover_info_lines()).unwrap();
    let was = t!("sel.was_in", folder = r"C:\o").into_owned();
    assert!(said.iter().any(|line| line.contains(&was)), "{said:?}");
    // The menu takes its place.
    kit::right_click_at(cx, tile);
    kit::draw(cx);
    assert!(cx.debug_bounds("hover-tip").is_none());
}

/// The middle of the second tile, once it is drawn.
fn wait_tile(cx: &mut VisualTestContext) -> gpui::Point<gpui::Pixels> {
    wait_screen(cx, "tiles", |cx| {
        cx.debug_bounds("recycle-tile-1").is_some()
    });
    kit::bounds(cx, "recycle-tile-1").center()
}

/// #372: the bin's rows ask the shared media cache for the item's thumbnail or icon, as a file
/// list's rows do, in the background: a type with its own registered icon gets it.
#[gpui::test]
fn bin_rows_ask_for_their_icons_like_a_file_list(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = open_recycle_page(cx, &shell, &["floor.dwg", "notes.txt"]);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let deadline = Instant::now() + Duration::from_secs(20);
    let dwg = (PathBuf::from("*.dwg"), crate::media::MediaKind::SystemIcon);
    while !loaded_media(&view, cx).contains(&dwg) {
        assert!(
            Instant::now() < deadline,
            "{:?} after {:?}",
            loaded_media(&view, cx),
            shell.type_icons.lock()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        *shell.type_icons.lock(),
        ["dwg"],
        "once, and never for .txt"
    );
}

/// A narrow window (or a wide sidebar) never draws the Original location column over Name: the
/// column gives way while Name would be left too narrow, and where it shows, the two sit side by
/// side (#1948).
#[gpui::test]
fn the_bins_columns_never_overlap_in_a_narrow_window(cx: &mut TestAppContext) {
    use gpui::px;
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = vec![crate::shell::RecycledItem {
        now: r"C:\$Recycle.Bin\S-1\$R000001".to_owned(),
        name: "a-rather-long-file-name.txt".to_owned(),
        from: PathBuf::from(r"C:\o\a\deep\folder"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1)),
        size: 1,
        is_dir: false,
    }];
    let (_page, cx) = open_bin_page(cx, &shell);
    let mut shown_somewhere = false;
    for width in [1600., 1100., 1000., 900., 760., 600., 420.] {
        cx.simulate_resize(gpui::size(px(width), px(900.)));
        wait_screen(cx, "the Name header", |cx| {
            cx.update(|window, _| window.refresh());
            cx.debug_bounds("recycle-header-Name").is_some()
        });
        // The list's width is measured while drawing, and the columns follow in the next frame.
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        let name = cx.debug_bounds("recycle-header-Name").expect("Name header");
        let deleted = cx
            .debug_bounds("recycle-header-Deleted")
            .expect("Deleted header");
        assert!(
            name.right() <= deleted.left() + px(0.5),
            "{width}: {name:?}"
        );
        if let Some(from) = cx.debug_bounds("recycle-header-From") {
            shown_somewhere = true;
            assert!(
                name.right() <= from.left() + px(0.5),
                "{width}: Name {name:?} under Original location {from:?}"
            );
            assert!(
                name.size.width >= px(100.),
                "{width}: Name squeezed to {name:?}"
            );
            assert!(from.right() <= deleted.left() + px(0.5), "{width}");
        }
    }
    assert!(
        shown_somewhere,
        "Original location shows when there is room"
    );
}

/// #1881: a file recycled while the Recycle Bin page is open shows up in it, also when a listing
/// is still running (it began before the delete and would miss the item).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_recycled_while_the_bin_is_open_appears_in_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    view.update(cx, |v, cx| {
        v.select_in_folder(Path::new(r"C:\o"), vec![Arc::from("a.txt")], cx);
    });
    read_bin(cx);
    open_recycle(cx);
    wait_screen(cx, "the empty bin is listed", |cx| bin_rows(cx).is_empty());

    // The fake bin gets the file as the real one would, then the delete runs in the folder's tab.
    *shell.recycled.lock() = vec![crate::shell::RecycledItem {
        now: r"C:\$Recycle.Bin\S-1\$Ra.txt".to_owned(),
        name: "a.txt".to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1000)),
        size: 1,
        is_dir: false,
    }];
    // The bin page has the focus: delete in the folder's tab as its toolbar button would.
    view.update_in(cx, |v, window, cx| v.delete_files(&DeleteFiles, window, cx));
    wait_screen(cx, "the bin shows the file", |cx| bin_rows(cx) == ["a.txt"]);
}

/// An item in the fake bin of the drive `drive`, as the shell would list it.
fn bin_item(drive: char, name: &str, secs: u64) -> crate::shell::RecycledItem {
    crate::shell::RecycledItem {
        now: format!(r"{drive}:\$Recycle.Bin\S-1\$R{name}"),
        name: name.to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size: 1,
        is_dir: false,
    }
}

/// #1881: with the page open, items that others put in the bin (File Explorer, another program,
/// another window) show from the watch on the bin's folder, a change that isn't the bin's (its
/// desktop.ini) lists nothing again, and a burst of changes while the bin is listed is read once
/// more, not once for each.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn items_others_put_in_the_bin_show_from_its_watch(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let bin = PathBuf::from(r"C:\$Recycle.Bin\S-1");
    *shell.recycle_watch.lock() = vec![bin.clone()];
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    open_recycle(cx);
    let listings = || shell.recycle_listings.load(Ordering::Relaxed);
    wait_screen(cx, "the empty bin is listed and watched", |cx| {
        bin_rows(cx).is_empty() && fs.watcher_count(&bin) == 1 && listings() >= 1
    });
    assert_eq!(listings(), 1);

    // Another program deletes a file: its record and item are made in the bin's folder.
    *shell.recycled.lock() = vec![bin_item('C', "one.txt", 100)];
    fs.emit_changed(&bin, &["$Ione.txt", "$Rone.txt"]);
    wait_screen(cx, "the bin shows it", |cx| bin_rows(cx) == ["one.txt"]);
    let after_one = listings();

    // Nothing of the bin's changed: no listing.
    fs.emit_changed(&bin, &["desktop.ini"]);
    cx.run_until_parked();
    assert_eq!(listings(), after_one);

    // The item taken out again, as File Explorer's Restore does.
    *shell.recycled.lock() = Vec::new();
    fs.emit_changed(&bin, &["$Rone.txt", "$Ione.txt"]);
    wait_screen(cx, "the bin is empty", |cx| bin_rows(cx).is_empty());

    // Changes that came while a listing read the bin: read again once the listing ends, and
    // not for each of them.
    let (gate_tx, gate_rx) = flume::unbounded();
    *shell.recycle_gate.lock() = Some(gate_rx);
    shell.recycle_chunk.store(1, Ordering::Relaxed);
    *shell.recycled.lock() = vec![bin_item('C', "a", 1), bin_item('C', "b", 2)];
    let before = listings();
    fs.emit_changed(&bin, &["$Ia", "$Ra"]);
    wait_screen(cx, "a listing began", |_| listings() == before + 1);
    for name in ["$Ib", "$Rb", "$Ib"] {
        fs.emit_changed(&bin, &[name]);
    }
    cx.run_until_parked();
    assert_eq!(listings(), before + 1, "no listing started over");
    gate_tx.send(()).unwrap();
    gate_tx.send(()).unwrap();
    // The first listing shows both already; the one that reads the bin again starts after it.
    wait_screen(cx, "both shown, and the bin read again", |cx| {
        bin_rows(cx) == ["b", "a"] && listings() >= before + 2
    });
    cx.run_until_parked();
    assert_eq!(listings(), before + 2, "read again once, as it began early");
}

/// #2213, #2018: the bin's icon in the sidebar shows whether something is in it, whoever put it
/// there or took it out, without a listing of the bin; collapsed, its button shows the same and
/// has its row's menu.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_bins_icon_shows_whether_it_holds_anything(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let bin = PathBuf::from(r"C:\$Recycle.Bin\S-1");
    *shell.recycle_watch.lock() = vec![bin.clone()];
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    let (as_shell, as_fs): (Arc<dyn crate::shell::Shell>, Arc<dyn arke_core::fs::Fs>) =
        (Arc::clone(&shell) as _, Arc::clone(&fs) as _);
    cx.update(|_, cx| crate::recycle_bin::follow_bin_held(as_shell, as_fs, cx));
    // It looks a little after a change, by the clock.
    let shows = |cx: &mut VisualTestContext, id: &'static str| {
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.debug_bounds(id).is_some()
    };
    wait_screen(cx, "the empty bin is followed", |cx| {
        fs.watcher_count(&bin) == 1 && shows(cx, "sidebar-bin Trash")
    });

    *shell.recycled.lock() = vec![bin_item('C', "one.txt", 100)];
    fs.emit_changed(&bin, &["$Ione.txt", "$Rone.txt"]);
    wait_screen(cx, "something is in it", |cx| {
        shows(cx, "sidebar-bin TrashFull")
    });

    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.sidebar_collapsed = true, cx);
        });
    });
    wait_screen(cx, "the collapsed sidebar shows it too", |cx| {
        shows(cx, "rail-bin TrashFull")
    });
    super::side_menus::right_click(cx, "rail-bin TrashFull");
    let rows = super::side_menus::labels(cx).expect("the button's menu opens");
    for row in ["recycle.empty_bin", "recycle.restore_all"] {
        assert!(rows.contains(&t!(row).into_owned()), "{rows:?}");
    }
    cx.simulate_keystrokes("escape");

    *shell.recycled.lock() = Vec::new();
    fs.emit_changed(&bin, &["$Rone.txt", "$Ione.txt"]);
    wait_screen(cx, "emptied elsewhere", |cx| shows(cx, "rail-bin Trash"));
    assert_eq!(shell.recycle_listings.load(Ordering::Relaxed), 0);
}

/// #2444: records that can't be read are said on the page, with how many.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn records_that_cannot_be_read_are_said_on_the_page(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.recycle_unreadable.store(2, Ordering::Relaxed);
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    open_recycle(cx);
    let said = t!("recycle.unreadable_other", count = "2").into_owned();
    // Not called empty.
    wait_screen(cx, "said in place of the list", |cx| {
        bin_message(cx).as_ref() == Some(&said)
    });

    *shell.recycled.lock() = vec![bin_item('C', "one.txt", 100)];
    cx.simulate_keystrokes("f5");
    wait_screen(cx, "said over the list", |cx| {
        bin_rows(cx) == ["one.txt"] && cx.debug_bounds("recycle-unreadable").is_some()
    });
    assert!(!bin_status(cx).contains(&said), "not beside the count too");

    // Read again without any: gone.
    shell.recycle_unreadable.store(0, Ordering::Relaxed);
    cx.simulate_keystrokes("f5");
    wait_screen(cx, "no longer said", |cx| {
        bin_rows(cx) == ["one.txt"] && cx.debug_bounds("recycle-unreadable").is_none()
    });
}

/// #1881: Refresh lists the bin again, whichever way it is asked: the page's F5, or the tab's
/// Refresh (the button, the menu) while the page is over the folder, which listed only the folder
/// under it. It reads every drive's bin, as of now: a drive that got its bin after the page
/// opened is followed from then on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn refresh_lists_the_bin_again_and_follows_a_new_drive(cx: &mut TestAppContext) {
    use crate::explorer::Refresh;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    read_bin(cx);
    open_recycle(cx);
    // No rows before the listing begins either: wait for the listing itself.
    let listings = || shell.recycle_listings.load(Ordering::Relaxed);
    wait_screen(cx, "the empty bin is listed", |cx| {
        bin_rows(cx).is_empty() && listings() >= 1
    });
    assert_eq!(listings(), 1);

    // The tab's Refresh, with the page shown over the folder.
    *shell.recycled.lock() = vec![bin_item('C', "one.txt", 100)];
    view.update_in(cx, |v, window, cx| v.refresh(&Refresh, window, cx));
    wait_screen(cx, "Refresh lists the bin", |cx| {
        bin_rows(cx) == ["one.txt"]
    });

    // The page's own F5.
    *shell.recycled.lock() = vec![bin_item('C', "one.txt", 100), bin_item('C', "two.txt", 200)];
    cx.simulate_keystrokes("f5");
    wait_screen(cx, "F5 lists the bin", |cx| {
        bin_rows(cx) == ["two.txt", "one.txt"]
    });

    // A drive got its bin: nobody told the page, but a refresh lists it and follows it.
    let drive_d = PathBuf::from(r"D:\$Recycle.Bin\S-1");
    *shell.recycle_watch.lock() = vec![drive_d.clone()];
    *shell.recycled.lock() = vec![bin_item('D', "three.txt", 300)];
    view.update_in(cx, |v, window, cx| v.refresh(&Refresh, window, cx));
    wait_screen(cx, "the new drive's item shows", |cx| {
        bin_rows(cx) == ["three.txt"] && fs.watcher_count(&drive_d) == 1
    });
    *shell.recycled.lock() = vec![
        bin_item('D', "three.txt", 300),
        bin_item('D', "four.txt", 400),
    ];
    fs.emit_changed(&drive_d, &["$Ifour.txt", "$Rfour.txt"]);
    wait_screen(cx, "the new drive's later item shows", |cx| {
        bin_rows(cx) == ["four.txt", "three.txt"]
    });
}
