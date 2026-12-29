// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Finding a tag by typing its name, or making it: what the list in the corner (`list.rs`) and
//! the menu's "Tags" (`explorer/menu/tags.rs`) have in common. Each shows it in its own way.

use arke_core::tags::{Tag, TagColor, TagId, clean_name, next_color, same_name};
use gpui::{App, Entity, Subscription};

use super::colors::Pick;
use crate::keynav::step_around;
use crate::tags::TagStore;
use crate::text_input::TextInput;

/// A row of the tags found.
pub(in crate::explorer) enum Row {
    Tag(Tag),
    /// Makes a tag called this.
    Make(String),
}

/// What is typed, the row the keyboard is on, and the color of the tag about to be made.
#[derive(Default)]
pub(in crate::explorer) struct Finder {
    /// The box typed into, once it was shown, and what listens to it.
    input: Option<(Entity<TextInput>, Vec<Subscription>)>,
    /// The row the keyboard is on, once an arrow key was pressed.
    pub(in crate::explorer) at: Option<usize>,
    /// The color picked for the tag about to be made, and whether the strip of hues is shown.
    color: Option<TagColor>,
    pub(in crate::explorer) hues: bool,
}

impl Finder {
    pub(in crate::explorer) fn input(&self) -> Option<&Entity<TextInput>> {
        self.input.as_ref().map(|(input, _)| input)
    }

    pub(in crate::explorer) fn set_input(
        &mut self,
        input: Entity<TextInput>,
        heard: Vec<Subscription>,
    ) {
        self.input = Some((input, heard));
    }

    pub(in crate::explorer) fn typed(&self, cx: &App) -> String {
        self.input()
            .map_or_else(String::new, |input| input.read(cx).query_text())
    }

    /// The tags with what is typed in their names; last, one of that name to make if none has it.
    pub(in crate::explorer) fn rows(&self, cx: &App) -> Vec<Row> {
        let (tags, make) = crate::tags::find(&self.typed(cx), cx);
        tags.into_iter()
            .map(Row::Tag)
            .chain(make.map(Row::Make))
            .collect()
    }

    /// The row Enter takes: the one the arrows are on, else with something typed the tag called
    /// just that, or the row that makes it.
    pub(in crate::explorer) fn current(&self, rows: &[Row], cx: &App) -> Option<usize> {
        if let Some(at) = self.at {
            return (!rows.is_empty()).then(|| at.min(rows.len() - 1));
        }
        let typed = clean_name(&self.typed(cx));
        if typed.is_empty() {
            return None;
        }
        rows.iter().position(|row| match row {
            Row::Tag(tag) => same_name(&tag.name, &typed),
            Row::Make(_) => true,
        })
    }

    /// Up or Down among `rows`, of which there are some: the row the keyboard is on now.
    pub(in crate::explorer) fn step(&mut self, rows: &[Row], forward: bool, cx: &App) -> usize {
        let at = step_around(self.current(rows, cx), rows.len(), forward);
        self.at = Some(at);
        at
    }

    /// Takes away what is typed, and the keyboard off its row.
    pub(in crate::explorer) fn clear(&mut self, cx: &mut App) {
        self.at = None;
        if let Some((input, _)) = &self.input {
            input.update(cx, |input, cx| input.set_text("", cx));
        }
    }

    /// The color the tag about to be made gets, with `tags` known.
    pub(in crate::explorer) fn new_color(&self, tags: &[Tag]) -> TagColor {
        self.color.unwrap_or_else(|| next_color(tags))
    }

    pub(in crate::explorer) fn pick(&mut self, pick: Pick) {
        match pick {
            Pick::Color(color) => self.color = Some(color),
            Pick::Hues => self.hues = !self.hues,
        }
    }

    /// The next tag made gets a color of its own again.
    pub(in crate::explorer) fn forget_color(&mut self) {
        self.color = None;
    }

    /// Makes the tag `name`, in the color picked. `None` when nothing is left of the name.
    pub(in crate::explorer) fn make(&mut self, name: &str, cx: &mut App) -> Option<TagId> {
        let color = self.color.take();
        self.hues = false;
        TagStore::global(cx).update(cx, |store, cx| store.make_tag(name, color, cx))
    }
}
