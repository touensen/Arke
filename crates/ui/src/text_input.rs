//! Text input with IME composition (Zhuyin, Cangjie, etc.) and candidate window positioning: one
//! line, or the text wrapped onto several (the rename box under an icon, #982).
//!
//! Adapted from GPUI's `examples/input.rs` (gpui-pre 0.3.11 / zed@f816e1f). Original license:
//! Apache License 2.0, Copyright Zed Industries, Inc. Full text in `THIRD_PARTY_LICENSES.md`
//! (under gpui-pre); `THIRD_PARTY_NOTICES.md` describes the adaptation.
//! Changes: theme colors, Windows shortcuts, Confirm/Cancel events, APIs such as `set_text` /
//! `select_all`.
//!
//! The key to IME is `EntityInputHandler::bounds_for_range`: it returns the on-screen position of
//! the composition range, which the platform layer (IMM32 / TSF on Windows) uses to place the
//! candidate window.

use std::ops::Range;
use std::sync::OnceLock;

use gpui::{
    AnimationExt as _, AnyElement, App, AvailableSpace, Bounds, ClickEvent, ClipboardItem, Context,
    CursorStyle, DispatchPhase, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, Font, GlobalElementId, IndentAdjustment, KeyBinding,
    LayoutId, LineFragment, LineLayout, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, Point, ShapedLine, SharedString, Style, Subscription, TextRun,
    UTF16Selection, UnderlineStyle, Window, actions, div, fill, point, prelude::*, px, relative,
    size, svg,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::click_away;
use crate::theme::{self, UiFont as _};

actions!(
    text_input,
    [
        /// Undoes the last edit.
        Undo,
        /// Deletes the selection, or the character before the caret.
        Backspace,
        /// Deletes the selection, or the character after the caret.
        Delete,
        /// Moves the caret one character left.
        Left,
        /// Moves the caret one character right.
        Right,
        /// Extends the selection one character left.
        SelectLeft,
        /// Extends the selection one character right.
        SelectRight,
        /// Moves the caret to the start of the word.
        WordLeft,
        /// Moves the caret to the end of the word.
        WordRight,
        /// Extends the selection to the start of the word.
        SelectWordLeft,
        /// Extends the selection to the end of the word.
        SelectWordRight,
        /// Deletes back to the start of the word.
        DeleteWordLeft,
        /// Deletes up to the end of the word.
        DeleteWordRight,
        /// Extends the selection to the start of the text.
        SelectHome,
        /// Extends the selection to the end of the text.
        SelectEnd,
        /// Extends the selection to the start of the text (Shift+Up in a one-line box).
        SelectUp,
        /// Extends the selection to the end of the text (Shift+Down in a one-line box).
        SelectDown,
        /// Selects all the text.
        SelectAll,
        /// Moves the caret to the start of the text.
        Home,
        /// Moves the caret to the end of the text.
        End,
        /// Pastes over the selection.
        Paste,
        /// Cuts the selection.
        Cut,
        /// Copies the selection.
        Copy,
        /// Enter: reports [`InputEvent::Confirm`].
        Confirm,
        /// Escape: reports [`InputEvent::Cancel`].
        Cancel,
        /// Opens the edit menu (the menu key, Shift+F10).
        OpenMenu,
        /// Moves up the open edit menu.
        MenuUp,
        /// Moves down the open edit menu.
        MenuDown,
    ]
);

const CONTEXT: &str = "TextInput";

/// Binds the text box's keys (in its `TextInput` key context).
pub fn bind_keys(cx: &mut App) {
    let ctx = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, ctx),
        // The same in a Windows edit box, and what some input methods send (#2565). With Ctrl as
        // well it does nothing there, so it is left alone here.
        KeyBinding::new("shift-backspace", Backspace, ctx),
        KeyBinding::new("delete", Delete, ctx),
        KeyBinding::new("left", Left, ctx),
        KeyBinding::new("right", Right, ctx),
        KeyBinding::new("shift-left", SelectLeft, ctx),
        KeyBinding::new("shift-right", SelectRight, ctx),
        // By word, as in a Windows edit box (#219).
        KeyBinding::new("ctrl-left", WordLeft, ctx),
        KeyBinding::new("ctrl-right", WordRight, ctx),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, ctx),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, ctx),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, ctx),
        KeyBinding::new("ctrl-delete", DeleteWordRight, ctx),
        KeyBinding::new("shift-home", SelectHome, ctx),
        KeyBinding::new("shift-end", SelectEnd, ctx),
        KeyBinding::new("ctrl-a", SelectAll, ctx),
        KeyBinding::new("ctrl-v", Paste, ctx),
        // The same plain-text paste, for a mouse button mapped to it (Xshell style, #428).
        KeyBinding::new("ctrl-shift-v", Paste, ctx),
        KeyBinding::new("ctrl-c", Copy, ctx),
        KeyBinding::new("ctrl-x", Cut, ctx),
        // The older keys of a Windows edit box (#1425).
        KeyBinding::new("shift-insert", Paste, ctx),
        KeyBinding::new("ctrl-insert", Copy, ctx),
        // Also with nothing selected: past the box it is the list's key, which deletes files for
        // good (#2742).
        KeyBinding::new("shift-delete", Cut, ctx),
        KeyBinding::new("ctrl-z", Undo, ctx),
        KeyBinding::new("home", Home, ctx),
        KeyBinding::new("end", End, ctx),
        KeyBinding::new("enter", Confirm, ctx),
        KeyBinding::new("escape", Cancel, ctx),
        // The edit menu from the keyboard, as in a Windows edit box.
        KeyBinding::new("shift-f10", OpenMenu, ctx),
        KeyBinding::new("menu", OpenMenu, ctx),
        KeyBinding::new("shift-menu", OpenMenu, ctx),
        // Move in the open edit menu; without one they pass on (a list or popup below the box).
        KeyBinding::new("up", MenuUp, ctx),
        KeyBinding::new("down", MenuDown, ctx),
        // As in a Windows edit box of one line (#1593).
        KeyBinding::new("shift-up", SelectUp, ctx),
        KeyBinding::new("shift-down", SelectDown, ctx),
    ]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// What a text input reports to its owner.
pub enum InputEvent {
    /// Enter was pressed.
    Confirm,
    /// Escape was pressed.
    Cancel,
    /// Content changed (typing, delete, paste, IME composition). Not fired by `set_text`.
    Changed,
}

/// How a [`rename_box`] was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameEnd {
    /// Enter was pressed.
    Enter,
    /// Escape was pressed.
    Escape,
    /// The keyboard went elsewhere.
    Blur,
}

/// A box that renames something where it is shown: `field` with `text` in it, all selected.
/// `done` hears how it was left. The caller gives it the keyboard, and keeps the subscriptions as
/// long as the box.
pub fn rename_box<T: 'static>(
    field: impl FnOnce(&mut Context<TextInput>) -> TextInput,
    text: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<T>,
    // Not `Copy`: here that is the action of Ctrl+C.
    done: impl Fn(&mut T, RenameEnd, &mut Window, &mut Context<T>) + Clone + 'static,
) -> (Entity<TextInput>, [Subscription; 2]) {
    let input = cx.new(|cx| {
        let mut input = field(cx);
        input.set_text(text, cx);
        input.select_all_text(cx);
        input
    });
    let focus = input.read(cx).focus_handle(cx);
    let left = done.clone();
    let subscriptions = [
        cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Confirm => done(this, RenameEnd::Enter, window, cx),
                InputEvent::Cancel => done(this, RenameEnd::Escape, window, cx),
                InputEvent::Changed => {}
            },
        ),
        cx.on_blur(&focus, window, move |this, window, cx| {
            left(this, RenameEnd::Blur, window, cx);
        }),
    ];
    (input, subscriptions)
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one field: masked, being selected, a tab stop"
)]
/// A text box: typing, selection, undo, IME composition, an edit menu on right-click and an
/// optional masked (password) mode. One line, or the text wrapped ([`Self::set_wrap`]).
pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    /// The line as drawn last; `None` in a box that wraps (see `last_wrap`).
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// How far the text is scrolled left so the caret stays in view when it is wider than the field.
    scroll_x: Pixels,
    /// The most rows a wrapping box grows to ([`Self::set_wrap`]); `None`: one line.
    wrap_lines: Option<usize>,
    /// A wrapping box's rows as drawn last.
    last_wrap: Option<Wrapped>,
    /// How far a wrapping box's rows are scrolled up, so the caret's row stays in view once the
    /// text takes more rows than the box shows.
    scroll_y: Pixels,
    /// The row a click (or Up and Down) put the caret on, with the caret's offset: where one row
    /// ends the next starts, and the caret stays at the end of the row it was put on rather than
    /// going to the start of the next.
    caret_row: Option<(usize, usize)>,
    /// The offset a click put the caret at against the character after it, where right-to-left
    /// text puts the two sides of a caret apart ([`CaretSide`]). Anything else that moves the
    /// caret clears it, back to the side of the character before.
    caret_before_next: Option<usize>,
    is_selecting: bool,
    /// Password field: drawn as dots, copy and cut disabled
    masked: bool,
    /// Tab stops here and the page scrolls it into view ([`Self::key_stop`]).
    key_stop: bool,
    /// Earlier states (content and selection), newest last, for Undo.
    undo: Vec<(SharedString, Range<usize>)>,
    /// What the newest Undo step is made of and where the caret sits after it, so the next
    /// character typed (or erased) there joins the same step.
    step: Option<(Step, usize)>,
    /// The edit under way is Backspace or Delete at the caret (set just before it).
    erasing: Option<Step>,
    /// Edit menu, while open.
    menu: Option<EditMenu>,
    /// Closes the edit menu when the window goes to the background.
    activation: Option<gpui::Subscription>,
    /// The most UTF-16 units the text may hold ([`Self::set_max_len`]); typing or pasting past it
    /// keeps what fits, as a Windows edit box does.
    max_len: Option<usize>,
    /// Where the window was last told an input method's candidate window goes, while the box has
    /// the keyboard ([`Self::note_ime_caret`]).
    ime_caret: Option<Bounds<Pixels>>,
}

/// Steps kept for Undo.
const UNDO_LIMIT: usize = 100;

/// A run of edits that undo together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Typing,
    Backspace,
    Delete,
}

/// The edit menu opened by right-click, Shift+F10 or the menu key.
struct EditMenu {
    position: Point<Pixels>,
    /// The clipboard held text when the menu opened.
    can_paste: bool,
    /// Row chosen with the arrow keys (an index into [`MENU_ROWS`]); Enter runs it.
    highlighted: Option<usize>,
    /// The window it is drawn in (`popup.rs`).
    popup: crate::popup::Single,
}

/// The edit menu's rows, in Windows order.
const MENU_ROWS: [EditCommand; 6] = [
    EditCommand::Undo,
    EditCommand::Cut,
    EditCommand::Copy,
    EditCommand::Paste,
    EditCommand::Delete,
    EditCommand::SelectAll,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A row of the edit menu.
pub enum EditCommand {
    /// Undo the last edit.
    Undo,
    /// Cut the selection.
    Cut,
    /// Copy the selection.
    Copy,
    /// Paste over the selection.
    Paste,
    /// Delete the selection.
    Delete,
    /// Select all the text.
    SelectAll,
}

/// The text of the edit menu's rows, in the user's language. The app hands in its own menu's words
/// ([`set_edit_labels`]) so both menus read the same; until it does, they are in English.
static EDIT_LABELS: OnceLock<fn(EditCommand) -> SharedString> = OnceLock::new();

/// Sets the text of the edit menu's rows. The first call wins: it is made once, at startup (and
/// with the same function by each test).
pub fn set_edit_labels(label: fn(EditCommand) -> SharedString) {
    // Already set means set to the same words; nothing to do.
    let _ = EDIT_LABELS.set(label);
}

fn edit_label(command: EditCommand) -> SharedString {
    if let Some(label) = EDIT_LABELS.get() {
        return label(command);
    }
    match command {
        EditCommand::Undo => "Undo",
        EditCommand::Cut => "Cut",
        EditCommand::Copy => "Copy",
        EditCommand::Paste => "Paste",
        EditCommand::Delete => "Delete",
        EditCommand::SelectAll => "Select all",
    }
    .into()
}

/// The keys that do `command` in a text box, as its row in the edit menu shows them and as a
/// screen reader is told them.
const fn edit_keys(command: EditCommand) -> &'static str {
    match command {
        EditCommand::Undo => "Ctrl+Z",
        EditCommand::Cut => "Ctrl+X",
        EditCommand::Copy => "Ctrl+C",
        EditCommand::Paste => "Ctrl+V",
        EditCommand::Delete => "Del",
        EditCommand::SelectAll => "Ctrl+A",
    }
}

/// Glyph drawn for each character in a password field
const MASK: &str = "•";

impl EventEmitter<InputEvent> for TextInput {}

impl TextInput {
    /// A field Tab stops at, on a page that moves through its controls with Tab (Settings, #322;
    /// see `keynav.rs`).
    #[must_use]
    pub fn key_stop(mut self) -> Self {
        // A tracked handle is a tab stop by its own setting, not the element's.
        self.focus_handle = self.focus_handle.tab_index(0).tab_stop(true);
        self.key_stop = true;
        self
    }

    /// An empty text box showing `placeholder`.
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_x: Pixels::ZERO,
            wrap_lines: None,
            last_wrap: None,
            scroll_y: Pixels::ZERO,
            caret_row: None,
            caret_before_next: None,
            is_selecting: false,
            masked: false,
            key_stop: false,
            undo: Vec::new(),
            step: None,
            erasing: None,
            menu: None,
            activation: None,
            max_len: None,
            ime_caret: None,
        }
    }

    /// Caps what typing and pasting can make the text: at most `units` UTF-16 units. Text set
    /// from outside ([`Self::set_text`]) isn't cut.
    pub fn set_max_len(&mut self, units: usize) {
        self.max_len = Some(units);
    }

    /// Make this a password field: content drawn as dots, copy and cut do nothing (passwords stay
    /// off the clipboard).
    pub fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        self.masked = masked;
        cx.notify();
    }

    /// Wraps the text onto as many rows as it takes, each centered, the box growing down to at
    /// most `max_lines` rows and scrolling inside past that, as File Explorer's rename box under
    /// an icon (#982). `None`: one line, scrolled sideways (the default). Up and Down move between
    /// the rows, and Home and End go to the row's start and end (with Shift they select). Not for
    /// a password field.
    pub fn set_wrap(&mut self, max_lines: Option<usize>, cx: &mut Context<Self>) {
        let max_lines = max_lines.map(|lines| lines.max(1));
        if self.wrap_lines == max_lines {
            return;
        }
        self.wrap_lines = max_lines;
        // The layout drawn last is the other kind; the next frame lays it out again.
        self.last_layout = None;
        self.last_wrap = None;
        self.scroll_x = Pixels::ZERO;
        self.scroll_y = Pixels::ZERO;
        self.caret_row = None;
        cx.notify();
    }

    /// The row the caret was put on, if it is still where it was put ([`Self::caret_row`]).
    fn pinned_row(&self) -> Option<usize> {
        self.caret_row
            .filter(|&(offset, _)| offset == self.cursor_offset())
            .map(|(_, row)| row)
    }

    /// Content byte offset -> offset in the drawn line (password dots differ in length from the
    /// characters).
    fn display_offset(&self, offset: usize) -> usize {
        if !self.masked {
            return offset;
        }
        let offset = offset.min(self.content.len());
        self.content
            .char_indices()
            .take_while(|(at, _)| *at < offset)
            .count()
            * MASK.len()
    }

    /// The text drawn: the placeholder while empty, dots for a password, otherwise the content.
    fn drawn_text(&self) -> SharedString {
        if self.content.is_empty() {
            self.placeholder.clone()
        } else if self.masked {
            SharedString::from(MASK.repeat(self.content.chars().count()))
        } else {
            self.content.clone()
        }
    }

    /// Offset in the drawn line -> content byte offset.
    fn content_offset(&self, display: usize) -> usize {
        if !self.masked {
            return display;
        }
        self.content
            .char_indices()
            .nth(display / MASK.len())
            .map_or(self.content.len(), |(at, _)| at)
    }

    /// The selected byte range (empty: the caret).
    pub fn selection(&self) -> Range<usize> {
        self.selected_range.clone()
    }

    /// The text, including an uncommitted IME composition (see [`Self::committed_text`]).
    pub fn text(&self) -> &str {
        &self.content
    }

    /// Whether the right-click edit menu is open.
    pub const fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Text without the uncommitted IME composition. Live filtering uses this so phonetic symbols
    /// aren't matched.
    pub fn committed_text(&self) -> String {
        match &self.marked_range {
            Some(r) => format!("{}{}", &self.content[..r.start], &self.content[r.end..]),
            None => self.content.to_string(),
        }
    }

    /// The text a search or filter box matches while the user types: the committed text, plus
    /// the IME composition when that is already a finished character. A Korean IME composes
    /// the last syllable in place (`케`), which is the text the user means, so results follow
    /// each key rather than lagging a syllable behind. A pinyin or kana composition is still
    /// phonetic input and a lone jamo is half a syllable: those are left out, as in
    /// [`Self::committed_text`].
    pub fn query_text(&self) -> String {
        match &self.marked_range {
            Some(r) if is_hangul_syllables(&self.content[r.clone()]) => self.content.to_string(),
            _ => self.committed_text(),
        }
    }

    /// Replaces the text and puts the caret at its end. Reports no [`InputEvent::Changed`].
    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.content = text.into();
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        self.marked_range = None;
        // Setting the text from outside starts over: Undo only covers what was typed since.
        self.undo.clear();
        self.step = None;
        self.menu = None;
        cx.notify();
    }

    /// Replaces the whole text on the user's behalf (Tab completing a typed path, a search filter
    /// written into the box): one Undo step takes it back to what was there. Like `set_text`, it
    /// fires no `Changed` and puts the caret at the end.
    pub fn replace_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        if text == self.content && self.marked_range.is_none() {
            self.selected_range = text.len()..text.len();
            self.selection_reversed = false;
            cx.notify();
            return;
        }
        self.push_undo();
        self.content = text;
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        self.marked_range = None;
        self.step = None;
        self.menu = None;
        cx.notify();
    }

    /// Tests: where the text was last drawn, to click in it. Kept: a screen reader isn't given
    /// where things are, and every field draws the same element id.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn bounds_for_test(&self) -> Option<Bounds<Pixels>> {
        self.last_bounds
    }

    /// Replaces the text shown while the box is empty.
    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    /// Select a byte range (clamped to character boundaries).
    pub fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let end = range.end.min(self.content.len());
        let start = range.start.min(end);
        if self.content.is_char_boundary(start) && self.content.is_char_boundary(end) {
            self.selected_range = start..end;
            self.selection_reversed = false;
            cx.notify();
        }
    }

    /// Selects all the text.
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        cx.notify();
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx);
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.previous_word(self.cursor_offset()), window, cx);
    }

    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.next_word(self.cursor_offset()), window, cx);
    }

    fn select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(self.previous_word(self.cursor_offset()), window, cx);
    }

    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(self.next_word(self.cursor_offset()), window, cx);
    }

    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_edge(false, true, window, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_edge(true, true, window, cx);
    }

    /// Home or End (`end`), moving the caret or with Shift (`select`) the selection: to the start
    /// or the end of the text, in a box that wraps of the row the caret is on, as in an edit box of
    /// several lines.
    fn go_to_edge(&mut self, end: bool, select: bool, window: &Window, cx: &mut Context<Self>) {
        let row_edge = self.last_wrap.as_ref().map(|wrapped| {
            let cursor = self.display_offset(self.cursor_offset());
            let row = wrapped.caret_row(cursor, self.pinned_row());
            let edge = if end {
                wrapped.end_of(row)
            } else {
                wrapped.rows.get(row).map_or(0, |r| r.start)
            };
            (edge, row)
        });
        let offset = match row_edge {
            Some((edge, _)) => self.content.floor_char_boundary(self.content_offset(edge)),
            None if end => self.content.len(),
            None => 0,
        };
        if select {
            self.select_to(offset, window, cx);
        } else {
            self.move_to(offset, window, cx);
        }
        // Where one row ends the next starts: the caret stays on the row it was sent to.
        self.caret_row = row_edge.map(|(_, row)| (offset, row));
    }

    /// Ctrl+Backspace: erases back to the start of the word (a selection is erased instead).
    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            let to = self.previous_word(self.cursor_offset());
            if to == self.cursor_offset() {
                return;
            }
            self.select_to(to, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Ctrl+Delete: erases up to the start of the next word.
    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            let to = self.next_word(self.cursor_offset());
            if to == self.cursor_offset() {
                return;
            }
            self.select_to(to, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_edge(false, false, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_edge(true, false, window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx);
            self.erasing = Some(Step::Backspace);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx);
            self.erasing = Some(Step::Delete);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Enter: runs the row chosen in the edit menu (or only closes the menu), otherwise confirms.
    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_ref() {
            match menu.highlighted.map(|ix| MENU_ROWS[ix]) {
                Some(command) if self.can(command) => self.run_edit(command, window, cx),
                _ => self.close_menu(cx),
            }
            return;
        }
        cx.emit(InputEvent::Confirm);
    }

    /// Shift+F10 or the menu key: the edit menu under the caret, its first usable row chosen.
    fn open_menu_from_keyboard(&mut self, _: &OpenMenu, _: &mut Window, cx: &mut Context<Self>) {
        let position = match (self.last_bounds, self.last_layout.as_ref()) {
            (Some(bounds), _) if self.last_wrap.is_some() => {
                let cursor = self.display_offset(self.cursor_offset());
                self.last_wrap.as_ref().map_or_else(
                    || bounds.bottom_left(),
                    |wrapped| {
                        let at = wrapped.caret_at(cursor, self.caret_side(), self.pinned_row());
                        point(
                            bounds.left() + at.x,
                            bounds.top() + at.y + wrapped.line_height,
                        )
                    },
                )
            }
            (Some(bounds), Some(line)) => {
                let cursor = self.display_offset(self.cursor_offset());
                let x = caret_x(line, cursor, self.caret_side());
                point(bounds.left() + x - self.scroll_x, bounds.bottom())
            }
            (Some(bounds), None) => bounds.bottom_left(),
            _ => point(px(0.), px(0.)),
        };
        self.show_menu(position, cx);
        self.move_in_menu(true, cx);
    }

    fn menu_up(&mut self, _: &MenuUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_none() {
            if !self.move_by_row(false, false, window, cx) {
                cx.propagate();
            }
            return;
        }
        self.move_in_menu(false, cx);
    }

    fn menu_down(&mut self, _: &MenuDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_none() {
            if !self.move_by_row(true, false, window, cx) {
                cx.propagate();
            }
            return;
        }
        self.move_in_menu(true, cx);
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to_end(false, window, cx);
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to_end(true, window, cx);
    }

    /// Shift+Up or Shift+Down: in a box of one line the selection to the start or the end of the
    /// text, as in a Windows edit box; in a box that wraps the selection to the row above or
    /// below, and past the first or last row to the start or the end. The open edit menu takes the
    /// keys as Up and Down.
    fn select_to_end(&mut self, end: bool, window: &Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.move_in_menu(end, cx);
        } else if self.wrap_lines.is_some() {
            // False only before the first frame has drawn the rows: the key goes on as before.
            if !self.move_by_row(end, true, window, cx) {
                cx.propagate();
            }
        } else {
            self.select_to(if end { self.content.len() } else { 0 }, window, cx);
        }
    }

    /// Up or Down in a box that wraps: the caret to the row above or below, under where it is,
    /// as in a Windows edit box of several lines; with `extend` (Shift) the selection reaches
    /// there instead, and past the first or last row the start or the end of the text. False where
    /// there is no such row (or the box doesn't wrap), so the key goes on to what is around the
    /// box, as in a one-line box.
    fn move_by_row(
        &mut self,
        down: bool,
        extend: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(wrapped) = self.last_wrap.as_ref() else {
            return false;
        };
        let cursor = self.display_offset(self.cursor_offset());
        let pinned = self.pinned_row();
        let row = wrapped.caret_row(cursor, pinned);
        let target = if down {
            Some(row + 1)
        } else {
            row.checked_sub(1)
        };
        let Some(target) = target.filter(|&target| target < wrapped.rows.len()) else {
            if extend {
                self.select_to(if down { self.content.len() } else { 0 }, window, cx);
            }
            return extend;
        };
        let x = wrapped.caret_at(cursor, self.caret_side(), pinned).x;
        let (offset, side) = wrapped.offset_in_row(target, x);
        let offset = self
            .content
            .floor_char_boundary(self.content_offset(offset));
        if extend {
            self.select_to(offset, window, cx);
        } else {
            self.move_to(offset, window, cx);
        }
        self.set_clicked_side(offset, side);
        self.caret_row = Some((offset, target));
        true
    }

    /// Chooses the next (or previous) usable row of the open menu, wrapping around.
    fn move_in_menu(&mut self, forward: bool, cx: &mut Context<Self>) {
        let usable: Vec<usize> = (0..MENU_ROWS.len())
            .filter(|&ix| self.can(MENU_ROWS[ix]))
            .collect();
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let next = match (menu.highlighted, forward) {
            (None, true) => usable.first().copied(),
            (None, false) => usable.last().copied(),
            (Some(at), true) => usable
                .iter()
                .copied()
                .find(|&ix| ix > at)
                .or_else(|| usable.first().copied()),
            (Some(at), false) => usable
                .iter()
                .rev()
                .copied()
                .find(|&ix| ix < at)
                .or_else(|| usable.last().copied()),
        };
        menu.highlighted = next;
        cx.notify();
    }

    /// Esc closes the edit menu first; only without one does it cancel the edit.
    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
            return;
        }
        cx.emit(InputEvent::Cancel);
    }

    /// Records the current state before an edit, unless the edit continues the last step (typing
    /// at the caret, Backspace or Delete again at the caret, an IME composition in progress).
    /// `erasing` is the edit when it is Backspace or Delete at the caret.
    fn remember(&mut self, range: &Range<usize>, new_text: &str, erasing: Option<Step>) {
        let continues = self.marked_range.is_some()
            || match (erasing, self.step) {
                (None, Some((Step::Typing, at))) => {
                    range.is_empty() && !new_text.is_empty() && at == range.start
                }
                (Some(Step::Backspace), Some((Step::Backspace, at))) => at == range.end,
                (Some(Step::Delete), Some((Step::Delete, at))) => at == range.start,
                _ => false,
            };
        if !continues {
            self.push_undo();
        }
    }

    fn push_undo(&mut self) {
        if self.undo.len() >= UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo
            .push((self.content.clone(), self.selected_range.clone()));
    }

    /// An edit left the text as the newest Undo step has it (an IME composition given up, a paste
    /// of the same text): that step would undo nothing, so it goes.
    fn drop_empty_step(&mut self) {
        if self.marked_range.is_none()
            && self
                .undo
                .last()
                .is_some_and(|(content, _)| *content == self.content)
        {
            self.undo.pop();
        }
    }

    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        // Mid-composition the IME owns the text being composed; undoing under it would leave the
        // composition pointing at text that is gone.
        if self.marked_range.is_some() {
            return;
        }
        let Some((content, selected)) = self.undo.pop() else {
            return;
        };
        self.content = content;
        self.selected_range = selected;
        self.selection_reversed = false;
        self.marked_range = None;
        self.step = None;
        self.menu = None;
        window.notify_text_input_changed(&self.focus_handle);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    /// Right-click: keeps the selection wherever in the box it lands, so Cut and Copy act on it,
    /// as in Notepad and File Explorer's address bar and rename box (#693). Without a selection
    /// it puts the caret there. Then it opens the edit menu.
    fn on_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The row or bar around the box has its own right-click menu.
        cx.stop_propagation();
        window.focus(&self.focus_handle, cx);
        self.is_selecting = false;
        if self.selected_range.is_empty() {
            let (at, side) = self.index_for_mouse_position(event.position);
            self.move_to(at, window, cx);
            self.set_clicked_side(at, side);
            self.set_clicked_row(at, event.position);
        }
        self.show_menu_for_pointer(event.position, window, cx);
    }

    /// Opens the edit menu at `position` (window coordinates), focusing the box. For a box drawn
    /// as plain text until it is used (the search box holding a query), which places the caret
    /// itself first.
    pub fn open_menu_at(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.show_menu_for_pointer(position, window, cx);
    }

    /// [`Self::show_menu`] for a menu opened with the mouse (or a screen reader's click). With a
    /// screen reader attached the first usable row is chosen at once, as it is when the keyboard
    /// opens the menu: the menu never takes focus itself, so without a row reported as focused
    /// the reader says nothing and the arrow keys have nothing it follows (#1842). Sighted mouse
    /// users see no row lit until they press a key.
    fn show_menu_for_pointer(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.show_menu(position, cx);
        if window.is_a11y_active() {
            self.move_in_menu(true, cx);
        }
    }

    fn show_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let can_paste = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .is_some_and(|text| !text.is_empty());
        self.menu = Some(EditMenu {
            position,
            can_paste,
            highlighted: None,
            popup: crate::popup::Single::new(),
        });
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    /// Whether `command` applies now (the menu's rows are greyed out otherwise).
    fn can(&self, command: EditCommand) -> bool {
        let selected = !self.selected_range.is_empty();
        match command {
            EditCommand::Undo => !self.undo.is_empty(),
            // Passwords stay off the clipboard.
            EditCommand::Cut | EditCommand::Copy => selected && !self.masked,
            EditCommand::Paste => self.menu.as_ref().is_some_and(|menu| menu.can_paste),
            EditCommand::Delete => selected,
            EditCommand::SelectAll => !self.content.is_empty(),
        }
    }

    fn run_edit(&mut self, command: EditCommand, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(cx);
        match command {
            EditCommand::Undo => self.undo(&Undo, window, cx),
            EditCommand::Cut => self.cut(&Cut, window, cx),
            EditCommand::Copy => self.copy(&Copy, window, cx),
            EditCommand::Paste => self.paste(&Paste, window, cx),
            EditCommand::Delete => {
                if !self.selected_range.is_empty() {
                    self.replace_text_in_range(None, "", window, cx);
                }
            }
            EditCommand::SelectAll => self.select_all(&SelectAll, window, cx),
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (at, side) = self.index_for_mouse_position(event.position);
        // Double-click selects the word, triple-click everything, as in a Windows edit box (#284).
        if event.click_count >= 2 && !event.modifiers.shift {
            self.is_selecting = false;
            let range = if event.click_count == 2 && !self.masked {
                word_at(&self.content, at)
            } else {
                0..self.content.len()
            };
            self.selected_range = range;
            self.selection_reversed = false;
            self.caret_before_next = None;
            self.step = None;
            window.notify_text_selection_changed(&self.focus_handle);
            cx.notify();
            return;
        }
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(at, window, cx);
        } else {
            self.move_to(at, window, cx);
        }
        self.set_clicked_side(at, side);
        self.set_clicked_row(at, event.position);
    }

    const fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            let (at, side) = self.index_for_mouse_position(event.position);
            self.select_to(at, window, cx);
            self.set_clicked_side(at, side);
            self.set_clicked_row(at, event.position);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            // A paste is a step of its own: it doesn't join the word typed before it, and what is
            // typed after it doesn't join the paste.
            self.step = None;
            self.replace_text_in_range(None, &text.replace(['\r', '\n'], " "), window, cx);
            self.step = None;
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.caret_before_next = None;
        self.caret_row = None;
        self.step = None;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    const fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    /// Where the caret goes for the mouse at `position`, and the side it is drawn on (#868): the
    /// line is measured from where it was drawn, scrolled by `scroll_x` as the drawing was.
    fn index_for_mouse_position(&self, position: Point<Pixels>) -> (usize, CaretSide) {
        let start = (0, CaretSide::default());
        if self.content.is_empty() {
            return start;
        }
        // A box that wraps: the row under the pointer (the top or bottom one above or below the
        // box), then the place in it.
        if let (Some(bounds), Some(wrapped)) = (self.last_bounds.as_ref(), self.last_wrap.as_ref())
        {
            let (offset, side, _) = wrapped.hit(position - bounds.origin);
            return (
                self.content
                    .floor_char_boundary(self.content_offset(offset)),
                side,
            );
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return start;
        };
        // One line: only how far along it the pointer is counts, so a drag that leaves the box
        // above or below keeps its place, as in a Windows edit box (#2633).
        let (offset, side) = offset_for_x(line, position.x - bounds.left() + self.scroll_x);
        // `line` is from the last frame. If the text changed since (Tab completing the path during
        // a drag), the offset may be past the end or inside a character of the new text.
        (
            self.content
                .floor_char_boundary(self.content_offset(offset)),
            side,
        )
    }

    /// After a click or drag put the caret at `offset`: draw it on the `side` the pointer was.
    fn set_clicked_side(&mut self, offset: usize, side: CaretSide) {
        self.caret_before_next = (side == CaretSide::BeforeNext).then_some(offset);
    }

    /// After a click or drag at `position` put the caret at `offset` in a box that wraps: keep it
    /// on the row clicked, where that row's end is the next one's start.
    fn set_clicked_row(&mut self, offset: usize, position: Point<Pixels>) {
        self.caret_row = match (self.last_bounds, self.last_wrap.as_ref()) {
            (Some(bounds), Some(wrapped)) if !self.content.is_empty() => {
                let (_, _, row) = wrapped.hit(position - bounds.origin);
                Some((offset, row))
            }
            _ => None,
        };
    }

    /// Where the text in `range_utf16` is drawn in a box drawn at `bounds`: what an input method
    /// places its candidate window by. It is read from the text as drawn last, and an input method
    /// asks between an edit and the frame that draws it (the composition it just changed, the
    /// selection it just replaced). Text that changed since is answered as far as it is the same,
    /// which reaches where the composition starts; before, the answer was none until the next
    /// frame, and the candidate window went to a corner of the screen or didn't show (#2140).
    fn ime_bounds(
        &self,
        range_utf16: &Range<usize>,
        bounds: Bounds<Pixels>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(range_utf16);
        let drawn = self.drawn_text();
        // Offsets in the drawn text (dots in a password field), kept to the part laid out as it
        // is now.
        let at = |laid_out: &str, offset: usize| {
            self.display_offset(offset)
                .min(same_prefix_len(laid_out, &drawn))
        };
        if let Some(wrapped) = self.last_wrap.as_ref() {
            // A box that wraps: on the row the range starts on, across it as far as it goes
            // there. Empty, the caret is where the first row starts, as it is drawn.
            let side = CaretSide::default();
            let pinned = self.pinned_row();
            let from = wrapped.caret_at(at(&wrapped.text, range.start), side, pinned);
            let to = wrapped.caret_at(at(&wrapped.text, range.end), side, pinned);
            let (left, right) = if from.y == to.y {
                (from.x.min(to.x), from.x.max(to.x))
            } else {
                (from.x, from.x)
            };
            return Some(Bounds::from_corners(
                point(bounds.left() + left, bounds.top() + from.y),
                point(
                    bounds.left() + right,
                    bounds.top() + from.y + wrapped.line_height,
                ),
            ));
        }
        // An empty box shows its placeholder, so the laid out text isn't the content: the caret
        // is at the start. An input method asks before the first character (composition starts),
        // and without an answer Windows puts its candidate window in a corner of the screen
        // (#876: the search box, the new tab box).
        if self.content.is_empty() {
            let left = bounds.left() - self.scroll_x;
            return Some(Bounds::from_corners(
                point(left, bounds.top()),
                point(left, bounds.bottom()),
            ));
        }
        let last_layout = self.last_layout.as_ref()?;
        let left = bounds.left() - self.scroll_x;
        // In right-to-left text the range starts on the right (#868).
        let side = CaretSide::default();
        let (from, to) = (
            caret_x(last_layout, at(&last_layout.text, range.start), side),
            caret_x(last_layout, at(&last_layout.text, range.end), side),
        );
        Some(Bounds::from_corners(
            point(left + from.min(to), bounds.top()),
            point(left + from.max(to), bounds.bottom()),
        ))
    }

    /// Notes, as the box is drawn, where an input method's candidate window goes now (what the
    /// window works out from the composition or the caret), and whether that moved since the
    /// window was last told. Windows is told only when a composition starts otherwise, and some
    /// input methods read where it goes before that, or follow the caret as the text is composed:
    /// a box that just took the keyboard (a rename box under the name it renames) had never been
    /// told, so they went by where the last one was, or by nothing (#2140). Told on the next
    /// frame (`Window::invalidate_character_coordinates`), only when it moved.
    fn note_ime_caret(&mut self, focused: bool, bounds: Bounds<Pixels>) -> bool {
        let caret = if focused {
            let marked = self
                .marked_range
                .as_ref()
                .map(|range| self.range_to_utf16(range));
            let selection = UTF16Selection {
                range: self.range_to_utf16(&self.selected_range),
                reversed: self.selection_reversed,
            };
            gpui::PlatformInputHandler::compute_ime_candidate_bounds(marked, &selection, |range| {
                self.ime_bounds(&range, bounds)
            })
        } else {
            None
        };
        let moved = caret.is_some() && caret != self.ime_caret;
        self.ime_caret = caret;
        moved
    }

    /// The side the caret is drawn on ([`Self::caret_before_next`]).
    fn caret_side(&self) -> CaretSide {
        if self.caret_before_next == Some(self.cursor_offset()) {
            CaretSide::BeforeNext
        } else {
            CaretSide::AfterPrevious
        }
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.caret_before_next = None;
        self.caret_row = None;
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    /// Start of the word before `offset`, skipping spaces and separators first (`\`, `.`, `-` and
    /// the like end a word, so in a path it stops at each folder name). A password field has no
    /// words: its start.
    fn previous_word(&self, offset: usize) -> usize {
        if self.masked {
            return 0;
        }
        previous_word(&self.content, offset)
    }

    /// Start of the next word after `offset`, as Ctrl+Right in a Windows edit box.
    fn next_word(&self, offset: usize) -> usize {
        if self.masked {
            return self.content.len();
        }
        next_word(&self.content, offset)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        // Past the cap, only what fits goes in (a finished IME composition too).
        let new_text = match self.max_len {
            Some(max) => {
                let kept = self.content[..range.start].encode_utf16().count()
                    + self.content[range.end..].encode_utf16().count();
                fit_utf16(new_text, max.saturating_sub(kept))
            }
            None => new_text,
        };
        if new_text.is_empty() && range.is_empty() && self.marked_range.is_none() {
            // Nothing fits and nothing is replaced: the text stays as it is.
            return;
        }

        let erasing = self.erasing.take();
        self.remember(&range, new_text, erasing);
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        // Typing over a selection starts a step too, and what follows at the caret joins it; so
        // does a run of Backspace or Delete.
        self.step = if new_text.is_empty() {
            erasing.map(|kind| (kind, range.start))
        } else {
            Some((Step::Typing, self.selected_range.end))
        };
        self.menu = None;
        self.marked_range.take();
        self.drop_empty_step();
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.remember(&range, new_text, None);
        self.erasing = None;
        self.step = None;
        self.menu = None;
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        if new_text.is_empty() {
            self.marked_range = None;
            // The composition was given up.
            self.drop_empty_step();
        } else {
            self.marked_range = Some(range.start..range.start + new_text.len());
        }
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        let caret = range.start + new_text.len();
        self.selected_range = new_selected_range_utf16.map_or(caret..caret, |selected| {
            self.range_from_utf16(
                &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                    ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
            )
        });
        self.selection_reversed = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.ime_bounds(&range_utf16, bounds)
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        if let Some(wrapped) = self.last_wrap.as_ref() {
            if wrapped.text != self.content {
                return None;
            }
            let (utf8_index, _, _) = wrapped.hit(line_point);
            return Some(self.offset_to_utf16(utf8_index));
        }
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.content {
            return None;
        }
        let (utf8_index, _) = offset_for_x(last_layout, line_point.x + self.scroll_x);
        Some(self.offset_to_utf16(utf8_index))
    }
}

fn caret_width() -> gpui::Pixels {
    crate::theme::scaled_px(1.5)
}

/// Scroll offset after a change: unchanged while the caret is visible, otherwise just enough to
/// bring it back in, and never past the end of the text.
fn follow_caret(scroll: Pixels, caret: Pixels, text_width: Pixels, field_width: Pixels) -> Pixels {
    let view = (field_width - caret_width()).max(Pixels::ZERO);
    let mut scroll = scroll;
    if caret - scroll > view {
        scroll = caret - view;
    }
    if caret < scroll {
        scroll = caret;
    }
    scroll.clamp(Pixels::ZERO, (text_width - view).max(Pixels::ZERO))
}

/// [`follow_caret`] up and down, in a box that wraps: the scroll after a change keeps the caret's
/// row, `top` from the first row's top, in the box `view` high, and never goes past the last row
/// of the `height` the rows take.
fn follow_caret_y(
    scroll: Pixels,
    top: Pixels,
    line_height: Pixels,
    height: Pixels,
    view: Pixels,
) -> Pixels {
    let mut scroll = scroll;
    if top + line_height - scroll > view {
        scroll = top + line_height - view;
    }
    if top < scroll {
        scroll = top;
    }
    scroll.clamp(Pixels::ZERO, (height - view).max(Pixels::ZERO))
}

/// Where the rows of `text` start (byte offsets, the first at 0) when it is wrapped `width` wide
/// in `font` at `font_size`: at a space or other break where the word fits, otherwise wherever
/// the row is full, as GPUI wraps a label, so the rename box breaks the name where the tile's
/// label did.
fn wrap_starts(text: &str, font: Font, font_size: Pixels, width: Pixels, cx: &App) -> Vec<usize> {
    let mut wrapper = cx.text_system().line_wrapper(font, font_size);
    let fragments = [LineFragment::text(text)];
    let mut starts = vec![0];
    for boundary in wrapper.wrap_line(&fragments, width, IndentAdjustment::NoIndent) {
        if boundary.ix > starts.last().copied().unwrap_or(0) && boundary.ix < text.len() {
            starts.push(boundary.ix);
        }
    }
    starts
}

/// The text runs of the part `range` of a text drawn with `runs`, for a row of its own.
fn runs_in(runs: &[TextRun], range: &Range<usize>) -> Vec<TextRun> {
    let mut at = 0;
    let mut out = Vec::new();
    for run in runs {
        let start = at.max(range.start);
        let end = (at + run.len).min(range.end);
        if start < end {
            out.push(TextRun {
                len: end - start,
                ..run.clone()
            });
        }
        at += run.len;
    }
    out
}

/// A box's text wrapped onto rows ([`TextInput::set_wrap`]), as drawn last.
struct Wrapped {
    /// Top to bottom; at least one.
    rows: Vec<WrapRow>,
    /// The text drawn: the rows' texts one after the other.
    text: SharedString,
    line_height: Pixels,
    /// How far the rows are scrolled up.
    scroll_y: Pixels,
}

/// A row of a [`Wrapped`] text.
struct WrapRow {
    /// Where its text starts in the whole text (byte offset).
    start: usize,
    /// Its text, shaped on its own: offsets in it are from `start`.
    line: ShapedLine,
    /// Where it starts from the box's left edge: rows are centered.
    left: Pixels,
}

impl Wrapped {
    /// Where row `row`'s text ends: where the next one starts, or the end of the text.
    fn end_of(&self, row: usize) -> usize {
        self.rows
            .get(row + 1)
            .map_or(self.text.len(), |next| next.start)
    }

    /// The row the caret at `offset` is drawn on: the one it is in, or at the start of. Where one
    /// row ends the next one starts, and a caret put at the end of a row (`pinned`) stays there.
    fn caret_row(&self, offset: usize, pinned: Option<usize>) -> usize {
        if let Some(row) = pinned
            && self
                .rows
                .get(row)
                .is_some_and(|r| r.start <= offset && offset <= self.end_of(row))
        {
            return row;
        }
        self.rows
            .partition_point(|row| row.start <= offset)
            .saturating_sub(1)
    }

    /// Where the caret at `offset` is drawn: the top of it, from the box's top left, scrolled.
    fn caret_at(&self, offset: usize, side: CaretSide, pinned: Option<usize>) -> Point<Pixels> {
        let ix = self.caret_row(offset, pinned);
        let Some(row) = self.rows.get(ix) else {
            return point(Pixels::ZERO, Pixels::ZERO);
        };
        point(
            row.left + caret_x(&row.line, offset.saturating_sub(row.start), side),
            self.line_height * ix as f32 - self.scroll_y,
        )
    }

    /// Where a click at `at` (from the box's top left) puts the caret, the side it is drawn on,
    /// and the row clicked: the row under it (the first or last one above or below them all),
    /// then the place in that row.
    fn hit(&self, at: Point<Pixels>) -> (usize, CaretSide, usize) {
        let y = at.y + self.scroll_y;
        let last = self.rows.len().saturating_sub(1);
        let row = if y <= Pixels::ZERO {
            0
        } else {
            ((y / self.line_height).floor() as usize).min(last)
        };
        let (offset, side) = self.offset_in_row(row, at.x);
        (offset, side, row)
    }

    /// Where a click `x` from the box's left edge on row `row` puts the caret.
    fn offset_in_row(&self, row: usize, x: Pixels) -> (usize, CaretSide) {
        let Some(r) = self.rows.get(row) else {
            return (self.text.len(), CaretSide::default());
        };
        let (offset, side) = offset_for_x(&r.line, x - r.left);
        (r.start + offset, side)
    }

    /// The rectangles the text in `range` is selected with, from the box's top left, scrolled:
    /// on each row it reaches, the spans of its glyphs there ([`selection_spans`]).
    fn selection_rects(&self, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let mut rects = Vec::new();
        for (ix, row) in self.rows.iter().enumerate() {
            let from = range.start.max(row.start);
            let to = range.end.min(self.end_of(ix));
            if from >= to {
                continue;
            }
            let local = from - row.start..to - row.start;
            let top = self.line_height * ix as f32 - self.scroll_y;
            let (first, rest) = selection_spans(glyph_edges(&row.line), row.line.width(), &local);
            for span in first.into_iter().chain(rest) {
                rects.push(Bounds::from_corners(
                    point(row.left + span.start, top),
                    point(row.left + span.end, top + self.line_height),
                ));
            }
        }
        rects
    }
}

/// Where the selected text is drawn on a line: the horizontal spans of the glyphs whose text
/// offsets are in `range`, left to right, as `(first, rest)` so a selection drawn as one span
/// (all left-to-right text, the usual case) allocates nothing.
///
/// `glyphs` gives each glyph's left edge and the text offset it draws. A glyph reaches to the
/// next glyph on its right, the last one to `width`. Right-to-left text puts glyphs out of
/// text order, so a selection can be several spans, and shaping can report runs out of visual
/// order (#692); then the glyphs are sorted by position first.
fn selection_spans<I>(
    glyphs: I,
    width: Pixels,
    range: &Range<usize>,
) -> (Option<Range<Pixels>>, Vec<Range<Pixels>>)
where
    I: Iterator<Item = (Pixels, usize)> + Clone,
{
    let mut first = None;
    let mut rest = Vec::new();
    let mut emit = |span: Range<Pixels>| {
        if first.is_none() {
            first = Some(span);
        } else {
            rest.push(span);
        }
    };
    if glyphs.clone().is_sorted_by_key(|(x, _)| x) {
        spans_of_sorted(glyphs, width, range, &mut emit);
    } else {
        let mut sorted: Vec<(Pixels, usize)> = glyphs.collect();
        sorted.sort_by_key(|&(x, _)| x);
        spans_of_sorted(sorted.into_iter(), width, range, &mut emit);
    }
    (first, rest)
}

/// [`selection_spans`] for glyphs already left to right: each stretch of selected glyphs side by
/// side is one span.
fn spans_of_sorted(
    glyphs: impl Iterator<Item = (Pixels, usize)>,
    width: Pixels,
    range: &Range<usize>,
    emit: &mut impl FnMut(Range<Pixels>),
) {
    let mut open: Option<Pixels> = None;
    for (x, index) in glyphs {
        match (open, range.contains(&index)) {
            (None, true) => open = Some(x),
            (Some(start), false) => {
                emit(start..x);
                open = None;
            }
            _ => {}
        }
    }
    if let Some(start) = open {
        emit(start..width);
    }
}

/// Every glyph of `line`: its left edge and the text offset it draws.
fn glyph_edges(line: &ShapedLine) -> impl Iterator<Item = (Pixels, usize)> + Clone {
    line.runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|glyph| (glyph.position.x, glyph.index))
}

/// Which character a caret between two is drawn against. Where right-to-left text meets other
/// text the two are apart (after "abc" and before a Hebrew word that follows it: right of the
/// "c", or at the far right of the Hebrew word, where it starts), so the caret has two places.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaretSide {
    /// Against the character before it, where typing leaves it. Also where nothing before it.
    #[default]
    AfterPrevious,
    /// Against the character after it: a click on the half of that character nearer its start.
    BeforeNext,
}

/// Where the caret at byte `offset` of `line`'s text is drawn, from the line's left edge.
///
/// GPUI's `x_for_index` takes the first glyph from the left whose offset is not less than
/// `offset`, which only holds for text drawn in text order: in right-to-left text that is the
/// leftmost glyph for every offset, so the caret was drawn at the left end whatever its offset
/// (#868). A line drawn in text order (any left-to-right text) still uses it, so there the caret
/// is where it always was.
pub fn caret_x(line: &ShapedLine, offset: usize, side: CaretSide) -> Pixels {
    if in_text_order(glyph_edges(line)) {
        return line.x_for_index(offset);
    }
    caret_x_in(
        &clusters(glyph_edges(line), line.width(), &line.text),
        offset,
        side,
        &line.text,
    )
}

/// The caret offset in `line`'s text closest to `x` (from the line's left edge), and the side
/// that draws it there with [`caret_x`]: where a click at `x` puts the caret.
///
/// GPUI's `closest_index_for_x` walks glyphs from the left expecting their offsets to grow, which
/// right-to-left text reverses, so a click inside it put the caret elsewhere (#868). A line drawn
/// in text order still uses it.
pub fn offset_for_x(line: &ShapedLine, x: Pixels) -> (usize, CaretSide) {
    if in_text_order(glyph_edges(line)) {
        return (line.closest_index_for_x(x), CaretSide::default());
    }
    offset_at_x(&clusters(glyph_edges(line), line.width(), &line.text), x)
}

/// [`offset_for_x`] for a line laid out by a text element rather than shaped here (a preview's
/// text): the offset in `text`, which `line` draws, closest to `x` from the line's left edge.
/// Right-to-left text is placed by its clusters as in a text box.
pub fn offset_in_layout(line: &LineLayout, text: &str, x: Pixels) -> usize {
    let edges = || {
        line.runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .map(|glyph| (glyph.position.x, glyph.index))
    };
    if in_text_order(edges()) {
        return line.closest_index_for_x(x);
    }
    offset_at_x(&clusters(edges(), line.width, text), x).0
}

/// Whether glyphs given as (left edge, text offset) are drawn in text order: left to right, each
/// at an offset no smaller than the one on its left. Then GPUI's own mapping between offsets and
/// positions is right.
fn in_text_order(glyphs: impl Iterator<Item = (Pixels, usize)>) -> bool {
    glyphs.is_sorted_by(|a, b| a.0 <= b.0 && a.1 <= b.1)
}

/// A cluster of a line as drawn: the glyphs for one text offset, side by side.
#[derive(Clone, Copy, Debug)]
struct Cluster {
    left: Pixels,
    right: Pixels,
    /// The text it draws: from its glyphs' offset to the next offset any glyph draws (or the end).
    start: usize,
    end: usize,
    /// Drawn right to left: the start of its text is on its right.
    rtl: bool,
}

/// The clusters of a line from its glyphs, given as (left edge, text offset), left to right.
///
/// Glyphs carry no direction, so it comes from the neighbours: a cluster with the text after it
/// on its right (or the text before it on its left) is left to right, the other way round right
/// to left. One with nothing to tell (a single letter among others) takes the direction of its
/// letter, left to right for a space, digit or symbol.
fn clusters(
    glyphs: impl Iterator<Item = (Pixels, usize)>,
    width: Pixels,
    text: &str,
) -> Vec<Cluster> {
    let mut glyphs: Vec<(Pixels, usize)> = glyphs.collect();
    // Shaping can report runs out of visual order (#692).
    glyphs.sort_by_key(|&(x, _)| x);
    // Marks drawn over a letter are glyphs of their own with the letter's offset.
    glyphs.dedup_by_key(|&mut (_, index)| index);
    let mut starts: Vec<usize> = glyphs.iter().map(|&(_, index)| index).collect();
    starts.sort_unstable();
    starts.dedup();
    let end_of = |start: usize| {
        starts
            .get(starts.partition_point(|&s| s <= start))
            .copied()
            .unwrap_or(text.len())
            .max(start)
    };
    let mut clusters: Vec<Cluster> = glyphs
        .iter()
        .enumerate()
        .map(|(i, &(left, start))| Cluster {
            left,
            right: glyphs.get(i + 1).map_or(width, |&(x, _)| x).max(left),
            start,
            end: end_of(start),
            rtl: false,
        })
        .collect();
    let directions: Vec<bool> = (0..clusters.len())
        .map(|i| {
            let cluster = clusters[i];
            let left = i.checked_sub(1).map(|j| clusters[j]);
            let right = clusters.get(i + 1).copied();
            let ltr = left.is_some_and(|l| l.end == cluster.start)
                || right.is_some_and(|r| r.start == cluster.end);
            let rtl = left.is_some_and(|l| l.start == cluster.end)
                || right.is_some_and(|r| r.end == cluster.start);
            match (ltr, rtl) {
                (true, false) => false,
                (false, true) => true,
                _ => text
                    .get(cluster.start..)
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(letter_is_right_to_left),
            }
        })
        .collect();
    for (cluster, rtl) in clusters.iter_mut().zip(directions) {
        cluster.rtl = rtl;
    }
    clusters
}

/// A letter of a right-to-left script (Hebrew, Arabic, Syriac, Thaana, N'Ko and the others Unicode
/// gives right-to-left blocks), as GPUI's line wrapper decides it.
fn letter_is_right_to_left(c: char) -> bool {
    !c.is_ascii()
        && c.is_alphabetic()
        && matches!(
            u32::from(c),
            0x0590..=0x08FF
                | 0xFB1D..=0xFDFF
                | 0xFE70..=0xFEFF
                | 0x10800..=0x10FFF
                | 0x1E800..=0x1EFFF
        )
}

/// [`caret_x`] on the clusters of a line. A cluster's text starts on its left when it is left to
/// right, on its right when right to left. The caret is where the text of the character before it
/// ends ([`CaretSide::AfterPrevious`]; at the start of the text, where the first character starts)
/// or where the text of the one after it starts ([`CaretSide::BeforeNext`]); inside a cluster of
/// several characters (an Arabic lam-alef) a share of the way across it.
fn caret_x_in(clusters: &[Cluster], offset: usize, side: CaretSide, text: &str) -> Pixels {
    let previous = clusters
        .iter()
        .filter(|cluster| cluster.start < offset)
        .max_by_key(|cluster| cluster.start);
    let cluster = match (side, previous) {
        (CaretSide::AfterPrevious, Some(previous)) => Some(previous),
        // The cluster the offset starts or is inside of; before all of them, the first.
        _ => clusters
            .iter()
            .filter(|cluster| cluster.start <= offset)
            .max_by_key(|cluster| cluster.start)
            .or_else(|| clusters.iter().min_by_key(|cluster| cluster.start)),
    };
    let Some(cluster) = cluster else {
        return Pixels::ZERO;
    };
    let chars = |range: Range<usize>| text.get(range).map_or(0, |s| s.chars().count());
    let share = if offset <= cluster.start {
        0.
    } else if offset >= cluster.end {
        1.
    } else {
        chars(cluster.start..offset) as f32 / chars(cluster.start..cluster.end).max(1) as f32
    };
    let width = cluster.right - cluster.left;
    if cluster.rtl {
        cluster.right - width * share
    } else {
        cluster.left + width * share
    }
}

/// [`offset_for_x`] on the clusters of a line: the edge of the cluster under `x` nearer to it.
/// The edge where its text starts is the caret before it, the other the caret after it. Left or
/// right of all the text, the cluster at that end.
fn offset_at_x(clusters: &[Cluster], x: Pixels) -> (usize, CaretSide) {
    let Some(last) = clusters.last() else {
        return (0, CaretSide::default());
    };
    let cluster = clusters
        .iter()
        .find(|cluster| x < cluster.right)
        .unwrap_or(last);
    let left_half = x < cluster.left + (cluster.right - cluster.left) / 2.;
    if left_half == cluster.rtl {
        (cluster.end, CaretSide::AfterPrevious)
    } else {
        (cluster.start, CaretSide::BeforeNext)
    }
}

/// How much of `now` is the text `laid_out` starts with (bytes, on a character boundary of both):
/// the part of text laid out earlier that is still drawn where it was.
fn same_prefix_len(laid_out: &str, now: &str) -> usize {
    laid_out
        .char_indices()
        .zip(now.chars())
        .find(|((_, was), is)| was != is)
        .map_or_else(|| laid_out.len().min(now.len()), |((at, _), _)| at)
}

/// The text runs of a line drawn with `run`: an IME composition in `marked` is underlined.
fn text_runs(run: TextRun, marked: Option<&Range<usize>>) -> Vec<TextRun> {
    let Some(marked) = marked else {
        return vec![run];
    };
    let len = run.len;
    [
        TextRun {
            len: marked.start,
            ..run.clone()
        },
        TextRun {
            len: marked.end - marked.start,
            underline: Some(UnderlineStyle {
                color: Some(run.color),
                thickness: px(1.0),
                wavy: false,
            }),
            ..run.clone()
        },
        TextRun {
            len: len - marked.end,
            ..run
        },
    ]
    .into_iter()
    .filter(|run| run.len > 0)
    .collect()
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    /// The rows, in a box that wraps (instead of `line`).
    wrapped: Option<Wrapped>,
    cursor: Option<PaintQuad>,
    /// The selection's first rectangle, and any more where right-to-left text splits it.
    selection: Option<PaintQuad>,
    more_selection: Vec<PaintQuad>,
    scroll_x: Pixels,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let input = self.input.read(cx);
        if let Some(max_rows) = input.wrap_lines {
            // As many rows as the text takes at the width it is given, up to the cap.
            let text = input.drawn_text();
            let text_style = window.text_style();
            let font = text_style.font();
            let font_size = text_style.font_size.to_pixels(window.rem_size());
            let line_height = window.line_height();
            let layout =
                window.request_measured_layout(style, move |known, available, _window, cx| {
                    let width = known.width.or(match available.width {
                        AvailableSpace::Definite(width) => Some(width),
                        _ => None,
                    });
                    let rows = width.map_or(1, |width| {
                        wrap_starts(&text, font.clone(), font_size, width, cx).len()
                    });
                    size(
                        width.unwrap_or_default(),
                        line_height * rows.clamp(1, max_rows) as f32,
                    )
                });
            return (layout, ());
        }
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        // Password fields draw dots: map cursor, selection and composition to offsets in the drawn
        // line.
        let selected_range = input.display_offset(input.selected_range.start)
            ..input.display_offset(input.selected_range.end);
        let cursor = input.display_offset(input.cursor_offset());
        let marked_range = input
            .marked_range
            .as_ref()
            .map(|r| input.display_offset(r.start)..input.display_offset(r.end));
        let style = window.text_style();

        let display_text = input.drawn_text();
        let text_color = if input.content.is_empty() {
            theme::placeholder()
        } else {
            style.color
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = text_runs(run, marked_range.as_ref());
        if input.wrap_lines.is_some() {
            return prepaint_wrapped(input, display_text, &runs, bounds, window, cx);
        }

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        // The caret where a click at it would put it, in right-to-left text too (#868); the
        // scroll below and `index_for_mouse_position` share `scroll_x`.
        let cursor_pos = caret_x(&line, cursor, input.caret_side());
        let scroll_x = if input.content.is_empty() {
            Pixels::ZERO
        } else {
            follow_caret(input.scroll_x, cursor_pos, line.width(), bounds.size.width)
        };
        let left = bounds.left() - scroll_x;
        let (selection, more_selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Vec::new(),
                Some(fill(
                    Bounds::new(
                        point(left + cursor_pos, bounds.top()),
                        size(caret_width(), bounds.bottom() - bounds.top()),
                    ),
                    theme::signal(),
                )),
            )
        } else {
            let quad = |span: Range<Pixels>| {
                fill(
                    Bounds::from_corners(
                        point(left + span.start, bounds.top()),
                        point(left + span.end, bounds.bottom()),
                    ),
                    theme::text_selection(),
                )
            };
            let (first, rest) = selection_spans(glyph_edges(&line), line.width(), &selected_range);
            (
                first.map(&quad),
                rest.into_iter().map(&quad).collect(),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            wrapped: None,
            cursor,
            selection,
            more_selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        // While a drag-selection is in progress the field keeps following the pointer outside its
        // own bounds (#410). Registered only then, so an idle field costs nothing.
        if self.input.read(cx).is_selecting {
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.pressed_button == Some(MouseButton::Left)
                {
                    input.update(cx, |input, cx| input.on_mouse_move(event, window, cx));
                }
            });
        }
        if let Some(wrapped) = prepaint.wrapped.take() {
            self.paint_wrapped(wrapped, bounds, prepaint, &focus_handle, window, cx);
            return;
        }
        let Some(line) = prepaint.line.take() else {
            return;
        };
        let scroll_x = prepaint.scroll_x;
        // Text scrolled out of the field is clipped; the caret may sit on the right edge.
        let mask = Bounds::new(
            bounds.origin,
            size(bounds.size.width + caret_width(), bounds.size.height),
        );
        window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection);
            }
            for selection in prepaint.more_selection.drain(..) {
                window.paint_quad(selection);
            }
            if let Err(err) = line.paint(
                point(bounds.left() - scroll_x, bounds.top()),
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            ) {
                log::warn!("text paint failed: {err}");
            }
            if focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });

        let focused = focus_handle.is_focused(window);
        let caret_moved = self.input.update(cx, |input, _cx| {
            input.last_layout = Some(line);
            input.last_wrap = None;
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll_x;
            input.note_ime_caret(focused, bounds)
        });
        if caret_moved {
            window.invalidate_character_coordinates();
        }
    }
}

/// [`TextElement`]'s prepaint in a box that wraps ([`TextInput::set_wrap`]): the text `text`,
/// drawn with `runs`, broken into rows as wide as the box, each shaped on its own and centered;
/// the rows scrolled so the caret's is in view; the caret or the selection on them.
fn prepaint_wrapped(
    input: &TextInput,
    text: SharedString,
    runs: &[TextRun],
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &App,
) -> PrepaintState {
    let style = window.text_style();
    let font_size = style.font_size.to_pixels(window.rem_size());
    let line_height = window.line_height();
    let starts = wrap_starts(&text, style.font(), font_size, bounds.size.width, cx);
    let rows: Vec<WrapRow> = starts
        .iter()
        .enumerate()
        .map(|(ix, &start)| {
            let end = starts.get(ix + 1).copied().unwrap_or(text.len());
            let line = window.text_system().shape_line(
                SharedString::from(text[start..end].to_owned()),
                font_size,
                &runs_in(runs, &(start..end)),
                None,
            );
            let left = ((bounds.size.width - line.width()) / 2.).max(Pixels::ZERO);
            WrapRow { start, line, left }
        })
        .collect();
    let height = line_height * rows.len() as f32;
    let mut wrapped = Wrapped {
        rows,
        text,
        line_height,
        scroll_y: Pixels::ZERO,
    };
    let cursor = input.display_offset(input.cursor_offset());
    let pinned = input.pinned_row();
    wrapped.scroll_y = if input.content.is_empty() {
        Pixels::ZERO
    } else {
        let top = line_height * wrapped.caret_row(cursor, pinned) as f32;
        follow_caret_y(input.scroll_y, top, line_height, height, bounds.size.height)
    };
    let selected = input.display_offset(input.selected_range.start)
        ..input.display_offset(input.selected_range.end);
    let origin = bounds.origin;
    let (selection, more_selection, cursor) = if selected.is_empty() {
        let at = wrapped.caret_at(cursor, input.caret_side(), pinned);
        let caret = Bounds::new(
            point(origin.x + at.x, origin.y + at.y),
            size(caret_width(), line_height),
        );
        (None, Vec::new(), Some(fill(caret, theme::signal())))
    } else {
        let mut quads = wrapped.selection_rects(&selected).into_iter().map(|rect| {
            fill(
                Bounds::new(
                    point(origin.x + rect.origin.x, origin.y + rect.origin.y),
                    rect.size,
                ),
                theme::text_selection(),
            )
        });
        let first = quads.next();
        (first, quads.collect(), None)
    };
    PrepaintState {
        line: None,
        wrapped: Some(wrapped),
        cursor,
        selection,
        more_selection,
        scroll_x: Pixels::ZERO,
    }
}

impl TextElement {
    /// [`Element::paint`] in a box that wraps: the selection, the rows that show and the caret,
    /// clipped to the box (the caret may sit on either edge), then the rows kept for clicks and
    /// the input method.
    fn paint_wrapped(
        &self,
        wrapped: Wrapped,
        bounds: Bounds<Pixels>,
        prepaint: &mut PrepaintState,
        focus_handle: &FocusHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mask = Bounds::new(
            point(bounds.left() - caret_width(), bounds.top()),
            size(bounds.size.width + caret_width() * 2., bounds.size.height),
        );
        window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection);
            }
            for selection in prepaint.more_selection.drain(..) {
                window.paint_quad(selection);
            }
            for (ix, row) in wrapped.rows.iter().enumerate() {
                let top = bounds.top() + wrapped.line_height * ix as f32 - wrapped.scroll_y;
                // Rows scrolled out of the box aren't drawn.
                if top + wrapped.line_height < bounds.top() || top > bounds.bottom() {
                    continue;
                }
                if let Err(err) = row.line.paint(
                    point(bounds.left() + row.left, top),
                    wrapped.line_height,
                    gpui::TextAlign::Left,
                    None,
                    window,
                    cx,
                ) {
                    log::warn!("text paint failed: {err}");
                }
            }
            if focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });
        let scroll_y = wrapped.scroll_y;
        let focused = focus_handle.is_focused(window);
        let caret_moved = self.input.update(cx, |input, _cx| {
            input.last_layout = None;
            input.last_wrap = Some(wrapped);
            input.last_bounds = Some(bounds);
            input.scroll_x = Pixels::ZERO;
            input.scroll_y = scroll_y;
            input.note_ime_caret(focused, bounds)
        });
        if caret_moved {
            window.invalidate_character_coordinates();
        }
    }
}

impl TextInput {
    /// Screen reader view of the field: one text run holding the text (dots for a password) and
    /// the caret or selection in it, so the reader can echo typing and move by character.
    fn a11y_text(&self) -> impl FnOnce(&mut gpui::A11ySubtreeBuilder) + 'static {
        let at = |offset: usize| {
            self.content
                .get(..offset.min(self.content.len()))
                .map_or(0, |s| s.chars().count())
        };
        let selection = (at(self.selected_range.start), at(self.selected_range.end));
        let text = if self.masked {
            MASK.repeat(self.content.chars().count())
        } else {
            self.content.to_string()
        };
        let reversed = self.selection_reversed;
        let placeholder = self.placeholder.clone();
        move |builder| {
            // A field under a form label (see `a11y::label_scope`) is named by it, others by
            // their placeholder.
            let label = crate::a11y::scope_label();
            let named = label.is_some();
            builder
                .parent_node()
                .set_label(label.unwrap_or_else(|| placeholder.clone()).to_string());
            if text.is_empty() && !placeholder.is_empty() {
                // The placeholder shown is text in the box, as in Windows' own: read with the
                // pointer on it (#2190), and with the box where its name says something else.
                if named {
                    builder
                        .parent_node()
                        .set_placeholder(placeholder.to_string());
                }
                let mut hint = gpui::accesskit::Node::new(gpui::Role::Label);
                hint.set_value(placeholder.to_string());
                if let Some(bounds) = builder.parent_node().bounds() {
                    hint.set_bounds(bounds);
                }
                let id = builder.synthetic_node_id(1);
                builder.push_child(id, hint);
            }
            let mut run = gpui::accesskit::Node::new(gpui::Role::TextRun);
            run.set_character_lengths(
                text.chars()
                    .map(|c| u8::try_from(c.len_utf8()).unwrap_or(1))
                    .collect::<Vec<_>>(),
            );
            run.set_value(text);
            let id = builder.synthetic_node_id(0);
            builder.push_child(id, run);
            let pos = |character_index| gpui::accesskit::TextPosition {
                node: id,
                character_index,
            };
            let (start, end) = selection;
            let (anchor, focus) = if reversed { (end, start) } else { (start, end) };
            builder
                .parent_node()
                .set_text_selection(gpui::accesskit::TextSelection {
                    anchor: pos(anchor),
                    focus: pos(focus),
                });
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TextInput {
    /// Each row of the open edit menu and whether it can be used; `None` while closed.
    pub fn menu_rows(&self) -> Option<Vec<(EditCommand, bool)>> {
        self.menu.as_ref()?;
        Some(
            MENU_ROWS
                .into_iter()
                .map(|command| (command, self.can(command)))
                .collect(),
        )
    }

    /// How many rows the text was drawn on last: 1 in a box that doesn't wrap.
    pub fn rows_drawn(&self) -> usize {
        self.last_wrap
            .as_ref()
            .map_or(1, |wrapped| wrapped.rows.len())
    }

    /// The row of the open edit menu chosen with the keyboard.
    pub fn menu_choice(&self) -> Option<EditCommand> {
        self.menu.as_ref()?.highlighted.map(|ix| MENU_ROWS[ix])
    }

    /// How many steps Undo can take back.
    pub const fn undo_steps(&self) -> usize {
        self.undo.len()
    }

    /// Window position of the caret at byte `offset` (where the character there starts, the left
    /// edge of a left-to-right one), as drawn last, in the middle of the line.
    pub fn point_at(&self, offset: usize) -> Option<Point<Pixels>> {
        if let (Some(bounds), Some(wrapped)) = (self.last_bounds, self.last_wrap.as_ref()) {
            let at = wrapped.caret_at(self.display_offset(offset), CaretSide::BeforeNext, None);
            return Some(point(
                bounds.left() + at.x,
                bounds.top() + at.y + wrapped.line_height / 2.,
            ));
        }
        let (bounds, line) = (self.last_bounds?, self.last_layout.as_ref()?);
        let x = caret_x(line, self.display_offset(offset), CaretSide::BeforeNext);
        Some(point(bounds.left() + x - self.scroll_x, bounds.center().y))
    }
}

/// Draw order of the edit menu's scrim (the menu is one above): over every other floating panel
/// (a search box's own panel, a dialog the box sits in, context menus and their submenus), which
/// would otherwise cover it where they overlap.
const MENU_PRIORITY: usize = 10;

impl TextInput {
    /// The edit menu over the page: Windows order (undo, cut, copy, paste, delete, select all),
    /// rows that don't apply greyed out. It never takes focus, so the box (and a rename or address
    /// edit that ends when focus leaves) stays as it is; the row chosen with the keyboard is
    /// reported to screen readers as focused instead. The menu is drawn in a window of its own
    /// (`popup.rs`); what stays here is the scrim that closes it.
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_mut()?;
        let at = crate::popup::to_screen(window, menu.position);
        menu.popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            |this: &mut Self| this.menu.as_mut().map(|m| &mut m.popup),
            |this, _, _, cx| {
                Some(
                    this.menu_panel(cx)
                        .with_animation(
                            "text-input-menu-appear",
                            crate::motion::menu_enter(),
                            crate::motion::fade_in,
                        )
                        .into_any_element(),
                )
            },
            |this, _, cx| this.close_menu(cx),
            window,
            cx,
        );
        let viewport = window.viewport_size();
        // A click anywhere else only closes the menu.
        let close = cx.listener(|this, _: &MouseDownEvent, _, cx| this.close_menu(cx));
        let scrim =
            click_away("text-input-menu-scrim", viewport, close).with_priority(MENU_PRIORITY);
        Some(scrim.into_any_element())
    }

    /// The rows of the edit menu.
    fn menu_panel(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let rows = [
            (EditCommand::Undo, Some(Icon::Undo)),
            (EditCommand::Cut, Some(Icon::Cut)),
            (EditCommand::Copy, Some(Icon::Copy)),
            (EditCommand::Paste, Some(Icon::Paste)),
            (EditCommand::Delete, Some(Icon::Trash)),
            (EditCommand::SelectAll, None),
        ];
        let mut panel = div()
            .id("text-input-menu")
            .role(gpui::Role::Menu)
            .occlude()
            .min_w(crate::theme::width_for_text(220.))
            .py(theme::s_4())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text());
        let chosen = self.menu.as_ref().and_then(|menu| menu.highlighted);
        let owner = self.menu.as_ref().and_then(|menu| menu.popup.owner());
        for (ix, (command, glyph)) in rows.into_iter().enumerate() {
            let (label, shortcut) = (edit_label(command), edit_keys(command));
            let enabled = self.can(command);
            let highlighted = chosen == Some(ix);
            if ix == 1 || ix == 5 {
                panel = panel.child(
                    div()
                        .h(px(1.))
                        .my(theme::s_4())
                        .mx(theme::s_8())
                        .bg(theme::line()),
                );
            }
            let color = if enabled {
                theme::text_muted()
            } else {
                theme::text_disabled()
            };
            panel = panel.child(
                div()
                    .id(("text-input-menu-item", ix))
                    .debug_selector(move || format!("text-input-menu-{command:?}"))
                    .a11y_menu_item(label.clone(), enabled, false, highlighted)
                    .aria_keyshortcuts(shortcut)
                    .h(theme::h_ctl_sm() + theme::s_4())
                    .mx(theme::s_4())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .when(highlighted, |d| d.bg(theme::wash_strong()))
                            .hover(|s| s.bg(theme::wash()))
                            .on_click(crate::popup::listener_in(
                                owner,
                                cx,
                                move |this, _: &ClickEvent, window, cx| {
                                    this.run_edit(command, window, cx);
                                },
                            ))
                    })
                    .child(
                        div()
                            .size(theme::icon())
                            .flex_none()
                            .children(glyph.map(|glyph| {
                                svg()
                                    .path(glyph.path())
                                    .size(theme::icon())
                                    .text_color(color)
                            })),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        div()
                            .flex_none()
                            .pl(theme::s_16())
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(shortcut),
                    ),
            );
        }
        panel
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Focus moved elsewhere (Tab, another window): the menu goes with it.
        if self.menu.is_some() && !self.focus_handle.is_focused(window) {
            self.menu = None;
        }
        // So does going to another window (Alt+Tab, a click on another app): Windows' own menus
        // close then too.
        if self.activation.is_none() {
            self.activation = Some(cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.close_menu(cx);
                }
            }));
        }
        let menu = self.render_menu(window, cx);
        // The menu is drawn in a window of its own, and the box keeps the keys: the row chosen
        // is told here, in the box's window, as the one that has the focus, so a screen reader
        // reads it (the row in the menu's window never is, #1842). Each row is an element of its
        // own: one that only changed its name wouldn't have its key read again.
        let chosen = crate::a11y::active()
            .then(|| self.menu.as_ref().and_then(|menu| menu.highlighted))
            .flatten()
            .map(|ix| {
                let command = MENU_ROWS[ix];
                gpui::StatefulInteractiveElement::a11y_focus_override(
                    div()
                        .id(("text-input-menu-focus", ix))
                        .absolute()
                        .size(px(1.))
                        .a11y_menu_item(edit_label(command), true, false, false)
                        .aria_keyshortcuts(edit_keys(command)),
                )
            });
        let a11y = crate::a11y::active().then(|| self.a11y_text());
        div()
            .id("text-input")
            .role(if self.masked {
                gpui::Role::PasswordInput
            } else {
                gpui::Role::TextInput
            })
            .when_some(
                a11y,
                gpui::StatefulInteractiveElement::a11y_synthetic_children,
            )
            .flex()
            .flex_1()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle(cx))
            .when(self.key_stop, crate::keynav::KeyStop::key_stop_plain)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::open_menu_from_keyboard))
            .on_action(cx.listener(Self::menu_up))
            .on_action(cx.listener(Self::menu_down))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(TextElement { input: cx.entity() })
            .children(menu)
            .children(chosen)
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod mask_tests {
    use super::*;

    #[gpui::test]
    fn masked_offsets_follow_characters(cx: &mut gpui::TestAppContext) {
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text("aé中!", cx);
            input.set_masked(true, cx);
            input
        });
        input.read_with(cx, |input, _| {
            // a(1) é(2) CJK(3) !(1): content byte offsets 0, 1, 3, 6, 7 map to dots 0-4
            let dot = MASK.len();
            for (content, shown) in [(0, 0), (1, 1), (3, 2), (6, 3), (7, 4)] {
                assert_eq!(input.display_offset(content), shown * dot);
                assert_eq!(input.content_offset(shown * dot), content);
            }
            // A click inside a dot still lands on a character boundary, never mid-character.
            assert_eq!(input.content_offset(dot + 1), 1);
            assert_eq!(input.content_offset(99), 7);
        });
    }
}

#[cfg(test)]
mod max_len_tests {
    use super::*;

    /// Typing or pasting past the cap keeps what fits, as a Windows edit box does, and never cuts
    /// a character outside the Basic Multilingual Plane in half (#645).
    #[gpui::test]
    fn text_past_the_cap_keeps_what_fits(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("", cx);
            input.set_max_len(5);
            input
        });
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "abcdefg", window, cx);
                assert_eq!(input.text(), "abcde");
                // Full: typing changes nothing.
                input.replace_text_in_range(None, "x", window, cx);
                assert_eq!(input.text(), "abcde");
                // Over a selection, the selected text makes room.
                input.select_range(0..2, cx);
                input.replace_text_in_range(None, "😀😀", window, cx);
                assert_eq!(input.text(), "😀cde", "the second emoji doesn't fit whole");
                // Text set from outside isn't cut.
                input.set_text("abcdefgh", cx);
                assert_eq!(input.text(), "abcdefgh");
            });
        });
        assert_eq!(fit_utf16("ab😀", 3), "ab");
        assert_eq!(fit_utf16("ab😀", 4), "ab😀");
        assert_eq!(fit_utf16("", 0), "");
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::*;

    #[test]
    fn long_text_scrolls_to_keep_the_caret_in_view() {
        let (field, text) = (crate::theme::scaled_px(100.), crate::theme::scaled_px(300.));
        let view = crate::theme::scaled_px(100.) - caret_width();
        // Fits: never scrolls.
        assert_eq!(
            follow_caret(
                px(0.),
                crate::theme::scaled_px(80.),
                crate::theme::scaled_px(80.),
                field
            ),
            px(0.)
        );
        // Caret past the right edge (typing or pasting at the end): just enough to show it.
        assert_eq!(follow_caret(px(0.), text, text, field), text - view);
        // Moving left inside the visible part leaves the scroll alone.
        assert_eq!(
            follow_caret(text - view, crate::theme::scaled_px(250.), text, field),
            text - view
        );
        // Home: back to the start.
        assert_eq!(follow_caret(text - view, px(0.), text, field), px(0.));
        // Text got shorter (deleted at the end): no empty space after it.
        assert_eq!(
            follow_caret(
                crate::theme::scaled_px(200.),
                crate::theme::scaled_px(120.),
                crate::theme::scaled_px(120.),
                field
            ),
            crate::theme::scaled_px(120.) - view
        );
    }
}

#[cfg(test)]
mod selection_span_tests {
    use super::*;

    /// The selection's spans for glyphs given as (left edge, text offset), in the order shaping
    /// reports them, each 10 px wide.
    fn spans(glyphs: &[(f32, usize)], range: Range<usize>) -> Vec<Range<Pixels>> {
        let width = px(glyphs.iter().map(|&(x, _)| x).fold(0., f32::max) + 10.);
        let glyphs = glyphs.iter().map(|&(x, index)| (px(x), index));
        let (first, rest) = selection_spans(glyphs, width, &range);
        first.into_iter().chain(rest).collect()
    }

    fn span(from: f32, to: f32) -> Range<Pixels> {
        px(from)..px(to)
    }

    #[test]
    fn left_to_right_text_is_one_span_without_allocating() {
        // "abcdef"
        let glyphs = [(0., 0), (10., 1), (20., 2), (30., 3), (40., 4), (50., 5)];
        assert_eq!(spans(&glyphs, 2..4), [span(20., 40.)]);
        assert_eq!(spans(&glyphs, 4..6), [span(40., 60.)]);
        assert_eq!(spans(&glyphs, 0..6), [span(0., 60.)]);

        let edges = glyphs.iter().map(|&(x, index)| (px(x), index));
        let (first, rest) = selection_spans(edges, px(60.), &(0..6));
        assert_eq!(first, Some(span(0., 60.)));
        assert_eq!(rest.capacity(), 0, "no allocation for a single span");
    }

    #[test]
    fn right_to_left_text_is_selected_from_the_right() {
        // "\u{5d0}\u{5d1}\u{5d2}\u{5d3}" (two bytes a letter), drawn right to left.
        let glyphs = [(0., 6), (10., 4), (20., 2), (30., 0)];
        assert_eq!(spans(&glyphs, 0..8), [span(0., 40.)], "everything");
        assert_eq!(spans(&glyphs, 0..2), [span(30., 40.)], "the first letter");
        assert_eq!(spans(&glyphs, 2..6), [span(10., 30.)]);
    }

    #[test]
    fn a_selection_across_directions_is_split() {
        // "ab \u{5d0}\u{5d1}\u{5d2} cd": the Hebrew word is drawn reversed.
        let glyphs = [
            (0., 0),
            (10., 1),
            (20., 2),
            (30., 7),
            (40., 5),
            (50., 3),
            (60., 9),
            (70., 10),
            (80., 11),
        ];
        assert_eq!(spans(&glyphs, 0..12), [span(0., 90.)], "everything");
        // "b \u{5d0}": "b" and the space on the left, the first Hebrew letter at the word's right.
        assert_eq!(spans(&glyphs, 1..5), [span(10., 30.), span(50., 60.)]);
        assert!(spans(&glyphs, 12..12).is_empty());
    }

    /// Shaping reported two right-to-left words in text order, the word drawn on the right first
    /// (#692): Select All used to cover only that word.
    #[test]
    fn runs_out_of_visual_order_are_sorted() {
        // "\u{5d0}\u{5d1} \u{5d2}\u{5d3}", drawn as "\u{5d3}\u{5d2} \u{5d1}\u{5d0}".
        let glyphs = [(30., 2), (40., 0), (20., 4), (0., 7), (10., 5)];
        assert_eq!(spans(&glyphs, 0..9), [span(0., 50.)], "everything");
        assert_eq!(spans(&glyphs, 0..4), [span(30., 50.)], "the first word");
        assert_eq!(spans(&glyphs, 5..9), [span(0., 20.)], "the second word");
    }
}

/// Clicking in and drawing the caret on right-to-left text (#868). The test platform lays every
/// line out left to right in text order, so these lines are built by hand the way DirectWrite
/// lays them out: glyphs left to right, right-to-left words reversed.
#[cfg(test)]
mod rtl_caret_tests {
    use std::sync::Arc;

    use gpui::{FontId, GlyphId, LineLayout, ShapedGlyph, ShapedRun};

    use super::*;

    /// "Annual report.txt" in Persian: the name is drawn reversed, the extension after it.
    const PERSIAN: &str = "گزارش سالانه.txt";
    const PERSIAN_VISUAL: [usize; 16] = [11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 12, 13, 14, 15];
    /// "File name-2024.txt": the number keeps its own order inside the reversed name, left of it.
    const MIXED: &str = "نام فایل-2024.txt";
    const MIXED_VISUAL: [usize; 17] = [9, 10, 11, 12, 8, 7, 6, 5, 4, 3, 2, 1, 0, 13, 14, 15, 16];
    /// "Report", right to left only.
    const WORD: &str = "گزارش";
    const WORD_VISUAL: [usize; 5] = [4, 3, 2, 1, 0];

    /// `text` drawn with one 10 px glyph for each character listed in `visual` (by its number in
    /// the text), left to right.
    fn line(text: &str, visual: &[usize]) -> ShapedLine {
        let glyphs = visual
            .iter()
            .enumerate()
            .map(|(i, &n)| ShapedGlyph {
                id: GlyphId(0),
                position: point(px(10. * i as f32), px(0.)),
                index: byte(text, n),
                is_emoji: false,
            })
            .collect();
        let mut line = ShapedLine::default();
        line.text = SharedString::from(text.to_owned());
        *line = Arc::new(LineLayout {
            font_size: px(16.),
            width: px(10. * visual.len() as f32),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs,
            }],
            len: text.len(),
            ..LineLayout::default()
        });
        line
    }

    /// The byte offset of character `n` of `text` (its length past the last one).
    fn byte(text: &str, n: usize) -> usize {
        text.char_indices().nth(n).map_or(text.len(), |(at, _)| at)
    }

    /// The glyph edge nearest to `x` on a line of 10 px glyphs `width` wide.
    fn nearest_edge(x: f32, width: f32) -> Pixels {
        let edge = if x <= 0. {
            0.
        } else if x >= width {
            width
        } else {
            let left = (x / 10.).floor() * 10.;
            if x - left < 5. { left } else { left + 10. }
        };
        px(edge)
    }

    #[test]
    fn every_click_puts_the_caret_where_it_is_then_drawn() {
        for (text, visual) in [
            (PERSIAN, &PERSIAN_VISUAL[..]),
            (MIXED, &MIXED_VISUAL[..]),
            (WORD, &WORD_VISUAL[..]),
        ] {
            let line = line(text, visual);
            let width = line.width().as_f32();
            for x in -5..(width as i32 + 5) {
                let x = x as f32;
                let (offset, side) = offset_for_x(&line, px(x));
                assert!(text.is_char_boundary(offset), "{text:?} at {x}: {offset}");
                assert_eq!(
                    caret_x(&line, offset, side),
                    nearest_edge(x, width),
                    "{text:?}: a click at {x} put the caret at {offset} ({side:?})"
                );
            }
        }
    }

    #[test]
    fn a_click_on_a_letter_puts_the_caret_beside_it() {
        let persian = line(PERSIAN, &PERSIAN_VISUAL);
        // The fifth letter is drawn 70 to 80 px: its right half is before it, its left after.
        assert_eq!(offset_for_x(&persian, px(78.)).0, byte(PERSIAN, 4));
        assert_eq!(offset_for_x(&persian, px(72.)).0, byte(PERSIAN, 5));
        // The first letter is drawn last before the extension.
        assert_eq!(offset_for_x(&persian, px(118.)).0, 0);
        // The extension, left to right as before.
        assert_eq!(offset_for_x(&persian, px(138.)).0, byte(PERSIAN, 14));

        let mixed = line(MIXED, &MIXED_VISUAL);
        // "2024" is drawn 0 to 40 px in its own order: right of its third digit is before "4".
        assert_eq!(offset_for_x(&mixed, px(25.)).0, byte(MIXED, 12));
        // The hyphen, 40 to 50 px, belongs to the name: its right half is before it.
        assert_eq!(offset_for_x(&mixed, px(48.)).0, byte(MIXED, 8));
        assert_eq!(offset_for_x(&mixed, px(42.)).0, byte(MIXED, 9));
    }

    #[test]
    fn a_click_past_either_end_goes_to_the_text_drawn_there() {
        let persian = line(PERSIAN, &PERSIAN_VISUAL);
        // Left: after the name's last letter, before the extension; right: the end.
        let (offset, side) = offset_for_x(&persian, px(-20.));
        assert_eq!(offset, byte(PERSIAN, 12));
        assert_eq!(caret_x(&persian, offset, side), px(0.));
        assert_eq!(offset_for_x(&persian, px(500.)).0, PERSIAN.len());

        let word = line(WORD, &WORD_VISUAL);
        assert_eq!(
            offset_for_x(&word, px(-20.)).0,
            WORD.len(),
            "left is its end"
        );
        assert_eq!(offset_for_x(&word, px(500.)).0, 0, "right is its start");

        let mixed = line(MIXED, &MIXED_VISUAL);
        assert_eq!(
            offset_for_x(&mixed, px(-20.)).0,
            byte(MIXED, 9),
            "before 2024"
        );
        assert_eq!(offset_for_x(&mixed, px(500.)).0, MIXED.len());
    }

    #[test]
    fn the_caret_is_drawn_where_its_text_starts_and_ends() {
        let persian = line(PERSIAN, &PERSIAN_VISUAL);
        let after = CaretSide::AfterPrevious;
        // The start of the name is its rightmost letter, at 110 to 120 px.
        assert_eq!(caret_x(&persian, 0, after), px(120.));
        assert_eq!(caret_x(&persian, PERSIAN.len(), after), px(160.));
        // Between two letters of the name: one place, whichever side.
        let fifth = byte(PERSIAN, 4);
        assert_eq!(caret_x(&persian, fifth, after), px(80.));
        assert_eq!(caret_x(&persian, fifth, CaretSide::BeforeNext), px(80.));
        // Between the name and ".txt": after the name's last letter (where typing leaves it), or
        // before the dot (a click on the dot's left half).
        let dot = byte(PERSIAN, 12);
        assert_eq!(caret_x(&persian, dot, after), px(0.));
        assert_eq!(caret_x(&persian, dot, CaretSide::BeforeNext), px(120.));

        let word = line(WORD, &WORD_VISUAL);
        assert_eq!(caret_x(&word, 0, after), px(50.));
        assert_eq!(caret_x(&word, WORD.len(), after), px(0.));
        assert_eq!(caret_x(&word, byte(WORD, 1), after), px(40.));
    }

    #[test]
    fn a_ligature_is_shared_by_its_letters() {
        // "Hello": lam and alef are drawn as one glyph, 10 to 20 px.
        let text = "سلام";
        let hello = line(text, &[3, 1, 0]);
        let after = CaretSide::AfterPrevious;
        assert_eq!(caret_x(&hello, byte(text, 1), after), px(20.));
        assert_eq!(caret_x(&hello, byte(text, 2), after), px(15.));
        assert_eq!(caret_x(&hello, byte(text, 3), after), px(10.));
        // A click lands on the ligature's edges.
        assert_eq!(offset_for_x(&hello, px(12.)).0, byte(text, 3));
        assert_eq!(offset_for_x(&hello, px(18.)).0, byte(text, 1));
    }

    #[test]
    fn the_direction_of_each_cluster_comes_from_its_neighbours() {
        let mixed = line(MIXED, &MIXED_VISUAL);
        let found = clusters(glyph_edges(&mixed), mixed.width(), MIXED);
        let rtl: Vec<bool> = found.iter().map(|cluster| cluster.rtl).collect();
        // "2024", then the hyphen and the name, then ".txt".
        let mut expected = vec![false; 4];
        expected.extend([true; 9]);
        expected.extend([false; 4]);
        assert_eq!(rtl, expected);

        // A single letter goes by its script.
        let alone = |text: &str| clusters(std::iter::once((px(0.), 0)), px(10.), text)[0].rtl;
        assert!(alone("س"));
        assert!(!alone("a"));
        assert!(!alone("7"));
    }

    #[test]
    fn left_to_right_text_maps_as_before() {
        // Drawn in text order, a right-to-left letter among others too.
        for text in ["report-2024.txt", "aسb", "中文.txt"] {
            let visual: Vec<usize> = (0..text.chars().count()).collect();
            let line = line(text, &visual);
            for offset in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
                for side in [CaretSide::AfterPrevious, CaretSide::BeforeNext] {
                    assert_eq!(caret_x(&line, offset, side), line.x_for_index(offset));
                }
            }
            let width = line.width().as_f32() as i32;
            for x in -5..width + 5 {
                let x = px(x as f32);
                assert_eq!(
                    offset_for_x(&line, x),
                    (line.closest_index_for_x(x), CaretSide::AfterPrevious)
                );
            }
        }
    }

    /// A box narrower than the name, scrolled: the click and the caret take the scroll the same
    /// way. Keys that move the caret draw it after the character before it again.
    #[gpui::test]
    fn a_click_in_a_scrolled_box_puts_the_caret_under_the_pointer(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("", cx);
            input.set_text(PERSIAN, cx);
            input
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let line = line(PERSIAN, &PERSIAN_VISUAL);
                let bounds = Bounds::new(point(px(100.), px(50.)), size(px(80.), px(20.)));
                let scroll = px(40.);
                input.last_layout = Some(line.clone());
                input.last_bounds = Some(bounds);
                input.scroll_x = scroll;
                for x in 0..80 {
                    let position = point(bounds.left() + px(x as f32), bounds.center().y);
                    let press = MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: gpui::Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    };
                    input.on_mouse_down(&press, window, cx);
                    let release = MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: gpui::Modifiers::none(),
                        click_count: 1,
                    };
                    input.on_mouse_up(&release, window, cx);
                    let drawn = bounds.left()
                        + caret_x(&line, input.cursor_offset(), input.caret_side())
                        - scroll;
                    assert_eq!(
                        drawn,
                        bounds.left() + nearest_edge(x as f32 + 40., 160.) - scroll,
                        "click {x} px into the box"
                    );
                }

                // The left half of the dot: before ".txt", drawn there.
                let dot = point(bounds.left() + px(121.) - scroll, bounds.center().y);
                let press = MouseDownEvent {
                    button: MouseButton::Left,
                    position: dot,
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                input.on_mouse_down(&press, window, cx);
                input.is_selecting = false;
                assert_eq!(input.cursor_offset(), byte(PERSIAN, 12));
                assert_eq!(input.caret_side(), CaretSide::BeforeNext);
                // A key moving the caret away and back: after the name's last letter again.
                input.left(&Left, window, cx);
                input.right(&Right, window, cx);
                assert_eq!(input.cursor_offset(), byte(PERSIAN, 12));
                assert_eq!(input.caret_side(), CaretSide::AfterPrevious);
            });
        });
    }
}

#[cfg(test)]
mod stale_layout_tests {
    use super::*;

    /// The text changes while the mouse is selecting (Tab completes the path during a drag), and a
    /// mouse event arrives before the next frame: its position is measured on the old line. It
    /// used to land inside a character of the new text, and the next key pressed panicked.
    #[gpui::test]
    fn a_mouse_event_on_the_previous_frame_lands_on_a_character(cx: &mut gpui::TestAppContext) {
        // New text, and the offset on the old line: inside a character, and past the end.
        for (new_text, old_offset) in [("a中中", 3), ("a", 9)] {
            let (input, cx) = cx.add_window_view(|_, cx| {
                let mut input = TextInput::new("", cx);
                input.set_text("中中中", cx);
                input
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                input.update(cx, |input, cx| {
                    let line = input.last_layout.clone().expect("drawn");
                    let bounds = input.last_bounds.expect("drawn");
                    let at = point(
                        bounds.left() + line.x_for_index(old_offset),
                        bounds.center().y,
                    );
                    input.set_text(new_text, cx);
                    input.is_selecting = true;
                    let event = MouseMoveEvent {
                        position: at,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::none(),
                    };
                    input.on_mouse_move(&event, window, cx);
                    let range = input.selected_range.clone();
                    assert!(
                        input.content.get(range.clone()).is_some(),
                        "{range:?} splits a character of {:?} or runs past it",
                        input.content
                    );
                    input.replace_text_in_range(None, "x", window, cx);
                });
            });
        }
    }
    /// Dragging a selection out of the field keeps extending it to the nearest end; a move
    /// without a press does nothing (#410).
    #[gpui::test]
    fn drag_selection_follows_the_pointer_outside_the_field(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("", cx);
            input.set_text("hello world", cx);
            input
        });
        cx.run_until_parked();
        let (bounds, line) = input.update(cx, |input, _| {
            (
                input.last_bounds.expect("drawn"),
                input.last_layout.clone().expect("drawn"),
            )
        });
        let mid = point(bounds.left() + line.x_for_index(5), bounds.center().y);
        let right = point(bounds.right() + px(300.), bounds.center().y);
        let left = point(bounds.left() - px(300.), bounds.center().y);
        let range = |cx: &mut gpui::VisualTestContext| {
            input.update(cx, |input, _| input.selected_range.clone())
        };

        // No press: moving outside changes nothing.
        cx.simulate_mouse_move(right, None, gpui::Modifiers::none());
        assert_eq!(range(cx), 11..11);

        cx.simulate_mouse_down(mid, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(right, Some(MouseButton::Left), gpui::Modifiers::none());
        assert_eq!(range(cx), 5..11);
        cx.simulate_mouse_move(left, Some(MouseButton::Left), gpui::Modifiers::none());
        assert_eq!(range(cx), 0..5);
        cx.simulate_mouse_move(right, Some(MouseButton::Left), gpui::Modifiers::none());
        cx.simulate_mouse_up(right, MouseButton::Left, gpui::Modifiers::none());
        assert_eq!(range(cx), 5..11);

        // After the release, moving does not extend the selection any more.
        cx.simulate_mouse_move(left, None, gpui::Modifiers::none());
        assert_eq!(range(cx), 5..11);
    }

    /// Dragged out above or below, the selection of a one-line field stays where the pointer is
    /// along the text, as in a Windows edit box, instead of jumping to its start or end (#2633).
    #[gpui::test]
    fn dragging_above_or_below_the_field_keeps_the_place_in_the_text(
        cx: &mut gpui::TestAppContext,
    ) {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("", cx);
            input.set_text("hello world", cx);
            input
        });
        cx.run_until_parked();
        let (bounds, line) = input.update(cx, |input, _| {
            (
                input.last_bounds.expect("drawn"),
                input.last_layout.clone().expect("drawn"),
            )
        });
        let at = |ix: usize, y| point(bounds.left() + line.x_for_index(ix), y);
        cx.simulate_mouse_down(
            at(2, bounds.center().y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        for y in [bounds.top() - px(40.), bounds.bottom() + px(40.)] {
            cx.simulate_mouse_move(at(8, y), Some(MouseButton::Left), gpui::Modifiers::none());
            let range = input.update(cx, |input, _| input.selected_range.clone());
            assert_eq!(range, 2..8, "the pointer at {y:?}");
        }
    }
}

/// The longest start of `text` that takes at most `units` UTF-16 units, cut between characters.
fn fit_utf16(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, ch) in text.char_indices() {
        used += ch.len_utf16();
        if used > units {
            return &text[..at];
        }
    }
    text
}

/// Whether `text` is made of finished Hangul syllables only (`케`, not the jamo `ㅋ` a syllable
/// starts as).
fn is_hangul_syllables(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c))
}

/// Whether a character (the first of a grapheme) belongs to a word: letters, digits and `_`.
/// Everything else (spaces, `\`, `/`, `.`, `-`, ...) separates words, so in a path or a file
/// name each part is a word of its own.
fn is_word(grapheme: &str) -> bool {
    grapheme
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// The word at `offset` in `text` (the one ending there at its end), or the run of separators
/// there, for a double-click.
pub fn word_at(text: &str, offset: usize) -> Range<usize> {
    let graphemes: Vec<(usize, &str)> = text.grapheme_indices(true).collect();
    let Some(ix) = graphemes
        .iter()
        .rposition(|(start, _)| *start <= offset)
        .map(|ix| {
            // At the very end, or just after a word: that word.
            let at_end = graphemes[ix].0 == offset && ix > 0 && !is_word(graphemes[ix].1);
            if (offset >= text.len() || at_end) && ix > 0 && is_word(graphemes[ix - 1].1) {
                ix - 1
            } else {
                ix
            }
        })
    else {
        return 0..0;
    };
    let word = is_word(graphemes[ix].1);
    let same = |g: &(usize, &str)| is_word(g.1) == word;
    let first = graphemes[..ix]
        .iter()
        .rposition(|g| !same(g))
        .map_or(0, |i| i + 1);
    let last = graphemes[ix..]
        .iter()
        .position(|g| !same(g))
        .map_or(graphemes.len(), |i| ix + i);
    let end = graphemes.get(last).map_or(text.len(), |g| g.0);
    graphemes[first].0..end
}

/// Start of the word before `offset` in `text`: separators and spaces right before it are skipped.
pub fn previous_word(text: &str, offset: usize) -> usize {
    let mut seen_word = false;
    let mut at = 0;
    for (start, g) in text.grapheme_indices(true).rev() {
        if start >= offset {
            continue;
        }
        if is_word(g) {
            at = start;
            seen_word = true;
        } else if seen_word {
            return at;
        }
    }
    if seen_word { at } else { 0 }
}

/// Start of the word after `offset` in `text` (the end when there is none), as Ctrl+Right in a
/// Windows edit box.
pub fn next_word(text: &str, offset: usize) -> usize {
    let mut passed_separator = false;
    for (start, g) in text.grapheme_indices(true) {
        if start < offset {
            continue;
        }
        if !is_word(g) {
            passed_separator = true;
        } else if passed_separator {
            return start;
        }
    }
    text.len()
}

#[cfg(test)]
mod ime_tests {
    use super::*;

    /// An empty box shows its placeholder; an input method asking where the caret is before the
    /// first character still gets the start of the box, or Windows puts the candidate window in a
    /// corner of the screen (#876).
    #[gpui::test]
    fn an_empty_box_tells_an_input_method_where_the_caret_is(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| TextInput::new("Search this PC", cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.last_bounds.expect("drawn");
                let caret = input
                    .bounds_for_range(0..0, bounds, window, cx)
                    .expect("the caret's place");
                assert_eq!(caret.left(), bounds.left());
                assert_eq!(caret.top(), bounds.top());
                assert_eq!(caret.bottom(), bounds.bottom());
                // Typed text is answered from the laid out line, as before.
                input.set_text("中", cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.last_bounds.expect("drawn");
                let caret = input
                    .bounds_for_range(1..1, bounds, window, cx)
                    .expect("the caret's place");
                assert!(caret.left() > bounds.left(), "after the character");
            });
        });
    }

    /// A search box matches a Korean syllable still being composed, but not a lone jamo, pinyin
    /// or kana: those only become text once committed (#2318).
    #[gpui::test]
    fn a_search_matches_a_composing_korean_syllable(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| TextInput::new("", cx));
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                // "아르" typed, then "ㅋ" starts the next syllable: half a syllable stays out.
                input.replace_text_in_range(None, "아르", window, cx);
                input.replace_and_mark_text_in_range(None, "ㅋ", None, window, cx);
                assert_eq!(input.text(), "아르ㅋ");
                assert_eq!(input.query_text(), "아르");
                // "케" is a syllable: the search follows it before it is committed.
                input.replace_and_mark_text_in_range(None, "케", None, window, cx);
                assert_eq!(input.query_text(), "아르케");
                assert_eq!(input.committed_text(), "아르");
                // Committed: the same text either way.
                input.replace_text_in_range(None, "케", window, cx);
                assert_eq!(input.query_text(), "아르케");
                assert_eq!(input.committed_text(), "아르케");
            });
        });
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_text("", cx);
                input.replace_and_mark_text_in_range(None, "zhao", None, window, cx);
                assert_eq!(input.query_text(), "");
                input.replace_and_mark_text_in_range(None, "あ", None, window, cx);
                assert_eq!(input.query_text(), "");
            });
        });
    }

    #[test]
    fn the_same_prefix_stops_at_the_first_change() {
        assert_eq!(same_prefix_len("report.txt", "report.txt"), 10);
        assert_eq!(same_prefix_len("report.txt", "zh.txt"), 0);
        assert_eq!(same_prefix_len("new report", "new zh"), 4);
        // A longer or shorter text that starts the same.
        assert_eq!(same_prefix_len("ab", "abc"), 2);
        assert_eq!(same_prefix_len("abc", "ab"), 2);
        // On a character boundary of both.
        assert_eq!(same_prefix_len("文件夹", "文件名"), "文件".len());
    }

    /// As a rename box opens: the name drawn with its stem selected. An input method's first
    /// composition replaces the selection, and the input method asks where it is before the box
    /// is drawn again: it is told where the selection started, not nothing (#2140).
    #[gpui::test]
    fn a_box_answers_between_a_composition_and_its_frame(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("", cx);
            input.set_text("new report.txt", cx);
            input.select_range(4..10, cx);
            input
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.last_bounds.expect("drawn");
                let selection = input
                    .bounds_for_range(4..10, bounds, window, cx)
                    .expect("the selection's place");
                input.replace_and_mark_text_in_range(None, "zh", None, window, cx);
                assert_eq!(input.text(), "new zh.txt");
                // Not drawn yet: the line laid out is the old one.
                let start = input
                    .bounds_for_range(4..4, bounds, window, cx)
                    .expect("where the composition starts");
                assert_eq!(start.left(), selection.left());
                // Past what is laid out as it is now: where the change starts.
                let end = input
                    .bounds_for_range(6..6, bounds, window, cx)
                    .expect("an answer");
                assert_eq!(end.left(), selection.left());
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.last_bounds.expect("drawn");
                let end = input
                    .bounds_for_range(6..6, bounds, window, cx)
                    .expect("the composition's end");
                let start = input
                    .bounds_for_range(4..4, bounds, window, cx)
                    .expect("the composition's start");
                assert!(
                    end.left() > start.left(),
                    "drawn: the composed text has a width"
                );
            });
        });
    }

    /// A password field is drawn as dots, and is answered from them.
    #[gpui::test]
    fn a_password_field_tells_where_its_caret_is(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("", cx);
            input.set_masked(true, cx);
            input.set_text("secret", cx);
            input
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.last_bounds.expect("drawn");
                let caret = input
                    .bounds_for_range(6..6, bounds, window, cx)
                    .expect("the caret's place");
                assert!(caret.left() > bounds.left(), "after the dots");
            });
        });
    }

    /// A box that has the keyboard notes where the candidate window goes as it is drawn, so the
    /// window is told before any composition starts (a rename box just opened, #2140); one
    /// without the keyboard notes nothing.
    #[gpui::test]
    fn a_focused_box_notes_its_caret_for_the_input_method(cx: &mut gpui::TestAppContext) {
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = TextInput::new("", cx);
            input.set_text("name", cx);
            input
        });
        cx.run_until_parked();
        input.update(cx, |input, _| assert_eq!(input.ime_caret, None));
        cx.update(|window, cx| {
            let focus = input.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.last_bounds.expect("drawn");
                let caret = input.ime_caret.expect("noted");
                // `set_text` leaves the caret at the end.
                let end = input
                    .bounds_for_range(4..4, bounds, window, cx)
                    .expect("the caret's place");
                assert_eq!(caret.left(), end.left());
            });
        });
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;

    /// A box 120 px wide that wraps, as the rename box under an icon (#982).
    struct Narrow {
        input: Entity<TextInput>,
    }

    impl Render for Narrow {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // Not stretched to the window's height: the box is as tall as its rows.
            div()
                .w(px(120.))
                .flex()
                .items_start()
                .child(self.input.clone())
        }
    }

    fn narrow(
        cx: &mut gpui::TestAppContext,
        max_lines: usize,
    ) -> (Entity<TextInput>, &mut gpui::VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let input = cx.new(|cx| {
                let mut input = TextInput::new("", cx);
                input.set_wrap(Some(max_lines), cx);
                input
            });
            Narrow { input }
        });
        let input = view.update(cx, |view, _| view.input.clone());
        cx.run_until_parked();
        (input, cx)
    }

    fn drawn(input: &Entity<TextInput>, cx: &mut gpui::VisualTestContext) -> (usize, Pixels) {
        input.update(cx, |input, _| {
            (
                input.rows_drawn(),
                input.last_bounds.expect("drawn").size.height,
            )
        })
    }

    /// The text breaks onto rows as wide as the box, and the box grows a row at a time up to its
    /// cap; past it the rows go on and the box keeps its height.
    #[gpui::test]
    fn long_text_wraps_and_the_box_grows_to_its_cap(cx: &mut gpui::TestAppContext) {
        let (input, cx) = narrow(cx, 4);
        input.update(cx, |input, cx| input.set_text("short", cx));
        cx.run_until_parked();
        let (rows, one) = drawn(&input, cx);
        assert_eq!(rows, 1);
        // The test fonts are 0.6 em a letter: 12 letters to a row 120 px wide.
        let mut last = one;
        for (len, want) in [(20, 2), (30, 3), (40, 4)] {
            input.update(cx, |input, cx| input.set_text("a".repeat(len), cx));
            cx.run_until_parked();
            let (rows, height) = drawn(&input, cx);
            assert_eq!(rows, want, "{len} letters");
            assert!(height > last, "{len} letters: {height:?} after {last:?}");
            last = height;
        }
        input.update(cx, |input, cx| input.set_text("a".repeat(100), cx));
        cx.run_until_parked();
        let (rows, height) = drawn(&input, cx);
        assert!(rows > 4, "{rows} rows");
        assert_eq!(height, last, "no taller than its cap of 4 rows");
        // One line again: the box is as it was with a short text.
        input.update(cx, |input, cx| input.set_wrap(None, cx));
        cx.run_until_parked();
        assert_eq!(drawn(&input, cx), (1, one));
    }

    /// Up and Down move the caret between the rows, under where it was; a click on a row puts it
    /// there, and the input method is told the row the caret is on.
    #[gpui::test]
    fn up_down_and_clicks_find_the_rows(cx: &mut gpui::TestAppContext) {
        let (input, cx) = narrow(cx, 6);
        input.update(cx, |input, cx| {
            input.set_text("a".repeat(30), cx);
            input.select_range(0..0, cx);
        });
        cx.run_until_parked();
        // Rows of 12, 12 and 6 letters, each centered.
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                assert!(input.move_by_row(true, false, window, cx));
                assert_eq!(input.cursor_offset(), 12, "the second row's start");
                assert!(input.move_by_row(true, false, window, cx));
                assert_eq!(input.cursor_offset(), 24, "the third row's start");
                // No row below the last: the key goes on, as in a one-line box.
                assert!(!input.move_by_row(true, false, window, cx));
                // Up from the start of the short last row: under it, 3 letters into the second.
                assert!(input.move_by_row(false, false, window, cx));
                assert_eq!(input.cursor_offset(), 15);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let bounds = input.last_bounds.expect("drawn");
                let line_height = input.last_wrap.as_ref().expect("wrapped").line_height;
                // Past the end of the first row: the caret goes to its end, and stays on it.
                let press = MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(bounds.right() - px(1.), bounds.top() + line_height / 2.),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                input.on_mouse_down(&press, window, cx);
                input.is_selecting = false;
                assert_eq!(input.cursor_offset(), 12);
                assert_eq!(input.pinned_row(), Some(0));
                let caret = input
                    .bounds_for_range(12..12, bounds, window, cx)
                    .expect("the caret's place");
                assert_eq!(caret.top(), bounds.top(), "on the first row");
                // The middle of the third row.
                let press = MouseDownEvent {
                    position: point(bounds.center().x, bounds.top() + line_height * 2.5),
                    ..press
                };
                input.on_mouse_down(&press, window, cx);
                input.is_selecting = false;
                assert_eq!(input.cursor_offset(), 27, "{:?}", input.selection());
            });
        });
    }

    /// Shift+Up and Shift+Down select by row, and past the first or last row to the start or the
    /// end of the text (#1593).
    #[gpui::test]
    fn shift_up_and_down_select_by_row(cx: &mut gpui::TestAppContext) {
        let (input, cx) = narrow(cx, 6);
        input.update(cx, |input, cx| {
            input.set_text("a".repeat(30), cx);
            input.select_range(5..5, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                // Rows of 12, 12 and 6 letters: the same letter of the next row, then of the last
                // (3 letters in from its left edge), then the end.
                assert!(input.move_by_row(true, true, window, cx));
                assert_eq!(input.selection(), 5..17);
                assert!(input.move_by_row(true, true, window, cx));
                assert_eq!(input.selection(), 5..26);
                assert!(input.move_by_row(true, true, window, cx));
                assert_eq!(input.selection(), 5..30, "no row below: to the end");
                assert!(input.move_by_row(false, true, window, cx));
                assert_eq!(input.selection(), 5..21);
                // The selection turns round the letter it started at.
                input.select_range(5..5, cx);
                assert!(input.move_by_row(false, true, window, cx));
                assert_eq!(input.selection(), 0..5, "no row above: to the start");
            });
        });
    }

    /// Home and End go to the start and the end of the row the caret is on, and stay on it where
    /// the row ends at the start of the next.
    #[gpui::test]
    fn home_and_end_go_to_the_row(cx: &mut gpui::TestAppContext) {
        let (input, cx) = narrow(cx, 6);
        input.update(cx, |input, cx| {
            input.set_text("a".repeat(30), cx);
            input.select_range(15..15, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.go_to_edge(false, false, window, cx);
                assert_eq!(input.cursor_offset(), 12, "the second row's start");
                input.select_range(15..15, cx);
                input.go_to_edge(true, false, window, cx);
                assert_eq!(input.cursor_offset(), 24, "the second row's end");
                assert_eq!(input.pinned_row(), Some(1), "drawn at the end of that row");
                input.select_range(15..15, cx);
                input.go_to_edge(false, true, window, cx);
                assert_eq!(input.selection(), 12..15);
                input.select_range(15..15, cx);
                input.go_to_edge(true, true, window, cx);
                assert_eq!(input.selection(), 15..24);
            });
        });
    }
}
