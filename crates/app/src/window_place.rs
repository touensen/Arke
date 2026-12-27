// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where a window opens and how big: the default and remembered sizes, and a saved window's
//! place on the screens there are now.

use gpui::{App, Bounds, Window, WindowBounds, px, size};

use crate::{explorer, platform, settings};

/// Mica backdrop on Windows 11. Off when ARKE_THEME forces light or dark, since Mica follows the
/// system theme and a mismatch looks washed out. `ARKE_NO_MICA` disables it.
pub(crate) fn use_mica() -> bool {
    platform::sys::supports_mica()
        && std::env::var_os("ARKE_NO_MICA").is_none()
        && std::env::var_os("ARKE_THEME").is_none()
}

/// The main screen. Wayland has none (gpui gives no primary display there): the smallest screen
/// stands in, so a window sized for it fits on whichever screen the compositor puts it on.
pub(crate) fn main_display(cx: &App) -> Option<std::rc::Rc<dyn gpui::PlatformDisplay>> {
    cx.primary_display().or_else(|| {
        cx.displays().into_iter().min_by(|a, b| {
            let area = |d: &std::rc::Rc<dyn gpui::PlatformDisplay>| {
                let size = d.bounds().size;
                f32::from(size.width) * f32::from(size.height)
            };
            area(a).total_cmp(&area(b))
        })
    })
}

/// The smallest window, at 100%. Microsoft asks for a width of at most 500 so a window fits the
/// snap layouts (#480); the sidebar is a column of icons then (`theme::squeezes_sidebar`).
const MIN_WINDOW: (f32, f32) = (500., 480.);

/// The smallest window at the interface's scale.
fn min_size() -> gpui::Size<gpui::Pixels> {
    size(
        crate::theme::scaled_px(MIN_WINDOW.0),
        crate::theme::scaled_px(MIN_WINDOW.1),
    )
}

/// Gives `window` the smallest size of the interface's scale: it opened before the settings were
/// read, or the scale was changed since.
pub(crate) fn follow_scale(window: &mut Window, cx: &App) {
    let display = window.display(cx).map(|d| d.id());
    let min = min_window_size(display, cx);
    window.set_min_size(min);
}

/// [`min_size`] for a window on the screen `display` (the main one with `None`): never more than
/// the screen has, or its edges would be out of reach (#2497).
pub(crate) fn min_window_size(
    display: Option<gpui::DisplayId>,
    cx: &App,
) -> gpui::Size<gpui::Pixels> {
    let screen = display
        .and_then(|id| cx.find_display(id))
        .or_else(|| main_display(cx));
    screen.map_or_else(min_size, |d| min_size().min(&d.visible_bounds().size))
}

/// New window size: 75% of the usable screen (so large screens don't get a tiny window), clamped to
/// 1180×760 .. 2200×1400.
pub(crate) fn default_window_size(cx: &App) -> gpui::Size<gpui::Pixels> {
    let screen = main_display(cx).map(|d| d.visible_bounds().size);
    screen.map_or(MIN_DEFAULT_SIZE, default_size_on)
}

/// The smallest default size of a window, unless the screen is smaller.
const MIN_DEFAULT_SIZE: gpui::Size<gpui::Pixels> = size(px(1180.), px(760.));

/// [`default_window_size`] for a usable screen of `screen`.
fn default_size_on(screen: gpui::Size<gpui::Pixels>) -> gpui::Size<gpui::Pixels> {
    let (min, max) = (MIN_DEFAULT_SIZE, size(px(2200.), px(1400.)));
    let fit = |want: gpui::Pixels, lo: gpui::Pixels, hi: gpui::Pixels, room: gpui::Pixels| {
        // Screens smaller than the minimum get 95% of the screen.
        (want.max(lo).min(hi)).min(room * 0.95)
    };
    size(
        fit(screen.width * 0.75, min.width, max.width, screen.width),
        fit(screen.height * 0.75, min.height, max.height, screen.height),
    )
}

/// The size a later window (not the first) opens at: the remembered window size, at most the
/// screen's usable area and at least the window minimum (unless the screen is smaller). Where it
/// goes is [`place_later`]'s to say, not the remembered position.
fn remembered_size(
    place: settings::WindowPlace,
    usable: gpui::Size<gpui::Pixels>,
) -> gpui::Size<gpui::Pixels> {
    size(px(place.width), px(place.height))
        .max(&min_size())
        .min(&usable)
}

/// Where a window opened while another one exists goes, as File Explorer does it: on the screen of
/// the window used last, maximized if that one is (#1652), else a step down and right of it
/// (#1185), past any open window already there ([`cascade`]), so it never opens exactly on top of
/// one. Its size is the remembered one ([`remembered_size`]), or the default
/// ([`default_window_size`]) while nothing is saved yet, as on a first run. `None` for the first
/// window.
///
/// With no Arke window to go by (only a Properties window is open, say) it is centered on the main
/// screen; on Windows without a remembered size `None`, the default size where the system places
/// it.
pub(crate) fn later_window_bounds(
    first_window: bool,
    remembered: Option<settings::WindowPlace>,
    cx: &mut App,
) -> Option<Restored> {
    if first_window {
        return None;
    }
    let main = Screen::of(&*main_display(cx)?);
    let current = crate::app_windows::last_window(cx).and_then(|w| {
        w.update(cx, |_, window, cx| {
            let screen = Screen::of(&*window.display(cx)?);
            Some((window.window_bounds(), screen))
        })
        .ok()
        .flatten()
    });
    if current.is_none() && remembered.is_none() && cfg!(windows) {
        return None;
    }
    let open: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<crate::workspace::Workspace>())
        .filter_map(|w| {
            w.update(cx, |_, window, cx| {
                (window.display(cx).map(|d| d.id()), window.bounds().origin)
            })
            .ok()
        })
        .collect();
    let size_on = |usable| match remembered.clone() {
        Some(place) => remembered_size(place, usable),
        None => default_size_on(usable),
    };
    Some(place_later(current, main, size_on, &open))
}

/// A screen and the part of it windows can use, in its own logical pixels: those of two screens
/// can overlap, so a place only means something together with its screen.
#[derive(Clone, Copy, Debug)]
struct Screen {
    id: gpui::DisplayId,
    area: Bounds<gpui::Pixels>,
}

impl Screen {
    fn of(display: &dyn gpui::PlatformDisplay) -> Self {
        Self {
            id: display.id(),
            area: display.visible_bounds(),
        }
    }
}

/// [`later_window_bounds`] on the screens there are: `current` is the window used last and the
/// screen it is on, `open` every open window's screen and top-left corner, `size_on` the size a
/// window gets on a screen of that usable size.
fn place_later(
    current: Option<(WindowBounds, Screen)>,
    main: Screen,
    size_on: impl Fn(gpui::Size<gpui::Pixels>) -> gpui::Size<gpui::Pixels>,
    open: &[(Option<gpui::DisplayId>, gpui::Point<gpui::Pixels>)],
) -> Restored {
    let Screen { id, area } = current.map_or(main, |(_, screen)| screen);
    let size = size_on(area.size).min(&area.size);
    let wanted = current.map_or_else(
        || Bounds::centered_at(area.center(), size),
        |(bounds, _)| stepped(Bounds::new(bounds.get_bounds().origin, size), area),
    );
    let taken: Vec<_> = open
        .iter()
        .filter(|(on, _)| on.is_none_or(|on| on == id))
        .map(|&(_, origin)| origin)
        .collect();
    let bounds = cascade(wanted, &taken, area);
    // Fullscreen counts as maximized, as it does where a window's place is saved.
    let maximized = current.is_some_and(|(bounds, _)| !matches!(bounds, WindowBounds::Windowed(_)));
    Restored {
        bounds: if maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        },
        display: current.map(|_| id),
    }
}

/// `bounds` (a window about to open), stepped past the open windows whose top-left corner is
/// where its own is ([`cascade`]) on the screen it is on. A maximized window stays as it is.
pub(crate) fn clear_of_open_windows(bounds: WindowBounds, cx: &mut App) -> WindowBounds {
    let WindowBounds::Windowed(wanted) = bounds else {
        return bounds;
    };
    let screen = cx
        .displays()
        .into_iter()
        .find(|d| d.bounds().contains(&wanted.origin))
        .or_else(|| main_display(cx));
    let Some(area) = screen.map(|d| d.visible_bounds()) else {
        return bounds;
    };
    let taken: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<crate::workspace::Workspace>())
        .filter_map(|w| w.update(cx, |_, window, _| window.bounds().origin).ok())
        .collect();
    WindowBounds::Windowed(cascade(wanted, &taken, area))
}

/// How far each window of a cascade is from the one before it, across and down: about a title
/// bar, as File Explorer steps its windows.
const CASCADE_STEP: f32 = 32.;

/// `bounds`, moved down and right by [`CASCADE_STEP`], or to the top-left of `area` (the usable
/// screen) when that would leave it.
fn stepped(bounds: Bounds<gpui::Pixels>, area: Bounds<gpui::Pixels>) -> Bounds<gpui::Pixels> {
    let mut moved = bounds;
    moved.origin += gpui::point(px(CASCADE_STEP), px(CASCADE_STEP));
    if moved.left() < area.left()
        || moved.top() < area.top()
        || moved.right() > area.right()
        || moved.bottom() > area.bottom()
    {
        moved.origin = area.origin;
    }
    moved
}

/// `bounds`, [`stepped`] while an open window's top-left corner (`taken`) is where its own is.
fn cascade(
    bounds: Bounds<gpui::Pixels>,
    taken: &[gpui::Point<gpui::Pixels>],
    area: Bounds<gpui::Pixels>,
) -> Bounds<gpui::Pixels> {
    let near = |a: gpui::Point<gpui::Pixels>, b: gpui::Point<gpui::Pixels>| {
        (a.x - b.x).abs() < px(2.) && (a.y - b.y).abs() < px(2.)
    };
    let mut placed = bounds;
    // Bounded: a screen holds only so many steps, and as many windows can't all be open.
    for _ in 0..=taken.len() {
        if !taken.iter().any(|&t| near(t, placed.origin)) {
            break;
        }
        placed = stepped(placed, area);
    }
    placed
}

/// Where a saved window opens again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Restored {
    pub(crate) bounds: WindowBounds,
    /// The screen it goes on; `None` for the main one. Windows checks the bounds against this
    /// screen, and would put a window meant for another one at the main screen's default spot.
    pub(crate) display: Option<gpui::DisplayId>,
}

/// Last window position, on the screen that shows most of it.
pub(crate) fn restored_bounds(place: settings::WindowPlace, cx: &App) -> Option<Restored> {
    let screens: Vec<_> = cx.displays().iter().map(|d| (d.id(), d.bounds())).collect();
    let main = main_display(cx).map(|d| d.bounds());
    place_on_screens(place, &screens, main)
}

/// [`restored_bounds`]: the screen showing most of the window, if at least a 240×120 patch of it
/// is still on one (so it never opens off-screen after unplugging a monitor). A maximized window
/// whose screen is gone is maximized on the main screen (`main`) instead; a window that wasn't
/// gets the default spot (`None`).
fn place_on_screens(
    place: settings::WindowPlace,
    screens: &[(gpui::DisplayId, Bounds<gpui::Pixels>)],
    main: Option<Bounds<gpui::Pixels>>,
) -> Option<Restored> {
    let bounds = Bounds::new(
        gpui::point(px(place.x), px(place.y)),
        size(px(place.width), px(place.height)).max(&min_size()),
    );
    let shown = |screen: &Bounds<gpui::Pixels>| {
        let overlap = screen.intersect(&bounds);
        (overlap.size.width >= px(240.) && overlap.size.height >= px(120.))
            .then(|| f32::from(overlap.size.width) * f32::from(overlap.size.height))
    };
    let screen = screens
        .iter()
        .filter_map(|(id, screen)| Some((*id, shown(screen)?)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id);
    match screen {
        Some(id) => Some(Restored {
            bounds: if place.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            },
            display: Some(id),
        }),
        None if place.maximized => main.map(|main| {
            let size = bounds.size.min(&main.size);
            let origin = gpui::point(
                main.origin.x + (main.size.width - size.width) / 2.,
                main.origin.y + (main.size.height - size.height) / 2.,
            );
            Restored {
                bounds: WindowBounds::Maximized(Bounds::new(origin, size)),
                display: None,
            }
        }),
        None => None,
    }
}

/// Device pixels per logical pixel on a monitor `device_width` device pixels wide, which gpui gives
/// as `logical_width` logical ones. `None` for an empty monitor.
pub(crate) fn monitor_scale(device_width: i32, logical_width: f32) -> Option<f32> {
    let device_width = device_width as f32;
    (logical_width > 0. && device_width > 0.).then(|| device_width / logical_width)
}

/// The window rectangle (left, top, width, height in device pixels) that puts a window's content
/// at `bounds`, logical pixels of a monitor with `scale`. `frame` is what the frame (the invisible
/// resize borders) adds to the content's width and height at the DPI the window has when it is
/// placed; it is split in half on each side, as gpui does when it places a window and reads its
/// position back.
pub(crate) fn device_rect(bounds: Bounds<gpui::Pixels>, scale: f32, frame: (i32, i32)) -> [i32; 4] {
    let device = |v: gpui::Pixels| (f32::from(v) * scale).round() as i32;
    let (extra_width, extra_height) = frame;
    [
        device(bounds.origin.x) - extra_width / 2,
        device(bounds.origin.y) - extra_height / 2,
        device(bounds.size.width) + extra_width,
        device(bounds.size.height) + extra_height,
    ]
}

/// Settings read only after the first window opened (a slow disk): it moves to where the window
/// it takes the tabs of was.
pub(crate) fn move_to_place(window: &mut gpui::Window, place: settings::WindowPlace, cx: &App) {
    let Some(restored) = restored_bounds(place, cx) else {
        return;
    };
    let bounds = restored.bounds.get_bounds();
    // gpui can resize a window but not move it.
    if let Some(hwnd) = explorer::Explorer::owner_from(window) {
        let screen = restored
            .display
            .and_then(|id| cx.find_display(id))
            .or_else(|| main_display(cx));
        if let Some(screen) = screen {
            platform::sys::move_window(hwnd, u64::from(screen.id()), screen.bounds(), bounds);
        }
    }
    if matches!(restored.bounds, WindowBounds::Maximized(_)) && !window.is_maximized() {
        window.zoom_window();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(x: f32, y: f32, width: f32, height: f32) -> Bounds<gpui::Pixels> {
        Bounds::new(gpui::point(px(x), px(y)), size(px(width), px(height)))
    }

    fn place(x: f32, y: f32, maximized: bool) -> settings::WindowPlace {
        settings::WindowPlace {
            x,
            y,
            width: 1000.,
            height: 700.,
            maximized,
            other: serde_json::Map::new(),
        }
    }

    /// A window saved on the second screen opens there: gpui is told which screen, or Windows
    /// puts it at the main screen's default spot.
    #[test]
    fn a_window_comes_back_on_the_screen_it_was_on() {
        let main = screen(0., 0., 2560., 1440.);
        let second = screen(2560., 0., 1920., 1080.);
        let (one, two) = (gpui::DisplayId::new(1), gpui::DisplayId::new(2));
        let screens = [(one, main), (two, second)];
        let on_second = place_on_screens(place(2700., 100., false), &screens, Some(main)).unwrap();
        assert_eq!(on_second.display, Some(two));
        assert_eq!(
            on_second.bounds,
            WindowBounds::Windowed(screen(2700., 100., 1000., 700.))
        );
        let maximized = place_on_screens(place(2700., 100., true), &screens, Some(main)).unwrap();
        assert_eq!(maximized.display, Some(two));
        assert!(matches!(maximized.bounds, WindowBounds::Maximized(_)));
        // Across the edge: the screen that shows more of it.
        let across = place_on_screens(place(2200., 100., false), &screens, Some(main)).unwrap();
        assert_eq!(across.display, Some(two));
        let across = place_on_screens(place(1800., 100., false), &screens, Some(main)).unwrap();
        assert_eq!(across.display, Some(one));
    }

    /// The screen a window was on is gone: a window gets the default spot, a maximized one is
    /// maximized on the main screen.
    #[test]
    fn a_window_whose_screen_is_gone_falls_back_to_the_main_one() {
        let main = screen(0., 0., 2560., 1440.);
        let screens = [(gpui::DisplayId::new(1), main)];
        assert_eq!(
            place_on_screens(place(3000., 100., false), &screens, Some(main)),
            None
        );
        let maximized = place_on_screens(place(3000., 100., true), &screens, Some(main)).unwrap();
        assert_eq!(maximized.display, None);
        assert_eq!(
            maximized.bounds,
            WindowBounds::Maximized(screen(780., 370., 1000., 700.))
        );
        // Only a sliver left on a screen is as good as gone.
        assert_eq!(
            place_on_screens(place(2500., 100., false), &screens, Some(main)),
            None
        );
        // Small saved sizes grow to the window's minimum.
        let small = settings::WindowPlace {
            width: 100.,
            height: 100.,
            ..place(10., 10., false)
        };
        assert_eq!(
            place_on_screens(small, &screens, Some(main)).map(|r| r.bounds),
            Some(WindowBounds::Windowed(screen(10., 10., 500., 480.)))
        );
    }

    /// A monitor's scale is its own: 2560×1440 at 125% is 2048 logical pixels wide.
    #[test]
    fn the_scale_comes_from_the_monitor_itself() {
        assert_eq!(monitor_scale(2560, 2048.), Some(1.25));
        assert_eq!(monitor_scale(3840, 2560.), Some(1.5));
        assert_eq!(monitor_scale(2560, 0.), None);
        assert_eq!(monitor_scale(0, 2048.), None);
    }

    /// The saved 1000×700 at (−1600, 480) on a 125% monitor is 1250×875 device pixels at
    /// (−2000, 600), with the frame added around it, half on each side (#466).
    #[test]
    fn the_rect_is_converted_once_at_the_target_monitors_scale() {
        let saved = screen(-1600., 480., 1000., 700.);
        assert_eq!(device_rect(saved, 1.25, (0, 0)), [-2000, 600, 1250, 875]);
        assert_eq!(device_rect(saved, 1.25, (20, 10)), [-2010, 595, 1270, 885]);
        // Read back the way gpui does (content in device pixels over the scale), the size is the
        // saved one: nothing shrinks from one start to the next.
        let [x, y, width, height] = device_rect(saved, 1.25, (20, 10));
        let back = screen(
            (x + 10) as f32 / 1.25,
            (y + 5) as f32 / 1.25,
            (width - 20) as f32 / 1.25,
            (height - 10) as f32 / 1.25,
        );
        assert_eq!(back, saved);
    }

    /// A Properties window opens on the screen of the window it came from. Given only that screen,
    /// another screen whose logical pixels overlap it (each monitor has its own) can't take it.
    #[test]
    fn properties_stay_on_the_screen_they_were_opened_from() {
        use crate::properties::place_window;
        // 3840×2160 at 150% and, to its right, 3840×2160 at 200%: logical 0..2560 and 1920..3840.
        let main = screen(0., 0., 2560., 1440.);
        let second = screen(1920., 0., 1920., 1080.);
        let source = screen(2000., 200., 800., 600.);
        let fresh = size(px(760.), px(520.));
        let both = place_window(Some((source, 2.)), &[main, second], fresh, None).unwrap();
        assert!(main.contains(&both.center()) && both.right() <= main.right());
        let got = place_window(Some((source, 2.)), &[second], fresh, None).unwrap();
        assert_eq!(got.center(), source.center());
        assert!(second.contains(&got.origin));
    }

    /// A later window steps down and right past the windows already at its spot, back to the
    /// screen's top-left once a step would leave the screen; a free spot is kept.
    #[test]
    fn later_windows_cascade_instead_of_covering_each_other() {
        let area = screen(0., 40., 1600., 1160.);
        let centered = screen(200., 190., 1200., 900.);
        let at = |x: f32, y: f32| gpui::point(px(x), px(y));
        assert_eq!(cascade(centered, &[], area), centered);
        assert_eq!(cascade(centered, &[at(10., 10.)], area), centered);
        assert_eq!(
            cascade(centered, &[at(200., 190.)], area),
            screen(232., 222., 1200., 900.)
        );
        assert_eq!(
            cascade(centered, &[at(232., 222.), at(200.5, 190.)], area),
            screen(264., 254., 1200., 900.)
        );
        // Off the bottom of the screen: back to its top-left corner.
        let low = screen(200., 290., 1200., 900.);
        assert_eq!(
            cascade(low, &[at(200., 290.)], area),
            screen(0., 40., 1200., 900.)
        );
    }

    /// Two screens side by side: 2560×1440 at 100%, and to its right 3840×2160 at 150%. In logical
    /// pixels, each screen's own, the second starts at 1706 and so overlaps the first.
    fn two_screens() -> (Screen, Screen) {
        let usable = |id, x| Screen {
            id: gpui::DisplayId::new(id),
            area: screen(x, 0., 2560., 1400.),
        };
        (usable(1, 0.), usable(2, 1706.))
    }

    /// [`place_later`] with a remembered size of 1000×700.
    fn later(
        current: Option<(WindowBounds, Screen)>,
        open: &[(Screen, f32, f32)],
    ) -> (WindowBounds, Option<gpui::DisplayId>) {
        let open: Vec<_> = open
            .iter()
            .map(|(on, x, y)| (Some(on.id), gpui::point(px(*x), px(*y))))
            .collect();
        let size_on = |usable| remembered_size(place(0., 0., false), usable);
        let placed = place_later(current, two_screens().0, size_on, &open);
        (placed.bounds, placed.display)
    }

    /// #1652: the window in use is maximized, so the next one is too, on the same screen, with the
    /// remembered size to go back to.
    #[test]
    fn a_window_opened_from_a_maximized_one_is_maximized() {
        let (_, second) = two_screens();
        let current = WindowBounds::Maximized(screen(1800., 100., 1200., 800.));
        assert_eq!(
            later(Some((current, second)), &[(second, 1800., 100.)]),
            (
                WindowBounds::Maximized(screen(1832., 132., 1000., 700.)),
                Some(second.id)
            )
        );
    }

    /// #1185: a later window opens on the screen of the window in use, a step to its lower right,
    /// as File Explorer does.
    #[test]
    fn a_later_window_opens_beside_the_one_in_use_on_its_screen() {
        let (main, second) = two_screens();
        let current = WindowBounds::Windowed(screen(1800., 100., 1200., 800.));
        let beside = |x, y| WindowBounds::Windowed(screen(x, y, 1000., 700.));
        assert_eq!(
            later(Some((current, second)), &[(second, 1800., 100.)]),
            (beside(1832., 132.), Some(second.id))
        );
        // A window at that spot already: one step further. One on the other screen, where the
        // same numbers mean another place, isn't in the way.
        let open = [(second, 1800., 100.), (second, 1832., 132.)];
        assert_eq!(
            later(Some((current, second)), &open),
            (beside(1864., 164.), Some(second.id))
        );
        let open = [(second, 1800., 100.), (main, 1832., 132.)];
        assert_eq!(
            later(Some((current, second)), &open),
            (beside(1832., 132.), Some(second.id))
        );
    }

    /// A step that would leave the screen, at the bottom or at the side, starts over at the
    /// top-left of what windows can use of it, not of the main screen.
    #[test]
    fn a_later_window_that_would_leave_the_screen_starts_over_at_its_top_left() {
        let (_, second) = two_screens();
        for (x, y) in [(1800., 680.), (3250., 100.)] {
            let current = WindowBounds::Windowed(screen(x, y, 1000., 700.));
            assert_eq!(
                later(Some((current, second)), &[(second, x, y)]),
                (
                    WindowBounds::Windowed(screen(1706., 0., 1000., 700.)),
                    Some(second.id)
                ),
                "from {x}, {y}"
            );
        }
    }

    /// No Arke window to open beside (only a Properties window, say): centered on the main screen.
    #[test]
    fn a_later_window_with_none_in_use_is_centered_on_the_main_screen() {
        assert_eq!(
            later(None, &[]),
            (
                WindowBounds::Windowed(screen(780., 350., 1000., 700.)),
                None
            )
        );
    }

    /// Later windows open at the remembered size, never larger than the usable screen and never
    /// below the window minimum.
    #[test]
    fn a_later_window_uses_the_remembered_size() {
        let usable = size(px(1920.), px(1040.));
        assert_eq!(
            remembered_size(place(50., 50., false), usable),
            size(px(1000.), px(700.))
        );
        let huge = settings::WindowPlace {
            width: 5000.,
            height: 3000.,
            ..place(0., 0., true)
        };
        assert_eq!(remembered_size(huge, usable), usable);
        let tiny = settings::WindowPlace {
            width: 100.,
            height: 100.,
            ..place(0., 0., false)
        };
        assert_eq!(
            remembered_size(tiny.clone(), usable),
            size(px(500.), px(480.))
        );
        // A screen smaller than the minimum wins over the minimum.
        assert_eq!(
            remembered_size(tiny, size(px(440.), px(400.))),
            size(px(440.), px(400.))
        );
    }
}
