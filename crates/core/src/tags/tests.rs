// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;

const WORK: TagId = TagId(1);
const LATER: TagId = TagId(2);

/// `path` under a root, written the way this system does.
fn p(path: &str) -> PathBuf {
    let root = if cfg!(windows) { "C:\\" } else { "/" };
    path.split('/')
        .fold(PathBuf::from(root), |path, name| path.join(name))
}

fn k(path: &str) -> String {
    key(&p(path))
}

fn tagged(items: &[(&str, &[TagId])]) -> TagItems {
    let mut tags = TagItems::default();
    for (path, with) in items {
        for tag in *with {
            tags.set([p(path).as_path()], *tag, true);
        }
    }
    tags
}

fn tag(id: u32, name: &str, color: TagColor) -> Tag {
    Tag {
        id: TagId(id),
        name: name.to_owned(),
        color,
    }
}

#[test]
fn tags_go_on_and_off() {
    let mut tags = TagItems::default();
    let (a, b) = (p("docs/a.txt"), p("docs/b.txt"));
    let before = tags.set([a.as_path(), &b], WORK, true);
    assert_eq!(before.len(), 2);
    assert_eq!(tags.of(&key(&a)), [WORK]);
    // One that has it already isn't changed, so undoing leaves it its tag.
    assert_eq!(tags.set([a.as_path()], WORK, true).len(), 0);
    tags.set([a.as_path()], LATER, true);
    assert_eq!(tags.of(&key(&a)), [WORK, LATER]);
    tags.set([a.as_path(), &b], WORK, false);
    assert_eq!(tags.of(&key(&a)), [LATER]);
    assert!(tags.get(&key(&b)).is_none(), "nothing left of it");
}

#[test]
fn a_change_is_undone_and_made_again() {
    let mut tags = tagged(&[("a.txt", &[WORK])]);
    let (a, b) = (p("a.txt"), p("b.txt"));
    let mut before = tags.set([a.as_path(), &b], LATER, true);
    before.and(tags.set([a.as_path()], WORK, false));
    assert_eq!(before.len(), 2, "each item once");
    let again = tags.undo(&before);
    assert_eq!(tags.of(&key(&a)), [WORK]);
    assert_eq!(tags.of(&key(&b)), []);
    tags.undo(&again);
    assert_eq!(tags.of(&key(&a)), [LATER]);
    assert_eq!(tags.of(&key(&b)), [LATER]);
}

#[test]
fn what_was_changed_there_and_back_is_no_change() {
    let mut tags = tagged(&[("a.txt", &[WORK])]);
    let (a, b, c) = (p("a.txt"), p("b.txt"), p("c.txt"));
    let mut before = tags.set([b.as_path(), &c], WORK, true);
    before.and(tags.set([b.as_path()], WORK, false));
    before.and(tags.set([a.as_path()], WORK, false));
    assert_eq!(before.len(), 3);
    before.settle(&tags);
    assert_eq!(before.len(), 2, "b.txt is as it was");
    assert_eq!(before.without(WORK), 1, "c.txt got it, a.txt lost it");
}

#[test]
fn items_are_found_by_several_tags() {
    let tags = tagged(&[
        ("docs/a.txt", &[WORK]),
        ("docs/b.txt", &[WORK, LATER]),
        ("docs/in/c.txt", &[LATER]),
        ("d.txt", &[LATER]),
    ]);
    let found = |wanted: &[Vec<TagId>], folder: Option<&str>| {
        let mut found = tags.having(wanted, folder);
        found.sort();
        found
    };
    let docs = k("docs");
    // Any of the tags of one term, a tag of every term.
    assert_eq!(
        found(&[vec![WORK, LATER]], Some(&docs)),
        [p("docs/a.txt"), p("docs/b.txt"), p("docs/in/c.txt")]
    );
    assert_eq!(found(&[vec![WORK], vec![LATER]], None), [p("docs/b.txt")]);
    assert_eq!(found(&[vec![]], None), Vec::<PathBuf>::new());
    let names = tags.names_having(&[vec![LATER]], &docs);
    assert_eq!(names, HashSet::from(["b.txt".to_owned()]));
}

#[test]
fn counts_go_down_into_the_folders() {
    let tags = tagged(&[
        ("docs/a.txt", &[WORK]),
        ("docs/sub/b.txt", &[WORK, LATER]),
        ("docs/sub/deep/c.txt", &[LATER]),
        ("docs/sub", &[WORK]),
        ("docs2/d.txt", &[WORK]),
        ("docs", &[WORK]),
    ]);
    let totals = tags.totals_in(&k("docs"));
    assert_eq!(totals.get(&WORK), Some(&3), "not the folder itself");
    assert_eq!(totals.get(&LATER), Some(&2));
    assert_eq!(tags.totals()[&WORK], 5);
    assert_eq!(
        tags.count_in(&k("docs"), &[WORK, LATER]),
        4,
        "sub itself too"
    );
    assert_eq!(tags.count_in(&k("docs/sub"), &[LATER]), 2);
    let direct: Vec<_> = tags.directly_in(&k("docs")).map(|(name, _)| name).collect();
    assert_eq!(direct, ["a.txt", "sub"]);
    // From the top: the root's key ends with the separator already.
    let root = key(p("").as_path());
    assert_eq!(tags.totals_in(&root)[&WORK], 5);
}

/// What is lit below a folder: the items, and the folders on the way to them.
#[test]
fn folders_on_the_way_to_a_match_are_lit() {
    let tags = tagged(&[
        ("docs", &[WORK]),
        ("docs/a.txt", &[LATER, WORK]),
        ("docs/sub", &[WORK]),
        ("docs/sub/deep/c.txt", &[LATER]),
        ("docs/other/d.txt", &[TagId(3)]),
    ]);
    let lit = tags.lit_below(&k("docs"), &[LATER, WORK]);
    let expected = HashMap::from([
        (k("docs/a.txt"), LATER),
        // Its own tag, not the one of what is in it.
        (k("docs/sub"), WORK),
        (k("docs/sub/deep"), LATER),
        (k("docs/sub/deep/c.txt"), LATER),
    ]);
    assert_eq!(lit, expected);
    // From the top: the root's key ends with the separator already.
    let root = key(p("").as_path());
    assert_eq!(tags.lit_below(&root, &[TagId(3)]).len(), 3);
}

#[test]
fn any_of_the_tags_is_a_match() {
    let tags = tagged(&[
        ("a.txt", &[WORK]),
        ("sub/b.txt", &[LATER]),
        ("sub/c.txt", &[WORK, LATER]),
        ("sub/d.txt", &[TagId(9)]),
    ]);
    assert_eq!(tags.with_any(&[WORK, LATER], None).len(), 3);
    assert_eq!(
        tags.with_any(&[WORK], Some(&k("sub"))),
        [p("sub/c.txt")],
        "in that folder only"
    );
}

#[test]
fn moving_a_folder_takes_what_is_in_it_along() {
    let mut tags = tagged(&[
        ("old", &[WORK]),
        ("old/a.txt", &[LATER]),
        ("older/b.txt", &[LATER]),
        ("new/a.txt", &[WORK]),
    ]);
    let now = tags.moved(&[(p("old"), p("new")), (p("no tags"), p("new"))]);
    assert_eq!(now, [p("new"), p("new/a.txt")]);
    assert_eq!(tags.of(&k("new")), [WORK]);
    assert_eq!(tags.of(&k("new/a.txt")), [LATER], "it replaced that one");
    assert_eq!(tags.get(&k("new/a.txt")).unwrap().path, p("new/a.txt"));
    assert_eq!(tags.of(&k("older/b.txt")), [LATER], "another folder");
    assert_eq!(tags.of(&k("old/a.txt")), []);
}

/// Two that take each other's names in one rename keep their own tags.
#[test]
fn names_exchanged_at_once_keep_their_tags() {
    let mut tags = tagged(&[("a.txt", &[WORK]), ("b.txt", &[LATER])]);
    tags.take_lines();
    tags.moved(&[
        (p("a.txt"), p("b.txt")),
        (p("b.txt"), p("a.txt")),
        (p("c.txt"), p("d.txt")),
    ]);
    assert_eq!(tags.of(&k("a.txt")), [LATER]);
    assert_eq!(tags.of(&k("b.txt")), [WORK]);
    assert_eq!(tags.take_lines().len(), 1);
}

/// Only the letters' case changes: the key stays, the name is the new one.
#[test]
fn a_change_of_case_keeps_the_tags() {
    let mut tags = tagged(&[("Docs/a.txt", &[WORK])]);
    tags.moved(&[(p("Docs"), p("docs"))]);
    assert_eq!(tags.of(&k("docs/a.txt")), [WORK]);
    assert_eq!(tags.get(&k("docs/a.txt")).unwrap().path, p("docs/a.txt"));
}

#[test]
fn a_copy_has_the_same_tags() {
    let mut tags = tagged(&[("a", &[WORK]), ("a/b.txt", &[LATER])]);
    tags.copied(&p("a"), &p("a - Copy"));
    assert_eq!(tags.of(&k("a - Copy")), [WORK]);
    assert_eq!(tags.of(&k("a - Copy/b.txt")), [LATER]);
    assert_eq!(tags.of(&k("a/b.txt")), [LATER]);
}

#[test]
fn a_deleted_item_counts_for_nothing_until_it_is_back() {
    let mut tags = tagged(&[("docs/a.txt", &[WORK]), ("docs/sub/b.txt", &[WORK])]);
    tags.set_gone(&p("docs/sub"), true);
    assert_eq!(tags.totals_in(&k("docs"))[&WORK], 1);
    assert_eq!(tags.with_any(&[WORK], None), [p("docs/a.txt")]);
    tags.set_gone(&p("docs/sub"), false);
    assert_eq!(tags.totals_in(&k("docs"))[&WORK], 2);
}

#[test]
fn deleting_a_tag_takes_it_off_and_can_be_undone() {
    let mut tags = tagged(&[("a.txt", &[WORK, LATER]), ("b.txt", &[WORK])]);
    let before = tags.drop_tag(WORK);
    assert_eq!(before.len(), 2);
    assert_eq!(tags.totals().get(&WORK), None);
    tags.undo(&before);
    assert_eq!(tags.of(&k("a.txt")), [WORK, LATER]);
}

/// The journal read back is what was there, however it was written: line by line or afresh.
#[test]
fn the_journal_tells_it_again() {
    let mut tags = TagItems::default();
    let (a, sub) = (p("docs/報告.txt"), p("docs/sub"));
    let mut text = String::new();
    let mut note = |tags: &mut TagItems| text.push_str(&lines_text(tags.take_lines()));
    tags.set([a.as_path(), &sub], WORK, true);
    note(&mut tags);
    let id = FileId {
        volume: 0xabc,
        item: u128::MAX,
    };
    tags.numbered(&a, id);
    tags.set([a.as_path()], LATER, true);
    tags.set([sub.as_path()], WORK, false);
    note(&mut tags);
    tags.moved(&[(p("docs"), p("papers"))]);
    tags.set_gone(&p("papers"), true);
    note(&mut tags);
    assert!(tags.take_lines().is_empty(), "each once");

    let read = TagItems::read(&text);
    assert_eq!(read.unread, 0);
    let item = read.items.get(&k("papers/報告.txt")).unwrap();
    assert_eq!(item.tags, [WORK, LATER]);
    assert_eq!(item.file, Some(id));
    assert!(item.gone);
    assert_eq!(read.items.items, tags.items);
    assert!(read.mostly_old());

    let names = [tag(1, "工作", TagColor::Custom(0x12_34_56))];
    let caught_up = CaughtUp {
        begun: Some(at(5)),
        folders: HashMap::from([(id, at(9))]),
    };
    let afresh = TagItems::read(&tags.write(&names, &caught_up));
    assert_eq!(afresh.unread, 0);
    assert_eq!(afresh.items.items, tags.items);
    assert_eq!(afresh.tags, names);
    assert_eq!(afresh.caught_up, caught_up);
    assert!(!afresh.mostly_old());
}

/// A time with a fraction of a second, as files have.
fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + std::time::Duration::new(secs, 123_456_700)
}

/// Each folder is read on from where it was read to, a new one from where tags began; times a
/// clock told before it was set back count for nothing.
#[test]
fn a_folder_is_read_on_from_where_it_was_read_to() {
    let folder = |item| FileId { volume: 1, item };
    let mut caught_up = CaughtUp::default();
    assert_eq!(caught_up.since(folder(1), at(50)), SystemTime::UNIX_EPOCH);
    caught_up.begun = Some(at(10));
    assert!(caught_up.read_to(folder(1), at(30), at(50)));
    assert!(!caught_up.read_to(folder(1), at(20), at(50)), "read before");
    assert_eq!(caught_up.since(folder(1), at(50)), at(30));
    assert_eq!(caught_up.since(folder(2), at(50)), at(10));
    assert_eq!(caught_up.since(folder(1), at(20)), at(10));
    assert_eq!(caught_up.since(folder(1), at(5)), SystemTime::UNIX_EPOCH);
    assert!(caught_up.read_to(folder(1), at(15), at(20)));
    assert_eq!(caught_up.since(folder(1), at(50)), at(15));
}

/// A line cut off, or damaged, loses only itself.
#[test]
fn a_damaged_journal_keeps_the_rest() {
    let mut tags = tagged(&[("a.txt", &[WORK]), ("b.txt", &[WORK])]);
    let text = lines_text(tags.take_lines());
    let cut = &text[..text.len() - 6];
    let read = TagItems::read(cut);
    assert!(read.torn);
    assert_eq!(read.unread, 0, "the last line only, which says nothing");
    assert_eq!(read.items.of(&k("a.txt")), [WORK]);
    let odd = format!("\0\0\0\n{text}");
    let read = TagItems::read(&odd);
    assert_eq!(read.items.items.len(), 2);
    assert_eq!((read.unread, read.torn), (1, false));
    // The same line with others after it isn't one cut off now.
    let read = TagItems::read(&format!("{cut}\n{text}"));
    assert_eq!((read.unread, read.torn), (1, false));
    // Only the line break is missing: nothing is lost.
    let read = TagItems::read(text.trim_end());
    assert_eq!((read.unread, read.torn), (0, false));
    assert_eq!(read.items.items.len(), 2);
}

/// What a later version notes is no damage, and is kept as it is.
#[test]
fn a_line_of_a_later_version_is_no_damage() {
    let mut tags = tagged(&[("a.txt", &[WORK])]);
    let later = r#"{"starred":["a.txt"]}"#;
    let text = format!("{later}\n{}", lines_text(tags.take_lines()));
    let read = TagItems::read(&text);
    assert_eq!((read.unread, read.torn), (0, false));
    assert_eq!(read.unknown, [later]);
    assert_eq!(read.items.of(&k("a.txt")), [WORK]);
}

#[test]
fn names_are_tidied() {
    assert_eq!(clean_name("  to   do "), "to do");
    assert_eq!(clean_name("a,b"), "a b");
    assert_eq!(clean_name(" , "), "");
    assert_eq!(clean_name(&"長".repeat(40)).chars().count(), NAME_MAX);
    let tags = [tag(1, "Work", TagColor::Red)];
    assert!(named(&tags, "wORK").is_some());
    assert!(named(&tags, "Wor").is_none());
}

#[test]
fn a_new_tag_takes_a_color_not_used_yet() {
    let mut tags = Vec::new();
    for (ix, color) in TagColor::SET.into_iter().enumerate() {
        assert_eq!(next_color(&tags), color);
        tags.push(tag(ix as u32, "t", color));
    }
    assert_eq!(next_color(&tags), TagColor::Red, "then around again");
    tags.remove(3);
    assert_eq!(next_color(&tags), TagColor::Green);
}

#[test]
fn colors_are_written_and_read() {
    for color in TagColor::SET
        .into_iter()
        .chain([TagColor::Custom(0x0a_0b_0c)])
    {
        assert_eq!(color.to_string().parse(), Ok(color));
    }
    assert!("#12".parse::<TagColor>().is_err());
    assert!("#+12345".parse::<TagColor>().is_err());
    let later: Tag = serde_json::from_str(r#"{"id":1,"name":"a","color":"mauve"}"#).unwrap();
    assert_eq!(later.color, TagColor::Red);
}

#[test]
fn what_is_kept_with_an_item() {
    let mark = |name: &str| Mark {
        name: name.to_owned(),
        color: Some(TagColor::Teal),
    };
    let marks = [mark("工作"), mark("b")];
    assert_eq!(read_mark_text(mark_text(&marks).as_bytes()), marks);
    assert_eq!(read_mark_text(b"not ours"), []);
    let names = read_mark_names("a, b ,,a");
    assert_eq!(mark_names(&names), "a,b");
    // Ours are what they are now, others' stay.
    let says = [mark("old"), mark("theirs"), mark("B")];
    let now = merged(&says, &marks, |name| name == "old");
    let names: Vec<_> = now.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["工作", "b", "theirs"]);
}
