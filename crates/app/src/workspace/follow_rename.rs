//! A folder was renamed: tabs and panes showing it, or something under it, follow it to the new
//! path (#690), as File Explorer's do. Renamed in Arke, the favorites follow it too.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::{App, Context};

use super::Workspace;
use crate::settings::SettingsStore;

/// Items that were renamed together: the old path of each, by its key, and the new one.
pub(crate) struct Renames(HashMap<String, PathBuf>);

impl Renames {
    fn new<'a>(renamed: impl IntoIterator<Item = (&'a Path, &'a Path)>) -> Self {
        Self(
            renamed
                .into_iter()
                .map(|(from, to)| (arke_core::path::key(from), to.to_path_buf()))
                .collect(),
        )
    }

    /// Where `path` is now: `Some` when it, or a folder above it, was renamed.
    pub(crate) fn rebased(&self, path: &Path) -> Option<PathBuf> {
        let (ancestor, to) = path
            .ancestors()
            .find_map(|a| Some((a, self.0.get(&arke_core::path::key(a))?)))?;
        let rest: PathBuf = path
            .components()
            .skip(ancestor.components().count())
            .collect();
        Some(if rest.as_os_str().is_empty() {
            to.clone()
        } else {
            arke_core::remote::canonical(to.join(rest))
        })
    }

    /// Without the names that one item gave up and another took: which of the two a pane is on
    /// can't be told once the system's own notices, one for each rename, may have moved it.
    fn without_reused_names(mut self) -> Self {
        let new: HashMap<String, String> = self
            .0
            .iter()
            .map(|(from, to)| (arke_core::path::key(to), from.clone()))
            .collect();
        let reused = |name: &String| {
            self.0.contains_key(name) && new.get(name).is_some_and(|from| from != name)
        };
        let unclear: Vec<String> = self
            .0
            .iter()
            .filter(|(from, to)| reused(from) || reused(&arke_core::path::key(to)))
            .map(|(from, _)| from.clone())
            .collect();
        for from in unclear {
            self.0.remove(&from);
        }
        self
    }
}

impl Workspace {
    /// Every pane of this window follows the renames, the ones behind a page and in other tabs
    /// too, and so does the sidebar's tree, for each of the `pairs` (old path, new path) it lists.
    fn follow_renames(
        &mut self,
        renames: &Renames,
        pairs: &[(PathBuf, PathBuf)],
        cx: &mut Context<Self>,
    ) {
        for (from, to) in pairs {
            self.tree_folder_renamed(from, to, cx);
        }
        let views: Vec<_> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.view.clone()))
            .collect();
        for view in views {
            view.update(cx, |v, cx| v.follow_renames(renames, cx));
        }
    }
}

/// Every window's panes and tree follow the renames, given as `pairs` too.
fn windows_follow(renames: &Renames, pairs: &[(PathBuf, PathBuf)], cx: &mut App) {
    for window in cx.windows() {
        if let Some(workspace) = window.downcast::<Workspace>() {
            let _ = workspace.update(cx, |ws, _, cx| ws.follow_renames(renames, pairs, cx));
        }
    }
}

/// The system says the folder `from` was renamed (or moved) to `to`, by any program: every window
/// follows. The favorites don't: a program that puts a new folder in an old one's place renames
/// the old one out of the way first.
pub(crate) fn follow_rename_everywhere(from: &Path, to: &Path, cx: &mut App) {
    let pair = [(from.to_path_buf(), to.to_path_buf())];
    windows_follow(&Renames::new([(from, to)]), &pair, cx);
}

/// Arke renamed these items (old path, new path), in whichever way: every window follows, and so
/// do the favorites. The one place every rename ends in, its undo included.
pub(crate) fn follow_own_renames(pairs: &[(PathBuf, PathBuf)], cx: &mut App) {
    if pairs.is_empty() {
        return;
    }
    let renames = Renames::new(pairs.iter().map(|(from, to)| (&**from, &**to)));
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|settings| settings.follow_renames(&renames), cx);
    });
    windows_follow(&renames.without_reused_names(), pairs, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An item, and what is inside it, moves to the new path; a name that only starts the same
    /// doesn't. In a batch where one item takes the name another gave up, each still goes to its
    /// own new name, and the panes are told of neither.
    #[test]
    fn renamed_paths_are_rebased_once() {
        let at = |name: &str| Path::new("top").join(name);
        let pairs = [("a", "b"), ("b", "c"), ("d", "e")].map(|(from, to)| (at(from), at(to)));
        let renames = Renames::new(pairs.iter().map(|(from, to)| (&**from, &**to)));
        assert_eq!(renames.rebased(&at("a")), Some(at("b")));
        assert_eq!(
            renames.rebased(&at("b").join("in").join("f.txt")),
            Some(at("c").join("in").join("f.txt"))
        );
        assert_eq!(renames.rebased(&at("ab")), None);
        assert_eq!(renames.rebased(Path::new("top")), None);
        let clear = renames.without_reused_names();
        assert_eq!(clear.rebased(&at("a")), None);
        assert_eq!(clear.rebased(&at("b")), None);
        assert_eq!(clear.rebased(&at("d")), Some(at("e")));
    }
}
