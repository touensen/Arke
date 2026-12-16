//! Keeps the folder handler registration (`arke_core::folder_handler`) in step with the "Open
//! folders in Arke" setting, and implements `arke --restore-explorer`.
//!
//! The registry and the backup file are reached through traits, so tests drive the whole flow with
//! in-memory fakes and never touch the real registry.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::folder_handler::{self, BackupStore, FileBackup, Registry, VerbMode};
use gpui::{App, Entity};

use super::machine_class;
use crate::settings::SettingsStore;

/// Whether the shell reaches Arke's folder-open COM class (`folder_com::works`).
pub(crate) type ComCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// Registers and unregisters Arke as the folder handler.
pub(crate) struct Handler {
    registry: Arc<dyn Registry>,
    backup: Arc<dyn BackupStore>,
    /// The exe the registered commands start.
    exe: PathBuf,
    /// Decides whether the folder verbs call Arke over COM (#340); without it (an Arke that is not
    /// resident, which doesn't answer COM) the verbs keep the way they are registered.
    com_check: Option<ComCheck>,
    /// Where the machine-wide class's jobs go when the setting changes (#451, #629); only the
    /// resident Arke has them.
    machine_jobs: Option<flume::Sender<machine_class::Job>>,
}

impl Handler {
    /// The real thing: this exe, the current user's registry, `%APPDATA%\Arke`'s backup file.
    /// `None` when the exe or the settings folder is unknown, or when a test environment asks to
    /// keep the shell alone.
    pub(crate) fn real() -> Option<Self> {
        if !shell_allowed() {
            log::info!("folder handler: disabled by the environment");
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let dir = settings_dir()?;
        Some(Self::new(
            Arc::new(super::registry::UserRegistry),
            Arc::new(FileBackup(dir.join(folder_handler::BACKUP_FILE))),
            exe,
        ))
    }

    pub(crate) fn new(
        registry: Arc<dyn Registry>,
        backup: Arc<dyn BackupStore>,
        exe: PathBuf,
    ) -> Self {
        Self {
            registry,
            backup,
            exe,
            com_check: None,
            machine_jobs: None,
        }
    }

    /// Lets `check` decide whether the folder verbs use COM each time the handler is registered.
    pub(crate) fn with_com_check(mut self, check: ComCheck) -> Self {
        self.com_check = Some(check);
        self
    }

    /// Sends the machine-wide class's jobs to `jobs` as the setting changes
    /// (`machine_class::job_after`).
    pub(crate) fn with_machine_jobs(mut self, jobs: flume::Sender<machine_class::Job>) -> Self {
        self.machine_jobs = Some(jobs);
        self
    }

    /// Registers the handler. Without a check the verbs keep reaching Arke the way they do now.
    /// With one, only the COM class (and its backup entry) goes in first, since the check needs
    /// it; the folder verbs are written once, after the check, straight in the mode it found. So
    /// when COM works they never hold an empty `DelegateExecute` on the way, not even while
    /// repairing a registration (#540). A check that passes again changes nothing.
    fn register(&self, win_e: bool) -> Result<folder_handler::Applied, folder_handler::Error> {
        let now = if folder_handler::uses_com(&*self.registry) {
            VerbMode::Com
        } else {
            verbs_without_com()
        };
        let Some(check) = &self.com_check else {
            return folder_handler::apply_mode(
                &*self.registry,
                &*self.backup,
                &self.exe,
                win_e,
                now,
            );
        };
        let class = folder_handler::register_com_class(&*self.registry, &*self.backup, &self.exe)?;
        let mode = if check() {
            VerbMode::Com
        } else {
            verbs_without_com()
        };
        if mode != now {
            log::info!(
                "folder handler: folder verbs {}",
                match mode {
                    VerbMode::Com => "call Arke over COM",
                    VerbMode::Command => "run the command (COM does not reach Arke)",
                }
            );
        }
        let verbs =
            folder_handler::apply_mode(&*self.registry, &*self.backup, &self.exe, win_e, mode)?;
        Ok(folder_handler::Applied {
            written: class.written + verbs.written,
            repaired: class.repaired + verbs.repaired,
            dropped: verbs.dropped,
        })
    }

    /// At startup with the setting on: deletes the per-user COM class and writes it again for
    /// this exe, before [`Self::sync`] (#750, #793). Every time, not only when it looks wrong:
    /// once COM failed to start an exe that was gone (a copy run from Downloads and deleted), it
    /// keeps answering "Class not registered" even after the value names an exe that is there,
    /// until the key is created anew, and no read tells that apart. One read for the log, a
    /// delete and a write, on this thread. Arke's class object is registered by then, so a
    /// request in between still reaches this Arke. Another copy of Arke that registered last
    /// gives way to the copy that runs, as `sync` always did: the setting is the same for every
    /// copy of this account (a portable copy never gets here).
    pub(crate) fn repair_com_server(&self) {
        let exists = |path: &Path| path.exists();
        let server = match folder_handler::com_server(&*self.registry, &self.exe, &exists) {
            Ok(server) => format!("{server:?}"),
            Err(err) => format!("unreadable: {err}"),
        };
        match folder_handler::repair_com_class(&*self.registry, &*self.backup, &self.exe) {
            Ok(_) => log::info!(
                "folder handler: COM class written anew (was {server}) for {}",
                self.exe.display()
            ),
            Err(err) => {
                log::warn!("folder handler: cannot write the COM class anew ({server}): {err}");
            }
        }
    }

    /// Makes the registry match `wanted`: on registers (or repairs) the handler, Win+E included
    /// only with `win_e`; off restores the previous values when Arke registered anything.
    pub(crate) fn sync(&self, wanted: bool, win_e: bool) {
        if wanted {
            match self.register(win_e) {
                Ok(done) if done.dropped > 0 => log::info!(
                    "folder handler: Win+E back to File Explorer ({} values)",
                    done.dropped
                ),
                Ok(done) if done.written == 0 => {
                    log::info!(
                        "folder handler: already registered for {}",
                        self.exe.display()
                    );
                }
                Ok(done) => log::info!(
                    "folder handler: wrote {} values ({} repaired) for {}",
                    done.written,
                    done.repaired,
                    self.exe.display()
                ),
                Err(err) => log::warn!("folder handler: cannot register: {err}"),
            }
        } else if matches!(self.backup.load(), Ok(Some(_))) {
            self.restore();
        }
    }

    /// Puts the registry back and removes the backup.
    pub(crate) fn restore(&self) -> bool {
        match folder_handler::restore(&*self.registry, &*self.backup) {
            Ok(done) => {
                log::info!(
                    "folder handler: restored {} values ({} left as other programs set them)",
                    done.values,
                    done.left_alone
                );
                true
            }
            Err(err) => {
                log::warn!("folder handler: cannot restore: {err}");
                false
            }
        }
    }
}

/// How the folder verbs reach Arke when COM is not known to: the check failed (DCOM was seen to
/// refuse the per-user class on some per-machine installs under Program Files; see
/// `folder_com.rs`), or this Arke is not resident and cannot check while the verbs aren't using
/// COM yet. For now they run the command, which takes an empty
/// `DelegateExecute`: the shape some antivirus programs flag (#540). This is the one place to
/// change once per-machine installs have been tried on a real machine.
const fn verbs_without_com() -> VerbMode {
    VerbMode::Command
}

/// `%APPDATA%\Arke`.
fn settings_dir() -> Option<PathBuf> {
    crate::settings::default_path()?
        .parent()
        .map(Path::to_path_buf)
}

/// Whether this process may change how the shell opens folders (the registration, the Win+E
/// hook); live checks and test runs turn it off through the environment.
pub(crate) fn shell_allowed() -> bool {
    // A portable copy leaves the registry alone, even to undo (#345).
    !crate::paths::is_portable() && allowed_here(|name| std::env::var_os(name).is_some())
}

/// Live checks (`ARKE_TAKEOVER_TEST_ROOT`) and `ARKE_NO_FOLDER_HANDLER` never touch the shell
/// registration; `is_set` answers whether an environment variable exists.
fn allowed_here(is_set: impl Fn(&str) -> bool) -> bool {
    !is_set("ARKE_TAKEOVER_TEST_ROOT") && !is_set("ARKE_NO_FOLDER_HANDLER")
}

/// Follows the setting for the rest of the run. The registry work happens on its own thread; only
/// the latest wish counts. At startup with the setting on, the registration is verified and
/// repaired (an exe that moved, a COM class that starts no Arke), with it off a leftover
/// registration is undone.
pub(crate) fn follow_setting(store: &Entity<SettingsStore>, handler: Handler, cx: &mut App) {
    let (tx, rx) = flume::unbounded::<(bool, bool)>();
    let handler = Arc::new(handler);
    crate::platform::spawn_thread("folder-handler", move || {
        // What the last sync made of the setting; `None` before the first, at startup.
        let mut last: Option<bool> = None;
        while let Ok(mut wanted) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                wanted = newer;
            }
            if last.is_none() && wanted.0 {
                handler.repair_com_server();
            }
            handler.sync(wanted.0, wanted.1);
            // The per-user registration first; then, on a thread of its own as it may wait for
            // an approval prompt, the machine-wide class.
            if let Some(job) = machine_class::job_after(last, wanted.0)
                && let Some(jobs) = &handler.machine_jobs
            {
                let _ = jobs.send(job);
            }
            last = Some(wanted.0);
        }
    });
    let mut applied: Option<(bool, bool)> = None;
    let mut follow = move |store: &SettingsStore| {
        // Before settings load the values are defaults.
        if !store.loaded {
            return;
        }
        let wanted = (
            store.settings.open_folders_in_arke,
            store.settings.win_e_opens_arke,
        );
        if applied.replace(wanted) != Some(wanted) {
            let _ = tx.send(wanted);
        }
    };
    follow(store.read(cx));
    cx.observe(store, move |store, cx| follow(store.read(cx)))
        .detach();
}

/// Keeps the registration in step with the setting ([`follow_setting`]) in every Arke that runs,
/// resident or not (a standalone Arke started through the folder verb keeps it repaired too). Only
/// the resident Arke answers COM, so only it decides whether the verbs use it.
pub(crate) fn follow_registration(store: &Entity<SettingsStore>, resident: bool, cx: &mut App) {
    if crate::paths::is_portable() {
        log::info!("portable: no folder handler registration");
        return;
    }
    let Some(handler) = Handler::real() else {
        return;
    };
    // Only the resident Arke asks for approval to register the class machine-wide: one prompt
    // for one change, whichever window it was made in.
    let handler = if resident {
        let machine = Arc::new(machine_class::SystemMachine::new(handler.exe.clone()));
        let jobs = machine_class::start(machine, cx);
        handler
            .with_com_check(Arc::new(super::folder_com::works))
            .with_machine_jobs(jobs)
    } else {
        handler
    };
    follow_setting(store, handler, cx);
}

/// Who the registry says handles folders and Win+E now, and whether Windows sends Win+E straight
/// to File Explorer, one line each (read only, for a bug report). Reads the registry.
pub(crate) fn describe() -> Vec<String> {
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let mut lines = folder_handler::describe(&super::registry::UserRegistry, &exe);
    // Where this is on, Win+E skips the registration and Arke takes it with a hook (#34); what
    // the check read, for a PC where Win+E skips it without the sign (#1384).
    lines.push(format!(
        "- Windows sends Win+E straight to File Explorer: {} ({})",
        super::e_hook::direct_launch_active(),
        super::e_hook::direct_launch_details()
    ));
    lines
}

/// `arke --restore-explorer`: undoes the registration and turns the setting off so it is not
/// registered again at the next start. Returns whether everything worked.
///
/// The one time a portable copy changes the registry (#345): it may be the only Arke left when
/// the one that opened folders was deleted, and then no folder opens. What it undoes is the other
/// copy's, so it goes by that one's backup and settings in `%APPDATA%\Arke`, not its own.
pub(crate) fn restore_cli() -> bool {
    if !allowed_here(|name| std::env::var_os(name).is_some()) {
        return false;
    }
    let (Ok(exe), Some(roaming)) = (std::env::current_exe(), crate::paths::roaming_root()) else {
        return false;
    };
    restore_from(
        Arc::new(super::registry::UserRegistry),
        &roaming.join(crate::paths::APP_DIR),
        exe,
    )
}

/// Undoes the registration by the backup in the settings folder `dir`, and turns the setting
/// there off.
fn restore_from(registry: Arc<dyn Registry>, dir: &Path, exe: PathBuf) -> bool {
    let backup = Arc::new(FileBackup(dir.join(folder_handler::BACKUP_FILE)));
    let restored = Handler::new(registry, backup, exe).restore();
    crate::settings::turn_off_takeover(&dir.join("settings.json")) && restored
}

/// Why File Explorer could not be made the folder handler again.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RestoreError {
    /// The registry could not be put back; the log says how.
    #[error("the previous folder handler could not be restored")]
    Failed,
}

/// Makes File Explorer open folders again (the uninstaller's step). Blocking; call from a
/// background thread or the uninstaller's own process. Nothing to undo when the environment keeps
/// the shell alone or Arke never registered.
pub(crate) fn restore_folder_handler() -> Result<(), RestoreError> {
    let Some(handler) = Handler::real() else {
        return Ok(());
    };
    // What Arke registered machine-wide for this exe goes too (#451, #629): one approval prompt
    // when there is something; declined, it stays, harmless on its own.
    machine_class::remove_for_uninstall(&handler.exe);
    if handler.restore() {
        Ok(())
    } else {
        Err(RestoreError::Failed)
    }
}

/// Whether folders or Win+E are registered to this exe (and not to another copy of Arke).
pub(crate) fn handled_by_this_exe() -> bool {
    Handler::real().is_some_and(|h| folder_handler::handled_by(&*h.registry, &h.exe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::folder_handler::{MemoryBackup, MemoryRegistry, RegValue};
    use gpui::TestAppContext;
    use std::time::{Duration, Instant};

    const DIR_CMD: &str = r"Software\Classes\Folder\shell\open\command";
    const EXPLORE_CMD: &str = r"Software\Classes\Folder\shell\explore\command";
    const COM_SERVER: &str =
        r"Software\Classes\CLSID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\LocalServer32";
    const STOCK_DELEGATE: &str = "{11dbb47c-a525-400b-9e80-a54615a090c0}";

    fn wait_for(cx: &mut TestAppContext, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            cx.run_until_parked();
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_environment_can_keep_the_shell_alone() {
        assert!(allowed_here(|_| false));
        assert!(!allowed_here(|n| n == "ARKE_TAKEOVER_TEST_ROOT"));
        assert!(!allowed_here(|n| n == "ARKE_NO_FOLDER_HANDLER"));
    }

    /// `--restore-explorer` from another copy of Arke (a portable one) undoes what a deleted copy
    /// registered, by that copy's backup, and turns its setting off so it doesn't come back.
    #[test]
    fn another_copy_restores_by_the_backup_and_settings_it_finds() {
        let reg = Arc::new(MemoryRegistry::default());
        reg.put(DIR_CMD, "", r#""D:\Other\fm.exe" "%1""#);
        let before = reg.snapshot();
        let tmp = tempfile::tempdir().unwrap();
        let settings = tmp.path().join("settings.json");
        std::fs::write(&settings, r#"{"open_folders_in_arke":true}"#).unwrap();
        let backup = FileBackup(tmp.path().join(folder_handler::BACKUP_FILE));
        let gone = Path::new(r"C:\Gone\arke.exe");
        folder_handler::apply_mode(&*reg, &backup, gone, true, VerbMode::Command).unwrap();
        assert!(reg.text(DIR_CMD, "").is_some_and(|t| t.contains("Gone")));

        assert!(restore_from(
            Arc::clone(&reg) as Arc<dyn Registry>,
            tmp.path(),
            PathBuf::from(r"E:\usb\arke.exe"),
        ));
        assert_eq!(reg.snapshot(), before);
        assert!(backup.load().unwrap().is_none());
        let saved = std::fs::read_to_string(&settings).unwrap();
        assert!(
            !saved.contains(r#""open_folders_in_arke": true"#),
            "{saved}"
        );
        assert!(!saved.contains(r#""open_folders_in_arke":true"#), "{saved}");
    }

    #[gpui::test]
    fn toggling_the_setting_registers_and_restores_through_the_registry(cx: &mut TestAppContext) {
        let reg = Arc::new(MemoryRegistry::default());
        let backup = Arc::new(MemoryBackup::default());
        reg.put(DIR_CMD, "", r#""D:\Other\fm.exe" "%1""#);
        let before = reg.snapshot();
        let exe = PathBuf::from(r"C:\Apps\Arke\arke.exe");
        let store = cx.update(|cx| {
            let store = SettingsStore::global(cx);
            store.update(cx, SettingsStore::mark_loaded);
            follow_setting(
                &store,
                Handler::new(
                    Arc::clone(&reg) as Arc<dyn Registry>,
                    Arc::clone(&backup) as Arc<dyn BackupStore>,
                    exe.clone(),
                ),
                cx,
            );
            store
        });

        // Off at the start and nothing registered: the registry is not touched.
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(reg.writes(), 0);

        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.update(|st| st.open_folders_in_arke = true, cx);
            });
        });
        wait_for(cx, "registered", || {
            reg.text(DIR_CMD, "")
                .is_some_and(|t| t.contains(r"C:\Apps\Arke\arke.exe"))
        });
        assert!(backup.load().unwrap().is_some(), "backup saved first");

        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.update(|st| st.open_folders_in_arke = false, cx);
            });
        });
        wait_for(cx, "restored", || backup.load().unwrap().is_none());
        assert_eq!(
            reg.snapshot(),
            before,
            "the other program's command is back"
        );
    }

    /// The resident Arke's check decides whether the folder verbs call it over COM, both ways;
    /// without a check the verbs stay as they are (#340).
    #[test]
    fn the_com_check_decides_how_the_folder_verbs_reach_arke() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let reg = Arc::new(MemoryRegistry::default());
        let backup = Arc::new(MemoryBackup::default());
        let reaches = Arc::new(AtomicBool::new(true));
        let answer = Arc::clone(&reaches);
        let handler = |check: bool| {
            let h = Handler::new(
                Arc::clone(&reg) as Arc<dyn Registry>,
                Arc::clone(&backup) as Arc<dyn BackupStore>,
                PathBuf::from(r"C:\Apps\Arke\arke.exe"),
            );
            if check {
                let answer = Arc::clone(&answer);
                h.with_com_check(Arc::new(move || answer.load(Ordering::SeqCst)))
            } else {
                h
            }
        };
        let delegate = || reg.text(DIR_CMD, "DelegateExecute");
        handler(true).sync(true, false);
        assert_eq!(delegate().as_deref(), Some(folder_handler::ARKE_CLSID));
        handler(false).sync(true, false);
        assert_eq!(delegate().as_deref(), Some(folder_handler::ARKE_CLSID));
        reaches.store(false, Ordering::SeqCst);
        handler(true).sync(true, false);
        assert_eq!(delegate().as_deref(), Some(""));
        handler(true).sync(false, false);
        assert!(
            reg.snapshot().is_empty(),
            "turning off removes the class too"
        );
    }

    /// A [`MemoryRegistry`] that keeps the whole state after every change, so a test sees each
    /// state the shell could have read in between.
    #[derive(Default)]
    struct Recording {
        reg: MemoryRegistry,
        states: parking_lot::Mutex<Vec<Vec<(String, String, String)>>>,
    }

    impl Recording {
        fn record(&self) {
            let state = self.reg.snapshot();
            self.states.lock().push(state);
        }

        /// How many recorded states `bad` holds for.
        fn count(&self, bad: impl Fn(&[(String, String, String)]) -> bool) -> usize {
            self.states.lock().iter().filter(|state| bad(state)).count()
        }
    }

    /// The folder verbs' command keys.
    const VERBS: [&str; 2] = [DIR_CMD, EXPLORE_CMD];

    /// A value in a [`MemoryRegistry::snapshot`], where keys and names are lower case.
    fn value<'a>(state: &'a [(String, String, String)], key: &str, name: &str) -> Option<&'a str> {
        let key = key.to_lowercase();
        state
            .iter()
            .find(|(k, n, _)| *k == key && n == name)
            .map(|(_, _, text)| text.as_str())
    }

    /// A folder verb has an empty `DelegateExecute`.
    fn empty_delegate(state: &[(String, String, String)]) -> bool {
        VERBS
            .iter()
            .any(|verb| value(state, verb, "delegateexecute") == Some(""))
    }

    /// A folder verb has a command without Arke's class id as its `DelegateExecute`.
    fn command_without_arkes_delegate(state: &[(String, String, String)]) -> bool {
        VERBS.iter().any(|verb| {
            value(state, verb, "").is_some()
                && value(state, verb, "delegateexecute")
                    .is_none_or(|id| !id.eq_ignore_ascii_case(folder_handler::ARKE_CLSID))
        })
    }

    /// A folder verb has a command with a missing or empty `DelegateExecute`.
    fn command_without_a_delegate(state: &[(String, String, String)]) -> bool {
        VERBS.iter().any(|verb| {
            value(state, verb, "").is_some()
                && value(state, verb, "delegateexecute").is_none_or(str::is_empty)
        })
    }

    /// A folder verb names Arke's class while the class is not registered.
    fn delegate_to_a_missing_class(state: &[(String, String, String)]) -> bool {
        value(state, COM_SERVER, "").is_none()
            && VERBS.iter().any(|verb| {
                value(state, verb, "delegateexecute")
                    .is_some_and(|id| id.eq_ignore_ascii_case(folder_handler::ARKE_CLSID))
            })
    }

    impl Registry for Recording {
        fn read(&self, key: &str, value: &str) -> Result<Option<RegValue>, folder_handler::Error> {
            self.reg.read(key, value)
        }

        fn key_exists(&self, key: &str) -> Result<bool, folder_handler::Error> {
            self.reg.key_exists(key)
        }

        fn write(
            &self,
            key: &str,
            value: &str,
            data: &RegValue,
        ) -> Result<(), folder_handler::Error> {
            self.reg.write(key, value, data)?;
            self.record();
            Ok(())
        }

        fn delete_value(&self, key: &str, value: &str) -> Result<(), folder_handler::Error> {
            self.reg.delete_value(key, value)?;
            self.record();
            Ok(())
        }

        fn delete_key_if_empty(&self, key: &str) -> Result<bool, folder_handler::Error> {
            let gone = self.reg.delete_key_if_empty(key)?;
            self.record();
            Ok(gone)
        }
    }

    /// When the check passes, the folder verbs go straight to Arke's class id: turning the setting
    /// on, repairing a moved exe and repairing a half-missing registration never leave an empty
    /// `DelegateExecute` on them, nor a command without Arke's class id next to it; the check runs
    /// with the class registered and the verbs untouched, and turning off still restores exactly
    /// (#540).
    #[test]
    fn a_passing_check_never_leaves_an_empty_delegate_on_the_folder_verbs() {
        let rec = Arc::new(Recording::default());
        let backup = Arc::new(MemoryBackup::default());
        rec.reg.put(DIR_CMD, "DelegateExecute", STOCK_DELEGATE);
        let before = rec.reg.snapshot();
        let handler = |exe: &str| {
            let seen = Arc::clone(&rec);
            let exe_text = exe.to_owned();
            Handler::new(
                Arc::clone(&rec) as Arc<dyn Registry>,
                Arc::clone(&backup) as Arc<dyn BackupStore>,
                PathBuf::from(exe),
            )
            .with_com_check(Arc::new(move || {
                assert_eq!(
                    seen.reg.text(COM_SERVER, "").as_deref(),
                    Some(format!(r#""{exe_text}""#).as_str()),
                    "the class is registered before the check"
                );
                true
            }))
        };

        // Turned on: the verbs are not touched before the check.
        let fresh = Handler::new(
            Arc::clone(&rec) as Arc<dyn Registry>,
            Arc::clone(&backup) as Arc<dyn BackupStore>,
            PathBuf::from(r"C:\Apps\Arke\arke.exe"),
        )
        .with_com_check({
            let seen = Arc::clone(&rec);
            Arc::new(move || {
                assert_eq!(
                    seen.reg.text(DIR_CMD, ""),
                    None,
                    "no command before the check"
                );
                assert_eq!(
                    seen.reg.text(DIR_CMD, "DelegateExecute").as_deref(),
                    Some(STOCK_DELEGATE),
                    "the verbs are untouched before the check"
                );
                assert!(seen.reg.text(COM_SERVER, "").is_some());
                true
            })
        });
        fresh.sync(true, false);
        for key in [DIR_CMD, EXPLORE_CMD] {
            assert_eq!(
                rec.reg.text(key, "DelegateExecute").as_deref(),
                Some(folder_handler::ARKE_CLSID)
            );
        }
        assert!(
            backup
                .load()
                .unwrap()
                .is_some_and(|b| b.entries.iter().any(|e| e.key == COM_SERVER)),
            "the class is in the backup"
        );

        // The exe moved.
        handler(r"E:\New\arke.exe").sync(true, false);
        assert!(
            rec.reg
                .text(DIR_CMD, "")
                .is_some_and(|t| t.contains(r"E:\New\arke.exe"))
        );

        // Something removed one of the values: the repair goes straight back to COM.
        rec.reg.delete_value(DIR_CMD, "DelegateExecute").unwrap();
        handler(r"E:\New\arke.exe").sync(true, false);
        assert_eq!(
            rec.reg.text(DIR_CMD, "DelegateExecute").as_deref(),
            Some(folder_handler::ARKE_CLSID)
        );

        assert!(!rec.states.lock().is_empty(), "writes were recorded");
        assert_eq!(rec.count(empty_delegate), 0, "{:?}", rec.states.lock());
        assert_eq!(
            rec.count(command_without_arkes_delegate),
            0,
            "a command never sits there without Arke's class id: {:?}",
            rec.states.lock()
        );

        rec.states.lock().clear();
        handler(r"E:\New\arke.exe").sync(false, false);
        assert_eq!(rec.reg.snapshot(), before, "turning off restores exactly");
        assert_eq!(
            rec.count(|state| command_without_a_delegate(state) && state != before.as_slice()),
            0,
            "turning off never leaves a command without its DelegateExecute: {:?}",
            rec.states.lock()
        );
        assert_eq!(
            rec.count(delegate_to_a_missing_class),
            0,
            "the class goes last: {:?}",
            rec.states.lock()
        );
    }

    /// Turning off puts each verb's command back before its `DelegateExecute` and the COM class
    /// last, whatever order the backup lists them in: as 0.10.2 wrote it (each command before its
    /// `DelegateExecute`, the class after the verbs), as this build writes it (the class first,
    /// each `DelegateExecute` before its command), or reversed (#540).
    #[test]
    fn turning_off_restores_in_a_safe_order_whatever_the_backup_order() {
        for order in ["0.10.2", "this build", "reversed"] {
            let rec = Arc::new(Recording::default());
            let backup = Arc::new(MemoryBackup::default());
            let exe = PathBuf::from(r"C:\Apps\Arke\arke.exe");
            rec.reg.put(DIR_CMD, "DelegateExecute", STOCK_DELEGATE);
            let before = rec.reg.snapshot();
            if order == "0.10.2" {
                // What 0.10.2 registered, and the order its backup lists the values in.
                folder_handler::apply_scoped(&rec.reg, &*backup, &exe, true).unwrap();
            }
            let handler = Handler::new(
                Arc::clone(&rec) as Arc<dyn Registry>,
                Arc::clone(&backup) as Arc<dyn BackupStore>,
                exe,
            )
            .with_com_check(Arc::new(|| true));
            handler.sync(true, true);
            assert_eq!(
                rec.reg.text(EXPLORE_CMD, "DelegateExecute").as_deref(),
                Some(folder_handler::ARKE_CLSID),
                "{order}"
            );
            if order == "reversed" {
                let mut saved = backup.load().unwrap().unwrap();
                saved.entries.reverse();
                backup.save(&saved).unwrap();
            }

            rec.states.lock().clear();
            handler.sync(false, true);
            assert_eq!(rec.reg.snapshot(), before, "{order}: restored exactly");
            assert_eq!(
                rec.count(|state| command_without_a_delegate(state) && state != before.as_slice()),
                0,
                "{order}: a command without its DelegateExecute: {:?}",
                rec.states.lock()
            );
            assert_eq!(
                rec.count(delegate_to_a_missing_class),
                0,
                "{order}: a verb names the class after it is gone: {:?}",
                rec.states.lock()
            );
        }
    }

    #[gpui::test]
    fn starting_with_the_setting_on_repairs_a_moved_exe(cx: &mut TestAppContext) {
        let reg = Arc::new(MemoryRegistry::default());
        let backup = Arc::new(MemoryBackup::default());
        folder_handler::apply(&*reg, &*backup, Path::new(r"C:\Old\arke.exe")).unwrap();
        cx.update(|cx| {
            let store = SettingsStore::global(cx);
            store.update(cx, |s, cx| {
                s.update(|st| st.open_folders_in_arke = true, cx);
                s.mark_loaded(cx);
            });
            follow_setting(
                &store,
                Handler::new(
                    Arc::clone(&reg) as Arc<dyn Registry>,
                    Arc::clone(&backup) as Arc<dyn BackupStore>,
                    PathBuf::from(r"E:\New\arke.exe"),
                ),
                cx,
            );
        });
        wait_for(cx, "repaired", || {
            reg.text(DIR_CMD, "")
                .is_some_and(|t| t.contains(r"E:\New\arke.exe"))
        });
    }

    /// The machine-wide class follows the setting after the per-user registration: startup with
    /// it on only looks, turning it off asks to remove, turning it on asks to register (#451,
    /// #629). Changing only Win+E asks nothing.
    #[gpui::test]
    fn the_machine_wide_class_follows_changes_made_while_running(cx: &mut TestAppContext) {
        use machine_class::Job;
        let reg = Arc::new(MemoryRegistry::default());
        let backup = Arc::new(MemoryBackup::default());
        let (jobs, received) = flume::unbounded::<Job>();
        let store = cx.update(|cx| {
            let store = SettingsStore::global(cx);
            store.update(cx, |s, cx| {
                s.update(|st| st.open_folders_in_arke = true, cx);
                s.mark_loaded(cx);
            });
            follow_setting(
                &store,
                Handler::new(
                    Arc::clone(&reg) as Arc<dyn Registry>,
                    Arc::clone(&backup) as Arc<dyn BackupStore>,
                    PathBuf::from(r"C:\Apps\Arke\arke.exe"),
                )
                .with_machine_jobs(jobs),
                cx,
            );
            store
        });
        let next = |cx: &mut TestAppContext| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                if let Ok(job) = received.try_recv() {
                    return job;
                }
                assert!(Instant::now() < deadline, "timed out waiting for a job");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let set = |cx: &mut TestAppContext, change: fn(&mut crate::settings::Settings)| {
            cx.update(|cx| store.update(cx, |s, cx| s.update(change, cx)));
        };
        assert_eq!(next(cx), Job::Check);
        assert!(
            reg.text(DIR_CMD, "").is_some(),
            "the per-user registration comes first"
        );
        set(cx, |st| st.win_e_opens_arke = true);
        set(cx, |st| st.open_folders_in_arke = false);
        assert_eq!(next(cx), Job::Unregister, "Win+E alone asks nothing");
        set(cx, |st| st.open_folders_in_arke = true);
        assert_eq!(next(cx), Job::Register);
        std::thread::sleep(Duration::from_millis(50));
        cx.run_until_parked();
        assert!(received.try_recv().is_err());
    }

    /// At startup the COM class is written anew for this exe whatever it held: this exe (COM may
    /// still remember an exe that was gone), an exe that is gone, a value Arke doesn't write, or
    /// another copy that is still there (#750, #793).
    #[test]
    fn the_com_class_is_written_anew_at_startup() {
        let reg = Arc::new(MemoryRegistry::default());
        let backup = Arc::new(MemoryBackup::default());
        let exe = PathBuf::from(r"C:\Apps\Arke\arke.exe");
        folder_handler::apply(&*reg, &*backup, &exe).unwrap();
        let handler = Handler::new(
            Arc::clone(&reg) as Arc<dyn Registry>,
            Arc::clone(&backup) as Arc<dyn BackupStore>,
            exe,
        );
        let ours = r#""C:\Apps\Arke\arke.exe""#;
        let writes = reg.writes();
        handler.repair_com_server();
        assert_eq!(reg.writes(), writes + 1, "this exe: written anew");
        assert_eq!(reg.text(COM_SERVER, "").as_deref(), Some(ours), "this exe");

        let tmp = tempfile::tempdir().unwrap();
        let gone = tmp.path().join("moved").join("arke.exe");
        reg.put(COM_SERVER, "", &format!(r#""{}""#, gone.display()));
        handler.repair_com_server();
        assert_eq!(reg.text(COM_SERVER, "").as_deref(), Some(ours), "gone exe");

        reg.put(COM_SERVER, "", r"C:\Apps\Arke\arke.exe");
        handler.repair_com_server();
        assert_eq!(reg.text(COM_SERVER, "").as_deref(), Some(ours), "unquoted");

        let other = tmp.path().join("arke.exe");
        std::fs::write(&other, b"x").unwrap();
        let theirs = format!(r#""{}""#, other.display());
        reg.put(COM_SERVER, "", &theirs);
        handler.repair_com_server();
        assert_eq!(
            reg.text(COM_SERVER, "").as_deref(),
            Some(ours),
            "another copy that is there gives way to the one that runs"
        );
    }

    #[gpui::test]
    fn starting_with_the_setting_off_undoes_a_leftover_registration(cx: &mut TestAppContext) {
        let reg = Arc::new(MemoryRegistry::default());
        let backup = Arc::new(MemoryBackup::default());
        folder_handler::apply(&*reg, &*backup, Path::new(r"C:\Old\arke.exe")).unwrap();
        cx.update(|cx| {
            let store = SettingsStore::global(cx);
            store.update(cx, SettingsStore::mark_loaded);
            follow_setting(
                &store,
                Handler::new(
                    Arc::clone(&reg) as Arc<dyn Registry>,
                    Arc::clone(&backup) as Arc<dyn BackupStore>,
                    PathBuf::from(r"C:\Old\arke.exe"),
                ),
                cx,
            );
        });
        wait_for(cx, "restored", || reg.snapshot().is_empty());
    }
}
