// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for remote locations, end to end against a real SFTP server on 127.0.0.1
//! (`arke_remote::testing`): the add dialog with host key confirmation, browsing, new folder,
//! permanent delete with confirmation, and upload by copying in.

use super::network::{alerts, field_text, press, type_in};
use super::screen::{self, Screen};
use super::*;
use crate::net_dialog::NetDialogKind;
use crate::settings::SettingsStore;
use arke_remote::mtp::Portable;
use arke_remote::testing::{PASSWORD, USER, serve_sftp};
use std::sync::Arc;

/// A folder of its own, and the guard that deletes it when dropped.
fn temp_dir(tag: &str) -> (PathBuf, tempfile::TempDir) {
    let guard = tempfile::Builder::new()
        .prefix(&format!("arke-app-remote-{tag}-"))
        .tempdir()
        .unwrap();
    (guard.path().to_path_buf(), guard)
}

fn setup_remote<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    start: &str,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::commands::init(&crate::settings::SettingsStore::global(cx), cx);
    });
    let remotes = crate::remote_shell::test_remotes();
    let services = Services {
        fs: Arc::new(arke_remote::RoutingFs::new(fs, Arc::clone(&remotes))),
        shell: Arc::new(crate::remote_shell::RemoteShell::new(
            Arc::new(FakeShell::default()),
            Arc::clone(&remotes),
        )),
        remotes,
    };
    let start = PathBuf::from(start);
    cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            start,
            false,
            None,
            None,
            Instant::now(),
            window,
            cx,
        )
    })
}

/// Reads the window as a screen reader does from now on.
fn connect(cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
}

/// The host key the dialog asks about: whether it says so (and how), and the fingerprint it reads
/// out.
fn host_key(cx: &mut VisualTestContext) -> Option<(String, String)> {
    let titles = [t!("net.key_new_title"), t!("net.key_changed_title")];
    let title = alerts(cx)
        .into_iter()
        .find(|a| titles.iter().any(|t| t == a))?;
    let screen = Screen::read(cx);
    let fingerprint = screen
        .with_role("Label")
        .filter_map(|n| n.label().split_once(' ').map(|(_, f)| f.to_owned()))
        .find(|f| f.starts_with("SHA256:"))
        .unwrap_or_default();
    Some((title, fingerprint))
}

fn wait(cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&mut VisualTestContext) -> bool) {
    super::wait(cx, what, done);
}

/// The app's shell is the local one wrapped for remote locations: what Windows says about Quick
/// Access pins, recent files and the drives must come through it, not the trait's defaults.
#[test]
fn the_wrapped_shell_answers_like_the_local_one() {
    let local = Arc::new(FakeShell::default());
    *local.quick_access.lock() = Some(vec![PathBuf::from(r"C:\w\pinned")]);
    local.recent_off.store(true, Ordering::Relaxed);
    *local.drives.lock() = Some(vec![(PathBuf::from(r"C:\"), 3)]);
    let shell = crate::remote_shell::RemoteShell::new(local, crate::remote_shell::test_remotes());
    let (pins, recent, drives) = std::thread::spawn(move || {
        (
            shell.quick_access_pinned(),
            shell.recent_files_enabled(),
            shell.drives_now(),
        )
    })
    .join()
    .unwrap();
    assert_eq!(pins, Some(vec![PathBuf::from(r"C:\w\pinned")]));
    assert!(!recent);
    assert_eq!(drives, Some(vec![(PathBuf::from(r"C:\"), 3)]));
}

#[gpui::test]
fn adds_an_sftp_location_and_works_in_it(cx: &mut TestAppContext) {
    let (root, _root) = temp_dir("root");
    std::fs::write(root.join("hello.txt"), b"hi").unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    let port = serve_sftp(root.clone(), 3);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    connect(cx);

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec!['Z'] }, None, window, cx);
        });
    });
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some());
    press(cx, &t!("net.proto_sftp"));
    type_in(cx, &t!("net.host"), "127.0.0.1");
    type_in(cx, &t!("net.port"), &port.to_string());
    type_in(cx, &t!("net.user"), USER);
    type_in(cx, &t!("net.password_or_agent"), PASSWORD);
    cx.simulate_keystrokes("enter");

    // First connection: the fingerprint is shown, nothing connects yet.
    wait(cx, "host key prompt", &|cx| host_key(cx).is_some());
    let (title, fingerprint) = host_key(cx).unwrap();
    assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
    assert_eq!(
        title,
        t!("net.key_new_title"),
        "a new key, not a changed one"
    );
    assert_eq!(
        view.update(cx, |v, _| v.current_path().map(Path::to_path_buf)),
        Some(PathBuf::from(r"C:\o"))
    );

    // Trust and connect: the dialog closes, the location is saved and the tab opens it.
    press(cx, &t!("net.key_trust"));
    wait(cx, "dialog closes", &|cx| {
        ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_none()
    });
    let url = format!("sftp://{USER}@127.0.0.1:{port}");
    wait_until(cx, &view, "server root listed", loaded(&url));
    let mut listed = view.update(cx, |v, _| names(v));
    listed.sort();
    assert_eq!(listed, ["docs", "hello.txt"]);
    let saved = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .remote_places
            .clone()
    });
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].url, PathBuf::from(&url));

    // New folder is created on the server and shows up (relisted: no watcher on servers).
    cx.simulate_keystrokes("ctrl-shift-n");
    let new_folder = t!("ops.new_folder_name").into_owned();
    wait(cx, "new folder on the server", &|_| {
        root.join(&new_folder).is_dir()
    });
    wait_until(cx, &view, "new folder listed", |v| {
        names(v).contains(&new_folder)
    });

    // Delete on a server is permanent: it asks first, then removes it.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        let ix = v
            .view()
            .unwrap()
            .iter()
            .position(|e| e.name.as_ref() == "hello.txt")
            .unwrap();
        v.select_index(ix, cx);
    });
    cx.dispatch_action(DeleteFiles);
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.confirm_title()).is_some(),
        "no confirmation before a permanent delete"
    );
    assert!(root.join("hello.txt").exists());
    cx.simulate_keystrokes("enter");
    wait(cx, "deleted on the server", &|_| {
        !root.join("hello.txt").exists()
    });
    wait_until(cx, &view, "gone from the list", |v| {
        !names(v).contains(&"hello.txt".to_owned())
    });
}

/// An address typed without a user asks to sign in; after signing in with a user the pane
/// reopens that folder as that user (the password is saved for the user, not for the bare
/// address), instead of asking again.
#[gpui::test]
fn signing_in_to_an_address_without_a_user_opens_the_folder(cx: &mut TestAppContext) {
    let (root, _root) = temp_dir("signin");
    std::fs::write(root.join("hello.txt"), b"hi").unwrap();
    let port = serve_sftp(root, 3);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    connect(cx);

    view.update(cx, |v, cx| {
        v.navigate(
            PathBuf::from(format!("sftp://127.0.0.1:{port}")),
            NavKind::New,
            cx,
        );
    });
    wait(cx, "sign-in is offered", &|cx| {
        view.update(cx, |v, _| {
            matches!(v.error_action, Some(crate::explorer::ErrorAction::Login(_)))
        })
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.run_error_action(window, cx));
    });
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some());
    // The server and port come from the address; the user and password are typed.
    type_in(cx, &t!("net.user"), USER);
    type_in(cx, &t!("net.password_or_agent"), PASSWORD);
    cx.simulate_keystrokes("enter");
    wait(cx, "host key prompt", &|cx| host_key(cx).is_some());
    press(cx, &t!("net.key_trust"));
    wait(cx, "dialog closes", &|cx| {
        ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_none()
    });

    wait_until(
        cx,
        &view,
        "folder listed",
        loaded(&format!("sftp://{USER}@127.0.0.1:{port}")),
    );
    assert_eq!(view.update(cx, |v, _| names(v)), ["hello.txt"]);
}

/// Plain http with a password is refused until the user allows it for that location: the dialog
/// warns first, and allowing lets the sign-in go on. The test hub has no HTTP, so the attempt
/// after allowing fails with its own message, which also takes the consent back (it was not used).
#[gpui::test]
fn plain_http_sign_in_asks_before_sending_the_password(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec!['Z'] }, None, window, cx);
        });
    });
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some());
    press(cx, &t!("net.proto_dav"));
    type_in(cx, &t!("net.host"), "http://nas.invalid/");
    type_in(cx, &t!("net.user_dav"), "u");
    type_in(cx, &t!("net.password"), "pw");
    cx.simulate_keystrokes("enter");
    let warning = t!("net.insecure_title").into_owned();
    wait(cx, "plain http warning", &|cx| {
        alerts(cx).contains(&warning)
    });
    // The warning only: no error.
    assert_eq!(alerts(cx), std::slice::from_ref(&warning));

    // Allow for this location: the sign-in goes on (and fails here for lack of HTTP).
    press(cx, &t!("net.insecure_allow"));
    wait(cx, "the sign-in was tried", &|cx| {
        alerts(cx).iter().any(|a| *a != warning)
    });
    let shown = alerts(cx);
    assert!(!shown.contains(&warning), "{shown:?}");
    assert!(
        !shown.contains(&arke_remote::RemoteError::Insecure.to_string()),
        "{shown:?}"
    );
    // Nothing is remembered from a sign-in that did not work.
    let allowed = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .insecure_http
            .clone()
    });
    assert!(allowed.is_empty(), "{allowed:?}");
}

/// #2465: an SFTP server that signs with SHA-1 only: the dialog says so first, then shows the key's
/// fingerprint as for any server, and what was allowed is kept once the sign-in worked.
#[gpui::test]
fn an_old_signature_is_asked_about_before_the_key(cx: &mut TestAppContext) {
    let (root, _guard) = temp_dir("sha1");
    std::fs::write(root.join("hello.txt"), b"hi").unwrap();
    let port = arke_remote::testing::serve_sftp_rsa(root, true);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec!['Z'] }, None, window, cx);
        });
    });
    press(cx, &t!("net.proto_sftp"));
    type_in(cx, &t!("net.host"), &format!("sftp://127.0.0.1:{port}/"));
    type_in(cx, &t!("net.user"), USER);
    type_in(cx, &t!("net.password_or_agent"), PASSWORD);
    cx.simulate_keystrokes("enter");
    let old = t!("net.old_key_title").into_owned();
    wait(cx, "the old signature", &|cx| alerts(cx).contains(&old));
    assert_eq!(alerts(cx), std::slice::from_ref(&old));
    press(cx, &t!("net.insecure_allow"));
    let new = t!("net.key_new_title").into_owned();
    wait(cx, "the fingerprint", &|cx| alerts(cx).contains(&new));
    press(cx, &t!("net.key_trust"));
    let origin = format!("sftp://{USER}@127.0.0.1:{port}");
    wait(cx, "what was allowed is kept", &|cx| {
        cx.update(|_, cx| {
            let store = SettingsStore::global(cx).read(cx);
            store.settings.insecure_http == [origin.clone()]
        })
    });
}

/// FTP is a choice of the add dialog, with its own port, and sends nothing before the user said
/// that the password and the files may go unencrypted (the address here is not this computer, and
/// nothing is sent to it: the test stops at the warning).
#[gpui::test]
fn ftp_is_added_in_the_dialog_and_asks_before_going_unencrypted(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec!['Z'] }, None, window, cx);
        });
    });
    let dialog = ws.update(cx, |ws, _| ws.net_dialog_for_test()).unwrap();
    press(cx, &t!("net.proto_ftp"));
    type_in(cx, &t!("net.host"), "192.0.2.7");
    let url = dialog
        .update(cx, |d, cx| d.remote_url_for_test(cx))
        .unwrap();
    assert_eq!(url.scheme, arke_core::remote::Scheme::Ftp);
    assert_eq!(url.port, 21, "FTP's own port, not SSH's");
    assert_eq!(url.user, None, "an account is not needed to be anonymous");
    type_in(cx, &t!("net.user_dav"), "u");
    type_in(cx, &t!("net.password"), "pw");
    cx.simulate_keystrokes("enter");
    let warning = t!("net.insecure_title").into_owned();
    wait(cx, "the warning", &|cx| alerts(cx).contains(&warning));
    // The warning only, no error: nothing was tried.
    assert_eq!(alerts(cx), std::slice::from_ref(&warning));
    let allowed = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .insecure_http
            .clone()
    });
    assert!(allowed.is_empty(), "{allowed:?}");
}

/// #1169: an FTP address typed with its password, as File Explorer takes one, opens the server
/// signed in with that password, and the password goes no further: the location and the path bar
/// show the address without it.
#[gpui::test]
fn an_ftp_address_typed_with_its_password_signs_in_with_it(cx: &mut TestAppContext) {
    let (root, _guard) = temp_dir("ftp-typed");
    std::fs::write(root.join("hello.txt"), b"hi").unwrap();
    let server =
        arke_remote::testing_ftp::serve_ftp(root, arke_remote::testing_ftp::FtpOptions::default());
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(&format!(
        "ftp://{USER}:{PASSWORD}@127.0.0.1:{}/",
        server.port
    ));
    cx.simulate_keystrokes("enter");
    let shown = format!("ftp://{USER}@127.0.0.1:{}", server.port);
    wait_until(cx, &view, "the server's folder", loaded(&shown));
    let (names, path, bar) = view.update(cx, |v, cx| {
        let path = v.current_path().unwrap().to_string_lossy().into_owned();
        (names(v), path, v.path_text(cx))
    });
    assert_eq!(names, ["hello.txt"], "signed in with the typed password");
    let crumbs = super::path_bar::crumbs(cx).join(" ");
    for text in [path, bar, crumbs] {
        assert!(!text.contains(PASSWORD), "the password shows: {text}");
    }
}

/// A file on an FTP server whose listing gives times to the minute or the day, and which tells the
/// second when asked about the file alone, is replaced when the user chose to; one that isn't the
/// file they saw is left as it is.
#[test]
fn a_file_is_replaced_whatever_the_precision_of_the_servers_listing() {
    use crate::shell::{Landing, OpOutcome, OpProgress, Placed, Seen, SettledOp};
    use arke_core::failure::FailReason;
    use arke_remote::testing_ftp::{FtpOptions, ListFormat, serve_ftp};
    let (here, _guard) = temp_dir("ftp-replace-from");
    let source = here.join("a.txt");
    std::fs::write(&source, b"the new one").unwrap();
    for (format, mdtm) in [
        (ListFormat::Dos, "20240115154535"),
        (ListFormat::Unix, "20240115102233"),
    ] {
        let (root, _guard) = temp_dir("ftp-replace");
        std::fs::write(root.join("a.txt"), b"old").unwrap();
        let server = serve_ftp(
            root.clone(),
            FtpOptions {
                format,
                mdtm: Some(mdtm),
                ..FtpOptions::default()
            },
        );
        let folder = PathBuf::from(format!("ftp://{USER}@127.0.0.1:{}", server.port));
        let url = arke_core::remote::RemoteUrl::from_path(&folder).unwrap();
        let remotes = crate::remote_shell::test_remotes();
        remotes.use_typed_password(&url, PASSWORD.to_owned());
        let shell = crate::remote_shell::RemoteShell::new(
            Arc::new(FakeShell::default()),
            Arc::clone(&remotes),
        );
        let listed = remotes.list(&url).unwrap().remove(0);
        let target = folder.join("a.txt");
        let asked = remotes.stat(&url.join("a.txt")).unwrap();
        assert_ne!(asked.modified, listed.modified, "{format:?}: more precise");
        let replace = |size: u64, modified: Option<std::time::SystemTime>| {
            let op = SettledOp {
                items: vec![Placed {
                    source: source.clone(),
                    folder: folder.clone(),
                    landing: Landing::Replaces,
                }],
                replaced: vec![Seen {
                    path: target.clone(),
                    size,
                    modified,
                }],
                ..SettledOp::plain(FileOp::Copy {
                    sources: vec![source.clone()],
                    dest: folder.clone(),
                })
            };
            let progress = Arc::new(OpProgress::default());
            shell.file_op_settled(&op, None, &progress).0
        };
        let hour = Duration::from_hours(1);
        let changed = listed.modified.map(|time| time - hour);
        for (size, modified) in [(listed.size + 1, listed.modified), (listed.size, changed)] {
            let Err(ShellError::Items { failed }) = replace(size, modified) else {
                panic!("{format:?}: another file than the one chosen");
            };
            assert_eq!(failed[0].reason, FailReason::NameTaken);
            assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"old");
        }
        let result = replace(listed.size, listed.modified);
        assert!(
            matches!(result, Ok(OpOutcome::Done)),
            "{format:?}: {result:?}"
        );
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"the new one");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "{format:?}");
    }
}

#[gpui::test]
fn unreachable_server_fails_fast_with_retry(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let started = Instant::now();
    view.update(cx, |v, cx| {
        v.navigate(
            PathBuf::from(format!("sftp://u@127.0.0.1:{port}/x")),
            NavKind::New,
            cx,
        );
    });
    wait_until(cx, &view, "error shown", |v| {
        v.error.is_some() || v.failed.is_some()
    });
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(matches!(
        view.update(cx, |v, _| v.error_action.clone()),
        Some(crate::explorer::ErrorAction::Retry(_))
    ));
    // The toast gives the reason only: with the path in front it ran past its four lines.
    if let Some(error) = view.update(cx, |v, _| v.error.clone()) {
        assert!(!error.contains("sftp://"), "{error}");
    }
}

/// The routing file system passes link targets (the Link target column) through to the local file
/// system and refuses them on servers.
#[test]
fn routing_fs_reads_local_link_targets_only() {
    use arke_core::fs::Fs as _;
    let local = FakeFs::new();
    local.insert_link(r"C:\l\docs", r"D:\docs");
    let fs = arke_remote::RoutingFs::new(local, crate::remote_shell::test_remotes());
    assert_eq!(
        fs.read_link(Path::new(r"C:\l\docs")).ok(),
        Some(PathBuf::from(r"D:\docs"))
    );
    assert!(fs.read_link(Path::new("sftp://u@h/docs")).is_err());
}

/// A whole URL in the Server field wins over the Port and folder fields: they show the URL's port
/// and path instead (dimmed), keep what was typed for when the URL goes, and the location is the
/// same as before.
#[gpui::test]
fn a_url_in_the_server_field_shows_its_port_and_path(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec!['Z'] }, None, window, cx);
        });
    });
    let dialog = ws.update(cx, |ws, _| ws.net_dialog_for_test()).unwrap();
    let (port, folder) = (t!("net.port"), t!("net.remote_path"));
    // The Port and folder fields as shown: what they hold while they can be typed in, else the
    // URL's values, dimmed in their place.
    let shown = |cx: &mut VisualTestContext, value: &str| {
        Screen::read(cx).find(&format!("{port}, {value}")).is_some()
    };
    press(cx, &t!("net.proto_dav"));
    type_in(cx, &t!("net.host"), "nas");
    type_in(cx, &port, "8443");
    type_in(cx, &folder, "/mine");
    assert_eq!(field_text(cx, &port).as_deref(), Some("8443"));
    assert_eq!(field_text(cx, &folder).as_deref(), Some("/mine"));

    type_in(cx, &t!("net.host"), "http://nas:8080/dav");
    assert_eq!(
        field_text(cx, &port),
        None,
        "the URL's port is shown instead"
    );
    assert!(shown(cx, "8080"));
    assert!(Screen::read(cx).find(&format!("{folder}, /dav")).is_some());
    let url = dialog
        .update(cx, |d, cx| d.remote_url_for_test(cx))
        .unwrap();
    assert_eq!((url.port, url.path.as_str()), (8080, "/dav"));

    // No port in the URL: the scheme's own.
    type_in(cx, &t!("net.host"), "http://nas");
    assert!(shown(cx, "80"));
    assert!(Screen::read(cx).find(&format!("{folder}, /")).is_some());

    // The "://" goes: the typed values apply again, kept in the fields while the URL won.
    type_in(cx, &t!("net.host"), "nas");
    assert_eq!(field_text(cx, &port).as_deref(), Some("8443"));
    assert_eq!(field_text(cx, &folder).as_deref(), Some("/mine"));
    let url = dialog
        .update(cx, |d, cx| d.remote_url_for_test(cx))
        .unwrap();
    assert_eq!((url.port, url.path.as_str()), (8443, "/mine"));
}

/// #2151: an address pasted into the add dialog with its password in it moves the password to the
/// masked Password field. The Server field keeps the user, port and folder, and shows no password.
#[gpui::test]
fn a_password_pasted_in_the_server_field_moves_to_the_password_field(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_remote(cx, fs, r"C:\o");
    connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec!['Z'] }, None, window, cx);
        });
    });
    let dialog = ws.update(cx, |ws, _| ws.net_dialog_for_test()).unwrap();
    press(cx, &t!("net.proto_ftp"));
    type_in(cx, &t!("net.host"), "ftp://root:pwd@10.2.126.37:3364/home");
    let shown = field_text(cx, &t!("net.host")).unwrap_or_default();
    assert!(!shown.contains("pwd"), "the password shows: {shown}");
    assert_eq!(
        dialog.update(cx, |d, cx| d.password_for_test(cx)),
        "pwd",
        "the password is in its own field"
    );
    let url = dialog
        .update(cx, |d, cx| d.remote_url_for_test(cx))
        .unwrap();
    assert_eq!(url.user.as_deref(), Some("root"));
    assert_eq!((url.host.as_str(), url.port), ("10.2.126.37", 3364));
    assert_eq!(url.path, "/home");
    assert!(!url.to_string().contains("pwd"), "{url}");
}

/// A fake phone whose reads are counted.
struct CountingPhone {
    devices: arke_remote::testing_mtp::FakeDevices,
    reads: std::sync::atomic::AtomicUsize,
}

impl Portable for CountingPhone {
    fn devices(&self) -> arke_remote::RemoteResult<Vec<arke_remote::mtp::Device>> {
        self.devices.devices()
    }
    fn list(
        &self,
        device: &str,
        path: &str,
    ) -> arke_remote::RemoteResult<Vec<arke_remote::mtp::Object>> {
        self.devices.list(device, path)
    }
    fn stat(
        &self,
        device: &str,
        path: &str,
    ) -> arke_remote::RemoteResult<arke_remote::mtp::Object> {
        self.devices.stat(device, path)
    }
    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn std::io::Write,
        max: u64,
        sink: &dyn arke_remote::TransferSink,
    ) -> arke_remote::RemoteResult<u64> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.devices.read(device, path, out, max, sink)
    }
}

/// Copying a phone's folder puts it on the clipboard (as virtual files, for other programs)
/// without reading a byte from the phone or staging anything (#529); pasting it in Arke copies
/// the originals straight from the phone, with progress in bytes.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one copy followed from the clipboard to the pasted tree"
)]
fn copying_from_a_phone_downloads_nothing_and_pasting_downloads_with_progress() {
    use arke_remote::testing_mtp::Node;
    let devices = arke_remote::testing_mtp::FakeDevices::default();
    devices.plug(
        "phone",
        "Phone",
        Node::folder([(
            "Internal",
            Node::folder([(
                "DCIM",
                Node::folder([
                    ("a.jpg", Node::file(b"jpeg bytes")),
                    (
                        "Camera",
                        Node::folder([("c.jpg", Node::file(b"camera bytes"))]),
                    ),
                ]),
            )]),
        )]),
    );
    let phone = Arc::new(CountingPhone {
        devices,
        reads: std::sync::atomic::AtomicUsize::new(0),
    });
    let (cache, _cache) = temp_dir("cache");
    let (dest, _dest) = temp_dir("paste");
    let remotes = crate::remote_shell::test_remotes_with(
        Arc::clone(&phone) as Arc<dyn Portable>,
        cache.clone(),
    );
    let local = Arc::new(FakeShell::default());
    let shell =
        crate::remote_shell::RemoteShell::new(Arc::clone(&local) as Arc<dyn Shell>, remotes);
    let dcim = PathBuf::from("mtp://phone/Internal/DCIM");

    let seq = shell
        .set_clipboard_files(&ClipboardFiles {
            paths: vec![dcim.clone()],
            cut: false,
        })
        .unwrap();
    assert_eq!(
        phone.reads.load(Ordering::Relaxed),
        0,
        "nothing was downloaded"
    );
    assert!(!cache.join("staged").exists(), "nothing was staged");
    assert!(
        local.clipboard.lock().is_none(),
        "no local copies on the clipboard"
    );
    let (items, _) = local.remote_clipboard.lock().clone().unwrap();
    assert_eq!(items.sources, std::slice::from_ref(&dcim));
    assert!(!items.cut);
    assert!(items.listed().is_none(), "nor listed, until a program asks");
    assert!(shell.clipboard_has_files());

    // Paste, as `paste_files` does it: what is on the clipboard, then a tracked copy into the
    // folder (the job the progress center draws).
    let (files, got) = shell.clipboard_files().unwrap().unwrap();
    assert_eq!(got, seq);
    assert_eq!(files.paths, std::slice::from_ref(&dcim));
    assert!(!files.cut);
    let progress = Arc::new(crate::shell::OpProgress::default());
    let op = FileOp::Copy {
        sources: files.paths,
        dest: dest.clone(),
    };
    let (result, undo) = shell.file_op_tracked(&op, None, &progress);
    assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
    assert!(undo.is_none());
    assert_eq!(
        std::fs::read(dest.join("DCIM").join("a.jpg")).unwrap(),
        b"jpeg bytes"
    );
    assert_eq!(
        std::fs::read(dest.join("DCIM").join("Camera").join("c.jpg")).unwrap(),
        b"camera bytes"
    );
    assert_eq!(
        phone.reads.load(Ordering::Relaxed),
        2,
        "each file read once"
    );
    assert!(progress.work().in_bytes);
    assert_eq!(progress.bytes_total.load(Ordering::Relaxed), 22);
    assert_eq!(progress.bytes.load(Ordering::Relaxed), 22);

    // A cut is pasted as a move of the originals.
    shell
        .set_clipboard_files(&ClipboardFiles {
            paths: vec![dcim.join("a.jpg")],
            cut: true,
        })
        .unwrap();
    let (files, _) = shell.clipboard_files().unwrap().unwrap();
    assert_eq!(files.paths, [dcim.join("a.jpg")]);
    assert!(files.cut);
    assert_eq!(phone.reads.load(Ordering::Relaxed), 2);

    // Something else copied: that is what a paste takes.
    let other = PathBuf::from(r"C:\o\a.txt");
    shell
        .set_clipboard_files(&ClipboardFiles {
            paths: vec![other.clone()],
            cut: false,
        })
        .unwrap();
    let (files, _) = shell.clipboard_files().unwrap().unwrap();
    assert_eq!(files.paths, [other]);
}

/// A folder moved to a server with a folder link in it, which isn't followed: what can be copied
/// is, and the original stays, with the reason. Without one it goes to the Recycle Bin.
#[test]
fn a_moved_folder_with_a_link_in_it_stays() {
    use crate::shell::{Landing, Placed, SettledOp};
    let (tmp, _tmp) = temp_dir("links");
    let root = tmp.join("root");
    std::fs::create_dir(&root).unwrap();
    for folder in ["linked", "plain"] {
        std::fs::create_dir(tmp.join(folder)).unwrap();
        std::fs::write(tmp.join(folder).join("a.txt"), "a").unwrap();
    }
    let link = tmp.join("linked").join("link");
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(tmp.join("plain"))
            .output()
            .unwrap();
        assert!(made.status.success(), "junction");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(tmp.join("plain"), &link).unwrap();
    let (url, remotes) = crate::remote_shell::tests::server(&root, &tmp.join("cache"));
    let inner = Arc::new(FakeShell::default());
    let shell =
        crate::remote_shell::RemoteShell::new(Arc::clone(&inner) as Arc<dyn Shell>, remotes);
    let placed = |name: &str| Placed {
        source: tmp.join(name),
        folder: url.to_path(),
        landing: Landing::Free,
    };
    let op = SettledOp {
        items: vec![placed("linked"), placed("plain")],
        ..SettledOp::plain(FileOp::Move {
            sources: vec![tmp.join("linked"), tmp.join("plain")],
            dest: url.to_path(),
        })
    };
    let (result, _) =
        shell.file_op_settled(&op, None, &Arc::new(crate::shell::OpProgress::default()));
    let Err(ShellError::Items { failed }) = result else {
        panic!("the link is reported: {result:?}");
    };
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].path, tmp.join("linked"));
    assert!(
        root.join("linked").join("a.txt").is_file() && root.join("plain").join("a.txt").is_file()
    );
    assert_eq!(
        inner.ops(),
        [FileOp::Delete {
            paths: vec![tmp.join("plain")],
            recycle: true,
        }]
    );
}

/// A program moved cut remote items out of a folder (#529): every pane showing that folder
/// relists, the way panes do after Arke's own operations on a server (which sends no change
/// notifications). The folder is a fake local one here; the relist only compares paths.
#[gpui::test]
fn a_folder_changed_outside_arke_is_relisted_where_it_shows(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![dir("moved"), file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, Arc::clone(&fs), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    assert!(
        view.update(cx, |v, _| names(v))
            .contains(&"moved".to_owned())
    );

    // Gone without a change notification, as on a server.
    fs.remove(Path::new(r"C:\o"), "moved");
    cx.cx
        .update(|cx| crate::workspace::reload_remote_everywhere(Path::new(r"C:\elsewhere"), cx));
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| names(v))
            .contains(&"moved".to_owned()),
        "a pane showing another folder is left alone"
    );
    cx.cx
        .update(|cx| crate::workspace::reload_remote_everywhere(Path::new(r"C:\o"), cx));
    wait_until(cx, &view, "relisted", |v| {
        !names(v).contains(&"moved".to_owned())
    });
}

/// #2920: a program gets a copy of a server's file, which is told once in a run, one file or
/// several; for a file on the disk nothing is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_servers_file_is_told_to_open_as_a_copy(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 3)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    let open = |cx: &mut VisualTestContext, paths: &[&str]| {
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        view.update(cx, |v, cx| {
            v.notice.text = None;
            v.open_files(paths.clone(), cx);
        });
        wait_until(cx, &view, "opened", |_| {
            let opened = shell.opened.lock();
            paths.iter().all(|path| opened.contains(path))
        });
    };
    let told = t!("remote.opened_copy").into_owned();
    // It would be told right after the file was handed over.
    let not_told = |cx: &mut VisualTestContext| {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        view.update(cx, |v, _| assert_ne!(v.notice.text.as_ref(), Some(&told)));
    };
    open(cx, &[r"C:\o\a.txt"]);
    not_told(cx);
    open(
        cx,
        &["sftp://me@nas/notes.txt", "sftp://me@nas/more notes.txt"],
    );
    wait_until(cx, &view, "told", |v| v.notice.text.as_ref() == Some(&told));
    open(cx, &["sftp://me@nas/last.txt"]);
    not_told(cx);
}

/// A remote file its server sends on to another server (#381, #1404) asks before going there:
/// "Go there" allows that server for the location from now on (in the settings, and for the
/// connection), and opens the file again; nothing is opened before.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_sent_to_another_server_asks_before_going_there(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 3)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    let file = PathBuf::from("https://u@nas.example.com/files/a.txt");
    let cdn = "https://cdn.example.net:443".to_owned();
    view.update(cx, |v, cx| {
        v.redirect_ask = Some((file.clone(), cdn.clone()));
        cx.notify();
    });
    wait_until(cx, &view, "asks", |v| v.confirm_title().is_some());
    view.update(cx, |v, _| {
        assert_eq!(v.confirm_title(), Some(t!("redirect.title").into_owned()));
        assert_eq!(
            v.confirm_body(),
            Some(t!("redirect.body", name = "a.txt", host = "cdn.example.net").into_owned())
        );
        assert_eq!(v.confirm_ok_label(), Some(t!("redirect.go").into_owned()));
    });
    assert!(
        shell.opened.lock().is_empty(),
        "nothing opened before the answer"
    );

    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "opened again", |_| {
        shell.opened.lock().contains(&file)
    });
    let saved = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .dav_redirects
            .clone()
    });
    assert_eq!(
        saved["https://u@nas.example.com"],
        std::slice::from_ref(&cdn)
    );
    let url = arke_core::remote::RemoteUrl::from_path(&file).unwrap();
    let remotes = view.update(cx, |v, _| Arc::clone(&v.services.remotes));
    assert_eq!(remotes.redirects_allowed(&url), [cdn]);
}

/// A folder on a server. The fake file system lists it like any other: only the path says it is
/// remote, which is all the pane looks at.
const SERVER: &str = "sftp://u@h/p";

fn server_fs(names: &[&str]) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(SERVER, names.iter().map(|n| file(n, 1)).collect());
    fs
}

/// Thumbnails are never made on a server (they would download every picture), so the photo view
/// has nothing to wait for there: its pictures show the type's icon and the name, not a blank
/// tile for ever.
#[gpui::test]
fn pictures_on_a_server_are_not_left_blank_in_the_photo_view(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        server_fs(&["a.jpg"]),
        Arc::new(FakeShell::default()),
        SERVER,
    );
    wait_until(cx, &view, "load", loaded(SERVER));
    let unread = view.update(cx, |v, cx| v.network_unread(Path::new(SERVER), cx));
    assert!(unread, "a picture on a server is not waited for");
}

/// The menu has no Properties on a server (its window would walk folders and read pictures
/// there), so Alt+Enter opens none either.
#[gpui::test]
fn alt_enter_opens_no_properties_window_on_a_server(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        server_fs(&["a.txt"]),
        Arc::new(FakeShell::default()),
        SERVER,
    );
    wait_until(cx, &view, "load", loaded(SERVER));
    // Clicking the row also gives the list the keyboard, as in the local Alt+Enter test.
    let row = cx.debug_bounds("name:a.txt").expect("the row is drawn");
    cx.simulate_click(row.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-enter");
    cx.run_until_parked();
    let windows = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<crate::properties::Properties>())
        .count();
    assert_eq!(windows, 0, "no Properties window for an item on a server");
}

/// The menu's "Open in new window" is not offered for a folder on a server, so Ctrl+N doesn't
/// open a window on one either: the new window starts where any new window does.
#[gpui::test]
fn ctrl_n_on_a_server_folder_opens_a_window_without_it(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, server_fs(&["a.txt"]), SERVER);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(SERVER));
    // Nothing left over from other tests on this thread.
    crate::instance::take_new_windows();
    cx.dispatch_action(crate::workspace::NewWindow);
    cx.run_until_parked();
    assert_eq!(crate::instance::take_new_windows(), [None]);
}

/// A server lists no created time and no picture sizes (reading them would download every
/// picture), so a folder on one is not offered a sort or a grouping by them: the flyout, the
/// background menu and the keyboard choices all take their columns from `sort_columns`.
#[gpui::test]
fn created_and_dimensions_are_not_offered_for_sorting_on_a_server(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        server_fs(&["a.jpg"]),
        Arc::new(FakeShell::default()),
        SERVER,
    );
    wait_until(cx, &view, "load", loaded(SERVER));
    let columns = view.update(cx, |v, _| v.sort_columns());
    for kept in [
        SortColumn::Name,
        SortColumn::Modified,
        SortColumn::Size,
        SortColumn::Type,
        SortColumn::Extension,
    ] {
        assert!(columns.contains(&kept), "{kept:?} stays: {columns:?}");
    }
    for gone in [
        SortColumn::Created,
        SortColumn::Dimensions,
        SortColumn::Length,
        SortColumn::Bitrate,
    ] {
        assert!(!columns.contains(&gone), "{gone:?} is not offered");
    }
}

/// Two panes on one server folder: a server sends no change notifications, so the pane that
/// made a change relists itself and has to tell the other.
#[gpui::test]
fn a_change_in_one_pane_reaches_the_other_pane_on_the_same_server_folder(cx: &mut TestAppContext) {
    let fs = server_fs(&["a.txt", "b.txt"]);
    let shell = Arc::new(FakeShell::default());
    {
        // The delete lands on the "server" without any change notification.
        let fs = Arc::clone(&fs);
        *shell.on_op.lock() = Some(Box::new(move |op| {
            if let FileOp::Delete { paths, .. } = op {
                for path in paths {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    fs.remove(path.parent().unwrap(), name);
                }
            }
        }));
    }
    let (ws, cx) = setup_workspace_with(cx, fs, shell, SERVER);
    let left = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &left, "load", loaded(SERVER));
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    wait_until(cx, &right, "the other pane lists it too", loaded(SERVER));

    let delete = FileOp::Delete {
        paths: vec![Path::new(SERVER).join("a.txt")],
        recycle: false,
    };
    // As the error's Retry runs one: in the folder shown, with no question.
    left.update(cx, |v, cx| v.retry_op(delete, cx));
    wait_until(cx, &left, "gone where it was deleted", |v| {
        names(v) == ["b.txt"]
    });
    // Waits for the relist the fix sends; without it the pane keeps both for ever.
    wait_until(cx, &right, "gone in the other pane", |v| {
        names(v) == ["b.txt"]
    });
}
