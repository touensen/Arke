// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How pinned Windows commands last looked: their icon, their access key, which may be written after
//! the name ("Send to(N)", #367), and whether the row is a whole submenu.
//! A row drawn before its source answers (`explorer_menu::coming_row`) shows it already. Kept on
//! disk too, so the first menu after Arke starts has the icons as well (#278).
//!
//! Only a change is written, a moment later, on a thread of its own.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use gpui::RenderImage;
use parking_lot::Mutex;

use crate::media::MenuIcon;
use crate::shell::Access;

#[derive(Clone, Default)]
struct Look {
    icon: Option<MenuIcon>,
    submenu: bool,
    access: Option<Access>,
}

static LOOKS: LazyLock<Mutex<HashMap<String, Look>>> = LazyLock::new(Mutex::default);
/// A write is already on its way.
static SAVING: AtomicBool = AtomicBool::new(false);

/// File header, with the format's version.
const MAGIC: &[u8; 4] = b"AMI1";
/// The place of an access key written after the name.
const AFTER: u32 = u32::MAX;
/// Menu icons are 16 to 32 px; anything past this isn't one of ours.
const MAX_SIDE: u16 = 256;
/// The write waits this long, so the rows filled in one after another save once.
const SAVE_AFTER: Duration = Duration::from_secs(2);

/// The icon pinned row `key` last had.
pub(crate) fn icon(key: &str) -> Option<MenuIcon> {
    LOOKS.lock().get(key).and_then(|l| l.icon.clone())
}

/// Whether pinned row `key` was last seen as a whole submenu.
pub(crate) fn is_submenu(key: &str) -> bool {
    LOOKS.lock().get(key).is_some_and(|l| l.submenu)
}

/// The access key pinned row `key` last had, where `label` can have it.
pub(crate) fn access(key: &str, label: &str) -> Option<Access> {
    let access = LOOKS.lock().get(key)?.access?;
    access.fits(label).then_some(access)
}

/// Notes the access key pinned row `key` has now; saved a moment later when it is another.
pub(crate) fn remember_access(key: &str, access: Option<Access>) {
    let mut looks = LOOKS.lock();
    let changed = (looks.get_mut(key)).filter(|look| look.access != access);
    if let Some(look) = changed {
        look.access = access;
        drop(looks);
        save_soon();
    }
}

/// Notes how pinned row `key` looks now (an icon left out keeps the one it had); saved a moment
/// later when that changed anything.
pub(crate) fn remember(key: &str, icon: Option<&MenuIcon>, submenu: bool) {
    if note(&mut LOOKS.lock(), key, icon, submenu) {
        save_soon();
    }
}

/// Forgets how row `key` looked: it is of another program now.
pub(crate) fn forget(key: &str) {
    if LOOKS.lock().remove(key).is_some() {
        save_soon();
    }
}

/// Puts the look in `looks`; whether that changed it.
fn note(
    looks: &mut HashMap<String, Look>,
    key: &str,
    icon: Option<&MenuIcon>,
    submenu: bool,
) -> bool {
    if !looks.contains_key(key) {
        looks.insert(key.to_string(), Look::default());
    }
    let Some(look) = looks.get_mut(key) else {
        return false;
    };
    let old = look.icon.as_ref().map(MenuIcon::original);
    let same_icon = icon.is_none_or(|new| old.is_some_and(|old| same(old, new.original())));
    if same_icon && look.submenu == submenu {
        return false;
    }
    if let Some(new) = icon.filter(|_| !same_icon) {
        look.icon = Some(new.clone());
    }
    look.submenu = submenu;
    true
}

/// The same picture: the same image, or the same size and pixels (each menu read makes new
/// images; the one already drawn is kept).
pub(crate) fn same(a: &Arc<RenderImage>, b: &Arc<RenderImage>) -> bool {
    Arc::ptr_eq(a, b) || (a.size(0) == b.size(0) && a.as_bytes(0) == b.as_bytes(0))
}

/// The width, height and pixels of `icon` as they are written down; `None` when a side is longer
/// than `most`.
pub(crate) fn pixels(icon: &RenderImage, most: u16) -> Option<(u16, u16, &[u8])> {
    let size = icon.size(0);
    let within = |len: i32| u16::try_from(len).ok().filter(|&len| len <= most);
    let (w, h) = (within(size.width.0)?, within(size.height.0)?);
    let bytes = icon.as_bytes(0)?;
    (bytes.len() == usize::from(w) * usize::from(h) * 4).then_some((w, h, bytes))
}

/// The picture of what [`pixels`] gave; `None` when they can't be one.
pub(crate) fn picture(w: u16, h: u16, pixels: Vec<u8>, most: u16) -> Option<Arc<RenderImage>> {
    let side = 1..=most;
    if !side.contains(&w) || !side.contains(&h) {
        return None;
    }
    let buffer = image::RgbaImage::from_raw(u32::from(w), u32::from(h), pixels)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

fn file() -> Option<PathBuf> {
    crate::paths::menu_icons_file()
}

/// Reads what was saved, for the commands still in `pinned`, keeping anything noted meanwhile.
/// Background thread, at startup.
pub(crate) fn load(pinned: &[String]) {
    if cfg!(test) || pinned.is_empty() {
        return;
    }
    let Some(bytes) = file().and_then(|f| std::fs::read(f).ok()) else {
        return;
    };
    let Some(saved) = decode(&bytes) else {
        log::warn!("menu icons file unreadable, ignored");
        return;
    };
    let mut looks = LOOKS.lock();
    for (key, look) in saved {
        if pinned.contains(&key) {
            looks.entry(key).or_insert(look);
        }
    }
}

fn save_soon() {
    if cfg!(test) || SAVING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("menu-icons-save".into())
        .spawn(|| {
            std::thread::sleep(SAVE_AFTER);
            SAVING.store(false, Ordering::Release);
            let bytes = encode(&LOOKS.lock());
            let Some(path) = file() else { return };
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            // Written whole, then put in place: a crash midway leaves the old file.
            let tmp = path.with_extension("tmp");
            if let Err(e) = arke_core::fs::replace_file(&path, &tmp, bytes) {
                log::warn!("menu icons not saved: {e}");
            }
        });
}

/// `MAGIC`, then per row: key length (u16 LE), key (UTF-8), flags (1: submenu, 2: icon, 4: access
/// key), with an icon its width and height (u16 LE) and BGRA pixels, and with an access key its
/// letter and where it is in the name (u32 LE, all ones: after it).
fn encode(looks: &HashMap<String, Look>) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for (key, look) in looks {
        let Ok(len) = u16::try_from(key.len()) else {
            continue;
        };
        let pixels = (look.icon.as_ref()).and_then(|icon| pixels(icon.original(), MAX_SIDE));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(key.as_bytes());
        let flag = |on: bool, flag: u8| if on { flag } else { 0 };
        out.push(
            u8::from(look.submenu) | flag(pixels.is_some(), 2) | flag(look.access.is_some(), 4),
        );
        if let Some((w, h, bytes)) = pixels {
            out.extend_from_slice(&w.to_le_bytes());
            out.extend_from_slice(&h.to_le_bytes());
            out.extend_from_slice(bytes);
        }
        if let Some(access) = look.access {
            let at = access.at.and_then(|at| u32::try_from(at).ok());
            out.extend_from_slice(&u32::from(access.key).to_le_bytes());
            out.extend_from_slice(&at.unwrap_or(AFTER).to_le_bytes());
        }
    }
    out
}

fn decode(bytes: &[u8]) -> Option<Vec<(String, Look)>> {
    let mut rest = bytes.strip_prefix(MAGIC.as_slice())?;
    let mut take = |n: usize| -> Option<&[u8]> {
        let (head, tail) = rest.split_at_checked(n)?;
        rest = tail;
        Some(head)
    };
    let mut out = Vec::new();
    while let Some(len) = take(2) {
        let len = u16::from_le_bytes([len[0], len[1]]);
        let key = std::str::from_utf8(take(usize::from(len))?)
            .ok()?
            .to_string();
        let flags = take(1)?[0];
        let icon = if flags & 2 == 0 {
            None
        } else {
            let size = take(4)?;
            let w = u16::from_le_bytes([size[0], size[1]]);
            let h = u16::from_le_bytes([size[2], size[3]]);
            if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                return None;
            }
            let pixels = take(usize::from(w) * usize::from(h) * 4)?.to_vec();
            picture(w, h, pixels, MAX_SIDE).map(MenuIcon::new)
        };
        let access = if flags & 4 == 0 {
            None
        } else {
            let letter = u32::from_le_bytes(take(4)?.try_into().ok()?);
            let at = u32::from_le_bytes(take(4)?.try_into().ok()?);
            Some(Access {
                key: char::from_u32(letter)?,
                at: (at != AFTER).then(|| usize::try_from(at).ok()).flatten(),
            })
        };
        out.push((
            key,
            Look {
                icon,
                submenu: flags & 1 != 0,
                access,
            },
        ));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, fill: u8) -> MenuIcon {
        let buffer = image::RgbaImage::from_raw(w, h, vec![fill; (w * h * 4) as usize]).unwrap();
        MenuIcon::new(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
    }

    #[test]
    fn looks_round_trip_through_the_file() {
        let mut looks = HashMap::new();
        looks.insert(
            "7-Zip › Add to archive".to_string(),
            Look {
                icon: Some(image(16, 16, 7)),
                submenu: false,
                access: Some(Access {
                    key: 'A',
                    at: Some(0),
                }),
            },
        );
        let after = Some(Access { key: 'N', at: None });
        looks.insert(
            "Send to".to_string(),
            Look {
                icon: None,
                submenu: true,
                access: after,
            },
        );
        let mut back = decode(&encode(&looks)).unwrap();
        back.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(back.len(), 2);
        let (key, look) = &back[0];
        assert_eq!(key, "7-Zip › Add to archive");
        assert!(!look.submenu);
        assert_eq!(look.access.map(|a| (a.key, a.at)), Some(('A', Some(0))));
        let icon = look.icon.as_ref().unwrap().original();
        assert!(same(icon, image(16, 16, 7).original()));
        assert!(!same(icon, image(16, 16, 8).original()));
        assert_eq!(back[1].0, "Send to");
        assert!(back[1].1.submenu && back[1].1.icon.is_none());
        assert_eq!(back[1].1.access, after);
    }

    #[test]
    fn a_damaged_file_reads_as_nothing() {
        let mut looks = HashMap::new();
        looks.insert(
            "x".to_string(),
            Look {
                icon: Some(image(16, 16, 1)),
                submenu: false,
                access: None,
            },
        );
        let bytes = encode(&looks);
        assert!(decode(&bytes[..bytes.len() - 1]).is_none(), "cut short");
        assert!(decode(b"nope").is_none(), "not ours");
        assert_eq!(decode(MAGIC).map(|v| v.len()), Some(0), "empty");
    }
}
