//! Arke: what a drag from another program would do if dropped here, and the keys held during it.
//!
//! OLE hands a drop target the keys held (`grfKeyState`) and the effects the source allows
//! (copy, move, link), and wants back the effect a drop would have, which the cursor shows.
//! Upstream ignored both and always answered copy, and the window's modifiers stayed as they
//! were before the drag: another program has the keyboard while it drags, so Arke heard no
//! keys. Shift held while dragging files from the desktop still copied them (#609).
//!
//! Now the keys come into GPUI as a `ModifiersChanged` event before each `FileDropEvent`
//! ([`drag_modifiers`]), so `Window::modifiers` is right while the drag and the drop are
//! handled. The app says what the drop would do with [`set_drop_effect`] while it handles a
//! drag move, which the cursor then shows, and asks [`drop_allows`] what the source allows.
//!
//! A drag with the right button ([`dragged_with_right_button`]) is no modifier, so it isn't in
//! the modifiers: the app asks for it while the drag and the drop are dispatched, to open its
//! menu on the drop as File Explorer does (#667). The button is up by the time of the drop, so
//! the drop goes by what the drag reported while it moved.
//!
//! An archive manager lists the places its files will have while the drag is under way, and only
//! extracts them when asked again on the drop, answering once it is done. Asked on this thread,
//! every window of the app stood still until then (#2596). So the app can say with
//! [`set_drop_may_wait`] that a drop where the cursor is can do without the files at first; if
//! they aren't there yet, the drop hands it the data object to ask in the background
//! (`virtual_drop.rs`).

use std::cell::Cell;

use gpui::Modifiers;
use windows::Win32::System::{
    Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, MK_ALT},
    SystemServices::{MK_CONTROL, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS},
};

/// What a drop does to the dragged files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropEffect {
    Copy,
    Move,
    Link,
}

impl DropEffect {
    fn flag(self) -> DROPEFFECT {
        match self {
            Self::Copy => DROPEFFECT_COPY,
            Self::Move => DROPEFFECT_MOVE,
            Self::Link => DROPEFFECT_LINK,
        }
    }
}

/// The app's answer while a drag event is dispatched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// Nothing under the cursor said: the drop is shown as a copy, as before.
    Unanswered,
    /// Dropping here does nothing.
    Nothing,
    Effect(DropEffect),
}

/// Every effect: what is allowed while no drag from another program is under way.
const ALL: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0);

thread_local! {
    static ANSWER: Cell<Answer> = const { Cell::new(Answer::Unanswered) };
    static ALLOWED: Cell<DROPEFFECT> = const { Cell::new(ALL) };
    static RIGHT_BUTTON: Cell<bool> = const { Cell::new(false) };
    static MAY_WAIT: Cell<bool> = const { Cell::new(false) };
}

/// Says what dropping where the cursor is would do (`None`: nothing), while a drag from another
/// program is dispatched (in a drag move handler, on the thread that received it). The last call
/// of a dispatch wins; outside one it does nothing that lasts.
pub fn set_drop_effect(effect: Option<DropEffect>) {
    ANSWER.with(|answer| answer.set(effect.map_or(Answer::Nothing, Answer::Effect)));
}

/// Says, as [`set_drop_effect`] does, whether a drop where the cursor is can start before the
/// files are there (see the module docs). Not unless said.
pub fn set_drop_may_wait(may: bool) {
    MAY_WAIT.with(|cell| cell.set(may));
}

/// What [`set_drop_may_wait`] said on the last move.
pub(crate) fn drop_may_wait() -> bool {
    MAY_WAIT.with(Cell::get)
}

/// Whether the source of the drag under way allows `effect` (a browser only lets its files be
/// copied). True when no drag from another program is under way.
pub fn drop_allows(effect: DropEffect) -> bool {
    ALLOWED.with(|allowed| allowed.get().0 & effect.flag().0 != 0)
}

/// Whether the drag from another program under way is made with the right button (#667): the
/// drop then asks what to do. False when no such drag is under way.
pub fn dragged_with_right_button() -> bool {
    RIGHT_BUTTON.with(Cell::get)
}

/// Notes the button of a drag entering or moving (`keys` is its key state). Not called for the
/// drop: the button has been released by then, and the drop is the drag the moves reported.
pub(crate) fn note_button(keys: MODIFIERKEYS_FLAGS) {
    RIGHT_BUTTON.with(|right| right.set(keys.0 & MK_RBUTTON.0 != 0));
}

/// The keys of a drag's key state as GPUI's modifiers.
pub(crate) fn drag_modifiers(keys: MODIFIERKEYS_FLAGS) -> Modifiers {
    Modifiers {
        control: keys.0 & MK_CONTROL.0 != 0,
        alt: keys.0 & MK_ALT != 0,
        shift: keys.0 & MK_SHIFT.0 != 0,
        platform: false,
        function: false,
    }
}

/// Runs `dispatch` (a drag entering or moving) with the source's `allowed` effects known, and
/// returns the effect to show: the app's answer if the source allows it.
pub(crate) fn ask(allowed: DROPEFFECT, dispatch: impl FnOnce()) -> DROPEFFECT {
    ALLOWED.with(|cell| cell.set(allowed));
    ANSWER.with(|answer| answer.set(Answer::Unanswered));
    set_drop_may_wait(false);
    dispatch();
    let answer = ANSWER.with(|answer| answer.replace(Answer::Unanswered));
    shown(answer, allowed)
}

/// Runs `dispatch` (the drop) with the source's `allowed` effects known.
pub(crate) fn dropping(allowed: DROPEFFECT, dispatch: impl FnOnce()) {
    ALLOWED.with(|cell| cell.set(allowed));
    dispatch();
    drag_ended();
}

/// The drag left the window or was dropped: nothing is known of a source any more.
pub(crate) fn drag_ended() {
    ALLOWED.with(|cell| cell.set(ALL));
    RIGHT_BUTTON.with(|right| right.set(false));
    ANSWER.with(|answer| answer.set(Answer::Unanswered));
    set_drop_may_wait(false);
}

/// The effect to show for `answer`. One the source doesn't allow becomes the first it allows
/// of copy, move and link (a move from a source that only lets copies be made is a copy).
fn shown(answer: Answer, allowed: DROPEFFECT) -> DROPEFFECT {
    let fallback = || {
        [DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_LINK]
            .into_iter()
            .find(|e| allowed.0 & e.0 != 0)
            .unwrap_or(DROPEFFECT_NONE)
    };
    match answer {
        Answer::Nothing => DROPEFFECT_NONE,
        Answer::Effect(effect) if allowed.0 & effect.flag().0 != 0 => effect.flag(),
        Answer::Effect(_) | Answer::Unanswered => fallback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_a_drag_are_its_modifiers() {
        let keys = |bits: u32| drag_modifiers(MODIFIERKEYS_FLAGS(bits));
        assert_eq!(keys(0), Modifiers::default());
        let shift = keys(MK_SHIFT.0);
        assert!(shift.shift && !shift.control && !shift.alt);
        let both = keys(MK_SHIFT.0 | MK_CONTROL.0);
        assert!(both.shift && both.control && !both.alt);
        assert!(keys(MK_ALT).alt);
        // The left button of the drag is no modifier.
        assert_eq!(keys(1), Modifiers::default());
        // Nor is the right one: it is noted on its own.
        assert_eq!(keys(MK_RBUTTON.0), Modifiers::default());
    }

    #[test]
    fn a_right_button_drag_is_known_until_it_ends() {
        assert!(!dragged_with_right_button());
        note_button(MODIFIERKEYS_FLAGS(MK_RBUTTON.0 | MK_SHIFT.0));
        assert!(dragged_with_right_button());
        // The drop reports the button released; the drag was still a right drag.
        dropping(ALL, || assert!(dragged_with_right_button()));
        assert!(!dragged_with_right_button(), "forgotten after the drop");
        note_button(MODIFIERKEYS_FLAGS(1));
        assert!(!dragged_with_right_button(), "the left button");
    }

    #[test]
    fn a_drop_may_wait_only_where_the_last_move_said_so() {
        ask(ALL, || set_drop_may_wait(true));
        assert!(drop_may_wait(), "known until the drop");
        ask(ALL, || {});
        assert!(!drop_may_wait(), "nothing said on this move");
        ask(ALL, || set_drop_may_wait(true));
        dropping(ALL, || {});
        assert!(!drop_may_wait(), "forgotten after the drop");
    }

    #[test]
    fn the_answer_is_shown_when_the_source_allows_it() {
        let copy_only = DROPEFFECT_COPY;
        assert_eq!(shown(Answer::Unanswered, ALL), DROPEFFECT_COPY);
        assert_eq!(shown(Answer::Nothing, ALL), DROPEFFECT_NONE);
        assert_eq!(
            shown(Answer::Effect(DropEffect::Move), ALL),
            DROPEFFECT_MOVE
        );
        assert_eq!(
            shown(Answer::Effect(DropEffect::Link), ALL),
            DROPEFFECT_LINK
        );
        assert_eq!(
            shown(Answer::Effect(DropEffect::Move), copy_only),
            DROPEFFECT_COPY
        );
        assert_eq!(shown(Answer::Unanswered, DROPEFFECT_MOVE), DROPEFFECT_MOVE);
    }

    #[test]
    fn what_the_source_allows_is_known_while_its_drag_is_dispatched() {
        assert!(drop_allows(DropEffect::Move));
        let shown = ask(DROPEFFECT_COPY, || {
            assert!(drop_allows(DropEffect::Copy));
            assert!(!drop_allows(DropEffect::Move));
            set_drop_effect(Some(DropEffect::Move));
        });
        assert_eq!(shown, DROPEFFECT_COPY);
        dropping(DROPEFFECT_COPY | DROPEFFECT_LINK, || {
            assert!(drop_allows(DropEffect::Link));
            assert!(!drop_allows(DropEffect::Move));
        });
        assert!(drop_allows(DropEffect::Move), "forgotten after the drop");
    }
}
