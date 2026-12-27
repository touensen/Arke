// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The welcome page's pictures of Arke: a window with a sample folder, drawn in the theme, the
//! language and the icons in use, the way the settings (and the preset picked) would show it. Also
//! what surrounds it where the page asks who opens folders: a browser's finished download and the
//! system's own file manager.

use std::time::{Duration, SystemTime};

use arke_core::filetype::FileKind;
use arke_core::{Entry, EntryKind};
use gpui::{Div, Pixels, Rgba, Size, div, prelude::*, px, svg};
use rust_i18n::t;

use crate::assets::Icon;
use crate::explorer::{ViewMode, entry_icon, typed_icon};
use crate::onboarding::{Item, Takeover};
use crate::platform::SystemShell;
use crate::settings::{FolderOrder, Settings, TabLayout};
use crate::shell::Shell as _;
use crate::theme;

use super::super::full_page::STAGE;

/// What of the settings the picture shows.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a setting of its own, as in `Settings`"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shape {
    pub(super) tabs: TabLayout,
    view: ViewMode,
    folders: FolderOrder,
    /// Extensions in the names, and in a column of their own.
    extensions: bool,
    extension_column: bool,
    type_column: bool,
    attributes_column: bool,
    full_dates: bool,
    decimal_sizes: bool,
}

impl Shape {
    pub(super) const fn of(s: &Settings) -> Self {
        Self {
            tabs: s.tab_layout,
            view: s.default_view,
            folders: s.folders,
            extensions: s.show_extensions,
            extension_column: s.show_extension,
            type_column: s.show_type,
            attributes_column: s.show_attributes,
            full_dates: s.full_dates,
            decimal_sizes: s.decimal_sizes,
        }
    }

    /// As with `item` set.
    pub(super) const fn with(mut self, item: Item) -> Self {
        match item {
            Item::Tabs(v) => self.tabs = v,
            Item::View(v) => self.view = v,
            Item::Folders(v) => self.folders = v,
            Item::ShowExtensions(v) => self.extensions = v,
            Item::ExtensionColumn(v) => self.extension_column = v,
            Item::TypeColumn(v) => self.type_column = v,
            Item::AttributesColumn(v) => self.attributes_column = v,
            Item::FullDates(v) => self.full_dates = v,
            Item::DecimalSizes(v) => self.decimal_sizes = v,
            _ => {}
        }
        self
    }
}

/// The sample folder: each item's name, its size, and how long ago it was changed. Names people
/// give their files, the same in every language, as in the clips.
const FILES: &[(&str, u64, u64)] = &[
    ("Fonts", 0, 9),
    ("Old Versions", 0, 34),
    ("About Page.html", 18_432, 3),
    ("Brand Guide.pdf", 5_557_452, 5),
    ("Checklist.txt", 2_252, 8),
    ("Contract Draft.docx", 62_464, 27),
    ("Feedback.docx", 37_888, 30),
    ("Handoff List.txt", 4_403, 31),
    ("Homepage Banner v3.psd", 37_748_736, 52),
    ("Homepage Banner.jpg", 798_720, 53),
    ("Icons.svg", 23_552, 75),
    ("Key Visual.jpg", 921_600, 77),
    ("Launch Plan.docx", 52_224, 98),
    ("Newsletter.html", 5_632, 101),
    ("Notes.txt", 2_355, 122),
    ("Palette.json", 1_843, 146),
    ("Product Shot 01.jpg", 808_960, 170),
    ("Product Shot 02.jpg", 829_440, 171),
    ("Quote.xlsx", 15_360, 195),
    ("Shop Front.jpg", 901_120, 220),
];

/// The sample folder's name, and those of the tabs beside it and of the favorites.
const FOLDER: &str = "Design";
const TABS: [&str; 3] = ["Contracts", "Video Edits", FOLDER];
const FAVORITES: [&str; 3] = ["Client Website", "Video Edits", "Wedding"];
const PATH: [&str; 4] = ["C:", "Work", "Client Website", FOLDER];

/// The window drawn: as large as Arke's own at first, in pixels at 100%.
const WINDOW: Size<f32> = Size {
    width: 1164.,
    height: 752.,
};
const SIDEBAR_W: f32 = 248.;
const BAR_H: f32 = 44.;
const ROW_H: f32 = 32.;

/// The sample folder's items as Arke lists them.
pub(super) fn sample(now: SystemTime) -> Vec<Entry> {
    FILES
        .iter()
        .map(|&(name, size, hours)| {
            let kind = if name.contains('.') {
                EntryKind::File
            } else {
                EntryKind::Dir
            };
            let changed = now.checked_sub(Duration::from_hours(hours));
            Entry::new(name, kind, size, changed, 0)
        })
        .collect()
}

/// The picture of a step: everything in it is placed on the page's stage and drawn `scale` times
/// its size there.
struct Stage {
    scale: f32,
}

impl Stage {
    fn new(size: Size<Pixels>) -> Self {
        Self {
            scale: size.width / px(STAGE.width),
        }
    }

    fn at(&self, value: f32) -> Pixels {
        px(value * self.scale)
    }
}

/// How far the drawn window is made smaller, on top of the stage's own scale.
struct Zoom(f32);

impl Zoom {
    fn px(&self, value: f32) -> Pixels {
        px(value * self.0)
    }

    fn icon(&self, icon: Icon, size: f32, color: Rgba) -> impl IntoElement + use<> {
        svg()
            .path(icon.path())
            .flex_none()
            .size(self.px(size))
            .text_color(color)
    }

    /// Text on one line, cut where its room ends.
    fn text(&self, text: impl Into<gpui::SharedString>, size: f32, color: Rgba) -> Div {
        div()
            .truncate()
            .text_size(self.px(size))
            .line_height(self.px(size * 1.4))
            .text_color(color)
            .child(text.into())
    }
}

/// The page's picture, `size` large, of Arke as `shape` says.
pub(super) fn arke(shape: Shape, items: &[Entry], size: Size<Pixels>) -> Div {
    let stage = Stage::new(size);
    canvas(size).child(
        window(shape, items, stage.scale * 744. / WINDOW.width)
            .absolute()
            .left(stage.at(40.))
            .top(stage.at(56.)),
    )
}

/// The picture of who opens a folder: a download finished in the browser, over the window that
/// "Show in folder" gives; with `takeover` for the Win key too, those keys.
pub(super) fn opens_in(
    takeover: Takeover,
    shape: Shape,
    items: &[Entry],
    size: Size<Pixels>,
) -> Div {
    let stage = Stage::new(size);
    let k = stage.scale;
    let behind = if takeover == Takeover::Off {
        file_manager(&stage)
    } else {
        window(shape, items, k * 672. / WINDOW.width)
    };
    canvas(size)
        .child(behind.absolute().left(stage.at(112.)).top(stage.at(56.)))
        .child(
            download(&stage)
                .absolute()
                .left(stage.at(40.))
                .top(stage.at(360.)),
        )
        .when(takeover == Takeover::FoldersAndWinE, |d| {
            d.child(
                win_e(&stage)
                    .absolute()
                    .left(stage.at(376.))
                    .top(stage.at(514.)),
            )
        })
}

fn canvas(size: Size<Pixels>) -> Div {
    div()
        .relative()
        .flex_none()
        .w(size.width)
        .h(size.height)
        // The window's interface font size doesn't reach in here: everything has its own.
        .font_weight(gpui::FontWeight::NORMAL)
}

/// The frame of a drawn window.
fn frame(k: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(9. * k))
        .shadow(theme::elev_window())
}

/// Arke's window with the sample folder, `k` times its size.
fn window(shape: Shape, items: &[Entry], k: f32) -> Div {
    let z = Zoom(k);
    let on_top = shape.tabs == TabLayout::Horizontal;
    let content = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .when(on_top, |d| d.child(tab_strip(&z)))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .mr(z.px(6.))
                .mb(z.px(6.))
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(z.px(8.))
                .border_1()
                .border_color(theme::line())
                .bg(theme::surface())
                .child(toolbar(&z))
                .child(if shape.view == ViewMode::Icons {
                    icons(&z, shape, items)
                } else {
                    details(&z, shape, items)
                })
                .child(
                    div()
                        .flex_none()
                        .h(z.px(28.))
                        .px(z.px(20.))
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(theme::line())
                        .bg(theme::surface())
                        .child(z.text(
                            tn!("info.items", items.len()).into_owned(),
                            12.,
                            theme::text_muted(),
                        )),
                ),
        );
    frame(k)
        .w(z.px(WINDOW.width))
        .h(z.px(WINDOW.height))
        .bg(theme::frame_solid())
        .child(title_bar(&z))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(sidebar(&z, !on_top))
                .child(content),
        )
}

fn title_bar(z: &Zoom) -> Div {
    let ink = theme::text_muted();
    let icons = |icons: &[Icon]| {
        let mut row = div().flex().flex_none().items_center().gap(z.px(20.));
        for icon in icons {
            row = row.child(z.icon(*icon, 14., ink));
        }
        row
    };
    div()
        .flex_none()
        .h(z.px(BAR_H))
        .px(z.px(20.))
        .flex()
        .items_center()
        .gap(z.px(20.))
        .child(crate::brand::drawn_mark(z.px(18.)))
        .child(icons(&[Icon::ArrowLeft, Icon::ArrowRight, Icon::Refresh]))
        .child(
            div().flex_1().flex().justify_center().child(
                div()
                    .w(z.px(412.))
                    .h(z.px(30.))
                    .px(z.px(12.))
                    .flex()
                    .items_center()
                    .gap(z.px(8.))
                    .rounded(z.px(6.))
                    .bg(theme::wash())
                    .child(z.icon(Icon::Search, 14., ink))
                    .child(z.text(
                        t!("filter.placeholder_in", folder = FOLDER).into_owned(),
                        13.,
                        ink,
                    )),
            ),
        )
        .child(icons(&[Icon::WinMin, Icon::WinMax, Icon::WinClose]))
}

/// The active tab's fill: the paper it shows, a step up from the frame in the dark themes.
fn here() -> Rgba {
    if theme::is_dark() {
        theme::blend(theme::frame_solid(), theme::text(), 0.1)
    } else {
        theme::surface()
    }
}

/// A folder and its name, as in a tab.
fn place(z: &Zoom, name: &'static str, color: Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .gap(z.px(10.))
        .child(folder_icon(z.px(16.)))
        .child(z.text(name, 13., color).flex_1().min_w_0())
}

fn folder_icon(size: Pixels) -> impl IntoElement {
    crate::explorer::kind_icon(FileKind::Folder, size)
}

fn sidebar(z: &Zoom, tabs: bool) -> Div {
    let ink = theme::text();
    let head = |icon: Icon, text: String| {
        div()
            .h(z.px(34.))
            .px(z.px(12.))
            .flex()
            .items_center()
            .gap(z.px(10.))
            .child(z.icon(icon, 14., theme::text_muted()))
            .child(
                z.text(text, 13., ink)
                    .font_weight(theme::FW_STRONG)
                    .flex_1()
                    .min_w_0(),
            )
    };
    let tiles = FAVORITES.iter().map(|name| {
        div()
            .flex_1()
            .min_w_0()
            .py(z.px(8.))
            .flex()
            .flex_col()
            .items_center()
            .gap(z.px(5.))
            .child(folder_icon(z.px(22.)))
            .child(
                z.text(*name, 11., theme::text_muted())
                    .max_w_full()
                    .px(z.px(4.)),
            )
    });
    let rows = TABS.iter().map(|name| {
        place(z, name, ink)
            .h(z.px(34.))
            .px(z.px(12.))
            .rounded(z.px(6.))
            .when(*name == FOLDER, |d| {
                d.bg(here())
                    .child(z.icon(Icon::Close, 10., theme::text_muted()))
            })
    });
    div()
        .flex_none()
        .w(z.px(SIDEBAR_W))
        .h_full()
        .px(z.px(8.))
        .pb(z.px(10.))
        .flex()
        .flex_col()
        .child(head(Icon::KfHome, t!("home.title").into_owned()))
        .child(head(Icon::Pin, t!("sidebar.favorites").into_owned()).mt(z.px(10.)))
        .child(div().flex().children(tiles))
        .when(tabs, |d| {
            d.child(head(Icon::TabsSide, t!("sidebar.tabs").into_owned()).mt(z.px(10.)))
                .children(rows)
        })
        .child(div().flex_1())
        .child(
            div()
                .flex_none()
                .px(z.px(12.))
                .flex()
                .items_center()
                .gap(z.px(22.))
                .children(
                    [Icon::Settings, Icon::Plus, Icon::Shelf, Icon::Trash]
                        .map(|icon| z.icon(icon, 14., theme::text_muted())),
                ),
        )
}

/// Tabs on top, over the folder.
fn tab_strip(z: &Zoom) -> Div {
    let tabs = TABS.iter().map(|name| {
        place(z, name, theme::text())
            .w(z.px(196.))
            .h(z.px(32.))
            .px(z.px(12.))
            .rounded(z.px(6.))
            .when(*name == FOLDER, |d| {
                d.bg(here())
                    .child(z.icon(Icon::Close, 10., theme::text_muted()))
            })
    });
    div()
        .flex_none()
        .h(z.px(38.))
        .flex()
        .items_start()
        .gap(z.px(4.))
        .children(tabs)
        .child(
            div()
                .h(z.px(32.))
                .px(z.px(10.))
                .flex()
                .items_center()
                .child(z.icon(Icon::Plus, 13., theme::text_muted())),
        )
}

/// Up, the path and the folder's buttons.
fn toolbar(z: &Zoom) -> Div {
    let ink = theme::text_muted();
    let last = PATH.len() - 1;
    let path = PATH.iter().enumerate().map(|(ix, name)| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(z.px(10.))
            .child(
                z.text(*name, 13., if ix == last { theme::text() } else { ink })
                    .when(ix == last, |d| d.font_weight(theme::FW_STRONG)),
            )
            .child(z.icon(Icon::ChevronRight, 10., ink))
    });
    div()
        .flex_none()
        .h(z.px(BAR_H))
        .px(z.px(20.))
        .flex()
        .items_center()
        .gap(z.px(16.))
        .child(z.icon(Icon::ArrowUp, 14., ink))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(z.px(30.))
                .px(z.px(12.))
                .flex()
                .items_center()
                .gap(z.px(10.))
                .overflow_hidden()
                .rounded(z.px(6.))
                .bg(theme::wash())
                .children(path),
        )
        .children(
            [
                Icon::Paste,
                Icon::FolderPlus,
                Icon::Sort,
                Icon::ViewList,
                Icon::Preview,
                Icon::Split,
            ]
            .map(|icon| z.icon(icon, 14., ink)),
        )
}

/// The items in the order `shape` lists them, by name.
fn ordered(shape: Shape, items: &[Entry]) -> Vec<&Entry> {
    let mut items: Vec<&Entry> = items.iter().collect();
    let mixed = shape.folders == FolderOrder::Mixed;
    let place = |entry: &Entry| !mixed && entry.kind != EntryKind::Dir;
    items.sort_by(|a, b| {
        place(a)
            .cmp(&place(b))
            .then_with(|| a.sort_key.cmp(&b.sort_key))
    });
    items
}

/// An item's name as `shape` shows it.
fn name_of(shape: Shape, entry: &Entry) -> String {
    let ext = entry.extension();
    if shape.extensions || ext.is_empty() || entry.kind == EntryKind::Dir {
        entry.name.to_string()
    } else {
        entry.name[..entry.name.len() - ext.len() - 1].to_owned()
    }
}

/// A column of the list: its name, its width (`None`: what the others leave) and its text.
type Column = (String, Option<f32>, fn(Shape, &Entry) -> String);

fn columns(shape: Shape) -> Vec<Column> {
    let mut columns: Vec<Column> = vec![
        (t!("col.name").into_owned(), None, name_of),
        (
            t!("col.modified").into_owned(),
            Some(if shape.full_dates { 190. } else { 150. }),
            |shape, entry| {
                entry.modified.map_or_default(|time| {
                    if shape.full_dates {
                        SystemShell.format_time(time)
                    } else {
                        SystemShell.format_time_short(time)
                    }
                })
            },
        ),
    ];
    if shape.type_column {
        columns.push((t!("col.type").into_owned(), Some(165.), |_, entry| {
            arke_core::format::type_label(entry)
        }));
    }
    if shape.extension_column {
        columns.push((
            t!("col.extension").into_owned(),
            Some(84.),
            |_, entry| match entry.extension() {
                "" => String::new(),
                ext => format!(".{ext}"),
            },
        ));
    }
    if shape.attributes_column {
        columns.push((
            crate::prefs::attributes_title().into_owned(),
            Some(80.),
            |_, entry| {
                // As the list writes an ordinary file's.
                match entry.kind {
                    EntryKind::Dir => "",
                    _ if cfg!(windows) => "A",
                    _ => "rw-r--r--",
                }
                .to_owned()
            },
        ));
    }
    columns.push((t!("col.size").into_owned(), Some(84.), |shape, entry| {
        if entry.kind == EntryKind::Dir {
            String::new()
        } else {
            arke_core::format::format_size_base(entry.size, shape.decimal_sizes)
        }
    }));
    columns
}

fn details(z: &Zoom, shape: Shape, items: &[Entry]) -> Div {
    let columns = columns(shape);
    let last = columns.len() - 1;
    // A cell: the name takes the room left, the size is at its right.
    let cell = |ix: usize, width: Option<f32>, text: String, color: Rgba| {
        let cell = z.text(text, 12.5, color);
        match width {
            None => cell.flex_1().min_w_0(),
            Some(width) => cell.w(z.px(width)).flex_none(),
        }
        .when(ix == last, gpui::Styled::text_right)
    };
    let row = || {
        div()
            .flex_none()
            .px(z.px(20.))
            .flex()
            .items_center()
            .gap(z.px(12.))
    };
    let heads = columns.iter().enumerate().map(|(ix, (name, width, _))| {
        cell(ix, *width, name.clone(), theme::text_muted())
            // The name's column starts over the names, not over their icons.
            .when(ix == 0, |d| d.pl(z.px(28.)))
    });
    let rows = ordered(shape, items).into_iter().map(|entry| {
        row()
            .h(z.px(ROW_H))
            .child(entry_icon(entry, z.px(16.)))
            .children(columns.iter().enumerate().map(|(ix, (_, width, text))| {
                let color = if ix == 0 {
                    theme::text()
                } else {
                    theme::text_muted()
                };
                cell(ix, *width, text(shape, entry), color)
            }))
    });
    div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(row().h(z.px(30.)).children(heads))
        .children(rows)
}

fn icons(z: &Zoom, shape: Shape, items: &[Entry]) -> Div {
    let tiles = ordered(shape, items).into_iter().map(|entry| {
        div()
            .flex_none()
            .w(z.px(142.))
            .h(z.px(140.))
            .p(z.px(8.))
            .flex()
            .flex_col()
            .items_center()
            .gap(z.px(8.))
            .child(entry_icon(entry, z.px(72.)))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_size(z.px(12.5))
                    .line_height(z.px(17.))
                    .text_color(theme::text())
                    .line_clamp(2)
                    .child(name_of(shape, entry)),
            )
    });
    div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .p(z.px(14.))
        .flex()
        .flex_wrap()
        .content_start()
        .children(tiles)
}

/// The title bar of another program's window.
fn other_title(stage: &Stage, name: String, buttons: &[Icon]) -> Div {
    let z = Zoom(stage.scale);
    let ink = theme::text_muted();
    let mut buttons_row = div().flex().flex_none().gap(z.px(18.));
    for icon in buttons {
        buttons_row = buttons_row.child(z.icon(*icon, 11., ink));
    }
    div()
        .flex_none()
        .h(z.px(32.))
        .px(z.px(14.))
        .flex()
        .items_center()
        .bg(theme::frame_solid())
        .child(z.text(name, 12., ink).flex_1().min_w_0())
        .child(buttons_row)
}

/// The system's file manager: a plain window, no picture of a real one.
fn file_manager(stage: &Stage) -> Div {
    let z = Zoom(stage.scale);
    let bar = |width: f32| {
        div()
            .flex_none()
            .w(z.px(width))
            .h(z.px(8.))
            .rounded(theme::R_FULL)
            .bg(theme::line_strong())
    };
    let name = if cfg!(windows) {
        t!("welcome.demo_explorer")
    } else {
        t!("settings.menu_entry_kind")
    };
    let rows = [150., 118., 176., 96., 160., 132., 108.];
    frame(stage.scale)
        .w(z.px(672.))
        .h(z.px(434.))
        .bg(theme::surface())
        .child(other_title(
            stage,
            name.into_owned(),
            &[Icon::WinMin, Icon::WinMax, Icon::WinClose],
        ))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .flex_none()
                        .w(z.px(154.))
                        .p(z.px(18.))
                        .flex()
                        .flex_col()
                        .gap(z.px(18.))
                        .border_r_1()
                        .border_color(theme::line())
                        .children([70., 54., 84., 62., 76.].map(bar)),
                )
                .child(
                    div()
                        .flex_1()
                        .p(z.px(18.))
                        .flex()
                        .flex_col()
                        .gap(z.px(20.))
                        .children(rows.map(|width| {
                            div()
                                .flex()
                                .items_center()
                                .gap(z.px(12.))
                                .child(
                                    div()
                                        .flex_none()
                                        .size(z.px(16.))
                                        .rounded(z.px(4.))
                                        .bg(theme::line_strong()),
                                )
                                .child(bar(width))
                                .child(div().flex_1())
                                .child(bar(64.))
                        })),
                ),
        )
}

/// A file the browser has just downloaded, and its link to the folder.
fn download(stage: &Stage) -> Div {
    const FILE: &str = "Brand Guide.pdf";
    let z = Zoom(stage.scale);
    frame(stage.scale)
        .w(z.px(296.))
        .bg(theme::overlay())
        .child(other_title(
            stage,
            t!("welcome.demo_browser").into_owned(),
            &[Icon::WinClose],
        ))
        .child(
            div()
                .p(z.px(16.))
                .flex()
                .flex_col()
                .items_start()
                .gap(z.px(14.))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(z.px(12.))
                        .child(typed_icon(FileKind::Pdf, "pdf", z.px(36.)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    z.text(FILE, 13., theme::text())
                                        .font_weight(theme::FW_STRONG),
                                )
                                .child(z.text(
                                    t!("welcome.demo_downloaded").into_owned(),
                                    12.,
                                    theme::text_muted(),
                                )),
                        ),
                )
                .child(
                    z.text(t!("welcome.demo_show").into_owned(), 12.5, theme::text())
                        .max_w_full()
                        .px(z.px(12.))
                        .py(z.px(7.))
                        .rounded(z.px(6.))
                        .font_weight(theme::FW_STRONG)
                        .bg(theme::signal_wash()),
                ),
        )
}

/// The Windows key and E.
fn win_e(stage: &Stage) -> Div {
    let z = Zoom(stage.scale);
    let ink = theme::text();
    let key = || {
        div()
            .flex_none()
            .w(z.px(50.))
            .h(z.px(46.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(z.px(8.))
            .bg(theme::overlay())
            .shadow(theme::elev_float())
    };
    let pane = || div().size(z.px(7.5)).bg(ink);
    let panes = || div().flex().gap(z.px(1.5)).child(pane()).child(pane());
    let text = |text: &'static str| z.text(text, 15., ink).font_weight(theme::FW_STRONG);
    div()
        .flex()
        .items_center()
        .gap(z.px(10.))
        .child(
            key().child(
                div()
                    .flex()
                    .flex_col()
                    .gap(z.px(1.5))
                    .child(panes())
                    .child(panes()),
            ),
        )
        .child(text("+"))
        // A key name, the same in every language.
        .child(key().child(text("E")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onboarding::Source;

    fn names(source: Option<Source>) -> Vec<String> {
        let shape = source
            .into_iter()
            .flat_map(Source::items)
            .fold(Shape::of(&Settings::default()), |shape, item| {
                shape.with(*item)
            });
        ordered(shape, &sample(SystemTime::now()))
            .into_iter()
            .map(|entry| name_of(shape, entry))
            .collect()
    }

    /// Each preset's picture differs where its description says it does.
    #[test]
    fn the_picture_follows_the_preset() {
        let own = names(None);
        assert_eq!(own[..3], ["Fonts", "Old Versions", "About Page.html"]);
        let commander = names(Some(Source::Commander));
        assert_eq!(commander[2], "About Page", "extensions are in their column");
        let finder = names(Some(Source::Finder));
        assert_eq!(finder[0], "About Page", "folders are mixed with files");
        assert!(finder[1..].contains(&"Fonts".to_owned()));
        let shape = Source::Finder
            .items()
            .iter()
            .fold(Shape::of(&Settings::default()), |s, item| s.with(*item));
        assert_eq!(shape.view, ViewMode::Icons);
        assert_eq!(shape.tabs, TabLayout::Horizontal);
    }
}
