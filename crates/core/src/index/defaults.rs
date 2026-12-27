// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folders left out of the index by default: what changes all the time on any Windows PC and
//! nobody searches for (temporary files, caches, browser profiles, Windows' own stores). Each rule
//! is bound to a known system folder, so a folder of the user's own that happens to be named
//! `Cache` elsewhere is never left out. Each can be added back in settings, by its id.
//!
//! Like a user's exclusion, a folder left out stays findable itself; only what is inside it is
//! left out.

use std::path::{Path, PathBuf};

/// Names of cache folders left out below the system's application data folders.
const CACHE_NAMES: &[&str] = &[
    "cache",
    "code cache",
    "gpucache",
    "cache_data",
    "shadercache",
];
/// Browser profiles (Edge, Chrome and the like keep everything in one).
const BROWSER_NAMES: &[&str] = &["user data"];

/// The system folders the default rules are bound to; `None` for one that isn't known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownFolders {
    /// `%LOCALAPPDATA%`.
    pub local_app_data: Option<PathBuf>,
    /// `%APPDATA%`.
    pub app_data: Option<PathBuf>,
    /// `%ProgramData%`.
    pub program_data: Option<PathBuf>,
    /// `%SystemRoot%` (`C:\Windows`).
    pub windows: Option<PathBuf>,
    /// `%TEMP%` and `%TMP%`, where they were moved to (#2371); [`Self::temp_folders`] says which
    /// of them count.
    pub temp: Vec<PathBuf>,
    /// `%USERPROFILE%`.
    pub profile: Option<PathBuf>,
    /// Arke's own folders (settings, the log, caches, this index itself), as the app's paths name
    /// them: what Arke writes all the time while it runs is not a change to index.
    pub arke: Vec<PathBuf>,
}

impl KnownFolders {
    /// This user's system folders, from the environment (Windows; none elsewhere), with Arke's
    /// own folders `arke` (on every system).
    pub fn of_this_user(arke: Vec<PathBuf>) -> Self {
        if !cfg!(windows) {
            return Self {
                arke,
                ..Self::default()
            };
        }
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            local_app_data: var("LOCALAPPDATA"),
            app_data: var("APPDATA"),
            program_data: var("ProgramData"),
            windows: var("SystemRoot").or_else(|| var("windir")),
            temp: ["TEMP", "TMP"].into_iter().filter_map(var).collect(),
            profile: var("USERPROFILE"),
            arke,
        }
    }

    /// The folders for temporary files: the user's and Windows' own, and where `%TEMP%` and
    /// `%TMP%` point. One that is a whole drive, or that holds a system folder or the user's own
    /// (`D:\`, `C:\Users`), isn't for temporary files alone, so it doesn't count.
    fn temp_folders(&self) -> Vec<PathBuf> {
        let mut folders: Vec<PathBuf> = [&self.local_app_data, &self.windows]
            .into_iter()
            .flatten()
            .map(|base| base.join("Temp"))
            .collect();
        let theirs: Vec<String> = [
            &self.local_app_data,
            &self.app_data,
            &self.program_data,
            &self.windows,
            &self.profile,
        ]
        .into_iter()
        .flatten()
        .map(|p| crate::path::key(p))
        .collect();
        for temp in &self.temp {
            let key = crate::path::key(temp);
            let shared = temp.parent().is_none()
                || temp.file_name().is_none()
                || theirs.iter().any(|t| crate::path::key_within(t, &key));
            if !shared && folders.iter().all(|f| crate::path::key(f) != key) {
                folders.push(temp.clone());
            }
        }
        folders
    }
}

/// How a rule finds its folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Finds {
    /// The folder at each of its places.
    Itself,
    /// Any folder below one of its places with one of these (lowercase) names.
    Named(&'static [&'static str]),
}

/// One default rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultRule {
    /// What settings keep when it is added back, and what names it in the UI's texts.
    pub id: &'static str,
    /// Where it applies, as shown: the folders themselves, or the folders below which its names
    /// are left out.
    pub places: Vec<PathBuf>,
    /// The names it leaves out below its places (empty: the places themselves).
    pub names: &'static [&'static str],
    /// The places' keys ([`crate::path::key`]).
    keys: Vec<String>,
    finds: Finds,
}

impl DefaultRule {
    fn new(id: &'static str, finds: Finds, places: Vec<PathBuf>) -> Self {
        let keys = places.iter().map(|p| crate::path::key(p)).collect();
        let names = match finds {
            Finds::Itself => &[][..],
            Finds::Named(names) => names,
        };
        Self {
            id,
            places,
            names,
            keys,
            finds,
        }
    }

    /// Whether the folder with key `key` and lowercase name `name` is one this rule leaves out.
    fn takes(&self, key: &str, name: &str) -> bool {
        match self.finds {
            Finds::Itself => self.keys.iter().any(|k| k == key),
            Finds::Named(names) => {
                names.contains(&name)
                    && self
                        .keys
                        .iter()
                        .any(|k| k != key && crate::path::key_within(key, k))
            }
        }
    }
}

/// The default rules in effect: those that apply on this system (their system folder is
/// known), less the ones the user added back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultExclusions {
    rules: Vec<DefaultRule>,
    /// Every name a rule can leave out (lowercase): most folders are rejected by this alone,
    /// without making their path.
    names: Vec<String>,
    /// The system folders the rules are bound to.
    known: KnownFolders,
    /// The ids of the rules added back, sorted.
    added_back: Vec<String>,
}

impl DefaultExclusions {
    /// Every rule that applies with these known folders, in the order the UI lists them.
    pub fn all(known: &KnownFolders) -> Vec<DefaultRule> {
        let join = |base: &Option<PathBuf>, rel: &str| base.as_ref().map(|b| b.join(rel));
        let some = |places: Vec<Option<PathBuf>>| places.into_iter().flatten().collect::<Vec<_>>();
        let app_folders = some(vec![
            known.local_app_data.clone(),
            known.app_data.clone(),
            known.program_data.clone(),
            known.windows.clone(),
        ]);
        let rules = [
            DefaultRule::new("temp", Finds::Itself, known.temp_folders()),
            DefaultRule::new("cache", Finds::Named(CACHE_NAMES), app_folders),
            DefaultRule::new(
                "browser",
                Finds::Named(BROWSER_NAMES),
                some(vec![known.local_app_data.clone()]),
            ),
            DefaultRule::new(
                "prefetch",
                Finds::Itself,
                some(vec![join(&known.windows, "Prefetch")]),
            ),
            DefaultRule::new(
                "updates",
                Finds::Itself,
                some(vec![join(&known.windows, "SoftwareDistribution")]),
            ),
            DefaultRule::new(
                "appcompat",
                Finds::Itself,
                some(vec![join(&known.windows, "appcompat")]),
            ),
            DefaultRule::new(
                "winsxs",
                Finds::Itself,
                some(vec![join(&known.windows, "WinSxS")]),
            ),
            DefaultRule::new(
                "containers",
                Finds::Itself,
                some(vec![join(
                    &known.program_data,
                    r"Microsoft\Windows\Containers",
                )]),
            ),
            DefaultRule::new("arke", Finds::Itself, known.arke.clone()),
        ];
        rules.into_iter().filter(|r| !r.places.is_empty()).collect()
    }

    /// The rules of [`Self::all`] but those whose ids are in `added_back`.
    pub fn new(known: &KnownFolders, added_back: &[String]) -> Self {
        let rules: Vec<DefaultRule> = Self::all(known)
            .into_iter()
            .filter(|r| !added_back.iter().any(|id| id == r.id))
            .collect();
        let mut names: Vec<String> = Vec::new();
        for rule in &rules {
            let own: Vec<String> = match rule.finds {
                Finds::Itself => rule
                    .places
                    .iter()
                    .filter_map(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .collect(),
                Finds::Named(list) => list.iter().map(|n| (*n).to_owned()).collect(),
            };
            for name in own {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let mut added_back = added_back.to_vec();
        added_back.sort();
        added_back.dedup();
        Self {
            rules,
            names,
            known: known.clone(),
            added_back,
        }
    }

    /// The same system folders with other rules added back (what the index followed before).
    #[must_use]
    pub fn with_added_back(&self, added_back: &[String]) -> Self {
        Self::new(&self.known, added_back)
    }

    /// The ids of the rules added back, sorted.
    pub fn added_back(&self) -> &[String] {
        &self.added_back
    }

    /// The system folders the rules are bound to.
    pub const fn known(&self) -> &KnownFolders {
        &self.known
    }

    /// The rules in effect.
    pub fn rules(&self) -> &[DefaultRule] {
        &self.rules
    }

    /// No rule in effect.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Whether a folder with this lowercase name can be one a rule leaves out (a cheap first
    /// check: only then is its path needed).
    pub fn may_take(&self, name_lower: &str) -> bool {
        self.names.iter().any(|n| n == name_lower)
    }

    /// The rule that leaves out folder `path`, if any.
    pub fn rule_of(&self, path: &Path) -> Option<&DefaultRule> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        if !self.may_take(&name) {
            return None;
        }
        let key = crate::path::key(path);
        self.rules.iter().find(|r| r.takes(&key, &name))
    }

    /// Whether a rule leaves out folder `path`.
    pub fn excludes(&self, path: &Path) -> bool {
        self.rule_of(path).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> KnownFolders {
        KnownFolders {
            local_app_data: Some(PathBuf::from(r"C:\Users\me\AppData\Local")),
            app_data: Some(PathBuf::from(r"C:\Users\me\AppData\Roaming")),
            program_data: Some(PathBuf::from(r"C:\ProgramData")),
            windows: Some(PathBuf::from(r"C:\Windows")),
            temp: vec![PathBuf::from(r"C:\Users\me\AppData\Local\Temp")],
            profile: Some(PathBuf::from(r"C:\Users\me")),
            arke: vec![
                PathBuf::from(r"C:\Users\me\AppData\Roaming\Arke"),
                PathBuf::from(r"C:\Users\me\AppData\Local\Arke"),
            ],
        }
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn rules_are_bound_to_the_system_folders() {
        let rules = DefaultExclusions::new(&known(), &[]);
        let out = |p: &str| rules.excludes(Path::new(p));
        assert!(out(r"C:\Users\me\AppData\Local\Temp"));
        assert!(out(r"c:\windows\temp"), "any letter case");
        assert!(out(r"C:\Windows\WinSxS"));
        assert!(out(r"C:\Windows\Prefetch"));
        assert!(out(r"C:\ProgramData\Microsoft\Windows\Containers"));
        assert!(out(r"C:\Users\me\AppData\Local\Microsoft\Edge\User Data"));
        assert!(out(r"C:\Users\me\AppData\Roaming\Code\Code Cache"));
        assert!(out(r"C:\Windows\System32\config\systemprofile\Cache"));
        // A user's own folders of the same names elsewhere are never left out.
        assert!(!out(r"D:\Work\Cache"));
        assert!(!out(r"C:\Users\me\Documents\Temp"));
        assert!(!out(r"C:\Users\me\Games\mod\ShaderCache"));
        assert!(!out(r"C:\Users\me\AppData\Local\Temp\inner"));
        // The place of a rule by name isn't left out itself.
        assert!(!out(r"C:\Users\me\AppData\Local"));
        assert_eq!(DefaultExclusions::all(&known()).len(), 9);
    }

    /// `%TEMP%` moved elsewhere is left out as well (#2371), but not where it is a whole drive or
    /// holds the user's own folders.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn temporary_files_moved_elsewhere_are_left_out() {
        let with = |temp: &[&str]| {
            let known = KnownFolders {
                temp: temp.iter().map(PathBuf::from).collect(),
                ..known()
            };
            DefaultExclusions::new(&known, &[])
        };
        let moved = with(&[r"D:\temp", r"D:\TEMP\", r"E:\tmp"]);
        assert!(moved.excludes(Path::new(r"D:\Temp")));
        assert!(moved.excludes(Path::new(r"E:\tmp")));
        assert!(moved.excludes(Path::new(r"C:\Users\me\AppData\Local\Temp")));
        let places = |rules: &DefaultExclusions| rules.rules()[0].places.len();
        assert_eq!(places(&moved), 4, "each folder once");

        let shared = with(&[r"D:\", r"C:\Users", r"C:\Users\me", r"C:\Users\me\AppData"]);
        assert_eq!(places(&shared), 2);
        assert!(!shared.excludes(Path::new(r"C:\Users\me")));
        assert!(!shared.excludes(Path::new(r"D:\")));
    }

    /// Arke's own folders (its settings, log, caches and this index) are left out: what it writes
    /// there while it runs is no change to index. A folder of the user's named Arke isn't.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn arkes_own_folders_are_left_out() {
        let rules = DefaultExclusions::new(&known(), &[]);
        let out = |p: &str| rules.excludes(Path::new(p));
        assert!(out(r"C:\Users\me\AppData\Roaming\Arke"));
        assert!(out(r"c:\users\me\appdata\local\arke"));
        assert!(!out(r"D:\Projects\Arke"));
        assert_eq!(
            rules
                .rule_of(Path::new(r"C:\Users\me\AppData\Local\Arke"))
                .map(|r| r.id),
            Some("arke")
        );
        // Added back like any other.
        let back = DefaultExclusions::new(&known(), &["arke".to_owned()]);
        assert!(!back.excludes(Path::new(r"C:\Users\me\AppData\Roaming\Arke")));
        // Known on every system, from the app's own paths.
        let only = KnownFolders {
            arke: vec![PathBuf::from(r"C:\data")],
            ..KnownFolders::default()
        };
        assert_eq!(DefaultExclusions::all(&only).len(), 1);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_rule_added_back_leaves_nothing_out() {
        let rules = DefaultExclusions::new(&known(), &["winsxs".to_owned(), "cache".to_owned()]);
        assert!(!rules.excludes(Path::new(r"C:\Windows\WinSxS")));
        assert!(!rules.excludes(Path::new(r"C:\Users\me\AppData\Local\x\Cache")));
        assert!(rules.excludes(Path::new(r"C:\Windows\Temp")));
        assert_eq!(rules.rules().len(), 7);
    }

    /// The one rule build, merge and recorded changes go by: build folders beside their project
    /// file, the user's exclusions, the default ones; the path is made only when needed.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn skips_folder_is_every_rule_in_one() {
        let rules = crate::index::BuildRules {
            skip_build_dirs: true,
            excluded: vec![PathBuf::from(r"D:\Media")],
            defaults: DefaultExclusions::new(&known(), &[]),
            ..crate::index::BuildRules::default()
        };
        let no_path = || -> PathBuf { panic!("no rule needs the path") };
        let csproj = |marks: fn(&str) -> bool| marks("app.csproj");
        let nothing = |_: fn(&str) -> bool| false;
        assert!(rules.skips_folder("node_modules", no_path, nothing));
        assert!(rules.skips_folder("bin", no_path, csproj));
        assert!(!rules.skips_folder("bin", no_path, nothing));
        assert!(!rules.skips_folder("src", no_path, nothing));
        assert!(rules.skips_folder("media", || PathBuf::from(r"d:\media"), nothing));
        assert!(!rules.skips_folder("media", || PathBuf::from(r"e:\media"), nothing));
        assert!(rules.skips_folder("winsxs", || PathBuf::from(r"C:\Windows\WinSxS"), nothing));
        assert!(!rules.skips_folder("cache", || PathBuf::from(r"D:\Work\Cache"), nothing));
        assert!(rules.is_inside_excluded(Path::new(r"C:\Windows\WinSxS\x86_a\b.dll")));
        assert!(!rules.is_inside_excluded(Path::new(r"C:\Windows\WinSxS")));
    }

    #[test]
    fn unknown_system_folders_have_no_rules() {
        let rules = DefaultExclusions::new(&KnownFolders::default(), &[]);
        assert!(rules.is_empty());
        assert!(!rules.may_take("temp"));
    }
}
