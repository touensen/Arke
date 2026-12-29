// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the Properties window (`properties.rs`): what it shows for one item, several
//! items, folders and drives, and that every change applies at once and reports failures.

use arke_core::format::format_size;
use gpui::Modifiers;

pub(super) use super::click_drawn as click;
use super::kit::single_click as set_single_click;
use super::screen::Screen;
use super::*;
use crate::properties::{Properties, Tri};
use crate::shell::{ATTR_HIDDEN, ATTR_READONLY};

pub(super) const PLACEHOLDER: u32 = 0x40_0000;

pub(super) fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

pub(super) fn services(fs: &Arc<FakeFs>, shell: &Arc<FakeShell>) -> Services {
    Services {
        fs: Arc::clone(fs) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::clone(shell) as Arc<dyn Shell>,
        remotes: crate::remote_shell::test_remotes(),
    }
}

/// A Properties window for `targets` (path, is a folder).
pub(super) fn props<'a>(
    cx: &'a mut TestAppContext,
    fs: &Arc<FakeFs>,
    shell: &Arc<FakeShell>,
    targets: &[(&str, bool)],
) -> (Entity<Properties>, &'a mut VisualTestContext) {
    props_with(cx, services(fs, shell), targets)
}

/// [`props`] with other services than a disk's.
pub(super) fn props_with<'a>(
    cx: &'a mut TestAppContext,
    services: Services,
    targets: &[(&str, bool)],
) -> (Entity<Properties>, &'a mut VisualTestContext) {
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
    });
    let targets: Vec<(PathBuf, bool)> = targets
        .iter()
        .map(|(p, dir)| (PathBuf::from(p), *dir))
        .collect();
    cx.add_window_view(move |window, cx| Properties::new(services, targets, window, cx))
}

pub(super) fn wait_for(
    cx: &mut VisualTestContext,
    view: &Entity<Properties>,
    what: &str,
    pred: impl Fn(&Properties) -> bool,
) {
    wait(cx, what, |cx| view.update(cx, |v, _| pred(v)));
}

pub(super) fn ready(cx: &mut VisualTestContext, view: &Entity<Properties>) {
    wait_for(
        cx,
        view,
        "the items to be read",
        Properties::is_loaded_for_test,
    );
}

/// The window as a screen reader reads it.
pub(super) fn read(cx: &mut VisualTestContext) -> Screen {
    screen::connect(cx);
    Screen::read(cx)
}

/// What the row labelled `label` says, as a screen reader reads it ("Size, 4.9 KB" is "4.9 KB"):
/// its text, else the link or button it holds (Location, Target, Unblock).
pub(super) fn info(cx: &mut VisualTestContext, label: &str) -> Option<String> {
    let screen = read(cx);
    let prefix = format!("{label}, ");
    let value = |role: &str| {
        screen
            .with_role(role)
            .find_map(|n| n.label().strip_prefix(prefix.as_str()).map(str::to_owned))
    };
    value("Label").or_else(|| value("Button"))
}

/// The errors the window reads out: each one is an alert.
pub(super) fn errors(cx: &mut VisualTestContext) -> Vec<String> {
    read(cx)
        .with_role("Alert")
        .map(|n| n.label().to_owned())
        .collect()
}

/// The texts a screen reader reads in the window (a row's is "Size, 4.9 KB"; the lines under the
/// name are read as they are).
pub(super) fn texts(cx: &mut VisualTestContext) -> Vec<String> {
    read(cx).labels("Label")
}

/// The window's title, as a screen reader names the window.
fn title(cx: &mut VisualTestContext) -> String {
    read(cx)
        .with_role("Window")
        .next()
        .map_or_default(|n| n.label().to_owned())
}

/// The size counted so far, once there is one ("Calculating…" before).
fn counted(cx: &mut VisualTestContext) -> Option<String> {
    info(cx, "Size").filter(|size| *size != t!("props.calculating"))
}

/// What a Properties window opened from the main window shows the item as, read by a screen
/// reader: the window's title and the folder the item is in.
fn shown_item(window: gpui::WindowHandle<Properties>, cx: &VisualTestContext) -> (String, String) {
    let mut cx = VisualTestContext::from_window(window.into(), &cx.cx);
    let cx = &mut cx;
    wait_screen(cx, "the Properties window to load", |cx| {
        info(cx, "Location").is_some()
    });
    (title(cx), info(cx, "Location").unwrap_or_default())
}

pub(super) fn file_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![
            Entry::new("a.txt", EntryKind::File, 5000, Some(at(1_600_000_000)), 0)
                .with_created(Some(at(1_500_000_000))),
            Entry::new(
                "b.txt",
                EntryKind::File,
                100,
                Some(at(1_600_000_000)),
                ATTR_HIDDEN,
            ),
            Entry::new("c.txt", EntryKind::File, 200, Some(at(1_600_000_000)), 0),
            dir("sub"),
        ],
    );
    fs
}

/// One file: name, type, where it is, both sizes, the three times and the program it opens with,
/// all from the listing and the shell; nothing is changed by looking.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_shows_its_details(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);

    assert_eq!(
        info(cx, "Location").as_deref(),
        Some(r"C:\p"),
        "the folder it is in"
    );
    assert_eq!(info(cx, "Size").as_deref(), Some("4.9 KB (5,000 bytes)"));
    assert_eq!(
        info(cx, "Size on disk").as_deref(),
        Some("8.0 KB (8,192 bytes)"),
        "Windows' own number for the space it takes"
    );
    for label in ["Date created", "Date modified", "Date accessed"] {
        assert_eq!(
            info(cx, label).as_deref(),
            Some("2026-01-01 00:00"),
            "{label}"
        );
    }
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    let name = view.update(cx, |v, cx| {
        v.name_input_for_test().read(cx).text().to_owned()
    });
    assert_eq!(name, "a.txt");
    assert!(cx.debug_bounds("props-change-app").is_some());
    assert!(cx.debug_bounds("props-readonly").is_some());
    assert!(
        shell.attribute_calls.lock().is_empty(),
        "looking changes nothing"
    );
    assert!(shell.ops().is_empty());
}

/// #2993: a long file name is cut off in the title bar instead of pushing the buttons out.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_long_name_leaves_the_caption_buttons_in_the_window(cx: &mut TestAppContext) {
    let name = format!("{}.txt", "long name ".repeat(20));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file(&name, 1)]);
    let shell = Arc::new(FakeShell::default());
    let path = format!(r"C:\p\{name}");
    let (view, cx) = props(cx, &fs, &shell, &[(path.as_str(), false)]);
    ready(cx, &view);
    cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(700.)));
    cx.run_until_parked();

    let width = cx.update(|window, _| window.viewport_size().width);
    for button in ["win-min", "win-max", "win-close"] {
        let at = cx.debug_bounds(button).expect("the button is drawn");
        assert!(at.right() <= width, "{button}: {at:?}");
    }
}

/// The window has the keyboard from the start, and a screen reader is told where: in the item's
/// Properties, not in a window with nothing focused (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_screen_reader_is_in_the_properties_from_the_start(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    super::screen::connect(cx);
    let screen = super::screen::Screen::read(cx);
    let on = screen.focused().expect("something has the focus");
    assert_eq!(on.json()["aria"]["role"], "Dialog");
    assert_eq!(
        on.json()["aria"]["label"].as_str(),
        Some(format!("a.txt - {}", t!("menu.properties")).as_str())
    );
}

/// The attribute check boxes work from the keyboard: Tab reaches them, Space toggles them, and a
/// screen reader reads each as a check box with its state, "some" included (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_attribute_check_boxes_work_from_the_keyboard(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(
        cx,
        &fs,
        &shell,
        &[(r"C:\p\a.txt", false), (r"C:\p\b.txt", false)],
    );
    ready(cx, &view);
    let hidden = t!("props.hidden").into_owned();
    let is_hidden = |n: &super::screen::Node<'_>| n.role() == "CheckBox" && n.label() == hidden;
    {
        let screen = read(cx);
        let node = screen
            .nodes()
            .find(|n| is_hidden(n))
            .expect("Hidden is read as a check box");
        // One of the two items is hidden.
        assert_eq!(node.json()["aria"]["toggled"], "Mixed");
    }
    let mut reached = false;
    for _ in 0..30 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        if read(cx).focused().is_some_and(|n| is_hidden(&n)) {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reaches Hidden");
    cx.simulate_keystrokes("space");
    super::dialog_keys::release(cx, "space");
    wait_for(cx, &view, "the change", |v| {
        v.attribute(ATTR_HIDDEN) == Tri::On && !shell.attribute_calls.lock().is_empty()
    });
    let screen = read(cx);
    let node = screen.focused().expect("the keyboard stays on it");
    assert!(is_hidden(&node), "{}", node.label());
    assert_eq!(node.json()["aria"]["toggled"], "True");
}

/// Several items: the total of their sizes, check boxes that say "some" when the items differ, and
/// a click that sets the attribute on all of them (and only that attribute).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn several_items_share_attributes(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(
        cx,
        &fs,
        &shell,
        &[
            (r"C:\p\a.txt", false),
            (r"C:\p\b.txt", false),
            (r"C:\p\c.txt", false),
        ],
    );
    ready(cx, &view);
    wait_for(cx, &view, "the total", |v| !v.is_counting_for_test());

    assert_eq!(info(cx, "Size").as_deref(), Some("5.2 KB (5,300 bytes)"));
    assert_eq!(info(cx, "Location").as_deref(), Some(r"C:\p"));
    assert!(
        cx.debug_bounds("props-name").is_none(),
        "several items have no name to edit"
    );
    assert!(cx.debug_bounds("props-change-app").is_none());
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_HIDDEN)), Tri::Mixed);
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_READONLY)), Tri::Off);

    click(cx, "props-hidden");
    wait_for(cx, &view, "the change", |v| {
        // The change runs on its own thread: wait for it to reach the shell too.
        v.attribute(ATTR_HIDDEN) == Tri::On && !shell.attribute_calls.lock().is_empty()
    });
    assert_eq!(
        *shell.attribute_calls.lock(),
        vec![(
            vec![
                PathBuf::from(r"C:\p\a.txt"),
                PathBuf::from(r"C:\p\b.txt"),
                PathBuf::from(r"C:\p\c.txt"),
            ],
            ATTR_HIDDEN,
            0
        )],
        "only the attribute that was clicked, on every item"
    );

    click(cx, "props-hidden");
    wait_for(cx, &view, "the change back", |v| {
        v.attribute(ATTR_HIDDEN) == Tri::Off && shell.attribute_calls.lock().len() == 2
    });
    assert_eq!(
        shell.attribute_calls.lock().last().map(|c| (c.1, c.2)),
        Some((0, ATTR_HIDDEN))
    );
    click(cx, "props-readonly");
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_READONLY)), Tri::On);
    wait_for(cx, &view, "the read-only change", |_| {
        shell.attribute_calls.lock().len() == 3
    });
    assert_eq!(
        shell.attribute_calls.lock().last().map(|c| (c.1, c.2)),
        Some((ATTR_READONLY, 0))
    );
    assert!(errors(cx).is_empty());
}

/// A refused change puts the check box back and says why under it.
#[gpui::test]
fn a_refused_attribute_shows_the_error(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    shell.fail_attributes.store(true, Ordering::Relaxed);
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);

    click(cx, "props-readonly");
    wait_screen(cx, "the error", |cx| !errors(cx).is_empty());
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_READONLY)), Tri::Off);
    let shown = errors(cx);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].contains("access denied"), "{shown:?}");
    assert!(
        cx.debug_bounds("props-attr-error").is_some(),
        "drawn under the check boxes"
    );
}

/// A folder is counted in the background: the numbers arrive, with files, folders and the space
/// they take.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_is_counted_in_the_background(cx: &mut TestAppContext) {
    let fs = file_fs();
    fs.insert_dir(
        r"C:\p\sub",
        vec![
            dir("deep"),
            Entry::new("x", EntryKind::File, 4097, None, 0),
            Entry::new("cloud", EntryKind::File, 9000, None, PLACEHOLDER),
        ],
    );
    fs.insert_dir(r"C:\p\sub\deep", vec![file("y", 10)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\sub", true)]);
    ready(cx, &view);
    wait_for(cx, &view, "the count", |v| !v.is_counting_for_test());

    assert_eq!(info(cx, "Size").as_deref(), Some("13 KB (13,107 bytes)"));
    // 4097 -> 8192, a cloud file that is not here -> 0, 10 -> 4096 (4 KB clusters)
    assert_eq!(
        info(cx, "Size on disk").as_deref(),
        Some("12 KB (12,288 bytes)")
    );
    assert_eq!(info(cx, "Contains").as_deref(), Some("3 files, 1 folder"));
    assert!(
        cx.debug_bounds("props-stop").is_none(),
        "nothing left to stop"
    );
}

/// While a folder is being walked its size counts up; Stop ends it and what arrives late is
/// ignored.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn counting_can_be_stopped(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\big", vec![dir("slow"), file("top", 1000)]);
    fs.insert_dir(r"C:\big\slow", vec![file("late", 5)]);
    fs.hang(r"C:\big\slow");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\big", true)]);
    wait_screen(cx, "the first count", |cx| counted(cx).is_some());

    assert!(view.update(cx, |v, _| v.is_counting_for_test()));
    assert_eq!(
        counted(cx).as_deref(),
        Some("1000 bytes …"),
        "what is counted so far shows while the rest is walked"
    );
    click(cx, "props-stop");
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
    let stopped = counted(cx).unwrap();
    assert!(stopped.starts_with("1000 bytes"), "{stopped}");

    fs.release(Path::new(r"C:\big\slow"));
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(counted(cx), Some(stopped), "the walk ended");
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
    assert!(cx.debug_bounds("props-stop").is_none());
}

/// A disk that never answers (the first listing of the folder hangs) holds up the count, never
/// the window: it is built, drawn and takes clicks, and Stop ends the wait.
#[gpui::test]
fn a_hung_disk_never_freezes_the_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\big", vec![file("top", 1000)]);
    fs.hang(r"C:\big");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\big", true)]);
    ready(cx, &view);

    assert!(view.update(cx, |v, _| v.is_counting_for_test()));
    assert!(cx.debug_bounds("props-hero").is_some(), "drawn");
    cx.run_until_parked();
    click(cx, "props-stop");
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
    assert!(cx.debug_bounds("props-stop").is_none());

    // The listing is let go: the worker ends, and nothing it says changes the window.
    fs.release(Path::new(r"C:\big"));
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
}

/// A cloud file that is not on this device: no icon is read for it, no program is asked about its
/// content, and it takes no space on disk.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_cloud_placeholder_is_never_opened(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\cloud",
        vec![Entry::new(
            "setup.exe",
            EntryKind::File,
            7_000_000,
            Some(at(1)),
            PLACEHOLDER,
        )],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\cloud\setup.exe", false)]);
    ready(cx, &view);
    wait_for(cx, &view, "the count", |v| !v.is_counting_for_test());

    assert!(
        shell.icons.lock().is_empty(),
        "an .exe placeholder gets no icon read from it"
    );
    assert_eq!(
        info(cx, "Size on disk").as_deref(),
        Some("0 bytes"),
        "even if the shell offered a number"
    );
    assert_eq!(
        info(cx, "Size").as_deref(),
        Some("6.7 MB (7,000,000 bytes)")
    );
}

/// Enter renames through the same file operation as the list (so it can be undone), after the
/// name was checked; a bad name is explained under the box and nothing runs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_name_is_edited_in_place(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    let input = view.update(cx, |v, _| v.name_input_for_test());
    let focus = input.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| window.focus(&focus, cx));

    input.update(cx, |i, cx| i.set_text("a/b.txt", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "a name with a slash is not used");
    assert_eq!(errors(cx).len(), 1);
    assert!(cx.debug_bounds("props-name-error").is_some());

    // Esc puts the old name back and the message goes.
    cx.simulate_keystrokes("escape");
    assert_eq!(input.read_with(cx, |i, _| i.text().to_owned()), "a.txt");
    assert!(errors(cx).is_empty());
    assert_eq!(title(cx), "a.txt - Properties");

    input.update(cx, |i, cx| i.set_text("renamed.txt", cx));
    cx.simulate_keystrokes("enter");
    // The window now stands for the renamed file: it is named after it.
    wait_screen(cx, "the new name", |cx| {
        title(cx) == "renamed.txt - Properties"
    });
    assert_eq!(
        shell.ops(),
        vec![FileOp::Rename {
            path: PathBuf::from(r"C:\p\a.txt"),
            new_name: "renamed.txt".into()
        }]
    );
    assert!(errors(cx).is_empty());
}

/// Types `name` in the window's name box and presses Enter.
fn rename_to(cx: &mut VisualTestContext, view: &Entity<Properties>, name: &'static str) {
    let input = view.update(cx, |v, _| v.name_input_for_test());
    let focus = input.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| window.focus(&focus, cx));
    input.update(cx, |i, cx| i.set_text(name, cx));
    cx.simulate_keystrokes("enter");
}

/// What the window's open question asks (its title), if one is open.
fn question(cx: &mut VisualTestContext) -> Option<String> {
    read(cx)
        .with_role("AlertDialog")
        .next()
        .map(|n| n.label().to_owned())
}

/// A new extension is asked about first, as in the list: No leaves the file and puts the old name
/// back, Yes renames it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_new_extension_is_asked_about(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    let asked = Some(t!("confirm.ext_title").into_owned());

    rename_to(cx, &view, "a.pdf");
    wait_screen(cx, "the question, or the rename", |cx| {
        question(cx).is_some() || !shell.ops().is_empty()
    });
    assert!(shell.ops().is_empty(), "renamed without asking");
    assert_eq!(question(cx), asked);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(question(cx), None);
    let input = view.update(cx, |v, _| v.name_input_for_test());
    assert_eq!(input.read_with(cx, |i, _| i.text().to_owned()), "a.txt");
    assert!(shell.ops().is_empty());

    rename_to(cx, &view, "a.pdf");
    cx.run_until_parked();
    assert_eq!(question(cx), asked);
    cx.simulate_keystrokes("enter");
    wait_screen(cx, "the new name", |cx| title(cx) == "a.pdf - Properties");
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\p\a.txt"),
            new_name: "a.pdf".into()
        }]
    );
    assert_eq!(question(cx), None);
}

/// A rename refused for lack of permission is offered as administrator, as in the list: a "no" at
/// the system's prompt asks again, a yes renames it, and no error shows either way.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_refused_rename_is_offered_as_administrator(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    shell.elevation.store(true, Ordering::Relaxed);
    let path = PathBuf::from(r"C:\p\a.txt");
    shell
        .fail_delete
        .lock()
        .push((path.clone(), FailReason::AccessDenied, Vec::new()));
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);

    rename_to(cx, &view, "b2.txt");
    wait_screen(cx, "the question, or the error", |cx| {
        question(cx).is_some() || !errors(cx).is_empty()
    });
    let asked = Some(t!("elevate.title_rename", name = "a.txt").into_owned());
    assert_eq!(question(cx), asked, "{:?}", errors(cx));

    // A no at the prompt: the question stays, for another try.
    shell.refuse_elevation.store(true, Ordering::Relaxed);
    cx.simulate_keystrokes("enter");
    wait_screen(cx, "the question again", |cx| {
        cx.debug_bounds("confirm-admin-waiting").is_none()
    });
    assert_eq!(question(cx), asked);
    assert!(shell.elevated.lock().is_empty());

    shell.refuse_elevation.store(false, Ordering::Relaxed);
    cx.simulate_keystrokes("enter");
    wait_screen(cx, "the new name", |cx| title(cx) == "b2.txt - Properties");
    let rename = FileOp::Rename {
        path,
        new_name: "b2.txt".into(),
    };
    let ran: Vec<FileOp> = shell.elevated.lock().iter().map(|o| o.op.clone()).collect();
    assert_eq!(ran, [rename]);
    assert_eq!(question(cx), None);
    assert!(errors(cx).is_empty());
}

/// The same name is no change: nothing runs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_unchanged_name_runs_nothing(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    let input = view.update(cx, |v, _| v.name_input_for_test());
    let focus = input.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| window.focus(&focus, cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.ops().is_empty());
}

/// "Windows properties..." hands the items to Windows' own window; "Change..." opens Windows'
/// "Choose another app" and shows the program picked.
#[gpui::test]
#[cfg_attr(
    not(windows),
    ignore = "Windows' own Properties dialog, shown on Windows only"
)]
fn windows_own_dialogs_are_one_button_away(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(
        cx,
        &fs,
        &shell,
        &[(r"C:\p\a.txt", false), (r"C:\p\c.txt", false)],
    );
    ready(cx, &view);
    click(cx, "props-native");
    wait_for(cx, &view, "the call", |_| {
        !shell.native_properties.lock().is_empty()
    });
    assert_eq!(
        *shell.native_properties.lock(),
        vec![vec![
            PathBuf::from(r"C:\p\a.txt"),
            PathBuf::from(r"C:\p\c.txt")
        ]]
    );
}

/// A folder says whether it is shared on the network, and "Share..." opens Windows' window for
/// it (#2141); files, several items and places without sharing have no such row.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_is_shared_through_windows(app: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let none_here = |app: &mut TestAppContext, items: &[(&str, bool)]| {
        let (view, cx) = props(app, &fs, &shell, items);
        ready(cx, &view);
        cx.run_until_parked();
        assert!(cx.debug_bounds("props-share").is_none(), "{items:?}");
    };
    none_here(app, &[(r"C:\p\sub", false)]);
    *shell.network_shares.lock() = Some(Vec::new());
    none_here(app, &[(r"C:\p\a.txt", false)]);
    none_here(app, &[(r"C:\p\sub", false), (r"C:\p\a.txt", false)]);

    let (view, cx) = props(app, &fs, &shell, &[(r"C:\p\sub", false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Network sharing").as_deref(), Some("Not shared"));
    click(cx, "props-share");
    wait_screen(cx, "shared", |cx| {
        info(cx, "Network sharing").as_deref() == Some("Shared")
    });
    assert_eq!(
        *shell.network_shares.lock(),
        Some(vec![PathBuf::from(r"C:\p\sub")])
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_program_can_be_changed(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    click(cx, "props-change-app");
    wait_screen(cx, "the new program", |cx| {
        info(cx, "Opens with").as_deref() == Some("Paint")
    });
    // "Change..." sets the default app; it must not open the file or use "Open with...".
    assert_eq!(
        *shell.set_default_app_calls.lock(),
        vec![PathBuf::from(r"C:\p\a.txt")]
    );
    assert!(shell.chose_app.lock().is_empty());
    assert!(shell.opened.lock().is_empty());
    assert!(shell.native_properties.lock().is_empty());
}

/// Where the system has no chooser for the default app (Linux), the program is shown and there is
/// no "Change..." to fail with an error (#2325).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn no_change_button_where_the_default_app_cannot_be_set(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    shell
        .no_default_app_change
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    assert!(cx.debug_bounds("props-change-app").is_none());
}

/// A shortcut shows where it points.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_shows_its_target(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("go.lnk", 900)]);
    let shell = Arc::new(FakeShell::default());
    shell.shortcuts.lock().push((
        PathBuf::from(r"C:\p\go.lnk"),
        PathBuf::from(r"D:\tools\app.exe"),
        false,
    ));
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\go.lnk", false)]);
    ready(cx, &view);
    assert_eq!(
        info(cx, "Target").as_deref(),
        Some(r"D:\tools\app.exe"),
        "a link to where it points"
    );
    assert!(cx.debug_bounds("props-target").is_some());
}

/// A symbolic link or junction shows where it points in the General card, not only behind
/// "Windows properties"; an item that is not a link has no such row.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_link_shows_where_it_points(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![Entry::new(
            "jump",
            EntryKind::Link { is_dir: true },
            0,
            None,
            0,
        )],
    );
    fs.insert_link(r"C:\p\jump", r"D:\real\place");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\jump", true)]);
    ready(cx, &view);
    assert_eq!(
        info(cx, "Link target").as_deref(),
        Some(r"D:\real\place"),
        "where the junction points"
    );
    assert!(cx.debug_bounds("props-link-target").is_some());
    assert_eq!(info(cx, "Target"), None, "not a shortcut");
}

/// An item that is not a link has no Link target row.
#[gpui::test]
fn a_plain_file_has_no_link_target(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Link target"), None);
}

/// A drive: capacity bar with used and free space and the file system, no attributes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_shows_its_capacity(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let shell = Arc::new(FakeShell::default());
    shell
        .disk_free
        .lock()
        .push((PathBuf::from(r"C:\"), (250_000_000_000, 1_000_000_000_000)));
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\", true)]);
    ready(cx, &view);
    assert_eq!(
        read(cx).labels("Heading"),
        [r"Data (C:\)"],
        "named by its label"
    );
    let size = |bytes: u64, count: &str| format!("{} ({count} bytes)", format_size(bytes));
    assert_eq!(info(cx, "File system").as_deref(), Some("NTFS"));
    assert_eq!(
        info(cx, "Used"),
        Some(size(750_000_000_000, "750,000,000,000"))
    );
    assert_eq!(
        info(cx, "Free"),
        Some(size(250_000_000_000, "250,000,000,000"))
    );
    assert_eq!(
        info(cx, "Capacity"),
        Some(size(1_000_000_000_000, "1,000,000,000,000"))
    );
    assert!(cx.debug_bounds("props-capacity").is_some());
    let used = cx.debug_bounds("props-capacity-used").unwrap();
    let whole = cx.debug_bounds("props-capacity").unwrap();
    let share = used.size.width / whole.size.width;
    assert!((share - 0.75).abs() < 0.02, "75% used, drawn {share}");
    assert!(cx.debug_bounds("props-file-system").is_some());
    assert!(
        cx.debug_bounds("props-readonly").is_none(),
        "a drive has no attributes here"
    );
    assert!(
        cx.debug_bounds("props-name").is_none(),
        "nor a name to edit"
    );
}

/// Esc closes the window.
#[gpui::test]
fn escape_closes_the_window(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "the window is gone");
}

/// Ctrl+W closes the window too, like Esc (#566).
#[gpui::test]
fn ctrl_w_closes_the_window(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "the window is gone");
}

/// A window cancels a count that is still running when it closes.
#[gpui::test]
fn closing_the_window_stops_the_count(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\big", vec![dir("slow"), file("top", 1)]);
    fs.insert_dir(r"C:\big\slow", vec![file("late", 5)]);
    fs.hang(r"C:\big\slow");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\big", true)]);
    wait_screen(cx, "the first count", |cx| counted(cx).is_some());
    let cancel = view.update(cx, |v, _| v.cancel_for_test());
    assert!(!cancel.load(Ordering::Relaxed));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.run_until_parked();
    assert!(cancel.load(Ordering::Relaxed));
    fs.release(Path::new(r"C:\big\slow"));
}

/// Alt+Enter in a folder opens a window for the selection, one per request; with nothing selected
/// it is the folder itself.
#[gpui::test]
fn alt_enter_opens_the_window(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    let windows = |cx: &mut VisualTestContext| {
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<Properties>())
            .collect::<Vec<_>>()
    };
    assert!(windows(cx).is_empty());

    let row = cx.debug_bounds("name:a.txt").expect("the row is drawn");
    cx.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-enter");
    cx.run_until_parked();
    let first = windows(cx);
    assert_eq!(first.len(), 1, "a window of its own");
    assert_eq!(
        shown_item(first[0], cx),
        ("a.txt - Properties".to_owned(), r"C:\p".to_owned())
    );

    // The list still has the focus; a second request opens a second window. With the right Alt of
    // a keyboard that has AltGr.
    cx.simulate_keystrokes("ctrl-alt-enter");
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 2, "several can be open");
}

/// #337: Alt+double-click opens the Properties window for the item, instead of opening it.
#[gpui::test]
fn alt_double_click_opens_the_window(cx: &mut TestAppContext) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent};
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    cx.simulate_click(row, alt);
    cx.simulate_event(MouseDownEvent {
        position: row,
        modifiers: alt,
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: row,
        modifiers: alt,
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    let windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Properties>())
        .collect();
    assert_eq!(windows.len(), 1, "the Properties window");
    assert_eq!(
        shown_item(windows[0], cx),
        ("a.txt - Properties".to_owned(), r"C:\p".to_owned())
    );
    assert!(shell.opened.lock().is_empty(), "not opened");
}

/// Presses and releases the left button on `at` with this click count and modifiers.
fn press_release(
    cx: &mut VisualTestContext,
    at: gpui::Point<gpui::Pixels>,
    m: Modifiers,
    n: usize,
) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent};
    cx.simulate_event(MouseDownEvent {
        position: at,
        modifiers: m,
        button: MouseButton::Left,
        click_count: n,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: at,
        modifiers: m,
        button: MouseButton::Left,
        click_count: n,
    });
    cx.run_until_parked();
}

fn properties_windows(cx: &mut VisualTestContext) -> Vec<gpui::WindowHandle<Properties>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Properties>())
        .collect()
}

/// #493: with "Open items with a single click", Alt+click opens the Properties window for the
/// item, without opening it.
#[gpui::test]
fn alt_click_opens_the_window_in_single_click_mode(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    set_single_click(true, cx);
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    press_release(cx, row, alt, 1);
    let windows = properties_windows(cx);
    set_single_click(false, cx);
    assert_eq!(windows.len(), 1, "the Properties window");
    assert_eq!(
        shown_item(windows[0], cx),
        ("a.txt - Properties".to_owned(), r"C:\p".to_owned())
    );
    assert!(shell.opened.lock().is_empty(), "not opened");
    assert!(view.update(cx, |v, _| loaded(r"C:\p")(v)), "not navigated");
}

/// #493: Alt+double-click in single-click mode opens one Properties window, not two, and does
/// not open the item.
#[gpui::test]
fn alt_double_click_opens_one_window_in_single_click_mode(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    set_single_click(true, cx);
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    press_release(cx, row, alt, 1);
    press_release(cx, row, alt, 2);
    let count = properties_windows(cx).len();
    set_single_click(false, cx);
    assert_eq!(count, 1, "one Properties window");
    assert!(shell.opened.lock().is_empty(), "not opened");
}

/// #493: a plain click in single-click mode still opens the item, and opens no Properties.
#[gpui::test]
fn plain_click_still_opens_in_single_click_mode(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    set_single_click(true, cx);
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    press_release(cx, row, Modifiers::default(), 1);
    let windows = properties_windows(cx).len();
    set_single_click(false, cx);
    assert_eq!(windows, 0, "no Properties window");
    wait_shell_in(cx, "a.txt opened", || !shell.opened.lock().is_empty());
}

/// The folder background menu has Arke's own Properties, for the folder shown (as Alt+Enter with
/// nothing selected); Windows' one under "Show more options" opened Explorer's dialog.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_background_menu_opens_the_folders_window(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    right_click(&view, cx, None);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(
        labels.contains(&t!("menu.properties").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::Properties);
    cx.run_until_parked();
    let windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Properties>())
        .collect();
    assert_eq!(windows.len(), 1);
    assert_eq!(
        shown_item(windows[0], cx),
        ("p - Properties".to_owned(), r"C:\".to_owned())
    );
}
