// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The tip below the pointer that rests on an item (#865), as File Explorer has it: its type and
//! what one would open Properties for (a program's version, a picture's size in pixels, a video's
//! length), its size and date, its tags, and its whole name where the view cuts it off. The same
//! tip in a folder, in search results and in the Recycle Bin ([`HoverList`]), where it also says
//! where the item was.
//!
//! - One tip for all of it. Whether the name was drawn whole is asked of the name itself as it is
//!   drawn ([`HoverInfo::watch`]), so no view measures its names for the tip.
//! - After as long as File Explorer's takes, so moving across the list shows nothing. It goes when
//!   the pointer leaves the item, at a press, a turn of the wheel or a key, and doesn't come back
//!   on that item until the pointer has left it. It takes no clicks: it is drawn over the files
//!   as every tooltip is, and there is only ever one tooltip in a window.
//! - What the list knows shows at once; what has to be read from the file follows, read on a
//!   thread of its own, one file at a time. Files that aren't on this PC (a cloud file, a server's
//!   or a phone's) aren't read for it.
//! - Screen readers are told of it as of every tooltip (`workspace/tooltips.rs`), and read it to
//!   whoever has them read tooltips (#2694). It follows the mouse alone; the preview pane and
//!   Properties say the same of the item the keyboard is on.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::filetype::can_read_version;
use arke_core::format::{format_size, type_label};
use arke_core::site::off_disk;
use arke_core::tags::Tag;
use arke_core::{Entry, Fs};
use gpui::{
    AnyElement, AnyTooltip, AnyView, App, Context, DispatchPhase, Div, KeyDownEvent,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, Render, ScrollEvent, SharedString, Task,
    WeakEntity, Window, canvas, div, prelude::*,
};

use super::sizes::FolderSize;
use super::view::decor::Decoration;
use super::view::tag_marks::tag_mark;
use super::{Explorer, ViewMode};
use crate::shell::Shell;
use crate::theme;
use crate::workspace::{below_pointer, heard, tooltip_card, tooltips_hidden, wraps_in_tooltip};

/// Which item: one of the list or of the search results, or one of a column before the current
/// one (the level and the row there).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spot {
    List(usize),
    Level(usize, usize),
}

/// The item under the resting mouse, if any.
#[derive(Default)]
pub(crate) struct HoverInfo {
    item: Option<Hovered>,
    /// A file is being read for it: the next one waits its turn.
    reading: bool,
    tip: Option<AnyView>,
    /// Whether the item was last drawn with its whole name.
    whole: Rc<Cell<bool>>,
    /// The item's tags, as last drawn.
    tags: RefCell<Vec<Tag>>,
}

struct Hovered {
    /// The view it was drawn in: in another one the same item is elsewhere.
    view: ViewMode,
    spot: Spot,
    entry: Entry,
    path: PathBuf,
    /// Where the mouse has been since when, but for a hand's tremble.
    still: (Point<Pixels>, Instant),
    /// Where the mouse came to rest on it: the tip shows there.
    at: Option<Point<Pixels>>,
    /// What was read from the file, once it was.
    read: Option<Vec<String>>,
    /// Until the tip shows. `None` once a press, the wheel or a key sent it away: nothing more
    /// for this item until the mouse has left it.
    rest: Option<Task<()>>,
}

/// What a list knows of an item besides its type.
#[derive(Default)]
pub(crate) struct Facts {
    /// Size and date.
    pub(crate) line: Vec<String>,
    /// Where it was, of an item that isn't there any more.
    pub(crate) was_in: Option<String>,
}

/// What the tip says.
struct Told {
    /// The whole name, where the view cuts it off or doesn't draw it.
    name: Option<SharedString>,
    /// Its tags, which the bookmarks tell by color alone.
    tags: Vec<Tag>,
    /// The type, and what the file says of itself.
    kind: String,
    /// Size and date, and where it was: a line each.
    facts: Vec<String>,
}

impl HoverInfo {
    /// `decor`, which the item at `spot` is about to be drawn with: if the tip is on that item, the
    /// name is told to say whether it was drawn whole.
    pub(crate) fn watch(&self, spot: Spot, decor: Decoration) -> Decoration {
        let watched = self.item.as_ref();
        if !watched.is_some_and(|item| item.at.is_some() && item.spot == spot) {
            return decor;
        }
        self.tags.replace(decor.own_tags().to_vec());
        self.whole.set(false);
        decor.telling(Rc::clone(&self.whole))
    }

    /// The item the tip is on.
    fn shown(&self) -> Option<&Hovered> {
        self.item.as_ref().filter(|item| item.at.is_some())
    }
}

/// A list whose items have the tip.
pub(crate) trait HoverList: Sized + 'static {
    fn hover_info(&self) -> &HoverInfo;
    fn hover_info_mut(&mut self) -> &mut HoverInfo;

    /// Whether the mouse is only looked with: not while something is renamed, dragged or marked
    /// with it, nor under a menu.
    fn may_show_tip(&self, cx: &App) -> bool;

    /// The view the items are drawn in.
    fn hover_view(&self) -> ViewMode;

    /// The item at `spot`, and where it is.
    fn item_at_spot(&self, spot: Spot) -> Option<(Entry, PathBuf)>;

    /// What the list knows of `entry`, which is at `spot`.
    fn facts_of(&self, spot: Spot, entry: &Entry) -> Facts;

    /// What an item's file is read with.
    fn readers(&self) -> Option<(Arc<dyn Fs>, Arc<dyn Shell>)>;

    /// The mouse moved over the item at `spot`.
    fn hover_info_moved(
        &mut self,
        spot: Spot,
        event: &MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button.is_some() || !self.may_show_tip(cx) {
            self.dismiss_hover_info(cx);
            return;
        }
        let Some((entry, path)) = self.item_at_spot(spot) else {
            return;
        };
        let now = (event.position, cx.background_executor().now());
        let view = self.hover_view();
        if let Some(item) = self.hover_info_mut().item.as_mut()
            && item.view == view
            && item.spot == spot
            && item.path == path
            && item.entry.modified == entry.modified
            && item.entry.size == entry.size
        {
            let (moved, tremble) = (event.position - item.still.0, cx.drag_threshold());
            if moved.x.abs() > tremble.width || moved.y.abs() > tremble.height {
                item.still = now;
            }
            return;
        }
        // File Explorer's tip on an item takes both, one after the other: the list first has to
        // take the pointer for a resting one, and then the tooltip does.
        let wait: Duration =
            crate::platform::sys::mouse_hover_time() + crate::platform::sys::double_click_time();
        let rest = cx.spawn_in(window, async move |this, cx| {
            let mut left = wait;
            while !left.is_zero() {
                cx.background_executor().timer(left).await;
                let now = cx.background_executor().now();
                // The mouse may have moved on within the item meanwhile.
                let rested = this.update(cx, |this, _| {
                    let item = this.hover_info().item.as_ref();
                    item.map(|item| now.saturating_duration_since(item.still.1))
                });
                let Ok(Some(rested)) = rested else { return };
                left = wait.saturating_sub(rested);
            }
            let _ = this.update_in(cx, |this, window, cx| this.show_hover_info(window, cx));
        });
        let shown = self.hover_info_mut().item.replace(Hovered {
            view,
            spot,
            entry,
            path,
            still: now,
            at: None,
            read: None,
            rest: Some(rest),
        });
        if shown.is_some_and(|item| item.at.is_some()) {
            cx.notify();
        }
    }

    /// The mouse left the item at `spot`.
    fn hover_info_left(&mut self, spot: Spot, cx: &mut Context<Self>) {
        let item = &mut self.hover_info_mut().item;
        if item
            .take_if(|item| item.spot == spot)
            .is_some_and(|item| item.at.is_some())
        {
            cx.notify();
        }
    }

    fn show_hover_info(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.may_show_tip(cx) {
            self.dismiss_hover_info(cx);
            return;
        }
        if let Some(item) = self.hover_info_mut().item.as_mut() {
            item.at = Some(window.mouse_position());
            self.read_hovered(cx);
            cx.notify();
        }
    }

    /// The tip goes, or doesn't come, until the mouse is on another item.
    fn dismiss_hover_info(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = self.hover_info_mut().item.as_mut() {
            item.rest = None;
            if item.at.take().is_some() {
                cx.notify();
            }
        }
    }

    /// Reads what the file under the mouse says of itself, unless another is still being read: this
    /// one is then read after it, if the mouse is still there.
    fn read_hovered(&mut self, cx: &mut Context<Self>) {
        if self.hover_info().reading {
            return;
        }
        let Some(item) = self.hover_info().shown() else {
            return;
        };
        if item.read.is_some() || !has_more(&item.entry) || off_disk(&item.path) {
            return;
        }
        let (entry, path) = (item.entry.clone(), item.path.clone());
        let Some((fs, shell)) = self.readers() else {
            return;
        };
        self.hover_info_mut().reading = true;
        let done = crate::ask::on_thread("hover-info", move || {
            let read = read_more(fs.as_ref(), shell.as_ref(), &path, &entry);
            (path, read)
        });
        cx.spawn(async move |this, cx| {
            let done = done.await;
            let _ = this.update(cx, |this, cx| {
                let hover = this.hover_info_mut();
                hover.reading = false;
                let Some((path, read)) = done else { return };
                match hover.item.as_mut() {
                    Some(item) if item.path == path => {
                        item.read = Some(read);
                        cx.notify();
                    }
                    _ => this.read_hovered(cx),
                }
            });
        })
        .detach();
    }

    /// The tip's lines, for tests.
    #[cfg(test)]
    fn hover_info_lines(&self) -> Option<Vec<String>> {
        Some(told(self)?.lines())
    }

    /// What shows the tip, and sends it away: draws nothing itself. A tooltip of the window, so
    /// it is on top of everything, stays inside the window, and gives way to the tooltip of
    /// something on the item (a state's mark).
    fn render_hover_tip(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.weak_entity();
        let at = self.hover_info().shown().and_then(|item| item.at);
        let tip = at.map(|at| {
            let view = self.hover_info_mut().tip.get_or_insert_with(|| {
                let list = me.clone();
                cx.new(|_| HoverTip { list }).into()
            });
            (view.clone(), at)
        });
        canvas(
            move |_, window, _| {
                if let Some((view, mouse_position)) = tip {
                    window.set_tooltip(AnyTooltip {
                        view,
                        mouse_position,
                        check_visible_and_update: Rc::new(|_, _, _| true),
                    });
                }
            },
            move |_, (), window, _| {
                let away = move |phase: DispatchPhase, cx: &mut App| {
                    if phase == DispatchPhase::Capture {
                        let _ = me.update(cx, Self::dismiss_hover_info);
                    }
                };
                let (pressed, turned) = (away.clone(), away.clone());
                window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| pressed(phase, cx));
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| turned(phase, cx));
                window.on_key_event(move |_: &KeyDownEvent, phase, _, cx| away(phase, cx));
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }
}

/// What the tip says of the item under the resting mouse in `list`.
fn told<L: HoverList>(list: &L) -> Option<Told> {
    let hover = list.hover_info();
    let item = hover.shown()?;
    let entry = &item.entry;
    // The list or its view may have changed under a mouse that didn't move.
    if item.view != list.hover_view() || list.item_at_spot(item.spot)?.1 != item.path {
        return None;
    }
    let mut kind = vec![type_label(entry)];
    kind.extend(item.read.iter().flatten().cloned());
    let Facts { line, was_in } = list.facts_of(item.spot, entry);
    Some(Told {
        name: (!hover.whole.get()).then(|| SharedString::from(&*entry.name)),
        tags: hover.tags.borrow().clone(),
        kind: kind.join(" · "),
        facts: [line.join(" · ")]
            .into_iter()
            .chain(was_in)
            .filter(|line| !line.is_empty())
            .collect(),
    })
}

impl HoverList for Explorer {
    fn hover_info(&self) -> &HoverInfo {
        &self.hover_info
    }

    fn hover_info_mut(&mut self) -> &mut HoverInfo {
        &mut self.hover_info
    }

    fn may_show_tip(&self, cx: &App) -> bool {
        self.renaming.is_none()
            && self.marquee.is_none()
            && self.context_menu.open.is_none()
            && !cx.has_active_drag()
            && !crate::platform::sys::pointer_is_touch_or_pen()
            && super::tagging::carried(cx).is_none()
    }

    fn hover_view(&self) -> ViewMode {
        self.view_mode
    }

    fn item_at_spot(&self, spot: Spot) -> Option<(Entry, PathBuf)> {
        match spot {
            Spot::Level(level, ix) => self.level_entry(level, ix),
            Spot::List(ix) => {
                let entry = if self.search.mode {
                    self.search_hit(Some(ix)).map(|hit| hit.entry.clone())
                } else {
                    self.view()?.get(ix).cloned()
                };
                Some((entry?, self.path_at(ix)?.0))
            }
        }
    }

    fn facts_of(&self, spot: Spot, entry: &Entry) -> Facts {
        let mut line = Vec::new();
        if !entry.is_dir_like() {
            line.push(format_size(entry.size));
        } else if !self.search.mode
            && matches!(spot, Spot::List(_))
            && let FolderSize::Known { bytes, .. } = self.folder_size(&entry.name)
        {
            line.push(format_size(bytes));
        }
        if entry.modified.is_some() {
            let date = self.date_text(entry.modified, crate::prefs::full_dates());
            line.push(t!("sel.modified", date = date.to_string()).into_owned());
        }
        Facts { line, was_in: None }
    }

    fn readers(&self) -> Option<(Arc<dyn Fs>, Arc<dyn Shell>)> {
        let services = &self.services;
        Some((Arc::clone(&services.fs), Arc::clone(&services.shell)))
    }
}

/// The tip, drawn by the window.
struct HoverTip<L> {
    list: WeakEntity<L>,
}

impl<L: HoverList> Render for HoverTip<L> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let told = (!tooltips_hidden(window))
            .then(|| told(self.list.upgrade()?.read(cx)))
            .flatten();
        div().children(told.map(|told| {
            let text = told.lines().join("\n");
            heard(below_pointer(told.card()), || text)
        }))
    }
}

impl Told {
    /// What it says, line by line.
    fn lines(&self) -> Vec<String> {
        let name = self.name.as_ref().map(ToString::to_string);
        let tags = super::tagging::names_of(&self.tags);
        name.into_iter()
            .chain([self.kind.clone()])
            .chain(self.facts.iter().cloned())
            .chain([tags])
            .filter(|line| !line.is_empty())
            .collect()
    }

    fn card(self) -> AnyElement {
        let Self { name, tags, .. } = self;
        let tag_names = super::tagging::names_of(&tags);
        let long = name.as_deref().is_some_and(wraps_in_tooltip)
            || [&self.kind, &tag_names]
                .into_iter()
                .chain(&self.facts)
                .any(|line| wraps_in_tooltip(line));
        // The first line stands out: the name, or the type where the name is whole in the list.
        let below_name = name.is_some();
        let muted = |line: Div| line.text_color(theme::text_muted());
        let lines = div()
            .debug_selector(|| "hover-tip".to_owned())
            .flex()
            .flex_col()
            .py(theme::s_2())
            .children(name.map(|name| div().child(name)))
            .child(div().when(below_name, muted).child(self.kind))
            .children(self.facts.into_iter().map(|line| muted(div()).child(line)))
            .when(!tags.is_empty(), |d| {
                let tags = tags.into_iter().map(|tag| {
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_4())
                        .child(tag_mark(tag.color, theme::s_8()))
                        .child(tag.name)
                });
                d.child(
                    div()
                        .flex()
                        .when(long, Styled::flex_wrap)
                        .gap_x(theme::s_12())
                        .children(tags),
                )
            });
        tooltip_card(lines, long)
    }
}

/// Whether the file says more of itself than the list knows.
fn has_more(entry: &Entry) -> bool {
    can_read_version(entry) || super::reads::is_readable(entry)
}

/// What the file says of itself: a program's description and version, a picture's or video's size
/// in pixels, a video's or song's length and bitrate.
fn read_more(fs: &dyn Fs, shell: &dyn Shell, path: &std::path::Path, entry: &Entry) -> Vec<String> {
    if can_read_version(entry) {
        let program = shell.program_version(path).unwrap_or_default();
        return [program.description, program.version]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect();
    }
    super::reads::read_one(fs, shell, path, entry).texts()
}
