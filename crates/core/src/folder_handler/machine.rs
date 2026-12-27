// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's COM class in the machine-wide registry, for programs running as administrator (#451,
//! #629).
//!
//! COM doesn't read per-user classes (`HKCU\Software\Classes`) for a caller running as
//! administrator, so such a program (Task Manager's "Open file location", an editor started as
//! administrator) got "Class not registered" from the folder verbs, which name Arke's class. The
//! class under `HKLM\Software\Classes` reaches those callers too; its AppID's `RunAs` "Interactive
//! User" makes COM start `arke.exe` as the signed-in user, never as administrator.
//!
//! The installer writes these values for an all-users install (`installer/arke.iss`), and they
//! are its own. For any other copy Arke writes the same values itself, from a short run of its
//! exe with administrator approval, and marks them as its own ([`MARK_VALUE`]): turning the setting
//! off then removes only what Arke wrote, never the installer's.
//!
//! Keys here are relative to `HKEY_LOCAL_MACHINE`, through the same [`Registry`] trait as the
//! per-user registration. On their own the values open nothing: only the folder verbs of an
//! account with "Open folders in Arke" on name the class.

use std::path::Path;

use super::{ARKE_CLSID, CLASSES, Error, RegValue, Registry, check_allowed, command_exe, same_exe};

/// The AppID's `RunAs`: COM starts the server as the user signed in at the console.
pub const RUN_AS: &str = "Interactive User";
/// The value under the class's key that marks the registration as Arke's own (not the
/// installer's).
pub const MARK_VALUE: &str = "RegisteredBy";
/// [`MARK_VALUE`]'s text.
pub const MARK: &str = "Open folders in Arke";
/// The class's name, as the installer writes it.
const NAME: &str = "Arke";

/// `Software\Classes\CLSID\{class}`.
fn class_key() -> String {
    format!(r"{CLASSES}\CLSID\{ARKE_CLSID}")
}

/// `Software\Classes\CLSID\{class}\LocalServer32`.
fn server_key() -> String {
    format!(r"{}\LocalServer32", class_key())
}

/// `Software\Classes\AppID\{class}`: the AppID has the class's id.
fn app_id_key() -> String {
    format!(r"{CLASSES}\AppID\{ARKE_CLSID}")
}

/// What the machine-wide registration is, seen from one exe ([`read`]). `ours`: Arke wrote it
/// (marked with [`MARK_VALUE`]); otherwise the installer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Machine {
    /// Nothing COM could use safely: no server, or a server without the `RunAs` that keeps it
    /// from starting as administrator.
    Missing {
        /// Arke wrote what is there.
        ours: bool,
    },
    /// Complete, for this exe.
    This {
        /// Arke wrote it.
        ours: bool,
    },
    /// For another exe that is there: another copy's, or the installer's for all users.
    Other {
        /// Arke wrote it (for another copy).
        ours: bool,
    },
    /// For an exe that is gone (or a server value Arke can't read).
    Gone {
        /// Arke wrote it.
        ours: bool,
    },
}

impl Machine {
    /// Whether Arke wrote it.
    #[must_use]
    pub const fn ours(self) -> bool {
        match self {
            Self::Missing { ours }
            | Self::This { ours }
            | Self::Other { ours }
            | Self::Gone { ours } => ours,
        }
    }

    /// Whether programs running as administrator miss this Arke and [`register`] would change
    /// that: nothing usable is there, the exe it names is gone, or it is Arke's registration for
    /// another copy. Never the installer's for an exe that is there: that is the installer's to
    /// keep, and the resident Arke answers its callers either way.
    #[must_use]
    pub const fn wants_register(self) -> bool {
        matches!(
            self,
            Self::Missing { .. } | Self::Gone { .. } | Self::Other { ours: true }
        )
    }

    /// Whether turning the setting off removes it ([`unregister`]): Arke wrote it, and not for
    /// another copy that is still there.
    #[must_use]
    pub const fn wants_unregister(self) -> bool {
        self.ours() && !matches!(self, Self::Other { .. })
    }
}

/// What the machine-wide registration is, for `exe`. `exists` is only asked about another exe.
/// Reads only; anything that can't be read counts as not there.
pub fn read(reg: &dyn Registry, exe: &Path, exists: &dyn Fn(&Path) -> bool) -> Machine {
    let text = |key: &str, name: &str| reg.read(key, name).ok().flatten().and_then(|v| v.as_sz());
    let class = class_key();
    let ours = text(&class, MARK_VALUE).is_some_and(|mark| mark == MARK);
    let Some(server) = text(&server_key(), "") else {
        return Machine::Missing { ours };
    };
    let runs_as_user = text(&app_id_key(), "RunAs")
        .is_some_and(|run_as| run_as.eq_ignore_ascii_case(RUN_AS))
        && text(&class, "AppID").is_some_and(|id| id.eq_ignore_ascii_case(ARKE_CLSID));
    match command_exe(&server, "") {
        None if ours => Machine::Gone { ours },
        // Not a value Arke or the installer writes: somebody else's, left alone.
        None => Machine::Other { ours },
        Some(path) if same_exe(&path, exe) => {
            if runs_as_user {
                Machine::This { ours }
            } else {
                Machine::Missing { ours }
            }
        }
        Some(path) if exists(&path) => Machine::Other { ours },
        Some(_) => Machine::Gone { ours },
    }
}

/// `exe` as COM's server command line: `"<exe>"` (COM adds `-Embedding`). Refused unless it is an
/// absolute `.exe` path without a quote, which would end the quoted path early.
fn server_command(exe: &Path) -> Result<String, Error> {
    let text = exe.to_string_lossy();
    let is_exe = exe
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if !exe.is_absolute() || !is_exe || text.contains('"') {
        return Err(Error::NotAnExe(text.into_owned()));
    }
    Ok(format!("\"{text}\""))
}

/// What [`ensure`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ensured {
    /// Written for `exe`.
    Registered,
    /// Nothing to do: it already reaches `exe`, or it is the installer's.
    Unchanged,
}

/// Registers Arke's class machine-wide for `exe` when [`Machine::wants_register`] says so.
/// Needs administrator rights (the elevated helper runs it).
///
/// # Errors
/// `exe` is not an exe path COM can start, or a registry call failed.
pub fn ensure(
    reg: &dyn Registry,
    exe: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<Ensured, Error> {
    if !read(reg, exe, exists).wants_register() {
        return Ok(Ensured::Unchanged);
    }
    register(reg, exe)?;
    Ok(Ensured::Registered)
}

/// Writes the class for `exe`, marked as Arke's own. `RunAs` goes in first and the server last,
/// so COM never finds a server it would start as the caller (as administrator).
///
/// # Errors
/// As [`ensure`].
pub fn register(reg: &dyn Registry, exe: &Path) -> Result<(), Error> {
    let command = server_command(exe)?;
    let (class, server, app_id) = (class_key(), server_key(), app_id_key());
    for key in [&class, &server, &app_id] {
        check_allowed(key)?;
    }
    reg.write(&app_id, "RunAs", &RegValue::sz(RUN_AS))?;
    reg.write(&class, "AppID", &RegValue::sz(ARKE_CLSID))?;
    reg.write(&class, MARK_VALUE, &RegValue::sz(MARK))?;
    reg.write(&class, "", &RegValue::sz(NAME))?;
    reg.write(&server, "", &RegValue::sz(&command))
}

/// Removes what [`register`] wrote when [`Machine::wants_unregister`] says so: the server first,
/// `RunAs` last, and each key only once nothing else is in it. Returns whether anything went.
/// Needs administrator rights (the elevated helper runs it).
///
/// # Errors
/// A registry call failed.
pub fn unregister(
    reg: &dyn Registry,
    exe: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<bool, Error> {
    if !read(reg, exe, exists).wants_unregister() {
        return Ok(false);
    }
    let (class, server, app_id) = (class_key(), server_key(), app_id_key());
    for key in [&class, &server, &app_id] {
        check_allowed(key)?;
    }
    reg.delete_value(&server, "")?;
    reg.delete_key_if_empty(&server)?;
    for name in [MARK_VALUE, "AppID", ""] {
        reg.delete_value(&class, name)?;
    }
    reg.delete_key_if_empty(&class)?;
    reg.delete_value(&app_id, "RunAs")?;
    reg.delete_key_if_empty(&app_id)?;
    Ok(true)
}

// Registry keys and `.exe` paths: only Windows has what these tests describe.
#[cfg(all(test, windows))]
mod tests {
    use super::super::MemoryRegistry;
    use super::*;

    const EXE: &str = r"C:\Users\me\Tools\Arke\arke.exe";
    const SERVER: &str =
        r"Software\Classes\CLSID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\LocalServer32";
    const CLASS: &str = r"Software\Classes\CLSID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";
    const APP_ID: &str = r"Software\Classes\AppID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";

    fn exe() -> &'static Path {
        Path::new(EXE)
    }

    /// A registry with the parent keys every Windows has, so a snapshot shows only what Arke
    /// adds or leaves.
    fn machine() -> MemoryRegistry {
        let reg = MemoryRegistry::default();
        reg.make_key(r"Software\Classes\CLSID");
        reg.make_key(r"Software\Classes\AppID");
        reg
    }

    /// What `installer/arke.iss` writes for an all-users install at `exe`.
    fn installer(reg: &MemoryRegistry, exe: &str) {
        reg.put(CLASS, "", "Arke");
        reg.put(CLASS, "AppID", ARKE_CLSID);
        reg.put(SERVER, "", &format!("\"{exe}\""));
        reg.put(APP_ID, "RunAs", RUN_AS);
    }

    /// Every other exe is there.
    fn there(_: &Path) -> bool {
        true
    }

    /// No other exe is there.
    fn not_there(_: &Path) -> bool {
        false
    }

    const THERE: &dyn Fn(&Path) -> bool = &there;
    const NOT_THERE: &dyn Fn(&Path) -> bool = &not_there;

    #[test]
    fn registers_unregisters_and_leaves_nothing_behind() {
        let reg = machine();
        let before = reg.snapshot();
        assert_eq!(read(&reg, exe(), THERE), Machine::Missing { ours: false });
        assert_eq!(ensure(&reg, exe(), THERE).unwrap(), Ensured::Registered);
        assert_eq!(read(&reg, exe(), THERE), Machine::This { ours: true });
        assert_eq!(reg.text(SERVER, "").unwrap(), format!("\"{EXE}\""));
        assert_eq!(reg.text(APP_ID, "RunAs").as_deref(), Some(RUN_AS));
        assert_eq!(reg.text(CLASS, "AppID").as_deref(), Some(ARKE_CLSID));
        // Done once: nothing more to write.
        let writes = reg.writes();
        assert_eq!(ensure(&reg, exe(), THERE).unwrap(), Ensured::Unchanged);
        assert_eq!(reg.writes(), writes);

        assert!(unregister(&reg, exe(), THERE).unwrap());
        assert_eq!(reg.snapshot(), before);
        assert!(
            !unregister(&reg, exe(), THERE).unwrap(),
            "nothing left to remove"
        );
    }

    /// The installer's registration is its own: never written over while its exe is there, and
    /// never removed when the setting goes off.
    #[test]
    fn leaves_the_installers_registration_alone() {
        let reg = machine();
        installer(&reg, EXE);
        assert_eq!(read(&reg, exe(), THERE), Machine::This { ours: false });
        let installed = r"C:\Program Files\Arke\arke.exe";
        installer(&reg, installed);
        let before = reg.snapshot();
        let state = read(&reg, exe(), THERE);
        assert_eq!(state, Machine::Other { ours: false });
        assert!(!state.wants_register() && !state.wants_unregister());
        assert_eq!(ensure(&reg, exe(), THERE).unwrap(), Ensured::Unchanged);
        assert!(!unregister(&reg, exe(), THERE).unwrap());
        assert_eq!(reg.snapshot(), before);

        // Its exe is gone (deleted without the uninstaller): this Arke may take it over.
        assert_eq!(read(&reg, exe(), NOT_THERE), Machine::Gone { ours: false });
        assert_eq!(ensure(&reg, exe(), NOT_THERE).unwrap(), Ensured::Registered);
        assert_eq!(read(&reg, exe(), THERE), Machine::This { ours: true });
    }

    /// Arke's registration for another copy: this copy may point it at itself, but turning the
    /// setting off here doesn't remove the other copy's. One for an exe that is gone goes.
    #[test]
    fn the_registration_of_another_copy_is_pointed_here_but_not_removed() {
        let reg = machine();
        let other = Path::new(r"D:\Apps\arke-0.11.0.exe");
        register(&reg, other).unwrap();
        let state = read(&reg, exe(), THERE);
        assert_eq!(state, Machine::Other { ours: true });
        assert!(state.wants_register() && !state.wants_unregister());
        assert!(!unregister(&reg, exe(), THERE).unwrap());

        let state = read(&reg, exe(), NOT_THERE);
        assert_eq!(state, Machine::Gone { ours: true });
        assert!(state.wants_register() && state.wants_unregister());
        assert!(unregister(&reg, exe(), NOT_THERE).unwrap());
        assert_eq!(read(&reg, exe(), THERE), Machine::Missing { ours: false });
    }

    /// A server without `RunAs` would start Arke as administrator: it counts as missing, and
    /// registering completes it.
    #[test]
    fn a_server_without_run_as_is_not_enough() {
        let reg = machine();
        reg.put(SERVER, "", &format!("\"{EXE}\""));
        let state = read(&reg, exe(), THERE);
        assert_eq!(state, Machine::Missing { ours: false });
        assert!(state.wants_register());
        assert_eq!(ensure(&reg, exe(), THERE).unwrap(), Ensured::Registered);
        assert_eq!(read(&reg, exe(), THERE), Machine::This { ours: true });
    }

    /// Only an absolute `.exe` path without a quote becomes a server command line.
    #[test]
    fn refuses_what_com_could_not_start_safely() {
        let reg = machine();
        for bad in [
            r"arke.exe",
            r"C:\Tools\arke.bat",
            r#"C:\Tools\ar"ke.exe"#,
            r"\\?\",
            "",
        ] {
            assert!(
                matches!(register(&reg, Path::new(bad)), Err(Error::NotAnExe(_))),
                "{bad}"
            );
        }
        assert_eq!(reg.writes(), 0);
    }

    /// A [`Registry`] that keeps the whole state after every change.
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
    }

    impl Registry for Recording {
        fn read(&self, key: &str, value: &str) -> Result<Option<RegValue>, Error> {
            self.reg.read(key, value)
        }
        fn key_exists(&self, key: &str) -> Result<bool, Error> {
            self.reg.key_exists(key)
        }
        fn write(&self, key: &str, value: &str, data: &RegValue) -> Result<(), Error> {
            self.reg.write(key, value, data)?;
            self.record();
            Ok(())
        }
        fn delete_value(&self, key: &str, value: &str) -> Result<(), Error> {
            self.reg.delete_value(key, value)?;
            self.record();
            Ok(())
        }
        fn delete_key_if_empty(&self, key: &str) -> Result<bool, Error> {
            let gone = self.reg.delete_key_if_empty(key)?;
            self.record();
            Ok(gone)
        }
    }

    /// No moment, registering or unregistering, has a server without `RunAs`: COM would start
    /// Arke as the administrator calling it.
    #[test]
    fn never_a_server_without_run_as() {
        let rec = Recording::default();
        rec.reg.make_key(r"Software\Classes\CLSID");
        register(&rec, exe()).unwrap();
        assert!(unregister(&rec, exe(), THERE).unwrap());
        let value = |state: &[(String, String, String)], key: &str, name: &str| {
            let key = key.to_lowercase();
            state.iter().any(|(k, n, _)| *k == key && n == name)
        };
        let states = rec.states.lock();
        assert!(!states.is_empty());
        for state in states.iter() {
            assert!(
                !value(state, SERVER, "") || value(state, APP_ID, "runas"),
                "a server without RunAs: {state:?}"
            );
        }
    }
}
