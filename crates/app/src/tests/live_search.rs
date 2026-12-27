// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests of a "This PC" search that keeps up with the disk by itself (#2343): what is made,
//! deleted or renamed comes and goes, nothing else asks the index again, and everything on screen
//! stays where it is.

use arke_core::fs::WatchEvent;
use gpui::WindowVisibility;

use super::*;
use crate::explorer::scope::Scope;
use crate::global_search::{GlobalSearch, Roots};

const DOCS: &str = r"C:\docs";

/// A window whose first tab searches "This PC" for `query` on a fake disk with `files` in
/// `C:\docs` (and `\\nas\share` when `share`), once the index is built and nothing is left to ask.
struct Pc<'a> {
    fs: Arc<FakeFs>,
    ws: Entity<Workspace>,
    view: Entity<Explorer>,
    cx: &'a mut VisualTestContext,
}

impl<'a> Pc<'a> {
    fn search(cx: &'a mut TestAppContext, files: Vec<Entry>, query: &str, share: bool) -> Self {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\t", vec![]);
        fs.insert_dir(r"C:\other", vec![]);
        fs.insert_dir(DOCS, files);
        fs.insert_dir(r"\\nas\share\team", vec![]);
        let shell = Arc::new(FakeShell::default());
        let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "load", loaded(r"C:\t"));
        cx.update(|_, cx| {
            GlobalSearch::init(
                Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
                shell as Arc<dyn Shell>,
                Roots::Fixed(vec![PathBuf::from(r"C:\")]),
                None,
                cx,
            );
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| {
                        st.global_search = true;
                        if share {
                            st.search_network = vec![PathBuf::from(r"\\nas\share")];
                        }
                    },
                    cx,
                );
            });
        });
        cx.dispatch_action(FocusFilter);
        cx.simulate_input(query);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_scope(Scope::Computer, cx);
                v.keep_filter_focus(window, cx);
            });
        });
        let mut this = Self { fs, ws, view, cx };
        this.settle();
        this
    }

    /// Waits until the indexes are built and the search has asked them for the last time.
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.cx.run_until_parked();
            let built = self.cx.update(|_, cx| {
                let global = GlobalSearch::global(cx).unwrap();
                let global = global.read(cx);
                std::iter::once(&global.status)
                    .chain(global.net.iter().map(|n| &n.status))
                    .all(|s| s.count.is_some() && s.scanning.is_none())
            });
            if built && self.view.update(self.cx, |v, _| v.pc_settled()) {
                return;
            }
            assert!(Instant::now() < deadline, "the index isn't built");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Reports changes at `paths` in one batch, as the watch of C: does.
    fn changed(&self, paths: &[&str]) {
        self.fs.emit(
            Path::new(r"C:\"),
            &WatchEvent::Changed(paths.iter().map(PathBuf::from).collect()),
        );
    }

    /// Makes `name` in `C:\docs`, reported.
    fn make(&self, name: &str) {
        self.fs.add_file(Path::new(DOCS), name, 1);
        self.changed(&[&format!(r"{DOCS}\{name}")]);
    }

    /// Waits until the index itself finds `count` items for `query`.
    fn wait_indexed(&mut self, query: &str, count: usize) {
        let index = self
            .cx
            .update(|_, cx| GlobalSearch::local_service(cx))
            .unwrap();
        wait_shell("the index has it", || {
            let clock = arke_core::index_query::Clock::default();
            index.search(query, clock, 100, false).len() == count
        });
    }

    fn wait_hits(&mut self, what: &str, hits: &[&str]) {
        let mut want: Vec<String> = hits.iter().map(|hit| format!(r"{DOCS}\{hit}")).collect();
        want.sort();
        wait_until(self.cx, &self.view, what, |v| {
            let mut found = final_hits(v);
            found.sort();
            found == want
        });
    }

    fn queries(&mut self) -> u64 {
        self.view.update(self.cx, |v, _| v.pc_queries())
    }
}

/// A new match shows by itself, also when another goes in the same batch (as many as before); one
/// deleted or renamed away goes, one renamed to a match comes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn matches_come_and_go_by_themselves(cx: &mut TestAppContext) {
    let docs = Path::new(DOCS);
    let mut pc = Pc::search(
        cx,
        vec![file("report-a.txt", 1), file("notes.txt", 1)],
        "report",
        false,
    );
    pc.wait_hits("the first", &["report-a.txt"]);
    pc.make("report-b.txt");
    pc.wait_hits("a new one", &["report-a.txt", "report-b.txt"]);

    pc.fs.remove(docs, "report-a.txt");
    pc.fs.add_file(docs, "report-c.txt", 1);
    pc.changed(&[r"C:\docs\report-a.txt", r"C:\docs\report-c.txt"]);
    pc.wait_hits("one gone, one new", &["report-b.txt", "report-c.txt"]);

    pc.fs.remove(docs, "report-b.txt");
    pc.fs.add_file(docs, "kept.txt", 1);
    pc.fs.remove(docs, "notes.txt");
    pc.fs.add_file(docs, "report-n.txt", 1);
    pc.changed(&[
        r"C:\docs\report-b.txt",
        r"C:\docs\kept.txt",
        r"C:\docs\notes.txt",
        r"C:\docs\report-n.txt",
    ]);
    pc.wait_hits(
        "renamed away, renamed to a match",
        &["report-c.txt", "report-n.txt"],
    );
}

/// Files with other names, made, changed and deleted, don't ask the index again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn changes_that_match_nothing_ask_nothing(cx: &mut TestAppContext) {
    let docs = Path::new(DOCS);
    let mut pc = Pc::search(cx, vec![file("report-a.txt", 1)], "report", false);
    let before = pc.queries();
    pc.make("~tmp1.tmp");
    pc.wait_indexed("tmp1", 1);
    pc.fs.remove(docs, "~tmp1.tmp");
    pc.changed(&[r"C:\docs\~tmp1.tmp"]);
    pc.wait_indexed("tmp1", 0);
    // Anything the two would have asked comes before this one.
    pc.make("report-b.txt");
    pc.wait_hits("the one that matches", &["report-a.txt", "report-b.txt"]);
    pc.settle();
    assert_eq!(pc.queries(), before + 1, "asked once, for the match");
}

/// A folder renamed: the hits below it are listed where they are now.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_renamed_folder_takes_its_hits_along(cx: &mut TestAppContext) {
    let mut pc = Pc::search(cx, vec![file("other.txt", 1)], "plan", false);
    pc.fs.insert_dir(r"C:\docs\work", vec![file("plan.txt", 1)]);
    pc.changed(&[r"C:\docs\work", r"C:\docs\work\plan.txt"]);
    pc.wait_hits("made", &[r"work\plan.txt"]);
    pc.fs
        .rename_dir(Path::new(r"C:\docs\work"), Path::new(r"C:\docs\job"));
    pc.changed(&[r"C:\docs\work", r"C:\docs\job", r"C:\docs\job\plan.txt"]);
    pc.wait_hits("where it is now", &[r"job\plan.txt"]);
}

/// #2295: a hit renamed here stays though the index no longer finds it, and once only when it does;
/// one renamed by another program still goes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_hit_renamed_here_stays(cx: &mut TestAppContext) {
    let docs = Path::new(DOCS);
    let files = vec![file("report-a.txt", 1), file("report-b.txt", 1)];
    let mut pc = Pc::search(cx, files, "report", false);
    let renamed = |pc: &mut Pc, from: &str, to: &str| {
        pc.fs.remove(docs, from);
        pc.fs.add_file(docs, to, 1);
        let pair = [(docs.join(from), docs.join(to))];
        pc.cx
            .update(|_, cx| cx.defer(move |cx| crate::workspace::follow_own_renames(&pair, cx)));
        pc.changed(&[&format!(r"{DOCS}\{from}"), &format!(r"{DOCS}\{to}")]);
        pc.settle();
    };
    renamed(&mut pc, "report-a.txt", "idea.txt");
    pc.wait_hits("stays", &["idea.txt", "report-b.txt"]);
    // Something else changing asks the index again.
    pc.make("report-c.txt");
    pc.wait_hits("still", &["idea.txt", "report-b.txt", "report-c.txt"]);
    renamed(&mut pc, "idea.txt", "report-a.txt");
    pc.wait_hits("once", &["report-a.txt", "report-b.txt", "report-c.txt"]);

    pc.fs.remove(docs, "report-b.txt");
    pc.fs.add_file(docs, "other.txt", 1);
    pc.changed(&[r"C:\docs\report-b.txt", r"C:\docs\other.txt"]);
    pc.wait_hits("another program's", &["report-a.txt", "report-c.txt"]);
}

/// Rows coming in above leave the cursor and the selection on their hits and the list where it is
/// scrolled to; the hit under the cursor deleted, the next one takes its place.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn everything_stays_in_place_when_rows_come_in_above(cx: &mut TestAppContext) {
    let docs = Path::new(DOCS);
    let files = (0..300)
        .map(|i| file(&format!("report-{i:03}.txt"), 1))
        .collect();
    let pc = Pc::search(cx, files, "report", false);
    wait_until(pc.cx, &pc.view, "all", |v| final_hits(v).len() == 300);
    let at = |v: &Explorer| {
        let hits = final_hits(v);
        let cursor = v.search.cursor.map(|ix| hits[ix].clone());
        let selected: Vec<String> = v
            .selected_hits()
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect();
        (cursor, selected)
    };
    pc.view.update(pc.cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Name, cx);
        v.select_index(150, cx);
    });
    pc.cx.run_until_parked();
    let hit = r"C:\docs\report-150.txt".to_owned();
    assert_eq!(
        pc.view.update(pc.cx, |v, _| at(v)),
        (Some(hit.clone()), vec![hit.clone()])
    );
    let row = pc.cx.debug_bounds("name:report-150.txt").expect("drawn");

    pc.make("report-!.txt");
    wait_until(pc.cx, &pc.view, "one more", |v| final_hits(v).len() == 301);
    pc.cx.run_until_parked();
    pc.view.update(pc.cx, |v, _| {
        assert_eq!(final_hits(v)[0], r"C:\docs\report-!.txt", "in name order");
        assert_eq!(at(v), (Some(hit.clone()), vec![hit.clone()]));
    });
    let now = pc.cx.debug_bounds("name:report-150.txt").expect("drawn");
    let moved = (now.origin.y - row.origin.y).abs();
    assert!(moved < gpui::px(1.), "the list moved by {moved:?}");

    pc.fs.remove(docs, "report-150.txt");
    pc.changed(&[r"C:\docs\report-150.txt"]);
    wait_until(pc.cx, &pc.view, "one less", |v| final_hits(v).len() == 300);
    let next = r"C:\docs\report-151.txt".to_owned();
    assert_eq!(
        pc.view.update(pc.cx, |v, _| at(v)),
        (Some(next.clone()), vec![next])
    );
}

/// D#1496: with more matches than are listed, sorting by date lists the newest of all of them, not
/// the newest of those whose names match best; back to relevance, those are listed again. Where
/// all are listed, a header asks nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sorted_by_date_the_newest_of_all_matches_are_listed(cx: &mut TestAppContext) {
    let song = |name: &str, days: u64| {
        let at = std::time::UNIX_EPOCH + Duration::from_secs(days * 86_400);
        Entry::new(name, EntryKind::File, 1, Some(at), 0)
    };
    let newest = "a song with quite a long name.mp3";
    let mut files: Vec<Entry> = (0..1_200)
        .map(|i| song(&format!("{i:04}.mp3"), 1_000 + i))
        .collect();
    files.push(song(newest, 9_000));
    files.push(song("few.flac", 1));
    let mut pc = Pc::search(cx, files, ".mp3", false);
    let newest = format!(r"{DOCS}\{newest}");
    let has = |v: &Explorer| final_hits(v).contains(&newest);
    assert!(
        !pc.view.update(pc.cx, |v, _| has(v)),
        "too many match better"
    );

    pc.view.update(pc.cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Modified, cx);
    });
    wait_until(pc.cx, &pc.view, "the newest", |v| {
        let hits = final_hits(v);
        hits.len() == 1_000 && hits[0] == newest && hits[1] == format!(r"{DOCS}\1199.mp3")
    });
    pc.settle();
    pc.view.update(pc.cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Modified, cx);
    });
    wait_until(pc.cx, &pc.view, "the oldest", |v| {
        let hits = final_hits(v);
        hits[0] == format!(r"{DOCS}\0000.mp3") && !has(v)
    });
    pc.settle();
    pc.view.update(pc.cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Modified, cx);
    });
    pc.settle();
    assert!(!pc.view.update(pc.cx, |v, _| has(v)), "by match again");

    pc.cx.simulate_input(" 119");
    wait_until(pc.cx, &pc.view, "a few", |v| final_hits(v).len() < 1_000);
    pc.settle();
    let before = pc.queries();
    pc.view.update(pc.cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Modified, cx);
    });
    pc.settle();
    assert_eq!(pc.queries(), before, "all are listed already");
}

/// Similar results listed because nothing matched as typed stay when a match comes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn similar_results_stay_listed_when_a_match_comes(cx: &mut TestAppContext) {
    let mut pc = Pc::search(cx, vec![file("r_e_p_o_r_t.txt", 1)], "report", false);
    pc.wait_hits("the similar one", &["r_e_p_o_r_t.txt"]);
    pc.make("report.txt");
    pc.wait_hits("both", &["r_e_p_o_r_t.txt", "report.txt"]);
    pc.view.update(pc.cx, |v, _| {
        assert_eq!(final_hits(v)[0], r"C:\docs\report.txt");
        assert_eq!(v.search.results.as_ref().map(|r| r.similar), Some(1));
    });
}

/// A network location's own index tells of its changes the same way.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn changes_on_a_network_location_show_too(cx: &mut TestAppContext) {
    let mut pc = Pc::search(cx, vec![file("report-a.txt", 1)], "report", true);
    pc.wait_hits("the local one", &["report-a.txt"]);
    let team = Path::new(r"\\nas\share\team");
    pc.fs.add_file(team, "report-nas.txt", 1);
    pc.fs.emit(
        Path::new(r"\\nas\share"),
        &WatchEvent::Changed(vec![team.join("report-nas.txt")]),
    );
    wait_until(pc.cx, &pc.view, "the share's", |v| {
        final_hits(v).contains(&r"\\nas\share\team\report-nas.txt".to_owned())
    });
}

/// Behind another tab, or minimized, the search asks nothing; back on screen it has what came
/// meanwhile.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_search_out_of_sight_waits(cx: &mut TestAppContext) {
    let mut pc = Pc::search(cx, vec![file("report-a.txt", 1)], "report", false);
    pc.ws.update_in(pc.cx, |ws, window, cx| {
        ws.open_tab(PathBuf::from(r"C:\other"), 1, true, window, cx);
    });
    let other = pc.ws.update(pc.cx, |ws, _| ws.active_view().clone());
    wait_until(pc.cx, &other, "the other tab", loaded(r"C:\other"));
    let before = pc.queries();
    pc.make("report-b.txt");
    wait_until(pc.cx, &pc.view, "due", Explorer::pc_due);
    pc.make("report-c.txt");
    pc.wait_indexed("report", 3);
    pc.cx.run_until_parked();
    assert_eq!(pc.queries(), before, "nothing asked behind the other tab");

    pc.cx.simulate_keystrokes("ctrl-tab");
    pc.wait_hits("back", &["report-a.txt", "report-b.txt", "report-c.txt"]);

    pc.settle();
    let before = pc.queries();
    pc.cx.simulate_visibility_change(WindowVisibility::Hidden);
    pc.make("report-d.txt");
    wait_until(pc.cx, &pc.view, "due", Explorer::pc_due);
    assert_eq!(pc.queries(), before, "nothing asked while minimized");
    pc.cx.simulate_visibility_change(WindowVisibility::Visible);
    pc.wait_hits(
        "shown again",
        &[
            "report-a.txt",
            "report-b.txt",
            "report-c.txt",
            "report-d.txt",
        ],
    );
}

/// A file deleted by Arke leaves at once, and comes back once it is made again at the same place.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_deleted_and_made_again_comes_back(cx: &mut TestAppContext) {
    let mut pc = Pc::search(
        cx,
        vec![file("report-a.txt", 1), file("report-b.txt", 1)],
        "report",
        false,
    );
    pc.wait_hits("both", &["report-a.txt", "report-b.txt"]);
    pc.fs.remove(Path::new(DOCS), "report-a.txt");
    pc.view.update(pc.cx, |v, cx| {
        v.forget_search_hits(&[PathBuf::from(r"C:\docs\report-a.txt")], cx);
        assert_eq!(final_hits(v), [r"C:\docs\report-b.txt"]);
    });
    pc.changed(&[r"C:\docs\report-a.txt"]);
    pc.wait_indexed("report", 1);
    pc.make("report-a.txt");
    pc.wait_hits("made again", &["report-a.txt", "report-b.txt"]);
}

/// Leaving the scope, or clearing the text, ends it: what changes then asks nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_search_left_is_told_nothing(cx: &mut TestAppContext) {
    let mut pc = Pc::search(cx, vec![file("report-a.txt", 1)], "report", false);
    pc.view.update(pc.cx, |v, cx| v.set_scope(Scope::Here, cx));
    pc.cx.run_until_parked();
    let before = pc.queries();
    pc.make("report-b.txt");
    pc.wait_indexed("report", 2);
    pc.cx.run_until_parked();
    assert_eq!(pc.queries(), before);
    assert!(!pc.view.update(pc.cx, |v, _| v.pc_due()));
}
