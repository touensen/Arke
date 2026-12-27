// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI test: an item opened right after renaming it, before the rename is done, opens under
//! its new name rather than the old one about to be gone.

use super::*;

/// Name a new folder and press Enter at once: while the copy engine is still renaming it, the
/// list shows the old name, and entering that path would fail a moment later ("path not found").
/// The folder is entered under its new name once the rename is done.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_right_after_renaming_opens_the_new_name(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    fs.insert_dir(dir_path, vec![dir("New folder")]);
    fs.insert_dir(r"C:\r\New folder", Vec::new());
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    // The rename waits for the test, as a slow copy engine would, then renames the folder.
    let (release, gate) = flume::unbounded::<()>();
    let inner = shell.on_op.lock().take().unwrap();
    let renamed_fs = Arc::clone(&fs);
    *shell.on_op.lock() = Some(Box::new(move |op| {
        if let FileOp::Rename { path, new_name } = op {
            let _ = gate.recv_timeout(Duration::from_secs(20));
            let dir = path.parent().unwrap();
            let old = path.file_name().unwrap().to_str().unwrap();
            renamed_fs.remove(dir, old);
            renamed_fs.insert_dir(dir.join(new_name), vec![file("inside.txt", 1)]);
            renamed_fs.emit_changed(dir, &[old, new_name.as_str()]);
        } else {
            inner(op);
        }
    }));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("home f2");
    cx.simulate_input("projects");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "rename sent", |v| {
        v.renaming.is_none() && v.running.count() == 1
    });
    // Enter while the rename runs: nothing opens yet, least of all the old path.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert_eq!(v.current_path(), Some(dir_path));
        assert!(v.error.is_none(), "{:?}", v.error);
    });

    release.send(()).unwrap();
    wait_until(
        cx,
        &view,
        "entered under the new name",
        loaded(r"C:\r\projects"),
    );
    view.update(cx, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert_eq!(names(v), ["inside.txt"]);
    });
}
