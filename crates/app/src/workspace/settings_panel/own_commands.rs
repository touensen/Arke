// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Context menu › "Custom commands": the user's own commands (`custom_commands.rs`),
//! each with its icon, name and command line, and the form that adds or edits one, in the row's
//! own place. Nothing is stored until Save; a command removed can be put back with "Undo".

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EntityInputHandler as _, FocusHandle,
    Focusable as _, SharedString, Subscription, Window, canvas, div, img, prelude::*, svg,
};
use rust_i18n::t;

use super::rows::{card_min_h, group, row_desc, row_icon, row_text, set, text_button};
use super::{Browse, Page, SettingsEvent, SettingsPanel, stop_handle};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, Checkbox, field};
use crate::custom_commands::{
    CustomCommand, Removed, new_id, problem, program_icon, remove, types_of,
};
use crate::settings::SettingsStore;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::menuprefs::{RowKeys, keyed_row};

/// The placeholders offered as chips, and what each stands for.
const PLACEHOLDERS: [(&str, &str); 4] = [
    ("{sources}", "owncmd.ph_sources"),
    ("{file}", "owncmd.ph_file"),
    ("{dir}", "owncmd.ph_dir"),
    ("{list}", "owncmd.ph_list"),
];

/// The page's own state.
pub(super) struct OwnCommands {
    rows: RowKeys,
    form: Option<Form>,
    /// The command just removed, for its "Undo".
    removed: Option<Removed>,
    /// The commands whose icon was asked for, by key, with the command line it was asked for.
    asked: Rc<RefCell<HashMap<&'static str, String>>>,
    add_focus: FocusHandle,
    undo_focus: FocusHandle,
}

/// The form, while a command is being added or edited.
struct Form {
    /// The command edited (its id is empty for a new one), with what it is for as ticked now. What
    /// is typed is in the boxes.
    draft: CustomCommand,
    name: Entity<TextInput>,
    run: Entity<TextInput>,
    types: Entity<TextInput>,
    /// Save was pressed with something missing: says what, from then on.
    tried: bool,
    /// Drawn since it opened: the page is scrolled to all of it, Save included, once.
    shown: Rc<Cell<bool>>,
    _events: [Subscription; 3],
}

impl OwnCommands {
    pub(super) fn new(cx: &mut Context<SettingsPanel>) -> Self {
        Self {
            rows: RowKeys::default(),
            form: None,
            removed: None,
            asked: Rc::default(),
            add_focus: stop_handle(cx),
            undo_focus: stop_handle(cx),
        }
    }

    /// Closes the form and forgets the command removed: the page is left.
    pub(super) fn leave(&mut self) {
        self.form = None;
        self.removed = None;
    }

    pub(super) const fn editing(&self) -> bool {
        self.form.is_some()
    }
}

impl Form {
    /// What it says as a command (its id is the edited one's, or empty).
    fn command(&self, cx: &App) -> CustomCommand {
        let text = |input: &Entity<TextInput>| input.read(cx).committed_text().trim().to_owned();
        CustomCommand {
            name: text(&self.name),
            run: text(&self.run),
            types: types_of(&text(&self.types)),
            ..self.draft.clone()
        }
    }

    /// What keeps it from being saved. What isn't filled in yet is only said once `tried`.
    fn problem(&self, cx: &App) -> Option<String> {
        let command = self.command(cx);
        if !command.run.is_empty()
            && let Err(err) = command.parsed()
        {
            return Some(problem(&err));
        }
        if !self.tried {
            return None;
        }
        let missing = if command.name.is_empty() {
            "owncmd.no_name"
        } else if command.run.is_empty() {
            "owncmd.no_program"
        } else if !(command.files || command.folders || command.background) {
            "owncmd.nowhere"
        } else {
            return None;
        };
        Some(t!(missing).into_owned())
    }
}

/// The program `path` as the start of a command line, with everything selected after it.
fn line_for(path: &Path) -> String {
    format!("\"{}\" {{sources}}", path.display())
}

/// The card: the commands, the form in the place of the one edited, and "Add a command".
pub(super) fn draw(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let own = &p.panel.own_commands;
    let commands = &p.s.commands;
    p.panel.read_command_icons(commands, p.window, cx);
    let edited = (own.form.as_ref())
        .map(|form| form.draft.id.as_str())
        .filter(|id| !id.is_empty());
    let keys: Vec<String> = commands
        .iter()
        .filter(|c| Some(c.id.as_str()) != edited)
        .map(|c| c.id.clone())
        .collect();
    let stops = own.rows.handles(&keys, p.window, cx);
    let mut list: Vec<AnyElement> = Vec::with_capacity(commands.len());
    let mut at = 0;
    for (ix, command) in commands.iter().enumerate() {
        let row = if Some(command.id.as_str()) == edited {
            form(p, cx)
        } else {
            let view = cx.entity().downgrade();
            let id = command.id.clone();
            let row = keyed_row(
                div()
                    .id(SharedString::from(format!("owncmd-row-{}", command.id)))
                    .debug_selector({
                        let name = command.name.clone();
                        move || format!("owncmd-row {name}")
                    }),
                command.name.clone().into(),
                (&stops, at),
                move |window, cx| {
                    let _ = view.update(cx, |panel, cx| panel.remove_command(&id, window, cx));
                },
            )
            .child(command_row(command, cx))
            .into_any_element();
            at += 1;
            row
        };
        list.push(
            div()
                .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
                .child(row)
                .into_any_element(),
        );
    }
    let mut rows: Vec<AnyElement> = Vec::new();
    if !list.is_empty() {
        rows.push(
            div()
                .id("owncmd-list")
                .a11y(gpui::Role::List, t!("owncmd.title"))
                .flex()
                .flex_col()
                .children(list)
                .into_any_element(),
        );
    }
    rows.extend(own.removed.as_ref().map(|gone| undo_row(gone, own, cx)));
    if own.form.is_some() && edited.is_none() {
        rows.push(form(p, cx));
    } else {
        rows.push(add_row(own, cx));
    }
    group(Some(t!("owncmd.title")), rows)
}

/// One command: its program's icon, its name over its command line, and Edit and Remove.
fn command_row(command: &CustomCommand, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let icon = match crate::menu_pin_looks::icon(command.key()) {
        Some(icon) => row_icon(Icon::Bolt, theme::clear())
            .relative()
            .child(img(icon.shown()).absolute().size(theme::icon())),
        None => row_icon(Icon::Bolt, theme::text_muted()),
    };
    let (edit, gone) = (command.id.clone(), command.id.clone());
    let button = |id: &str, label: String| {
        Button::new(SharedString::from(format!("{id}-{}", command.id)), label)
            .selector(format!("{id} {}", command.name))
            .in_row()
            .key_stop()
    };
    div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::label_scope(command.name.clone().into()))
        })
        .child(icon)
        .child(row_text(
            command.name.clone().into(),
            Some(
                div()
                    .truncate()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(command.run.clone())
                    .into_any_element(),
            ),
        ))
        .child(
            div()
                .flex_none()
                .flex()
                .gap(theme::s_8())
                .child(
                    button("owncmd-edit", t!("owncmd.edit").into_owned()).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.edit_command(Some(&edit), window, cx);
                        },
                    )),
                )
                .child(
                    button("owncmd-remove", t!("openwith.remove").into_owned()).on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.remove_command(&gone, window, cx);
                        }),
                    ),
                ),
        )
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        })
        .into_any_element()
}

/// The last row: "Add a command", with a line on what one is while there are none.
fn add_row(own: &OwnCommands, cx: &mut Context<SettingsPanel>) -> AnyElement {
    div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(row_icon(Icon::Plus, theme::text_muted()))
        .child(row_text(
            t!("owncmd.add").into_owned().into(),
            Some(row_desc(t!("owncmd.add_desc"))),
        ))
        .child(
            Button::new("owncmd-add", t!("owncmd.add_button").into_owned())
                .in_row()
                .key_stop()
                .track_focus(&own.add_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.edit_command(None, window, cx);
                })),
        )
        .into_any_element()
}

/// After a command was removed: which, and "Undo".
fn undo_row(gone: &Removed, own: &OwnCommands, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let text = SharedString::from(t!("owncmd.removed", name = gone.command.name).into_owned());
    div()
        .id("owncmd-removed")
        .a11y_live(gpui::Role::Status, text.clone())
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(row_icon(Icon::Trash, theme::text_muted()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme::text_muted())
                .child(text),
        )
        .child(
            Button::new("owncmd-undo", t!("settings.reset_undo").into_owned())
                .in_row()
                .key_stop()
                .track_focus(&own.undo_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    if let Some(gone) = this.own_commands.removed.take() {
                        set(cx, |s| gone.put_back(s));
                    }
                    window.focus(&this.own_commands.add_focus, cx);
                    cx.notify();
                })),
        )
        .into_any_element()
}

/// A part of the form: what it asks over the control.
fn asked(label: &str, control: impl IntoElement) -> gpui::Div {
    let label = t!(label).into_owned();
    div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::label_scope(label.clone().into()))
        })
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(label),
        )
        .child(control)
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        })
}

/// One of the things a command can be for, as the form ticks it.
type Flag = fn(&mut CustomCommand) -> &mut bool;

fn form(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let Some(form) = p.panel.own_commands.form.as_ref() else {
        return div().into_any_element();
    };
    let draft = &form.draft;
    let run = div()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(field(&form.run, p.window, cx).flex_1().min_w_0())
        .child(text_button(
            "owncmd-browse",
            t!("settings.browse"),
            cx.listener(|_, _: &ClickEvent, _, cx| {
                cx.emit(SettingsEvent::Browse(Browse::CommandProgram));
            }),
        ));
    let chips = div()
        .flex()
        .flex_wrap()
        .gap(theme::s_6())
        .children(PLACEHOLDERS.map(|(name, meaning)| chip(name, meaning, cx)));
    let check = |id: &'static str, label: &str, on: bool, flag: Flag| {
        let view = cx.entity().downgrade();
        Checkbox::new(id, t!(label).into_owned(), on)
            .key_stop()
            .on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |panel, cx| {
                    if let Some(form) = panel.own_commands.form.as_mut() {
                        *flag(&mut form.draft) = on;
                        cx.notify();
                    }
                });
            })
    };
    let places = div()
        .flex()
        .flex_wrap()
        .gap_x(theme::s_24())
        .gap_y(theme::s_8())
        .child(check("owncmd-files", "owncmd.on_files", draft.files, |f| {
            &mut f.files
        }))
        .child(check(
            "owncmd-folders",
            "owncmd.on_folders",
            draft.folders,
            |f| &mut f.folders,
        ))
        .child(check(
            "owncmd-background",
            "owncmd.on_background",
            draft.background,
            |f| &mut f.background,
        ));
    let wrong = form.problem(cx).map(SharedString::from);
    let shown = Rc::clone(&form.shown);
    div()
        .id("owncmd-form")
        .debug_selector(|| "owncmd-form".to_owned())
        .relative()
        .child(
            canvas(
                move |bounds, window, _| {
                    if !shown.replace(true) {
                        crate::keynav::show(bounds, window);
                    }
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .px(theme::s_16())
        .py(theme::s_16())
        .flex()
        .flex_col()
        .gap(theme::s_16())
        .child(asked("owncmd.name", field(&form.name, p.window, cx)))
        .child(asked("owncmd.run", run).child(div().mt(theme::s_4()).child(chips)))
        .child(asked("owncmd.shown_on", places))
        // Only files have a type.
        .when(draft.files, |d| {
            d.child(asked("owncmd.types", field(&form.types, p.window, cx)))
        })
        .children(wrong.map(problem_line))
        .child(save_or_cancel(cx))
        .into_any_element()
}

/// The form's buttons.
fn save_or_cancel(cx: &Context<SettingsPanel>) -> impl IntoElement {
    div()
        .flex()
        .justify_end()
        .gap(theme::s_8())
        .child(
            Button::new("owncmd-save", t!("owncmd.save").into_owned())
                .variant(ButtonVariant::Primary)
                .key_stop()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.save_command(window, cx);
                })),
        )
        .child(
            Button::new("owncmd-cancel", t!("confirm.cancel").into_owned())
                .key_stop()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.close_command_form(window, cx);
                })),
        )
}

/// What keeps the form from being saved, read out as it appears.
fn problem_line(text: SharedString) -> impl IntoElement {
    div()
        .id("owncmd-problem")
        .debug_selector(|| "owncmd-problem".to_owned())
        .a11y_live(gpui::Role::Alert, text.clone())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .text_size(theme::fs_12())
        .text_color(theme::danger())
        .child(
            svg()
                .path(Icon::Info.path())
                .flex_none()
                .size(theme::icon_sm())
                .text_color(theme::danger()),
        )
        .child(div().min_w_0().child(text))
}

/// A placeholder that a click writes into the command line, where the caret is.
fn chip(name: &'static str, meaning: &'static str, cx: &mut Context<SettingsPanel>) -> Button {
    Button::new(name, format!("{name}  {}", t!(meaning)))
        .in_row()
        .key_stop()
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            let Some(form) = this.own_commands.form.as_ref() else {
                return;
            };
            let input = form.run.clone();
            // As if typed, and as an argument of its own after another placeholder.
            input.update(cx, |input, cx| {
                let at = (input.selected_text_range(true, window, cx)).map_or(0, |s| s.range.start);
                let before = at
                    .checked_sub(1)
                    .and_then(|last| input.text_for_range(last..at, &mut None, window, cx));
                let text = if before.as_deref() == Some("}") {
                    format!(" {name}")
                } else {
                    name.to_owned()
                };
                input.replace_text_in_range(None, &text, window, cx);
            });
            window.focus(&input.focus_handle(cx), cx);
        }))
}

impl SettingsPanel {
    /// Opens the form on the command `id`, or empty for a new one, with the keyboard on its name.
    fn edit_command(&mut self, id: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let commands = &SettingsStore::global(cx).read(cx).settings.commands;
        let command = id
            .and_then(|id| commands.iter().find(|c| c.id == id).cloned())
            .unwrap_or_default();
        let mut events = Vec::with_capacity(3);
        let mut input = |hint: &str, text: String| {
            let hint = t!(hint).into_owned();
            let input = cx.new(|cx| {
                let mut input = TextInput::new(hint, cx).key_stop();
                input.set_text(text, cx);
                input
            });
            events.push(cx.subscribe_in(&input, window, Self::on_form_input));
            input
        };
        let name = input("owncmd.name_hint", command.name.clone());
        let run = input("owncmd.run_hint", command.run.clone());
        let types = input("owncmd.types_hint", command.types.join(", "));
        let Ok(events) = <[Subscription; 3]>::try_from(events) else {
            return;
        };
        window.focus(&name.focus_handle(cx), cx);
        self.own_commands.removed = None;
        self.own_commands.form = Some(Form {
            draft: command,
            name,
            run,
            types,
            tried: false,
            shown: Rc::default(),
            _events: events,
        });
        cx.notify();
    }

    /// Enter in one of the form's boxes saves, Esc cancels; typing checks the command line.
    fn on_form_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.save_command(window, cx),
            InputEvent::Cancel => self.close_command_form(window, cx),
            InputEvent::Changed => cx.notify(),
        }
    }

    /// Stores what the form says, when nothing is missing in it.
    fn save_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.own_commands.form.as_mut() else {
            return;
        };
        form.tried = true;
        cx.notify();
        if form.problem(cx).is_some() {
            return;
        }
        let mut command = form.command(cx);
        if command.id.is_empty() {
            command.id = new_id(&SettingsStore::global(cx).read(cx).settings.commands);
        }
        set(cx, |s| {
            match s.commands.iter_mut().find(|c| c.id == command.id) {
                Some(kept) => {
                    if kept.run != command.run {
                        // The icon noted may be of another program: it is read again.
                        crate::menu_pin_looks::forget(command.key());
                    }
                    *kept = command;
                }
                // A new one, or one removed elsewhere meanwhile.
                None => s.commands.push(command),
            }
        });
        self.close_command_form(window, cx);
    }

    /// Reads the icons of the programs `commands` run that aren't known yet, off the UI thread,
    /// for the rows here and in the menus. Each command line is asked about once.
    fn read_command_icons(
        &self,
        commands: &[CustomCommand],
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let asked = &self.own_commands.asked;
        asked
            .borrow_mut()
            .retain(|key, _| commands.iter().any(|c| c.key() == *key));
        let mut new = Vec::new();
        for command in commands {
            let key = command.key();
            if asked.borrow().get(key) == Some(&command.run) {
                continue;
            }
            asked.borrow_mut().insert(key, command.run.clone());
            if crate::menu_pin_looks::icon(key).is_none()
                && let Ok(line) = command.parsed()
            {
                new.push((key, command.run.clone(), line.program));
            }
        }
        if new.is_empty() {
            return;
        }
        let px = crate::media::icon_source_px(f32::from(theme::icon()), window.scale_factor());
        let shell = Arc::clone(&self.shell);
        let (tx, rx) = flume::unbounded();
        crate::explorer::spawn_thread("command-icons", move || {
            for (key, run, program) in new {
                if let Some(icon) = program_icon(&*shell, &program, px) {
                    let _ = tx.send((key, run, icon));
                }
            }
        });
        let asked = Rc::clone(asked);
        cx.spawn(async move |this, cx| {
            while let Ok((key, run, icon)) = rx.recv_async().await {
                // The command may run something else by now.
                if asked.borrow().get(key) != Some(&run) {
                    continue;
                }
                let image = crate::media::to_render_image(icon);
                if let Some(icon) = image.map(crate::media::MenuIcon::new) {
                    crate::menu_pin_looks::remember(key, Some(&icon), false);
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }

    /// Closes the form; the keyboard goes to "Add a command".
    pub(super) fn close_command_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.own_commands.form = None;
        window.focus(&self.own_commands.add_focus, cx);
        cx.notify();
    }

    /// Removes the command `id`; "Undo" takes its place, with the keyboard on it.
    fn remove_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut removed = None;
        set(cx, |s| removed = remove(s, id));
        if removed.is_some() {
            self.own_commands.removed = removed;
            window.focus(&self.own_commands.undo_focus, cx);
        }
        cx.notify();
    }

    /// The program picked with Browse: the start of the command line, and the name while that is
    /// empty.
    pub(in crate::workspace) fn command_program(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(form) = self.own_commands.form.as_ref() else {
            return;
        };
        let line = line_for(path);
        form.run
            .update(cx, |input, cx| input.replace_text(line, cx));
        form.name.update(cx, |input, cx| {
            if input.committed_text().trim().is_empty() {
                input.replace_text(crate::explorer::app_name(path), cx);
            }
        });
        cx.notify();
    }
}
