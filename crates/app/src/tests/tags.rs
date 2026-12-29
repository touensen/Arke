// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: tags on files and folders (#312): the marks every view draws of them, the list in
//! the corner, sticking one on item after item, the menu's "Tags", searching by tag, and what
//! becomes of them as items are moved, copied and deleted here and by other programs.

use std::collections::{BTreeMap, HashMap};

use arke_core::tags::{TagColor, TagId, merged};
use gpui::{Focusable as _, Modifiers, MouseButton, point, px};

use super::kit::change as change_settings;
use super::tab_drag::{move_to, release_at, start_row_drag};
use super::*;
use crate::explorer::{FocusSearch, ViewMode, drawn};
use crate::settings::SettingsStore;
use crate::shell::{FileId, Mark, Whereabouts};
use crate::tags::{TagStore, look};

const DIR: &str = r"C:\shelf";

/// What the fake shell keeps with items, and the numbers it knows them by.
#[derive(Default)]
pub(super) struct OnItems {
    kept: HashMap<PathBuf, Vec<Mark>>,
    numbers: HashMap<PathBuf, FileId>,
    whereabouts: HashMap<FileId, Whereabouts>,
    /// The items asked for what is kept with them, in order.
    asked: Vec<PathBuf>,
    /// Each answer to that waits for a word on it, until it is closed.
    gate: Option<flume::Receiver<()>>,
}

impl OnItems {
    pub(super) fn ask(&mut self, path: &Path) -> (Vec<Mark>, Option<flume::Receiver<()>>) {
        self.asked.push(path.to_path_buf());
        (self.kept(path), self.gate.clone())
    }

    pub(super) fn kept(&self, path: &Path) -> Vec<Mark> {
        self.kept.get(path).cloned().unwrap_or_default()
    }

    pub(super) fn keep(&mut self, path: &Path, now: &[Mark], ours: &dyn Fn(&str) -> bool) {
        let marks = merged(&self.kept(path), now, ours);
        self.kept.insert(path.to_path_buf(), marks);
    }

    pub(super) fn number(&self, path: &Path) -> Option<FileId> {
        self.numbers.get(path).copied()
    }

    pub(super) fn locate(&self, id: FileId) -> Whereabouts {
        let at = self.whereabouts.get(&id);
        at.cloned().unwrap_or(Whereabouts::Unknown)
    }
}

const fn number(item: u128) -> FileId {
    FileId { volume: 1, item }
}

fn mark(name: &str) -> Mark {
    Mark {
        name: name.to_owned(),
        color: Some(TagColor::SET[4]),
    }
}

/// `C:\shelf` with two folders and three files; one folder has more below it.
fn shelf() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        DIR,
        vec![
            dir("box"),
            dir("empty"),
            file("a.txt", 1),
            file("b.txt", 1),
            file("c.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\shelf\box", vec![dir("deep"), file("x.txt", 1)]);
    fs.insert_dir(r"C:\shelf\box\deep", vec![file("y.txt", 1)]);
    fs.insert_dir(r"C:\shelf\empty", vec![]);
    fs
}

/// The shelf in Details.
fn open(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let (view, cx) = setup(cx, shelf(), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    (view, cx)
}

fn on_disk(fs: &Arc<FakeFs>, shell: &Arc<FakeShell>) -> crate::tags::Disk {
    let (fs, shell) = (Arc::clone(fs), Arc::clone(shell));
    (fs, shell)
}

/// The shelf with a list of tags that reads and writes the items themselves.
fn open_on_disk(
    cx: &mut TestAppContext,
    fs: Arc<FakeFs>,
    shell: Arc<FakeShell>,
) -> (Entity<Explorer>, &mut VisualTestContext) {
    let disk = on_disk(&fs, &shell);
    cx.update(|cx| TagStore::init(None, Some(disk), cx));
    let (view, cx) = setup(cx, fs, shell, DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    (view, cx)
}

fn at(path: &str) -> PathBuf {
    if path.is_empty() {
        return PathBuf::from(DIR);
    }
    Path::new(DIR).join(path)
}

/// Makes the tag `name`.
fn make(cx: &mut VisualTestContext, name: &str) -> TagId {
    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| store.make_tag(name, None, cx).unwrap())
    })
}

/// Puts `tag` on `paths`, below the shelf.
fn put(cx: &mut VisualTestContext, tag: TagId, paths: &[&str]) {
    let paths: Vec<PathBuf> = paths.iter().map(|path| at(path)).collect();
    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| store.set(&paths, tag, true, cx));
    });
    cx.run_until_parked();
}

/// The names of the tags of the item at `path`.
fn tags_of(cx: &mut VisualTestContext, path: &Path) -> Vec<String> {
    cx.update(|_, cx| {
        let known = crate::tags::tags(cx);
        let store = TagStore::global(cx).read(cx);
        let has = store.items().of(&arke_core::path::key(path));
        has.iter()
            .filter_map(|id| known.iter().find(|tag| tag.id == *id))
            .map(|tag| tag.name.clone())
            .collect()
    })
}

fn wait_tags(cx: &mut VisualTestContext, path: &Path, want: &[&str]) {
    let what = format!("{} has {want:?}", path.display());
    wait_screen(cx, &what, |cx| tags_of(cx, path) == want);
}

fn tag_names(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        let tags = crate::tags::tags(cx);
        tags.into_iter().map(|tag| tag.name).collect()
    })
}

/// How many items below the shelf count as tagged with `tag`.
fn count(cx: &mut VisualTestContext, tag: TagId) -> usize {
    cx.update(|_, cx| {
        let store = TagStore::global(cx).read(cx);
        store
            .items()
            .count_in(&arke_core::path::key(&at("")), &[tag])
    })
}

/// Draws until the items show just this of tags: "Tags: Work", "holds 2", "faded".
fn draws(cx: &mut VisualTestContext, want: &[(&str, &[&str])]) {
    let want: BTreeMap<String, Vec<String>> = want
        .iter()
        .map(|(name, marks)| {
            let marks = marks.iter().map(ToString::to_string).collect();
            ((*name).to_owned(), marks)
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        drawn::take();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let mut got: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, marks) in drawn::take() {
            let ours = marks.into_iter().filter_map(|mark| match mark.as_str() {
                "faded for tags" => Some("faded".to_owned()),
                other if other.starts_with("Tags: ") || other.starts_with("holds ") => Some(mark),
                _ => None,
            });
            let ours: Vec<String> = ours.collect();
            if !ours.is_empty() {
                got.insert(name, ours);
            }
        }
        if got == want {
            return;
        }
        assert!(Instant::now() < deadline, "drew {got:?}, not {want:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The rows of the list in the corner, as a screen reader reads them, and which are pinned.
fn listed(cx: &mut VisualTestContext) -> Vec<(String, bool)> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|node| {
            node.role() == "ListBoxOption"
                && node.json()["element_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("tag-row"))
        })
        .map(|node| (node.label().to_owned(), node.selected() == Some(true)))
        .collect()
}

/// Whether a button with this name is shown.
fn button(cx: &mut VisualTestContext, name: &str) -> bool {
    screen::connect(cx);
    let labels = screen::Screen::read(cx).labels("Button");
    labels.iter().any(|label| label == name)
}

fn notice(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> Option<String> {
    view.update(cx, |v, _| v.notice.text.clone())
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_view_shows_an_items_tags(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    draws(cx, &[]);
    let (work, later) = (make(cx, "Work"), make(cx, "Later"));
    put(cx, work, &["a.txt", "box"]);
    put(cx, later, &["a.txt"]);
    let marked: [(&str, &[&str]); 2] =
        [("a.txt", &["Tags: Work, Later"]), ("box", &["Tags: Work"])];
    draws(cx, &marked);
    for mode in [
        ViewMode::List,
        ViewMode::Icons,
        ViewMode::Photos,
        ViewMode::Columns,
    ] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        cx.run_until_parked();
        draws(cx, &marked);
    }
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Details, cx));
    cx.run_until_parked();
    // Read out with the item's name.
    screen::connect(cx);
    let told = screen::Screen::read(cx)
        .nodes()
        .any(|node| node.label().contains("a.txt") && node.label().contains("Tags: Work, Later"));
    assert!(told, "a screen reader is told");
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("txt");
    wait_until(cx, &view, "the hits", |v| {
        final_hits(v).iter().any(|hit| hit.ends_with("a.txt"))
    });
    draws(cx, &marked[..1]);
    cx.simulate_keystrokes("escape escape");
    // Turned off nothing is drawn, and nothing is lost.
    change_settings(cx, |s| s.tags_on = false);
    draws(cx, &[]);
    change_settings(cx, |s| s.tags_on = true);
    draws(cx, &marked);
}

/// On a tile the name stands in the middle whether or not the item is tagged, and the bookmark
/// right before its letters, also where the name takes two lines.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_tag_leaves_a_tiles_name_in_the_middle(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let long = "contract draft of the garden.txt";
    fs.insert_dir(DIR, vec![file("a.txt", 1), file(long, 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Icons, cx));
    draws(cx, &[]);
    let places = |cx: &mut VisualTestContext| {
        ["name:a.txt", "name:contract draft of the garden.txt"]
            .map(|name| cx.debug_bounds(name).expect("drawn"))
    };
    let bare = places(cx);
    let (work, later) = (make(cx, "Work"), make(cx, "Later"));
    put(cx, work, &["a.txt", long]);
    draws(cx, &[("a.txt", &["Tags: Work"]), (long, &["Tags: Work"])]);
    let tagged = places(cx);
    for (bare, tagged) in bare.iter().zip(&tagged) {
        assert_eq!(bare.center().x, tagged.center().x);
        assert_eq!(bare.size.width, tagged.size.width);
    }
    let one = cx.debug_bounds("tile-tag:a.txt").expect("drawn");
    let wrapped = cx
        .debug_bounds("tile-tag:contract draft of the garden.txt")
        .expect("drawn");
    assert!(one.left() > tagged[0].left() + px(10.), "by the letters");
    assert!(one.right() < tagged[0].center().x, "before them");
    let tile = cx.debug_bounds("tile-1").expect("drawn");
    assert!(wrapped.left() >= tile.left(), "within the tile");

    // The count of the others goes below the bookmark, and still fits the tile.
    put(cx, later, &["a.txt"]);
    draws(
        cx,
        &[("a.txt", &["Tags: Work, Later"]), (long, &["Tags: Work"])],
    );
    let two = cx.debug_bounds("tile-tag:a.txt").expect("drawn");
    assert!(two.size.height > one.size.height);
    let tile = cx.debug_bounds("tile-0").expect("drawn");
    assert!(two.bottom() <= tile.bottom(), "{two:?} in {tile:?}");
}

/// The List view's columns are as wide as a name and the tags after it, so a short name with
/// several tags isn't cut off for them.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_list_view_makes_room_for_the_tags(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::List, cx));
    change_settings(cx, |s| s.tag_names = true);
    draws(cx, &[]);
    let column = |cx: &mut VisualTestContext| {
        cx.debug_bounds("list-column-0")
            .expect("the first column")
            .size
            .width
    };
    let bare = column(cx);
    for name in ["Work in progress", "Later this week", "Important"] {
        let tag = make(cx, name);
        put(cx, tag, &["a.txt"]);
    }
    draws(
        cx,
        &[(
            "a.txt",
            &["Tags: Work in progress, Later this week, Important"],
        )],
    );
    let tagged = column(cx);
    assert!(tagged > bare + px(100.), "{bare:?}, then {tagged:?}");
    // Turned off, the room goes with them.
    change_settings(cx, |s| s.tags_on = false);
    draws(cx, &[]);
    assert_eq!(column(cx), bare);
}

/// The column view's upper levels show them as well.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_columns_beside_the_folder_show_tags(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let work = make(cx, "Work");
    put(cx, work, &["a.txt", r"box\x.txt"]);
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Columns, cx));
    view.update(cx, |v, cx| v.navigate(at("box"), NavKind::New, cx));
    wait_until(cx, &view, "load", loaded(r"C:\shelf\box"));
    wait_until(cx, &view, "the column beside it", |v| {
        v.parent_column_names().len() == 5
    });
    draws(
        cx,
        &[("a.txt", &["Tags: Work"]), ("x.txt", &["Tags: Work"])],
    );
}

/// A tag pinned keeps what has it lit: the others fade, folders with some below them say how
/// many, and the scrollbar shows where they are.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_tag_lights_what_has_it(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let (work, later) = (make(cx, "Work"), make(cx, "Later"));
    put(cx, work, &["a.txt", r"box\x.txt", r"box\deep\y.txt"]);
    put(cx, later, &["c.txt"]);
    click_drawn(cx, "tag-pile");
    assert_eq!(
        listed(cx),
        [
            ("Work, 3 items".to_owned(), false),
            ("Later, 1 item".to_owned(), false)
        ]
    );
    click_drawn(cx, "tag-row-0");
    assert!(listed(cx)[0].1, "pinned");
    // Out of the way: the pointer on the row would light it too.
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_move(point(px(300.), px(500.)), None, Modifiers::none());
    draws(
        cx,
        &[
            ("a.txt", &["Tags: Work"]),
            ("b.txt", &["faded"]),
            ("box", &["holds 2"]),
            ("c.txt", &["Tags: Later", "faded"]),
            ("empty", &["faded"]),
        ],
    );
    wait_until(cx, &view, "the places", |v| v.lit_places() == [0, 2]);
    assert!(button(cx, &tn!("tag.list_all", 3)));

    // Any of several pinned is enough.
    click_drawn(cx, "tag-pile");
    click_drawn(cx, "tag-row-1");
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_move(point(px(300.), px(500.)), None, Modifiers::none());
    draws(
        cx,
        &[
            ("a.txt", &["Tags: Work"]),
            ("b.txt", &["faded"]),
            ("box", &["holds 2"]),
            ("c.txt", &["Tags: Later"]),
            ("empty", &["faded"]),
        ],
    );
    wait_until(cx, &view, "the places", |v| v.lit_places() == [0, 2, 4]);

    // They go along into a folder.
    view.update(cx, |v, cx| v.navigate(at("box"), NavKind::New, cx));
    wait_until(cx, &view, "load", loaded(r"C:\shelf\box"));
    draws(cx, &[("deep", &["holds 1"]), ("x.txt", &["Tags: Work"])]);

    click_drawn(cx, "tag-unpin");
    draws(cx, &[("x.txt", &["Tags: Work"])]);
    wait_until(cx, &view, "no places", |v| v.lit_places().is_empty());
}

/// Resting on the pile opens the list, resting on a tag there lights it, and leaving both puts
/// everything back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_pointer_opens_the_list_and_lights_a_tag(cx: &mut TestAppContext) {
    let (_view, cx) = open(cx);
    let work = make(cx, "Work");
    put(cx, work, &["a.txt"]);
    let pile = cx.debug_bounds("tag-pile").expect("the pile").center();
    cx.simulate_mouse_move(pile, None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_millis(50));
    cx.run_until_parked();
    assert!(cx.debug_bounds("tag-list").is_none(), "not in passing");
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    let row = cx.debug_bounds("tag-row-0").expect("the list opened");
    cx.simulate_mouse_move(row.center(), None, Modifiers::none());
    cx.run_until_parked();
    draws(
        cx,
        &[
            ("a.txt", &["Tags: Work"]),
            ("b.txt", &["faded"]),
            ("box", &["faded"]),
            ("c.txt", &["faded"]),
            ("empty", &["faded"]),
        ],
    );
    cx.simulate_mouse_move(point(px(300.), px(500.)), None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    draws(cx, &[("a.txt", &["Tags: Work"])]);
    assert!(listed(cx).is_empty(), "the list went");
}

/// #2934: a tag lit by resting on it goes out as the pane goes elsewhere: the mark it was on is
/// gone, and nothing says that the pointer left it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_tag_rested_on_goes_out_with_its_folder(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let work = make(cx, "Work");
    put(cx, work, &["box"]);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let mark = cx.debug_bounds("tag-mark-0").expect("the mark");
    cx.simulate_mouse_move(mark.center(), None, Modifiers::none());
    draws(
        cx,
        &[
            ("a.txt", &["faded"]),
            ("b.txt", &["faded"]),
            ("box", &["Tags: Work"]),
            ("c.txt", &["faded"]),
            ("empty", &["faded"]),
        ],
    );
    view.update(cx, |v, cx| v.navigate(at("box"), NavKind::New, cx));
    wait_until(cx, &view, "load", loaded(r"C:\shelf\box"));
    draws(cx, &[]);
}

/// Everything in the list from the keyboard: a tag is made by typing its name, found, pinned,
/// renamed, moved and deleted, which can be undone.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_list_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, cx| view.update(cx, |v, cx| v.hold_tag_list(window, cx)));
    cx.run_until_parked();
    cx.simulate_input("Work");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("  Later  ");
    cx.simulate_keystrokes("enter");
    assert_eq!(tag_names(cx), ["Work", "Later"]);
    // The same name again finds the one there is, and pins it.
    cx.simulate_input("work");
    cx.simulate_keystrokes("enter");
    assert_eq!(tag_names(cx), ["Work", "Later"]);
    assert_eq!(listed(cx), [("Work, 0 items".to_owned(), true)]);
    cx.simulate_keystrokes("enter escape");
    assert_eq!(listed(cx).len(), 2, "all of them again");
    assert!(listed(cx).iter().all(|(_, pinned)| !pinned));

    // The second one goes first, and gets another name; a name taken is refused.
    cx.simulate_keystrokes("down down alt-shift-up");
    assert_eq!(tag_names(cx), ["Later", "Work"]);
    cx.simulate_keystrokes("f2");
    cx.simulate_input("Work");
    cx.simulate_keystrokes("enter");
    assert_eq!(tag_names(cx), ["Later", "Work"]);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Soon");
    cx.simulate_keystrokes("enter");
    assert_eq!(tag_names(cx), ["Soon", "Work"]);

    let work = make(cx, "Work");
    put(cx, work, &["a.txt", "b.txt"]);
    cx.simulate_input("work");
    cx.simulate_keystrokes("f2");
    press_as(cx, "Button", &tn!("tag.delete_on", 2));
    assert_eq!(tag_names(cx), ["Soon"]);
    assert_eq!(count(cx, work), 0);
    let told = t!("tag.deleted", name = "Work").into_owned();
    assert_eq!(notice(cx, &view), Some(told));
    cx.simulate_keystrokes("escape escape");
    cx.simulate_keystrokes("ctrl-z");
    wait_screen(cx, "the tag is back", |cx| {
        tag_names(cx) == ["Soon", "Work"]
    });
    assert_eq!(count(cx, work), 2);
    cx.simulate_keystrokes("ctrl-y");
    wait_screen(cx, "and gone again", |cx| tag_names(cx) == ["Soon"]);
}

/// The pointer carries a tag: a click puts it on an item or takes it off, a stroke over several
/// does it to all of them, a double click still opens a folder, and it is one step to undo.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_tag_is_stuck_on_item_after_item(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let work = make(cx, "Work");
    put(cx, work, &["c.txt"]);
    click_drawn(cx, "tag-pile");
    let row = cx.debug_bounds("tag-row-0").expect("the tag's row");
    cx.simulate_click(row.center(), Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: row.center(),
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: row.center(),
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("tag-sticking").is_some(), "it is carried");
    assert!(!button(cx, &t!("tag.unpin", tag = "Work")), "not pinned");

    let a = name_at(cx, "name:a.txt");
    let b = name_at(cx, "name:b.txt");
    let c = name_at(cx, "name:c.txt");
    cx.simulate_mouse_down(a, MouseButton::Left, Modifiers::none());
    move_to(cx, b);
    move_to(cx, c);
    cx.simulate_mouse_up(c, MouseButton::Left, Modifiers::none());
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert_eq!(tags_of(cx, &at(name)), ["Work"], "{name}");
    }
    cx.simulate_click(b, Modifiers::none());
    assert!(tags_of(cx, &at("b.txt")).is_empty(), "taken off");
    assert!(selected_names_of(cx, &view).is_empty(), "nothing selected");

    // Into a folder, which ends up as it was; the tag goes along.
    let folder = name_at(cx, "name:box");
    cx.simulate_click(folder, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: folder,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: folder,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    wait_until(cx, &view, "in the folder", loaded(r"C:\shelf\box"));
    assert!(tags_of(cx, &at("box")).is_empty());
    let x = name_at(cx, "name:x.txt");
    cx.simulate_click(x, Modifiers::none());
    assert_eq!(tags_of(cx, &at(r"box\x.txt")), ["Work"]);

    // Only what is different counts: a.txt and x.txt.
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("tag-sticking").is_none());
    let told = tn!("tag.stuck", 2, tag = "Work").into_owned();
    assert_eq!(notice(cx, &view), Some(told));
    cx.simulate_keystrokes("ctrl-z");
    wait_tags(cx, &at("a.txt"), &[]);
    assert!(tags_of(cx, &at(r"box\x.txt")).is_empty());
    assert_eq!(tags_of(cx, &at("c.txt")), ["Work"], "it had it before");
    cx.simulate_keystrokes("ctrl-y");
    wait_tags(cx, &at("a.txt"), &["Work"]);
}

fn selected_names_of(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> Vec<String> {
    view.update(cx, |v, _| selected_names(v))
}

/// With the keyboard Space sticks the tag on what is selected, and the arrows go on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn space_sticks_the_tag_carried(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let work = make(cx, "Work");
    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| store.start_sticking(work, cx));
    });
    cx.simulate_keystrokes("down down down space down space");
    assert_eq!(tags_of(cx, &at("a.txt")), ["Work"]);
    assert_eq!(tags_of(cx, &at("b.txt")), ["Work"]);
    cx.simulate_keystrokes("space");
    assert!(tags_of(cx, &at("b.txt")).is_empty(), "taken off again");
    // A right click lets go of it, and opens no menu.
    right_click(&view, cx, Some(2));
    assert!(menu_labels(&view, cx).is_none());
    assert!(cx.debug_bounds("tag-sticking").is_none());
}

/// A tag is dragged from the list onto an item, and items onto the pile and a tag in the list
/// that opens there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tags_and_items_are_dragged_to_each_other(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    make(cx, "Work");
    make(cx, "Later");
    click_drawn(cx, "tag-pile");
    let from = cx.debug_bounds("tag-row-1").expect("Later").center();
    let to = name_at(cx, "name:b.txt");
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    move_to(cx, from - point(px(12.), px(0.)));
    cx.update(|_, cx| assert!(cx.has_active_drag(), "the tag is dragged"));
    move_to(cx, to);
    assert_eq!(cx.debug_bounds("tag-list"), None, "out of the way");
    assert!(cx.debug_bounds("tag-list-aside").is_some(), "but in sight");
    release_at(cx, to, Modifiers::none());
    assert_eq!(tags_of(cx, &at("b.txt")), ["Later"]);
    assert_eq!(
        cx.debug_bounds("tag-list-aside"),
        None,
        "gone with the drag"
    );

    start_row_drag(cx, &view, 2);
    let pile = cx.debug_bounds("tag-pile").expect("the pile").center();
    move_to(cx, pile);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    let row = cx.debug_bounds("tag-row-0").expect("the list opened");
    release_at(cx, row.center(), Modifiers::none());
    assert_eq!(tags_of(cx, &at("a.txt")), ["Work"]);
    let told = tn!("tag.stuck", 1, tag = "Work").into_owned();
    assert_eq!(notice(cx, &view), Some(told));
}

/// The menu's "Tags": typing finds a tag or makes one, Enter puts it on the items, and the menu
/// stays for the next.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_menu_puts_tags_on_items(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    make(cx, "Work");
    let row = format!("{} ›", t!("tag.list"));
    let level = |cx: &mut VisualTestContext| {
        view.update(cx, |v, _| {
            let menu = v.context_menu.open.as_ref();
            menu.map_or_else(Default::default, |m| (m.depth(), m.labels_at(1)))
        })
    };
    right_click(&view, cx, Some(2));
    assert!(menu_labels(&view, cx).is_some_and(|rows| rows.contains(&row)));
    super::popup_menus::highlight_row(cx, &t!("tag.list"));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(level(cx), (1, vec!["Work".to_owned()]));

    // A letter goes into the box, not to the row it is the access key of.
    cx.simulate_input("La");
    assert_eq!(
        level(cx).1,
        [t!("tag.make", name = "La").into_owned()],
        "nothing is called that"
    );
    cx.simulate_input("ter");
    cx.simulate_keystrokes("enter");
    assert_eq!(level(cx).1, ["Work", "Later"], "made, and the box is empty");
    assert_eq!(tags_of(cx, &at("a.txt")), ["Later"]);
    // Enter takes the tag of that name, whatever its case; part of a name makes a new one.
    cx.simulate_input("work");
    cx.simulate_keystrokes("enter");
    assert_eq!(tags_of(cx, &at("a.txt")), ["Later", "Work"]);
    cx.simulate_keystrokes("enter");
    assert_eq!(tags_of(cx, &at("a.txt")), ["Later"], "off again");

    // Esc clears what is typed, then leaves the submenu, then the menu.
    cx.simulate_input("zz");
    cx.simulate_keystrokes("escape");
    assert_eq!(level(cx).1.len(), 2);
    cx.simulate_keystrokes("escape");
    assert_eq!(level(cx).0, 0, "only the menu");
    cx.simulate_keystrokes("escape");
    assert!(menu_labels(&view, cx).is_none());

    // Each was a step of its own.
    cx.simulate_keystrokes("ctrl-z");
    wait_tags(cx, &at("a.txt"), &["Later", "Work"]);

    // Turned off, the row is gone.
    change_settings(cx, |s| s.tags_on = false);
    right_click(&view, cx, Some(2));
    assert!(menu_labels(&view, cx).is_some_and(|rows| !rows.contains(&row)));
}

/// Tags are turned off and on again from the row at the bottom; what has them stays.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_status_rows_menu_turns_tags_off_and_on(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let work = make(cx, "Work");
    put(cx, work, &["a.txt"]);
    let press = |cx: &mut VisualTestContext| {
        let row = cx.debug_bounds("status-row").expect("the status row");
        let at = point(row.left() + px(40.), row.center().y);
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    };
    press(cx);
    assert_eq!(
        menu_labels(&view, cx),
        Some(vec![t!("tag.turn_off").into_owned()])
    );
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(!settings(cx).tags_on);
    assert!(cx.debug_bounds("tag-pile").is_none());
    draws(cx, &[]);
    assert_eq!(notice(cx, &view), Some(t!("tag.turned_off").into_owned()));
    press(cx);
    assert_eq!(
        menu_labels(&view, cx),
        Some(vec![t!("tag.turn_on").into_owned()])
    );
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(settings(cx).tags_on);
    draws(cx, &[("a.txt", &["Tags: Work"])]);
}

/// Without the row at the bottom the pile stays where it was, clear of every file; what doesn't
/// fit in that strip has a thin row, for as long as it is there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_pile_stays_without_the_status_row(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let files = (0..200).map(|n| file(&format!("{n:03}.jpg"), 1)).collect();
    fs.insert_dir(DIR, files);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    make(cx, "Work");
    let settle = |cx: &mut VisualTestContext| {
        for _ in 0..4 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    settle(cx);
    let with_row = cx.debug_bounds("tag-pile").expect("the pile");
    let short = view.update(cx, |v, _| v.list_bounds_for_test());
    change_settings(cx, |s| s.status_chip = false);
    settle(cx);
    let pile = cx.debug_bounds("tag-pile").expect("the pile");
    assert_eq!(pile, with_row, "where it was");
    let tall = view.update(cx, |v, _| v.list_bounds_for_test());
    assert!(
        tall.bottom() > short.bottom() + px(20.),
        "the list has the row's room"
    );

    // No file is under it, in the views that go down.
    for (mode, item) in [
        (ViewMode::Details, "row"),
        (ViewMode::Icons, "tile"),
        (ViewMode::Photos, "photo"),
    ] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        for width in [1200., 1130., 1060., 990.] {
            cx.simulate_resize(gpui::size(px(width), px(800.)));
            settle(cx);
            let corner = cx.debug_bounds("tag-corner-alone").expect("the corner");
            let mut seen = 0;
            for ix in 0..200 {
                let name: &'static str = format!("{item}-{ix}").leak();
                if let Some(file) = cx.debug_bounds(name) {
                    seen += 1;
                    assert!(!file.intersects(&corner), "{mode:?} {width}: {name}");
                }
            }
            assert!(seen > 3, "{mode:?}: {seen}");
            let list = view.update(cx, |v, _| v.list_bounds_for_test());
            assert!(corner.top() < list.bottom(), "beside the files");
        }
    }

    // The List view runs on sideways below it: there it has a row of its own.
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let own_row = |cx: &mut VisualTestContext| {
        settle(cx);
        let corner = cx.debug_bounds("tag-corner-alone").expect("the corner");
        let list = view.update(cx, |v, _| v.list_bounds_for_test());
        corner.top() >= list.bottom()
    };
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::List, cx));
    assert!(own_row(cx));
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Details, cx));
    assert!(!own_row(cx));

    // So have a pinned tag and its buttons, and only while it is pinned.
    click_drawn(cx, "tag-pile");
    click_drawn(cx, "tag-row-0");
    cx.simulate_keystrokes("escape");
    assert!(own_row(cx));
    click_drawn(cx, "tag-unpin");
    assert!(!own_row(cx));

    // Columns wider than the pane scroll through that strip.
    cx.simulate_resize(gpui::size(px(420.), px(800.)));
    assert!(own_row(cx));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    assert!(!own_row(cx));

    // Its menu turns tags off, and then nothing is left there.
    let at = cx.debug_bounds("tag-pile").expect("the pile").center();
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        menu_labels(&view, cx),
        Some(vec![t!("tag.turn_off").into_owned()])
    );
    cx.simulate_keystrokes("down enter");
    settle(cx);
    assert!(cx.debug_bounds("tag-corner-alone").is_none());
}

/// `tag:` in the search box, in the folder and below it, with other terms, and what is pinned
/// listed from the corner; clearing the box goes back to it pinned.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
#[expect(
    clippy::print_stderr,
    reason = "what each search finds is said, for when one never finds what it should"
)]
fn items_are_searched_by_tag(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let (work, later) = (make(cx, "Work"), make(cx, "Later on"));
    put(cx, work, &["a.txt", "box", r"box\x.txt", r"box\deep\y.txt"]);
    put(cx, later, &["b.txt", r"box\x.txt"]);
    let hits = |cx: &mut VisualTestContext, query: &str, want: &[&str]| {
        cx.dispatch_action(FocusSearch);
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(query);
        let want: Vec<String> = want.iter().map(ToString::to_string).collect();
        let seen = std::cell::RefCell::new(Vec::new());
        wait_until_ticking(cx, &view, query, |v| {
            let mut hits = final_hits(v);
            hits.sort();
            if *seen.borrow() != hits {
                eprintln!("{query}: {hits:?}");
                seen.replace(hits.clone());
            }
            hits == want
        });
    };
    hits(
        cx,
        "tag:work",
        &["a.txt", "box", r"box\deep\y.txt", r"box\x.txt"],
    );
    // A name with a space in it, any of several names; one after the other, all of them.
    hits(cx, r#"tag:"later on""#, &["b.txt", r"box\x.txt"]);
    hits(
        cx,
        r#"tag:work,"later on""#,
        &["a.txt", "b.txt", "box", r"box\deep\y.txt", r"box\x.txt"],
    );
    hits(cx, r#"tag:work,"later on" b"#, &["b.txt", "box"]);
    hits(cx, r#"tag:work tag:"later on""#, &[r"box\x.txt"]);
    hits(cx, "tag:work y", &[r"box\deep\y.txt"]);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_keystrokes("backspace escape escape");

    click_drawn(cx, "tag-pile");
    click_drawn(cx, "tag-row-1");
    cx.simulate_keystrokes("escape");
    press_as(cx, "Button", &tn!("tag.list_all", 2));
    wait_until_ticking(cx, &view, "listed", |v| {
        let mut hits = final_hits(v);
        hits.sort();
        hits == [r"C:\shelf\b.txt", r"C:\shelf\box\x.txt"]
    });
    // One of them loses it: it leaves the results.
    cx.update(|_, cx| {
        let store = TagStore::global(cx);
        store.update(cx, |store, cx| store.set(&[at("b.txt")], later, false, cx));
    });
    wait_until_ticking(cx, &view, "searched again", |v| {
        final_hits(v) == [r"C:\shelf\box\x.txt"]
    });
    cx.dispatch_action(FocusSearch);
    cx.simulate_keystrokes("ctrl-a backspace escape");
    cx.run_until_parked();
    assert!(
        button(cx, &t!("tag.unpin", tag = "Later on")),
        "still pinned"
    );
    assert!(view.read_with(cx, |v, _| !v.search.mode), "and the folder");
}

/// "List all" finds what was tagged in other folders too, also from one that has none (#312), and
/// says how many weren't there: on a drive taken out, or a server that doesn't answer.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn whatever_has_the_tag_is_listed_from_any_folder(cx: &mut TestAppContext) {
    let fs = shelf();
    fs.insert_dir(r"C:\other", vec![file("w.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let work = make(cx, "Work");
    put(cx, work, &[r"C:\other\w.txt", r"E:\w.txt", r"E:\box\v.txt"]);
    click_drawn(cx, "tag-pile");
    assert_eq!(
        listed(cx),
        [("Work, 0 items".to_owned(), false)],
        "the number in the list is of this folder"
    );
    click_drawn(cx, "tag-row-0");
    cx.simulate_keystrokes("escape");
    press_as(cx, "Button", &tn!("tag.list_all", 3));
    wait_until_ticking(cx, &view, "listed", |v| {
        final_hits(v) == [r"C:\other\w.txt"]
    });
    let said = |cx: &mut VisualTestContext| view.update(cx, |v, cx| v.info_parts(cx));
    assert!(said(cx).contains(&tn!("tag.missing", 2).into_owned()));
    // Of those with another name nothing is said.
    view.update_in(cx, Explorer::keep_filter_focus);
    cx.simulate_input("w");
    wait_until_ticking(cx, &view, "narrowed", |v| {
        v.search.results.as_ref().is_some_and(|r| r.missing == 1)
    });
    assert!(said(cx).contains(&tn!("tag.missing", 1).into_owned()));
}

/// The Info list of the preview names them.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_preview_names_the_tags(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let work = make(cx, "Work");
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    let a = name_at(cx, "name:a.txt");
    cx.simulate_click(a, Modifiers::none());
    wait_screen(cx, "previewed", |cx| {
        preview_info::info_value(cx, &t!("col.type")).is_some()
    });
    assert_eq!(preview_info::info_value(cx, &t!("tag.list")), None);
    put(cx, work, &["a.txt"]);
    wait_screen(cx, "the tag is listed", |cx| {
        preview_info::info_value(cx, &t!("tag.list")) == Some("Work".to_owned())
    });
}

/// Renamed, deleted and copied here, items keep their tags; undone they are where they were.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tags_follow_what_is_done_to_items(cx: &mut TestAppContext) {
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = open_on_disk(cx, fs, Arc::clone(&shell));
    let work = make(cx, "Work");
    put(cx, work, &["a.txt", "b.txt", r"box\x.txt"]);
    // Kept with the items as well.
    wait_shell_in(cx, "kept with the item", || {
        shell.on_items.lock().kept(&at("a.txt")).len() == 1
    });

    let a = name_at(cx, "name:a.txt");
    cx.simulate_click(a, Modifiers::none());
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input("new.txt");
    cx.simulate_keystrokes("enter");
    wait_tags(cx, &at("new.txt"), &["Work"]);
    assert!(tags_of(cx, &at("a.txt")).is_empty());
    wait_until(cx, &view, "renamed", |v| {
        view_names(v).contains(&"new.txt".to_owned())
    });

    // A folder deleted takes what is in it along, and brings it back.
    let folder = name_at(cx, "name:box");
    cx.simulate_click(folder, Modifiers::none());
    cx.simulate_keystrokes("delete");
    wait_screen(cx, "deleted", |cx| count(cx, work) == 2);
    cx.simulate_keystrokes("ctrl-z");
    wait_screen(cx, "back", |cx| count(cx, work) == 3);

    let b = name_at(cx, "name:b.txt");
    cx.simulate_click(b, Modifiers::none());
    cx.simulate_keystrokes("ctrl-c");
    wait_shell_in(cx, "on the clipboard", || shell.clipboard().is_some());
    view.update(cx, |v, cx| v.navigate(at("empty"), NavKind::New, cx));
    wait_until(cx, &view, "load", loaded(r"C:\shelf\empty"));
    cx.simulate_keystrokes("ctrl-v");
    wait_tags(cx, &at(r"empty\b.txt"), &["Work"]);
    assert_eq!(tags_of(cx, &at("b.txt")), ["Work"]);
}

/// Items other programs moved, deleted, brought back and copied here.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tags_follow_what_other_programs_do(cx: &mut TestAppContext) {
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    let numbers = [("a.txt", 1), ("b.txt", 2), (r"box\x.txt", 3)];
    for (path, item) in numbers {
        let mut on_items = shell.on_items.lock();
        on_items.numbers.insert(at(path), number(item));
    }
    let (view, cx) = open_on_disk(cx, Arc::clone(&fs), Arc::clone(&shell));
    let work = make(cx, "Work");
    put(cx, work, &["a.txt", "b.txt", r"box\x.txt"]);
    let knows = |cx: &mut VisualTestContext, path: &str| {
        cx.update(|_, cx| {
            let store = TagStore::global(cx).read(cx);
            let item = store.items().get(&arke_core::path::key(&at(path)));
            item.is_some_and(|item| item.file.is_some())
        })
    };
    wait_screen(cx, "their numbers", |cx| {
        numbers.iter().all(|(path, _)| knows(cx, path))
    });
    let shelf_dir = Path::new(DIR);
    wait_watcher(&fs, shelf_dir);

    // Moved within the drive.
    let there = PathBuf::from(r"C:\other\a renamed.txt");
    let found = |id, whereabouts| {
        let mut on_items = shell.on_items.lock();
        on_items.whereabouts.insert(number(id), whereabouts);
    };
    found(1, Whereabouts::At(there.clone()));
    fs.remove(shelf_dir, "a.txt");
    fs.emit_changed(shelf_dir, &["a.txt"]);
    wait_tags(cx, &there, &["Work"]);
    assert!(tags_of(cx, &at("a.txt")).is_empty());

    // Into the Recycle Bin, and out of it.
    found(2, Whereabouts::Recycled);
    fs.remove(shelf_dir, "b.txt");
    fs.emit_changed(shelf_dir, &["b.txt"]);
    wait_screen(cx, "deleted", |cx| count(cx, work) == 1);
    fs.add_file(shelf_dir, "b.txt", 1);
    fs.emit_changed(shelf_dir, &["b.txt"]);
    wait_screen(cx, "brought back", |cx| count(cx, work) == 2);

    // In a folder that isn't shown: noticed as another folder of the drive is.
    found(3, Whereabouts::At(at(r"box\deep\x.txt")));
    fs.remove(&at("box"), "x.txt");
    view.update(cx, |v, cx| v.navigate(at("empty"), NavKind::New, cx));
    wait_tags(cx, &at(r"box\deep\x.txt"), &["Work"]);

    // One that comes with tags of its own, of which one isn't known here.
    view.update(cx, |v, cx| v.navigate(at(""), NavKind::New, cx));
    wait_until(cx, &view, "load", loaded(DIR));
    wait_watcher(&fs, shelf_dir);
    let brought = vec![mark("Work"), mark("Holiday")];
    shell.on_items.lock().kept.insert(at("d.txt"), brought);
    fs.add_file(shelf_dir, "d.txt", 1);
    fs.emit_changed(shelf_dir, &["d.txt"]);
    wait_tags(cx, &at("d.txt"), &["Work", "Holiday"]);
    assert_eq!(tag_names(cx), ["Work", "Holiday"]);
}

/// Where an item is that has another number than the one tagged, or none.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_item_is_told_from_one_that_took_its_name() {
    use crate::tags::Look;
    let fs = shelf();
    let shell = FakeShell::default();
    let a = at("a.txt");
    let looks = |file| look(&*fs, &shell, &a, file);
    // The file system numbers nothing.
    assert_eq!(looks(Some(number(1))), Look::Here);
    shell.on_items.lock().numbers.insert(a.clone(), number(1));
    assert_eq!(looks(Some(number(1))), Look::Here);
    assert_eq!(looks(None), Look::Here);

    // Saved as a new file under the old name; the old one is gone, or a backup beside it.
    shell.on_items.lock().numbers.insert(a.clone(), number(9));
    let went = |to: Whereabouts| {
        let mut on_items = shell.on_items.lock();
        on_items.whereabouts.insert(number(1), to);
    };
    assert_eq!(looks(Some(number(1))), Look::Replaced);
    went(Whereabouts::Gone);
    assert_eq!(looks(Some(number(1))), Look::Replaced);
    went(Whereabouts::At(at("a.txt.bak")));
    assert_eq!(looks(Some(number(1))), Look::Replaced);
    // Moved elsewhere, or deleted, before another one got its name.
    went(Whereabouts::At(at(r"box\a.txt")));
    assert_eq!(looks(Some(number(1))), Look::Moved(at(r"box\a.txt")));
    went(Whereabouts::Recycled);
    assert_eq!(looks(Some(number(1))), Look::Another);

    fs.remove(Path::new(DIR), "a.txt");
    assert_eq!(looks(Some(number(1))), Look::Deleted);
    went(Whereabouts::Gone);
    assert_eq!(looks(Some(number(1))), Look::Deleted);
    went(Whereabouts::Unknown);
    assert_eq!(looks(Some(number(1))), Look::Unknown);
    assert_eq!(looks(None), Look::Unknown);
}

/// The file of that name on another drive, which has the letter now.
const ELSEWHERE: FileId = FileId { volume: 2, item: 5 };

/// Another drive that got the letter of the one the item is on has no item of ours, whatever is
/// at its path there.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_item_of_another_drive_took_no_ones_place() {
    use crate::tags::Look;
    let fs = shelf();
    let shell = FakeShell::default();
    let a = at("a.txt");
    shell.on_items.lock().numbers.insert(a.clone(), ELSEWHERE);
    assert_eq!(look(&*fs, &shell, &a, Some(number(1))), Look::Unknown);
}

/// A tag renamed is renamed in what the items keep, and not in what another drive has at the
/// path of one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn another_drives_items_are_left_alone(cx: &mut TestAppContext) {
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    shell.on_items.lock().numbers.insert(at("a.txt"), number(1));
    let (_view, cx) = open_on_disk(cx, fs, Arc::clone(&shell));
    let work = make(cx, "Work");
    put(cx, work, &["a.txt", "b.txt"]);
    wait_screen(cx, "its number", |cx| {
        cx.update(|_, cx| {
            let store = TagStore::global(cx).read(cx);
            let item = store.items().get(&arke_core::path::key(&at("a.txt")));
            item.is_some_and(|item| item.file.is_some())
        })
    });
    {
        let mut on_items = shell.on_items.lock();
        on_items.numbers.insert(at("a.txt"), ELSEWHERE);
        on_items.kept.remove(&at("a.txt"));
    }
    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| {
            assert!(store.change_tag(work, "Job", TagColor::SET[1], cx));
        });
    });
    // Both were asked for at once, `a.txt` first.
    wait_shell_in(cx, "renamed with the other", || {
        let kept = shell.on_items.lock().kept(&at("b.txt"));
        kept.iter().any(|mark| mark.name == "Job")
    });
    assert!(shell.on_items.lock().kept(&at("a.txt")).is_empty());
}

/// What has which tags is written as it changes, and read again; with the file lost, the items
/// of the folders shown say what they have.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_list_of_tags_is_kept_and_found_again(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tags.jsonl");
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    // The tags are known from the settings, which are read before the list.
    cx.update(|_, cx| {
        let settings = crate::settings::SettingsStore::global(cx);
        settings.update(cx, crate::settings::SettingsStore::mark_loaded);
    });
    let again = |cx: &mut VisualTestContext, path: &Path| {
        let disk = on_disk(&fs, &shell);
        cx.update(|_, cx| TagStore::init(Some(path.to_path_buf()), Some(disk), cx));
    };
    again(cx, &path);
    let work = make(cx, "Work");
    put(cx, work, &["a.txt", r"box\x.txt"]);
    let written = |text: &str| {
        let kept = std::fs::read_to_string(&path).unwrap_or_default();
        kept.contains(text)
    };
    wait_shell_in(cx, "written", || written("x.txt"));
    again(cx, &path);
    wait_tags(cx, &at("a.txt"), &["Work"]);
    assert_eq!(count(cx, work), 2);

    wait_shell_in(cx, "kept with the items", || {
        let on_items = shell.on_items.lock();
        !on_items.kept(&at("a.txt")).is_empty() && !on_items.kept(&at(r"box\x.txt")).is_empty()
    });
    // The list is lost. Not deleted: the stores from before may still write it.
    again(cx, &temp.path().join("lost.jsonl"));
    view.update(cx, |v, cx| v.navigate(at("box"), NavKind::New, cx));
    wait_tags(cx, &at(r"box\x.txt"), &["Work"]);
    view.update(cx, |v, cx| v.navigate(at(""), NavKind::New, cx));
    wait_screen(cx, "a.txt found again from what it keeps", |cx| {
        tags_of(cx, &at("a.txt")) == ["Work"]
    });
}

/// The shelf, its settings read, with the tag "Work" on `a.txt` and `b.txt` in the list at `path`
/// whose last line a power cut cut off. The tag, and what takes it off `b.txt`, are returned.
fn open_with_torn_list<'a>(
    cx: &'a mut TestAppContext,
    path: &Path,
) -> (TagId, crate::tags::TagUndo, &'a mut VisualTestContext) {
    let (_view, cx) = open(cx);
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, SettingsStore::mark_loaded));
    let work = make(cx, "Work");
    let mut items = arke_core::tags::TagItems::default();
    items.set([at("a.txt").as_path(), at("b.txt").as_path()], work, true);
    let list = arke_core::tags::lines_text(items.take_lines());
    std::fs::write(path, format!("{list}{{\"path\":\"C")).unwrap();
    // Put on it before the list is there to be read.
    let undo = cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| {
            store.set(&[at("b.txt")], work, true, cx).unwrap()
        })
    });
    (work, undo, cx)
}

fn read_list(path: &Path) -> arke_core::tags::Read {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    arke_core::tags::TagItems::read(&text)
}

/// A list whose last line was cut off is written anew once, and is a whole one from then on. What
/// was changed before it was read is changed in what it has, not in place of it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_torn_list_is_mended_and_changes_wait_for_it(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tags.jsonl");
    let (_work, undo, cx) = open_with_torn_list(cx, &path);
    let later = make(cx, "Later");
    cx.update(|_, cx| {
        let store = TagStore::init(Some(path.clone()), None, cx);
        store.update(cx, |store, cx| {
            assert!(store.set(&[at("a.txt")], later, true, cx).is_none());
            assert!(store.undo(undo, cx).is_none());
        });
    });
    wait_tags(cx, &at("a.txt"), &["Work", "Later"]);
    assert!(tags_of(cx, &at("b.txt")).is_empty());
    wait_shell_in(cx, "written", || {
        let read = read_list(&path);
        read.items.of(&arke_core::path::key(&at("a.txt"))).len() == 2
            && !read.torn
            && read.unread == 0
    });
}

/// What happened right before Arke quits is in the list.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn quitting_waits_for_the_list(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tags.jsonl");
    let (work, _, cx) = open_with_torn_list(cx, &path);
    cx.update(|_, cx| TagStore::init(Some(path.clone()), None, cx));
    wait_tags(cx, &at("a.txt"), &["Work"]);
    cx.update(|_, cx| {
        // Told by the operation's thread, and not looked at yet.
        crate::tags::Follower::of(cx).undone(
            &crate::shell::Undo::Remove(vec![at("a.txt")]),
            &Ok(crate::shell::OpOutcome::Done),
        );
        TagStore::global(cx).update(cx, |store, cx| {
            store.set(&[at("c.txt")], work, true, cx);
        });
    });
    cx.quit();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let read = read_list(&path);
        let has = |name: &str| !read.items.of(&arke_core::path::key(&at(name))).is_empty();
        if has("c.txt") && !has("a.txt") {
            assert!(has("b.txt"));
            return;
        }
        assert!(Instant::now() < deadline, "not written before it quit");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A file whose dates are all old, as a copy or a program that keeps them leaves it, and which
/// came at `changed`.
fn came(name: &str, changed: SystemTime) -> Entry {
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    Entry::new(name, EntryKind::File, 1, Some(old), 0)
        .with_created(Some(old))
        .with_changed(Some(changed))
}

/// The folder `path`, which has the number `item`, with `entries` that all say they are tagged
/// with "Work".
fn put_in(fs: &FakeFs, shell: &FakeShell, path: &Path, item: u128, entries: Vec<Entry>) {
    {
        let mut on_items = shell.on_items.lock();
        on_items.numbers.insert(path.to_path_buf(), number(item));
        on_items
            .kept
            .extend((entries.iter()).map(|entry| (path.join(&*entry.name), vec![mark("Work")])));
    }
    for entry in entries {
        fs.add_entry(path, entry);
    }
}

fn go(cx: &mut VisualTestContext, view: &Entity<Explorer>, path: &Path) {
    view.update(cx, |v, cx| v.navigate(path.to_path_buf(), NavKind::New, cx));
    wait_until(cx, view, "load", |v| {
        v.current_path() == Some(path) && v.model.as_ref().is_some_and(|m| m.complete)
    });
    cx.run_until_parked();
}

fn times_asked(shell: &FakeShell, path: &Path) -> usize {
    let asked = shell.on_items.lock().asked.clone();
    asked.iter().filter(|asked| *asked == path).count()
}

/// Asks two items, one after the other, once whatever was asked before went first.
fn ask_last(cx: &mut VisualTestContext, shell: &FakeShell) {
    for name in ["a.txt", "b.txt"] {
        cx.update(|_, cx| crate::tags::ask_of(&at(name), cx));
        wait_shell_in(cx, name, || times_asked(shell, &at(name)) > 0);
    }
}

/// A tagged file copied in while nobody looked, its dates as old as the original's, has its tags
/// as the folder is opened. What didn't change isn't asked, nor is anything asked twice, even
/// after a restart.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn what_came_while_nobody_looked_is_filled_in(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tags.jsonl");
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    cx.update(|_, cx| {
        let settings = crate::settings::SettingsStore::global(cx);
        settings.update(cx, crate::settings::SettingsStore::mark_loaded);
    });
    let start = |cx: &mut VisualTestContext| {
        let disk = on_disk(&fs, &shell);
        cx.update(|_, cx| TagStore::init(Some(path.clone()), Some(disk), cx))
    };
    let written = |text: &str| {
        let kept = std::fs::read_to_string(&path).unwrap_or_default();
        kept.contains(text)
    };
    let store = start(cx);
    let before = SystemTime::now();
    // The first tag there is: what came before it has none of this user's.
    store.update(cx, |store, cx| {
        store.when_loaded(cx, |store, cx| {
            store.make_tag("Work", None, cx);
        });
    });
    wait_shell_in(cx, "tags began", || written("begun"));

    let empty = at("empty");
    let files = vec![came("old.txt", before), came("copy.txt", SystemTime::now())];
    put_in(&fs, &shell, &empty, 7, files);
    go(cx, &view, &empty);
    wait_tags(cx, &empty.join("copy.txt"), &["Work"]);
    assert!(tags_of(cx, &empty.join("old.txt")).is_empty());
    wait_shell_in(cx, "how far it came", || written("folder"));

    start(cx);
    wait_tags(cx, &empty.join("copy.txt"), &["Work"]);
    go(cx, &view, &at("box"));
    let files = vec![came("later.txt", SystemTime::now())];
    put_in(&fs, &shell, &empty, 7, files);
    go(cx, &view, &empty);
    wait_tags(cx, &empty.join("later.txt"), &["Work"]);
    ask_last(cx, &shell);
    let asked = shell.on_items.lock().asked.clone();
    let names = ["copy.txt", "later.txt"].map(|name| empty.join(name));
    assert_eq!(asked, [&names[..], &[at("a.txt"), at("b.txt")]].concat());
}

/// Leaving the folder stops it. The next time it goes on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn leaving_a_folder_stops_filling_it_in(cx: &mut TestAppContext) {
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = open_on_disk(cx, Arc::clone(&fs), Arc::clone(&shell));
    make(cx, "Work");
    let now = SystemTime::now();
    let empty = at("empty");
    let after = |millis| now + Duration::from_millis(millis);
    // The one that came first is asked first, wherever it is in the list.
    let files = vec![
        came("3.txt", after(3)),
        came("1.txt", after(1)),
        came("2.txt", after(2)),
    ];
    std::thread::sleep(Duration::from_millis(5));
    put_in(&fs, &shell, &empty, 7, files);
    let (gate, waits) = flume::unbounded();
    shell.on_items.lock().gate = Some(waits);
    let [first, second, third] = ["1.txt", "2.txt", "3.txt"].map(|name| empty.join(name));

    go(cx, &view, &empty);
    wait_shell_in(cx, "the first", || times_asked(&shell, &first) == 1);
    go(cx, &view, &at("box"));
    drop(gate);
    wait_tags(cx, &first, &["Work"]);
    ask_last(cx, &shell);
    assert_eq!(times_asked(&shell, &second), 0);
    assert_eq!(times_asked(&shell, &third), 0);

    go(cx, &view, &empty);
    wait_tags(cx, &second, &["Work"]);
    wait_tags(cx, &third, &["Work"]);
}

/// Nothing is asked on a server, in a folder that is synced and of a file that isn't here, which
/// asking could bring.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn servers_and_the_cloud_are_not_filled_in(cx: &mut TestAppContext) {
    /// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`
    const ONLINE_ONLY: u32 = 0x40_0000;
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    let share = PathBuf::from(r"\\nas\team");
    fs.insert_dir(&share, vec![]);
    let (view, cx) = open_on_disk(cx, Arc::clone(&fs), Arc::clone(&shell));
    make(cx, "Work");
    let new = |name: &str| came(name, SystemTime::now());

    put_in(&fs, &shell, &share, 7, vec![new("shared.txt")]);
    go(cx, &view, &share);
    let mut online = new("online.txt");
    online.attributes = ONLINE_ONLY;
    let empty = at("empty");
    put_in(&fs, &shell, &empty, 8, vec![online, new("here.txt")]);
    go(cx, &view, &empty);
    wait_tags(cx, &empty.join("here.txt"), &["Work"]);

    shell.cloud.lock().sync_root = true;
    put_in(&fs, &shell, &at("box"), 9, vec![new("synced.txt")]);
    go(cx, &view, &at("box"));
    ask_last(cx, &shell);
    let asked = shell.on_items.lock().asked.clone();
    assert_eq!(asked, [empty.join("here.txt"), at("a.txt"), at("b.txt")]);
}

/// With tags turned off nothing is asked; turned on again, the folder shown is filled in.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn nothing_is_filled_in_with_tags_off(cx: &mut TestAppContext) {
    let fs = shelf();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = open_on_disk(cx, Arc::clone(&fs), Arc::clone(&shell));
    make(cx, "Work");
    let empty = at("empty");
    let files = vec![came("copy.txt", SystemTime::now())];
    put_in(&fs, &shell, &empty, 7, files);
    change_settings(cx, |s| s.tags_on = false);
    go(cx, &view, &empty);
    go(cx, &view, &at("box"));
    go(cx, &view, &empty);
    assert!(shell.on_items.lock().asked.is_empty());
    assert!(tags_of(cx, &empty.join("copy.txt")).is_empty());
    change_settings(cx, |s| s.tags_on = true);
    wait_tags(cx, &empty.join("copy.txt"), &["Work"]);
}

/// The names written out in place of the bookmarks, and the corner reached with F6.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f6_reaches_the_list_of_tags(cx: &mut TestAppContext) {
    tags_from_the_keyboard(cx, true);
}

/// The same without the row the corner is in.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn f6_reaches_the_list_of_tags_without_the_row(cx: &mut TestAppContext) {
    tags_from_the_keyboard(cx, false);
}

fn tags_from_the_keyboard(cx: &mut TestAppContext, row: bool) {
    let (ws, cx) = setup_workspace(cx, shelf(), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    change_settings(cx, |s| s.status_chip = row);
    make(cx, "Work");
    let held = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| view.read(cx).tag_list_held(window, cx))
    };
    let mut presses = 0;
    while !held(cx) {
        presses += 1;
        assert!(presses < 9, "F6 never got there");
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
    }
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("enter");
    assert!(listed(cx)[0].1, "pinned");
    // The switch at its foot.
    let names = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.tag_names)
    };
    assert!(!names(cx));
    press_as(cx, "CheckBox", &t!("tag.show_names"));
    assert!(names(cx));
    cx.simulate_keystrokes("escape");
    assert!(!held(cx));
    let in_files = cx.update(|window, cx| view.read(cx).focus_handle(cx).is_focused(window));
    assert!(in_files, "the keyboard is back in the files");
}
