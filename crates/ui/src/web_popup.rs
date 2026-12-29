// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Popups in a browser: each is a canvas of its own above the window's, known by the number in its
//! `data-popup`; the window itself is 0. The page is the only monitor.

use wasm_bindgen::prelude::*;

use crate::popup::{InFront, Monitor, ScreenRect};

#[wasm_bindgen(inline_js = "
export const popup_number = (canvas) => Number(canvas.dataset.popup ?? 0);
export const has_focus = () => document.hasFocus();
export function move_canvas(id, left, top, width, height) {
  const canvas = document.querySelector(`canvas[data-popup=\"${id}\"]`);
  if (!canvas) return;
  const dpr = devicePixelRatio;
  Object.assign(canvas.style, {
    left: `${left / dpr}px`,
    top: `${top / dpr}px`,
    width: `${width / dpr}px`,
    height: `${height / dpr}px`,
    visibility: 'visible',
  });
}
export function let_through(id) {
  const canvas = document.querySelector(`canvas[data-popup=\"${id}\"]`);
  if (canvas) canvas.style.pointerEvents = 'none';
}
export function origin_x(id) {
  const canvas = document.querySelector(id ? `canvas[data-popup=\"${id}\"]` : '#arke-window canvas');
  return canvas ? canvas.getBoundingClientRect().left * devicePixelRatio : 0;
}
export function origin_y(id) {
  const canvas = document.querySelector(id ? `canvas[data-popup=\"${id}\"]` : '#arke-window canvas');
  return canvas ? canvas.getBoundingClientRect().top * devicePixelRatio : 0;
}
export const page_width = () => innerWidth;
export const page_height = () => innerHeight;
export const page_scale = () => devicePixelRatio;
")]
extern "C" {
    fn popup_number(canvas: &JsValue) -> i32;
    fn has_focus() -> bool;
    fn move_canvas(id: i32, left: i32, top: i32, width: i32, height: i32);
    fn let_through(id: i32);
    fn origin_x(id: i32) -> f32;
    fn origin_y(id: i32) -> f32;
    fn page_width() -> f32;
    fn page_height() -> f32;
    fn page_scale() -> f32;
}

pub(crate) fn popup_of(handle: raw_window_handle::WebCanvasWindowHandle) -> isize {
    // SAFETY: the handle points at the canvas the window holds, which is alive while it is asked.
    popup_number(unsafe { handle.obj.cast::<JsValue>().as_ref() }) as isize
}

/// Where the window's or a popup's canvas is in the page's view.
pub(crate) fn client_origin(id: isize) -> Option<(i32, i32)> {
    let id = id as i32;
    Some((origin_x(id).round() as i32, origin_y(id).round() as i32))
}

pub(crate) fn monitors() -> Vec<Monitor> {
    let scale = page_scale();
    let whole = ScreenRect::new(
        0,
        0,
        (page_width() * scale) as i32,
        (page_height() * scale) as i32,
    );
    vec![Monitor {
        bounds: whole,
        work: whole,
        scale,
    }]
}

pub(crate) fn whose_in_front(_: isize) -> InFront {
    if has_focus() {
        InFront::This
    } else {
        InFront::Other
    }
}

pub(crate) const fn in_front() -> &'static str {
    "another page or program"
}

pub(crate) fn move_popup(id: isize, frame: ScreenRect) {
    move_canvas(
        id as i32,
        frame.left,
        frame.top,
        frame.width(),
        frame.height(),
    );
}

pub(crate) fn pass_mouse_through(id: isize) {
    let_through(id as i32);
}

/// The room for the shadow takes presses here; `PopupView` hands them on.
pub(crate) const fn set_hit_area(_: isize, _: ScreenRect) {}
