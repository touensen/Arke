//! Arke: touch screen contacts as GPUI touch events (see third_party/README.md).
//!
//! Upstream leaves `WM_POINTER*` to `DefWindowProc`, which turns a finger into a mouse: a drag on
//! a list made a marquee or dragged files instead of scrolling (#378). GPUI's core already has a
//! portable touch recognizer (taps become clicks, pans become scrolls with momentum, long presses
//! can be claimed), fed by `PlatformInput::Touch`. This is the Windows side of it: contacts of
//! `PT_TOUCH` pointers are reported as touch events and not passed on, so Windows makes no mouse
//! messages for them. Pen, touchpad and mouse pointers go to `DefWindowProc` as before.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{Pixels, Point, TouchId, TouchPhase};
use smallvec::SmallVec;
use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyboardState, SetKeyboardState, VK_LBUTTON,
};
use windows::Win32::UI::Input::Pointer::{
    GetPointerInfo, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
    POINTER_FLAG_UP, POINTER_FLAGS, POINTER_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, PostMessageW, SetCursorPos, WM_MOUSEMOVE,
};

/// Windows' id of the touch contact followed for a drag out to other programs, or [`NO_CONTACT`].
/// One for the whole process: the drag loop is, too.
static CONTACT: AtomicU32 = AtomicU32::new(NO_CONTACT);

const NO_CONTACT: u32 = u32::MAX;

/// The pointer followed after a message about `pointer` with `flags`, `followed` being the one
/// followed so far: a contact that went down is the one, the one that ended is let go.
fn followed_after(followed: u32, pointer: u32, flags: POINTER_FLAGS) -> u32 {
    if flags.contains(POINTER_FLAG_DOWN) {
        pointer
    } else if followed == pointer
        && (flags.contains(POINTER_FLAG_UP) || flags.contains(POINTER_FLAG_CANCELED))
    {
        NO_CONTACT
    } else {
        followed
    }
}

/// Notes a message about the touch `pointer`, for [`touch_contact`].
pub(crate) fn follow(pointer: u32, flags: POINTER_FLAGS) {
    let followed = CONTACT.load(Ordering::Relaxed);
    CONTACT.store(followed_after(followed, pointer, flags), Ordering::Relaxed);
}

/// Where a finger is on the screen, in physical pixels, while one is down on a window of this
/// process. Windows' drag loop reads the mouse button, which a finger doesn't hold, so the app
/// asks this instead (a drag out to other programs, #1621). Asks Windows each time, so a contact
/// whose end was never heard of isn't believed.
pub fn touch_contact() -> Option<(i32, i32)> {
    let pointer = CONTACT.load(Ordering::Relaxed);
    if pointer == NO_CONTACT {
        return None;
    }
    let mut info = POINTER_INFO::default();
    // SAFETY: a valid out pointer; fails for a pointer that has ended.
    let down = unsafe { GetPointerInfo(pointer, &raw mut info) }.is_ok()
        && info.pointerFlags.contains(POINTER_FLAG_INCONTACT);
    if !down {
        CONTACT.store(NO_CONTACT, Ordering::Relaxed);
        return None;
    }
    Some((info.ptPixelLocation.x, info.ptPixelLocation.y))
}

thread_local! {
    /// Whether this thread sees the left mouse button as held for a finger (see [`hold_button`]).
    static HOLDS_BUTTON: Cell<bool> = const { Cell::new(false) };
}

/// Has this thread see the left mouse button as held while a finger drags files out, and as let go
/// again. Windows' drag loop tells the program under the pointer which buttons are down, and a
/// drop with none is taken for one of the right button: File Explorer asked what to do with the
/// files (#1621). Does nothing where the button isn't held for a finger, so the real one stays.
pub(crate) fn hold_button(held: bool) {
    if HOLDS_BUTTON.replace(held) == held {
        return;
    }
    let mut keys = [0; 256];
    // SAFETY: a buffer of the size both calls want; they are about this thread's own key state.
    unsafe {
        if GetKeyboardState(&mut keys).is_ok() {
            keys[usize::from(VK_LBUTTON.0)] = if held { 0x80 } else { 0 };
            let _ = SetKeyboardState(&keys);
        }
    }
}

/// Puts the mouse pointer where the finger is, for Windows' drag loop to find it there.
pub(crate) fn nudge_cursor_to(at: (i32, i32)) {
    // SAFETY: a plain call; the position is on the screen the finger touches.
    let _ = unsafe { SetCursorPos(at.0, at.1) };
}

/// Has Windows' drag loop on this thread look again, with the finger at `at`. It only looks when a
/// mouse message comes, and a finger makes none (it is reported as touch). Moving the pointer to
/// the finger makes one, but not where the pointer is already, as when the finger lifts where it
/// last was: then one is posted to the window the loop holds the mouse with.
pub(crate) fn wake_drag_loop(at: (i32, i32)) {
    let mut before = POINT::default();
    // SAFETY: a valid out pointer; the capture window is one of this thread's, or none.
    unsafe {
        let there = GetCursorPos(&raw mut before).is_ok() && (before.x, before.y) == at;
        if !there {
            nudge_cursor_to(at);
            return;
        }
        let window = GetCapture();
        if window.is_invalid() {
            return;
        }
        let _ = ScreenToClient(window, &raw mut before);
        let place = (before.y as u16 as u32) << 16 | before.x as u16 as u32;
        let _ = PostMessageW(
            Some(window),
            WM_MOUSEMOVE,
            // `MK_LBUTTON` while the button is held for the finger: the loop goes by this too.
            WPARAM(usize::from(HOLDS_BUTTON.get())),
            LPARAM(place as i32 as isize),
        );
    }
}

/// The touch contacts in progress in one window.
#[derive(Default)]
pub(crate) struct Touches {
    contacts: RefCell<SmallVec<[Contact; 2]>>,
    next: Cell<u64>,
    /// Touches that ended while GPUI couldn't take input, to be reported as cancelled first
    /// thing next time (see [`Self::missed`]).
    unheard: RefCell<SmallVec<[TouchId; 2]>>,
}

struct Contact {
    /// Windows' pointer id. Windows reuses them; GPUI wants a new id for every touch.
    pointer: u32,
    id: TouchId,
    /// Where it was last reported.
    at: Option<Point<Pixels>>,
}

impl Touches {
    /// The GPUI touch and phase for a pointer message about `pointer` with `flags`, or `None` for
    /// a contact this window didn't see start (it went down while the window couldn't take
    /// input). An ended or cancelled contact is forgotten.
    pub(crate) fn event(
        &self,
        pointer: u32,
        flags: POINTER_FLAGS,
    ) -> Option<(TouchId, TouchPhase)> {
        let mut contacts = self.contacts.borrow_mut();
        if flags.contains(POINTER_FLAG_DOWN) {
            let id = TouchId(self.next.get());
            self.next.set(self.next.get() + 1);
            contacts.retain(|c| c.pointer != pointer);
            contacts.push(Contact {
                pointer,
                id,
                at: None,
            });
            return Some((id, TouchPhase::Started));
        }
        let at = contacts.iter().position(|c| c.pointer == pointer)?;
        let id = contacts[at].id;
        let phase = if flags.contains(POINTER_FLAG_CANCELED) {
            TouchPhase::Cancelled
        } else if flags.contains(POINTER_FLAG_UP) {
            TouchPhase::Ended
        } else {
            return Some((id, TouchPhase::Moved));
        };
        contacts.remove(at);
        Some((id, phase))
    }

    /// The window lost `pointer` (`WM_POINTERCAPTURECHANGED`): its touch is cancelled.
    pub(crate) fn lost(&self, pointer: u32) -> Option<TouchId> {
        let mut contacts = self.contacts.borrow_mut();
        let at = contacts.iter().position(|c| c.pointer == pointer)?;
        Some(contacts.remove(at).id)
    }

    /// Notes that touch `id` is `at`. Returns whether it moved: Windows also sends updates for
    /// a finger held still, which needn't reach GPUI.
    pub(crate) fn moved_to(&self, id: TouchId, at: Point<Pixels>) -> bool {
        let mut contacts = self.contacts.borrow_mut();
        let Some(contact) = contacts.iter_mut().find(|c| c.id == id) else {
            return true;
        };
        contact.at.replace(at) != Some(at)
    }

    /// A pointer message GPUI can't take (an event handler runs a message loop of its own).
    /// Returns whether the message is about a touch already reported, which stays this
    /// window's: a new contact is left to `DefWindowProc` (a mouse, as upstream). One that ends
    /// meanwhile is kept for [`Self::take_unheard`], since GPUI's recognizer follows one touch at
    /// a time and would ignore every later touch while waiting for this one to end.
    pub(crate) fn missed(&self, pointer: u32, flags: POINTER_FLAGS) -> bool {
        if flags.contains(POINTER_FLAG_DOWN) {
            return false;
        }
        match self.event(pointer, flags) {
            Some((id, TouchPhase::Ended | TouchPhase::Cancelled)) => {
                self.unheard.borrow_mut().push(id);
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    /// The touches that ended unheard (see [`Self::missed`]), to report as cancelled.
    pub(crate) fn take_unheard(&self) -> SmallVec<[TouchId; 2]> {
        std::mem::take(&mut *self.unheard.borrow_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::Pointer::POINTER_FLAG_UPDATE;

    #[test]
    fn the_contact_followed_is_the_one_that_moved_until_it_ends() {
        assert_eq!(followed_after(NO_CONTACT, 4, DOWN), 4);
        assert_eq!(followed_after(4, 4, MOVE), 4);
        assert_eq!(followed_after(4, 4, POINTER_FLAG_UP), NO_CONTACT);
        assert_eq!(followed_after(4, 4, POINTER_FLAG_CANCELED), NO_CONTACT);
        // Another finger moving or lifting doesn't change which one is followed.
        assert_eq!(followed_after(4, 5, MOVE), 4);
        assert_eq!(followed_after(4, 5, POINTER_FLAG_UP), 4);
    }

    const DOWN: POINTER_FLAGS = POINTER_FLAGS(POINTER_FLAG_DOWN.0 | POINTER_FLAG_INCONTACT.0);
    const MOVE: POINTER_FLAGS = POINTER_FLAGS(POINTER_FLAG_UPDATE.0 | POINTER_FLAG_INCONTACT.0);

    #[test]
    fn a_contact_starts_moves_and_ends_with_one_id() {
        let touches = Touches::default();
        let (id, phase) = touches.event(7, DOWN).unwrap();
        assert_eq!(phase, TouchPhase::Started);
        assert_eq!(touches.event(7, MOVE), Some((id, TouchPhase::Moved)));
        assert_eq!(
            touches.event(7, POINTER_FLAG_UP),
            Some((id, TouchPhase::Ended))
        );
        assert_eq!(touches.event(7, MOVE), None, "forgotten once it ended");
    }

    #[test]
    fn updates_of_a_finger_held_still_are_left_out() {
        let touches = Touches::default();
        let (id, _) = touches.event(7, DOWN).unwrap();
        let at = gpui::point(gpui::px(10.), gpui::px(20.));
        assert!(touches.moved_to(id, at), "where it went down");
        assert!(!touches.moved_to(id, at));
        assert!(touches.moved_to(id, gpui::point(gpui::px(11.), gpui::px(20.))));
    }

    #[test]
    fn a_reused_pointer_id_is_a_new_touch() {
        let touches = Touches::default();
        let (first, _) = touches.event(7, DOWN).unwrap();
        touches.event(7, POINTER_FLAG_UP);
        let (second, _) = touches.event(7, DOWN).unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn cancelled_and_lost_contacts_end_as_cancelled() {
        let touches = Touches::default();
        let (id, _) = touches.event(3, DOWN).unwrap();
        let cancelled = POINTER_FLAGS(POINTER_FLAG_UP.0 | POINTER_FLAG_CANCELED.0);
        assert_eq!(
            touches.event(3, cancelled),
            Some((id, TouchPhase::Cancelled))
        );
        let (id, _) = touches.event(3, DOWN).unwrap();
        assert_eq!(touches.lost(3), Some(id));
        assert_eq!(touches.lost(3), None);
        assert_eq!(touches.event(3, MOVE), None, "forgotten once lost");
    }

    #[test]
    fn a_touch_that_ends_unheard_is_cancelled_later() {
        let touches = Touches::default();
        assert!(!touches.missed(5, DOWN), "a new contact is left to Windows");
        assert_eq!(touches.event(5, MOVE), None);
        let (id, _) = touches.event(6, DOWN).unwrap();
        assert!(touches.missed(6, MOVE));
        assert!(touches.take_unheard().is_empty(), "still going");
        assert!(touches.missed(6, POINTER_FLAG_UP));
        assert_eq!(touches.take_unheard().as_slice(), [id]);
        assert!(touches.take_unheard().is_empty());
    }

    #[test]
    fn contacts_it_did_not_see_start_are_left_alone() {
        let touches = Touches::default();
        assert_eq!(touches.event(9, MOVE), None);
        assert_eq!(touches.event(9, POINTER_FLAG_UP), None);
    }
}
