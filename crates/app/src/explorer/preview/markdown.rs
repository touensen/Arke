// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A Markdown preview's document, shown whole however long it is (`markdown_view.rs` draws it).
//!
//! - The blocks parsed by `arke_core::markdown` are laid flat into [`Row`]s in reading order: a
//!   paragraph, one row of a table, a stretch of a code block. A row knows the quotes and list
//!   items around it ([`Wrap`]), so any few rows can be drawn without the others, and only those
//!   on screen are.
//! - The load reads the head of the file (64 KB) as for other text. The rest is read, off the UI
//!   thread, once the view comes near the end of the head, so selecting a large file reads no more
//!   than before.
//! - The pictures from the file's folder (#554) are read as they come into view, and the ones out
//!   of view longest are let go.
//!
//! The text is selected by pieces (`select.rs`): a paragraph, a table cell, a code block. They are
//! numbered here, not as they are drawn, so a selection can start and end out of view.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Fs;
use arke_core::highlight::Token;
use arke_core::markdown::{Align, Block, Doc, Inline};
use arke_core::site::off_disk;
use gpui::{RenderImage, SharedString};

use super::super::{AppEvent, spawn_thread};
use super::heights::Heights;
use super::load::{markdown_page, markdown_picture};
use super::markdown_view::Metrics;
use super::select::{LAST_PIECE, Spot};
use super::text::{Reader, marks_in};
use super::{MdImage, TEXT_HEAD};
use crate::shell::Shell;

/// Lines of a code block drawn as one row.
const CODE_LINES: usize = 32;
/// The longest text laid out at once, in bytes: the head's size, the most there was before the
/// rest was shown. Longer ones (a book without a line break) go on in further rows.
const TEXT_MAX: usize = TEXT_HEAD as usize;
/// Pictures kept decoded at a time; the ones on screen always are.
const PICTURES_KEPT: usize = 24;
/// Bytes a parsed document may take for each byte of its file: a file of nothing but one-letter
/// paragraphs, each a row of its own.
const PARSED_COST: u64 = 200;

/// A Markdown document as rows.
pub(crate) struct Page {
    pub(super) rows: Vec<Row>,
    /// Pieces of text in all rows.
    pieces: usize,
}

/// A part of the document that is drawn on its own, as wide as the page.
pub(super) struct Row {
    /// The quote or list item it is in, innermost.
    pub(super) within: Option<Arc<Wrap>>,
    /// The room above it, and inside how many of the wraps around it that is.
    pub(super) gap: Option<(usize, Gap)>,
    /// Number of its first piece of text (of the next one, for a row without text).
    pub(super) piece: usize,
    pub(super) content: Content,
    /// How much text it has (a table's row: its longest cell), worked out once for the estimates
    /// of its height.
    pub(super) extent: Extent,
}

/// How much text there is.
#[derive(Clone, Copy, Default)]
pub(super) struct Extent {
    pub(super) bytes: usize,
    /// Lines, without wrapping
    pub(super) lines: usize,
}

impl Extent {
    fn of(text: &str) -> Self {
        Self {
            bytes: text.len(),
            lines: text.matches('\n').count() + 1,
        }
    }
}

/// A quote, or an item of a list, around rows.
pub(super) struct Wrap {
    pub(super) kind: WrapKind,
    pub(super) outer: Option<Arc<Self>>,
    /// How many wraps it is in, itself counted.
    pub(super) depth: usize,
    /// The row it starts with, which shows an item's marker.
    pub(super) first: usize,
}

pub(super) enum WrapKind {
    Quote,
    /// Bullet
    Item,
    Numbered(u64),
    Task(bool),
}

/// The room between two blocks, by what they are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gap {
    Page,
    Quote,
    List,
}

pub(super) enum Content {
    /// `first` and `last`: whether it starts and ends the heading, which only one too long to
    /// lay out at once isn't
    Heading {
        level: u8,
        text: Part,
        first: bool,
        last: bool,
    },
    Text(Part),
    Code(CodeRow),
    Rule,
    Cells(TableRow),
    /// An item or a quote with nothing in it
    Empty,
}

/// A piece of styled text, or a stretch of one too long to lay out at once.
pub(super) struct Part {
    pub(super) text: Inline,
    /// Where it starts in the whole text, and that, unless this is all of it.
    of: Option<(usize, SharedString)>,
}

/// Lines of a code block.
pub(super) struct CodeRow {
    /// The whole block's text, and the bytes of it here.
    pub(super) whole: SharedString,
    pub(super) range: Range<usize>,
    /// Syntax colors, counted from the start of `range`.
    pub(super) marks: Vec<(Range<usize>, Token)>,
    /// The language, in the first row
    pub(super) lang: String,
    pub(super) first: bool,
    pub(super) last: bool,
}

/// A row of a table.
pub(super) struct TableRow {
    pub(super) aligns: Arc<[Align]>,
    /// Its cells; `None` where a cell is over while another goes on from the row above.
    pub(super) cells: Vec<Option<Part>>,
    pub(super) header: bool,
    /// Goes on from the row above
    pub(super) goes_on: bool,
    /// The table's last
    pub(super) last: bool,
}

impl TableRow {
    /// Whether the table starts with it.
    pub(super) const fn first(&self) -> bool {
        self.header && !self.goes_on
    }
}

impl Part {
    /// `text`, cut after white space where it is too long to lay out at once.
    fn cut(text: Inline) -> Vec<Self> {
        if text.text.len() <= TEXT_MAX {
            return vec![Self { text, of: None }];
        }
        let whole = SharedString::from(text.text.clone());
        let mut parts = Vec::new();
        let mut start = 0;
        while start < whole.len() {
            let room = whole.floor_char_boundary((start + TEXT_MAX).min(whole.len()));
            let end = if room == whole.len() {
                room
            } else {
                whole[start..room]
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(room, |(at, c)| start + at + c.len_utf8())
            };
            parts.push(Self {
                text: text.slice(start..end),
                of: Some((start, whole.clone())),
            });
            start = end;
        }
        parts
    }

    /// Where it starts in its piece.
    pub(super) fn start(&self) -> usize {
        self.of.as_ref().map_or(0, |(start, _)| *start)
    }

    /// Its piece's text.
    pub(super) fn whole(&self) -> SharedString {
        match &self.of {
            Some((_, whole)) => whole.clone(),
            None => SharedString::from(self.text.text.clone()),
        }
    }
}

/// The stretches of `text`, a code block, that are drawn as a row each: whole lines, without the
/// break between two rows.
fn code_rows(text: &str) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut start = 0;
    loop {
        let room = text.floor_char_boundary((start + TEXT_MAX).min(text.len()));
        let breaks: Vec<usize> = text[start..room]
            .match_indices('\n')
            .take(CODE_LINES)
            .map(|(at, _)| start + at)
            .collect();
        if room == text.len() && breaks.len() < CODE_LINES {
            rows.push(start..room);
            return rows;
        }
        // Without a break in reach, the line is cut.
        let (end, next) = breaks.last().map_or((room, room), |&at| (at, at + 1));
        rows.push(start..end);
        start = next;
    }
}

/// Lays a document's blocks flat.
#[derive(Default)]
struct Flat {
    rows: Vec<Row>,
    pieces: usize,
    /// The room above the next row.
    gap: Option<(usize, Gap)>,
}

impl Flat {
    fn push(&mut self, within: Option<&Arc<Wrap>>, content: Content) {
        let gap = self.gap.take();
        let extent = match &content {
            Content::Heading { text, .. } | Content::Text(text) => Extent::of(&text.text.text),
            Content::Code(code) => Extent::of(&code.whole[code.range.clone()]),
            Content::Cells(row) => {
                let cells = row
                    .cells
                    .iter()
                    .flatten()
                    .map(|cell| Extent::of(&cell.text.text));
                cells.fold(Extent::default(), |most, cell| Extent {
                    bytes: most.bytes.max(cell.bytes),
                    lines: most.lines.max(cell.lines),
                })
            }
            Content::Rule | Content::Empty => Extent::default(),
        };
        self.rows.push(Row {
            within: within.cloned(),
            gap,
            piece: self.pieces,
            content,
            extent,
        });
    }

    fn blocks(&mut self, blocks: Vec<Block>, within: Option<&Arc<Wrap>>, gap: Gap) {
        let depth = within.map_or(0, |wrap| wrap.depth);
        for (ix, block) in blocks.into_iter().enumerate() {
            if ix > 0 {
                self.gap = Some((depth, gap));
            }
            self.block(block, within);
        }
    }

    /// The blocks of a quote or an item.
    fn wrapped(&mut self, kind: WrapKind, blocks: Vec<Block>, outer: Option<&Arc<Wrap>>, gap: Gap) {
        let wrap = Arc::new(Wrap {
            kind,
            outer: outer.cloned(),
            depth: outer.map_or(0, |wrap| wrap.depth) + 1,
            first: self.rows.len(),
        });
        if blocks.is_empty() {
            self.push(Some(&wrap), Content::Empty);
        } else {
            self.blocks(blocks, Some(&wrap), gap);
        }
    }

    fn block(&mut self, block: Block, within: Option<&Arc<Wrap>>) {
        match block {
            Block::Heading { level, text } => {
                let parts = Part::cut(text);
                let last = parts.len() - 1;
                for (ix, text) in parts.into_iter().enumerate() {
                    let content = Content::Heading {
                        level,
                        text,
                        first: ix == 0,
                        last: ix == last,
                    };
                    self.push(within, content);
                }
                self.pieces += 1;
            }
            Block::Paragraph(text) => {
                for part in Part::cut(text) {
                    self.push(within, Content::Text(part));
                }
                self.pieces += 1;
            }
            Block::Quote(blocks) => self.wrapped(WrapKind::Quote, blocks, within, Gap::Quote),
            Block::List { start, items } => {
                let depth = within.map_or(0, |wrap| wrap.depth);
                for (ix, item) in items.into_iter().enumerate() {
                    if ix > 0 {
                        self.gap = Some((depth, Gap::List));
                    }
                    let kind = match (item.task, start) {
                        (Some(done), _) => WrapKind::Task(done),
                        (None, Some(first)) => WrapKind::Numbered(first.saturating_add(ix as u64)),
                        (None, None) => WrapKind::Item,
                    };
                    self.wrapped(kind, item.blocks, within, Gap::List);
                }
            }
            Block::Code { lang, text, marks } => {
                let ranges = code_rows(&text);
                let last = ranges.len() - 1;
                let whole = SharedString::from(text);
                let mut lang = Some(lang);
                for (ix, range) in ranges.into_iter().enumerate() {
                    let content = Content::Code(CodeRow {
                        whole: whole.clone(),
                        marks: marks_in(&marks, &range),
                        range,
                        lang: lang.take().unwrap_or_default(),
                        first: ix == 0,
                        last: ix == last,
                    });
                    self.push(within, content);
                }
                self.pieces += 1;
            }
            Block::Rule => self.push(within, Content::Rule),
            Block::Table { aligns, head, rows } => {
                let aligns: Arc<[Align]> = aligns.into();
                let last = rows.len();
                for (ix, cells) in std::iter::once(head).chain(rows).enumerate() {
                    self.table_row(&aligns, cells, (ix, last), within);
                }
            }
        }
    }

    /// Row `ix` of a table (0: its head) whose last one is `last`.
    fn table_row(
        &mut self,
        aligns: &Arc<[Align]>,
        cells: Vec<Inline>,
        (ix, last): (usize, usize),
        within: Option<&Arc<Wrap>>,
    ) {
        let pieces = cells.len();
        let mut cells: Vec<_> = cells
            .into_iter()
            .map(|cell| Part::cut(cell).into_iter())
            .collect();
        let tall = cells.iter().map(ExactSizeIterator::len).max().unwrap_or(1);
        for part in 0..tall {
            let content = Content::Cells(TableRow {
                aligns: Arc::clone(aligns),
                cells: cells.iter_mut().map(Iterator::next).collect(),
                header: ix == 0,
                goes_on: part > 0,
                last: ix == last && part + 1 == tall,
            });
            self.push(within, content);
        }
        self.pieces += pieces;
    }
}

impl Row {
    /// Pieces of text in it.
    fn pieces(&self) -> usize {
        match &self.content {
            Content::Heading { .. } | Content::Text(_) | Content::Code(_) => 1,
            Content::Cells(row) => row.cells.len(),
            Content::Rule | Content::Empty => 0,
        }
    }

    /// Its styled text, each with its piece's number.
    fn parts(&self) -> impl Iterator<Item = (usize, &Part)> {
        let (one, cells): (Option<&Part>, &[Option<Part>]) = match &self.content {
            Content::Heading { text, .. } | Content::Text(text) => (Some(text), &[]),
            Content::Cells(row) => (None, &row.cells),
            Content::Code(_) | Content::Rule | Content::Empty => (None, &[]),
        };
        let cells = cells.iter().enumerate();
        let cells = cells.filter_map(|(ix, cell)| Some((self.piece + ix, cell.as_ref()?)));
        one.map(|part| (self.piece, part)).into_iter().chain(cells)
    }

    /// How many quotes and items it is in.
    pub(super) fn depth(&self) -> usize {
        self.within.as_ref().map_or(0, |wrap| wrap.depth)
    }

    /// The quotes and items it is in, innermost first.
    pub(super) fn wraps(&self) -> impl Iterator<Item = &Wrap> {
        std::iter::successors(self.within.as_deref(), |wrap| wrap.outer.as_deref())
    }
}

impl Page {
    pub(super) fn new(doc: Doc) -> Self {
        let mut flat = Flat::default();
        flat.blocks(doc.blocks, None, Gap::Page);
        Self {
            rows: flat.rows,
            pieces: flat.pieces,
        }
    }

    /// The text from `from` to `to`, each piece on a line of its own. A picture that is `shown`
    /// isn't text: what is on either side of it is on lines of its own too.
    fn text(&self, from: Spot, to: Spot, shown: impl Fn(&str) -> bool) -> String {
        let mut out = String::new();
        let mut any = false;
        let mut add = |text: &str| {
            if any {
                out.push_str("\r\n");
            }
            any = true;
            out.push_str(text);
        };
        // The bytes selected of piece `piece`, whose text is `text`.
        let cut = |piece: usize, text: &str| {
            let at = |offset: usize| text.floor_char_boundary(offset.min(text.len()));
            let low = if piece == from.piece {
                at(from.offset)
            } else {
                0
            };
            let high = if piece == to.piece {
                at(to.offset)
            } else {
                text.len()
            };
            low..high.max(low)
        };
        let first = self
            .rows
            .partition_point(|row| row.piece + row.pieces() <= from.piece);
        for row in &self.rows[first..] {
            if row.piece > to.piece {
                break;
            }
            if let Content::Code(code) = &row.content
                && code.first
            {
                add(&code.whole[cut(row.piece, &code.whole)]);
            }
            for (piece, part) in row.parts() {
                // A piece cut into rows comes whole, with the first of them.
                if !(from.piece..=to.piece).contains(&piece) || part.start() > 0 {
                    continue;
                }
                if let Some((_, whole)) = &part.of {
                    add(&whole[cut(piece, whole)]);
                    continue;
                }
                let text = &part.text.text;
                let range = cut(piece, text);
                let mut pictures = part.text.images.iter().filter(|p| shown(&p.src)).peekable();
                if pictures.peek().is_none() {
                    add(&text[range]);
                    continue;
                }
                let mut at = range.start;
                let ends = pictures.map(|p| (p.range.start, p.range.end));
                for (start, next) in ends.chain([(text.len(), text.len())]) {
                    let beside = at..start.min(range.end).max(at);
                    if !text[beside.clone()].trim().is_empty() {
                        add(&text[beside]);
                    }
                    at = next.max(at);
                }
            }
        }
        out
    }

    /// The text of the pieces before piece `end`, with their numbers, to tell two pages apart.
    fn texts(&self, end: usize) -> impl Iterator<Item = (usize, &str)> {
        self.rows
            .iter()
            .take_while(move |row| row.piece < end)
            .flat_map(|row| {
                let code = match &row.content {
                    Content::Code(code) => Some((row.piece, &code.whole[code.range.clone()])),
                    _ => None,
                };
                let parts = row.parts().map(|(piece, part)| (piece, &*part.text.text));
                code.into_iter().chain(parts)
            })
            .filter(move |(piece, _)| *piece < end)
    }
}

/// The head of a Markdown file as loaded in the background.
pub(crate) struct MdHead {
    pub(super) page: Page,
    /// The file, when it goes on past its head.
    pub(super) rest: Option<PathBuf>,
}

/// Whether a file of `size` bytes can be parsed whole without running out of memory, which would
/// end Arke. One that can't be is shown as the text it is, which is read as it is scrolled to.
pub(super) fn can_parse(size: u64) -> bool {
    usize::try_from(size.saturating_mul(PARSED_COST))
        .is_ok_and(|bytes| Vec::<u8>::new().try_reserve_exact(bytes).is_ok())
}

/// The whole document at `file`; `None` when it can't be read. Background thread.
fn read_whole(fs: &dyn Fs, shell: &dyn Shell, file: &Path) -> Option<Page> {
    let bytes = match fs.read(file, u64::MAX) {
        Ok(bytes) => bytes,
        Err(err) => {
            log::warn!("preview: couldn't read the rest of a Markdown file: {err}");
            return None;
        }
    };
    let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
    let (text, _) = arke_core::text::decode_text(&bytes, &decode)?;
    Some(markdown_page(&text))
}

/// How a view of a document (the pane, Quick Look) lays it out.
#[derive(Default)]
pub(super) struct MdLayout {
    /// What `heights` was made for.
    pub(super) metrics: Option<Metrics>,
    pub(super) heights: Heights,
}

/// A picture from the file's folder.
enum Picture {
    /// Being read; or it can't be shown, and its description is.
    Asked,
    Shown {
        picture: MdImage,
        /// [`Pictures::tick`] of the last frame that drew it
        used: u64,
    },
    /// Let go while it was out of view: its size, so the page keeps the room for it
    Away { size: (u32, u32), asked: bool },
}

/// What to draw for a picture.
pub(super) enum Shown {
    Picture(MdImage),
    /// Room of this size: it is on its way back
    Room(u32, u32),
}

/// The pictures of a document that came into view, by source as written.
#[derive(Default)]
struct Pictures {
    all: HashMap<String, Picture>,
    /// Counts the frames drawn.
    tick: u64,
}

impl Pictures {
    /// What to draw for `src`, `None` for its description; and whether to have it read.
    fn draw(&mut self, src: &str) -> (Option<Shown>, bool) {
        match self.all.get_mut(src) {
            Some(Picture::Asked) => (None, false),
            Some(Picture::Shown { picture, used }) => {
                *used = self.tick;
                (Some(Shown::Picture(picture.clone())), false)
            }
            Some(Picture::Away { size, asked }) => {
                let ask = !std::mem::replace(asked, true);
                (Some(Shown::Room(size.0, size.1)), ask)
            }
            None => {
                self.all.insert(src.to_owned(), Picture::Asked);
                let ask = arke_core::markdown::local_image_path(src).is_some();
                (None, ask)
            }
        }
    }

    /// `src` was read. Returns the ones let go for it.
    fn add(&mut self, src: String, picture: MdImage) -> Vec<Arc<RenderImage>> {
        let used = self.tick;
        let old = self.all.insert(src, Picture::Shown { picture, used });
        let mut gone = Vec::new();
        if let Some(Picture::Shown { picture, .. }) = old {
            gone.push(picture.image);
        }
        // Those out of view longest go first. Both views may be on screen, a frame each.
        let mut shown: Vec<(u64, &mut Picture)> = Vec::new();
        for picture in self.all.values_mut() {
            if let Picture::Shown { used, .. } = &*picture {
                shown.push((*used, picture));
            }
        }
        let over = shown.len().saturating_sub(PICTURES_KEPT);
        shown.sort_by_key(|(used, _)| *used);
        for (at, slot) in shown.into_iter().take(over) {
            if at + 2 > used {
                break;
            }
            if let Picture::Shown { picture, .. } = &*slot {
                let size = (picture.width, picture.height);
                gone.push(Arc::clone(&picture.image));
                *slot = Picture::Away { size, asked: false };
            }
        }
        gone
    }
}

/// A Markdown preview: its document, as far as it was read, and the pictures in it.
pub(crate) struct MdView {
    /// The preview generation this was loaded for; what is read for it carries it.
    pub(crate) generation: u64,
    page: RefCell<Arc<Page>>,
    /// The file, until all of it is in `page`; and whether that is being read.
    rest: RefCell<Option<PathBuf>>,
    reading: Cell<bool>,
    /// The folder the pictures are read from.
    dir: Option<PathBuf>,
    pictures: RefCell<Pictures>,
    /// The thread that reads them, once there is one to read; it ends with this view.
    requests: RefCell<Option<flume::Sender<String>>>,
    reader: Reader,
    pane: Rc<RefCell<MdLayout>>,
    look: Rc<RefCell<MdLayout>>,
}

impl MdView {
    /// `head` of the file at `path`.
    pub(super) fn new(generation: u64, path: &Path, head: MdHead, reader: Reader) -> Self {
        // On a server and in an archive no picture is read.
        let dir = path.parent().filter(|dir| !off_disk(dir));
        Self {
            generation,
            page: RefCell::new(Arc::new(head.page)),
            rest: RefCell::new(head.rest),
            reading: Cell::new(false),
            dir: dir.map(Path::to_path_buf),
            pictures: RefCell::default(),
            requests: RefCell::default(),
            reader,
            pane: Rc::default(),
            look: Rc::default(),
        }
    }

    pub(super) fn page(&self) -> Arc<Page> {
        Arc::clone(&self.page.borrow())
    }

    pub(super) const fn layout(&self, large: bool) -> &Rc<RefCell<MdLayout>> {
        if large { &self.look } else { &self.pane }
    }

    /// Whether the document has text to select.
    pub(super) fn has_text(&self) -> bool {
        self.page.borrow().pieces > 0
    }

    /// Whether all of the file is in the document.
    pub(super) fn is_whole(&self) -> bool {
        self.rest.borrow().is_none()
    }

    /// The end of what was read is near: reads the rest, once.
    pub(super) fn want_rest(&self) {
        let Some(file) = self.rest.borrow().clone() else {
            return;
        };
        if self.reading.replace(true) {
            return;
        }
        let generation = self.generation;
        let (fs, shell) = (Arc::clone(&self.reader.fs), Arc::clone(&self.reader.shell));
        let tx = self.reader.tx.clone();
        spawn_thread("preview-markdown", move || {
            if let Some(page) = read_whole(&*fs, &*shell, &file) {
                let _ = tx.send(AppEvent::PreviewMarkdown { generation, page });
            }
        });
    }

    /// The whole document is in. Whether a selection up to piece `selected` is still of the same
    /// text: it is, but for what the end of the head changed the meaning of.
    pub(super) fn set_whole(&self, page: Page, selected: Option<usize>) -> bool {
        let old = self.page.replace(Arc::new(page));
        self.rest.take();
        let page = self.page.borrow();
        selected.is_none_or(|piece| {
            // The head's last piece may be cut off.
            let end = piece.min(old.pieces.saturating_sub(1));
            old.texts(end).eq(page.texts(end))
        })
    }

    /// Copies the text from `from` to `to`: what does it, off the UI thread, since it may have to
    /// read the rest of the file. `None` comes out when that can't be had.
    pub(super) fn copy_job(
        &self,
        from: Spot,
        to: Spot,
    ) -> impl FnOnce() -> Option<String> + Send + use<> {
        let page = self.page();
        // All of the text is that of the whole file.
        let rest = self
            .rest
            .borrow()
            .clone()
            .filter(|_| to.piece == LAST_PIECE);
        let (fs, shell) = (Arc::clone(&self.reader.fs), Arc::clone(&self.reader.shell));
        let shown: std::collections::HashSet<String> = self
            .pictures
            .borrow()
            .all
            .iter()
            .filter(|(_, picture)| !matches!(picture, Picture::Asked))
            .map(|(src, _)| src.clone())
            .collect();
        move || {
            let page = match rest {
                Some(file) => Arc::new(read_whole(&*fs, &*shell, &file)?),
                None => page,
            };
            Some(page.text(from, to, |src| shown.contains(src)))
        }
    }

    /// A new frame of the document is drawn.
    pub(super) fn begin_frame(&self) {
        self.pictures.borrow_mut().tick += 1;
    }

    /// What to draw for the picture `src`, as written; `None` for its description. One not seen
    /// yet is read from the file's folder, and drawn once it is in.
    pub(super) fn picture(&self, src: &str) -> Option<Shown> {
        let dir = self.dir.as_ref()?;
        let (shown, ask) = self.pictures.borrow_mut().draw(src);
        if ask {
            self.request(dir, src);
        }
        shown
    }

    /// Has the picture `src` read.
    fn request(&self, dir: &Path, src: &str) {
        let mut requests = self.requests.borrow_mut();
        let requests = requests.get_or_insert_with(|| {
            let (tx, rx) = flume::unbounded();
            let (fs, events) = (Arc::clone(&self.reader.fs), self.reader.tx.clone());
            let (dir, generation) = (dir.to_path_buf(), self.generation);
            spawn_thread("preview-pictures", move || {
                read_pictures(&*fs, &dir, &rx, |src, image| {
                    let _ = events.send(AppEvent::PreviewPicture {
                        generation,
                        src,
                        image,
                    });
                });
            });
            tx
        });
        let _ = requests.send(src.to_owned());
    }

    /// The picture `src` is in. Returns the ones let go for it.
    pub(super) fn add_picture(&self, src: String, picture: MdImage) -> Vec<Arc<RenderImage>> {
        self.pictures.borrow_mut().add(src, picture)
    }

    /// The document goes: the pictures it had.
    pub(super) fn take_pictures(&self) -> Vec<Arc<RenderImage>> {
        self.pictures
            .take()
            .all
            .into_values()
            .filter_map(|picture| match picture {
                Picture::Shown { picture, .. } => Some(picture.image),
                _ => None,
            })
            .collect()
    }

    /// Tests: how many rows the document has so far, and whether that is all of the file.
    #[cfg(test)]
    pub(crate) fn rows_for_test(&self) -> (usize, bool) {
        (self.page.borrow().rows.len(), self.is_whole())
    }

    /// Tests: the text shown so far, a line per piece.
    #[cfg(test)]
    pub(crate) fn text_for_test(&self) -> String {
        let (from, to) = (
            Spot::default(),
            Spot {
                piece: LAST_PIECE,
                offset: usize::MAX,
            },
        );
        self.page.borrow().text(from, to, |_| false)
    }

    /// Tests: the sources of the pictures shown.
    #[cfg(test)]
    pub(crate) fn pictures_for_test(&self) -> Vec<String> {
        let pictures = self.pictures.borrow();
        let shown = pictures
            .all
            .iter()
            .filter(|(_, picture)| matches!(picture, Picture::Shown { .. }));
        let mut sources: Vec<String> = shown.map(|(src, _)| src.clone()).collect();
        sources.sort();
        sources
    }
}

/// Reads the pictures asked for on `requests` from `dir`, until the view asking is gone. The ones
/// asked for last come first: they are what is on screen.
fn read_pictures(
    fs: &dyn Fs,
    dir: &Path,
    requests: &flume::Receiver<String>,
    found: impl Fn(String, MdImage),
) {
    let inside = std::fs::canonicalize(dir).ok();
    let mut waiting: Vec<String> = Vec::new();
    loop {
        let mut asked = Vec::new();
        if waiting.is_empty() {
            let Ok(src) = requests.recv() else {
                return;
            };
            asked.push(src);
        }
        // Those of a frame in the order they were asked for, before those of earlier ones.
        asked.extend(requests.try_iter());
        waiting.extend(asked.into_iter().rev());
        if requests.is_disconnected() {
            return;
        }
        if let Some(src) = waiting.pop()
            && let Some(image) = markdown_picture(fs, dir, inside.as_deref(), &src)
        {
            found(src, image);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str) -> Page {
        Page::new(arke_core::markdown::parse(text))
    }

    /// All of the text, with the pictures in `shown` drawn.
    fn all(page: &Page, shown: &[&str]) -> String {
        let to = Spot {
            piece: LAST_PIECE,
            offset: usize::MAX,
        };
        page.text(Spot::default(), to, |src| shown.contains(&src))
    }

    /// Blocks inside each other become rows that know what is around them: the marker is on an
    /// item's first row, and the room above a row is inside what both it and the one before are in.
    #[test]
    fn blocks_are_laid_flat_with_what_is_around_them() {
        let page = page("# T\n\n1. one\n\n   more\n2. two\n   > q\n\nend\n");
        let shape: Vec<_> = page
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let starts = row.wraps().filter(|wrap| wrap.first == ix).count();
                (row.depth(), starts, row.gap)
            })
            .collect();
        assert_eq!(
            shape,
            [
                (0, 0, None),
                (1, 1, Some((0, Gap::Page))),
                (1, 0, Some((1, Gap::List))),
                (1, 1, Some((0, Gap::List))),
                (2, 1, Some((1, Gap::List))),
                (0, 0, Some((0, Gap::Page))),
            ]
        );
        assert_eq!(all(&page, &[]), "T\r\none\r\nmore\r\ntwo\r\nq\r\nend");
    }

    /// An item with nothing in it still has a row, for its marker.
    #[test]
    fn an_empty_item_has_a_row() {
        let page = page("- a\n-\n- b\n");
        assert_eq!(page.rows.len(), 3);
        assert!(matches!(page.rows[1].content, Content::Empty));
        assert_eq!(all(&page, &[]), "a\r\nb");
    }

    /// A long code block is several rows, with nothing lost between them, but one piece of text:
    /// what is copied is the block as it was, and the colors stay on their words.
    #[test]
    fn a_long_code_block_is_rows_of_one_piece() {
        let code: Vec<String> = (0..100).map(|n| format!("let x{n} = {n};")).collect();
        let code = code.join("\n");
        let page = page(&format!("```rust\n{code}\n```\n\nafter\n"));
        let rows: Vec<&CodeRow> = page
            .rows
            .iter()
            .filter_map(|row| match &row.content {
                Content::Code(code) => Some(code),
                _ => None,
            })
            .collect();
        assert_eq!(rows.len(), 100_usize.div_ceil(CODE_LINES));
        let texts: Vec<&str> = rows.iter().map(|c| &c.whole[c.range.clone()]).collect();
        assert_eq!(texts.join("\n"), code);
        for (row, text) in rows.iter().zip(&texts) {
            assert_eq!(&text[row.marks[0].0.clone()], "let");
        }
        assert!(rows[0].first && !rows[0].last && rows[3].last);
        assert_eq!((rows[0].lang.as_str(), rows[1].lang.as_str()), ("rust", ""));
        assert_eq!(page.pieces, 2);
        assert_eq!(all(&page, &[]), format!("{code}\r\nafter"));
    }

    /// Code ending in empty lines, code without any, and a line longer than is laid out at once.
    #[test]
    fn code_is_cut_at_lines_where_it_can_be() {
        assert_eq!(code_rows(""), vec![Range::default()]);
        assert_eq!(code_rows("a\nb"), vec![Range { start: 0, end: 3 }]);
        let breaks = "\n".repeat(CODE_LINES);
        assert_eq!(
            code_rows(&breaks),
            [0..CODE_LINES - 1, CODE_LINES..CODE_LINES]
        );
        let long = "x".repeat(TEXT_MAX * 2 + 5);
        assert_eq!(
            code_rows(&long),
            [
                0..TEXT_MAX,
                TEXT_MAX..TEXT_MAX * 2,
                TEXT_MAX * 2..TEXT_MAX * 2 + 5
            ]
        );
    }

    /// A paragraph, a heading and a cell longer than is laid out at once go on in further rows,
    /// as the same piece: selected over the cut, the text comes out as it was.
    #[test]
    fn a_very_long_text_goes_on_in_further_rows() {
        let long = "word ".repeat(TEXT_MAX / 5 * 2);
        let long = long.trim_end();
        for (text, cells) in [
            (long.to_owned(), 0),
            (format!("# {long}"), 0),
            (format!("| a | b |\n|---|---|\n| {long} | short |"), 2),
        ] {
            let page = page(&text);
            assert_eq!(page.pieces, if cells == 0 { 1 } else { 4 });
            assert!(page.rows.len() >= 2);
            assert!(all(&page, &[]).contains(long));
            let (piece, near) = (cells, TEXT_MAX - 20);
            let from = Spot {
                piece,
                offset: near,
            };
            let to = Spot {
                piece,
                offset: near + 40,
            };
            assert_eq!(page.text(from, to, |_| false), long[near..near + 40]);
        }
    }

    /// Copied text leaves out a picture that is drawn, and has the description of one that isn't.
    #[test]
    fn a_drawn_picture_is_not_copied() {
        let page = page("before ![alt](a.png) after\n\n![b](b.png) ![c](c.png)\n\nend\n");
        assert_eq!(all(&page, &[]), "before alt after\r\nb c\r\nend");
        assert_eq!(
            all(&page, &["a.png", "b.png", "c.png"]),
            "before \r\n after\r\nend"
        );
    }

    /// A part of a selection: from inside one piece to inside another.
    #[test]
    fn a_selection_is_cut_where_it_starts_and_ends() {
        let page = page("zero\n\none-xyz\n\ntwo\n\nthree\n");
        let spot = |piece, offset| Spot { piece, offset };
        let text = page.text(spot(1, 5), spot(3, 2), |_| false);
        assert_eq!(text, "yz\r\ntwo\r\nth");
    }

    /// A PNG of one color.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(width, height, image::Rgba([10, 120, 200, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    /// Markdown pictures (#554): the ones in the folder are decoded; one that is missing, too big
    /// or not a picture, and any path out of the folder, is left out (it shows its description).
    #[test]
    fn pictures_come_from_the_folder_only() {
        let fs = arke_core::fake::FakeFs::new();
        // Joined with this system's separator, as the preview joins what the document names.
        let docs = Path::new("docs");
        fs.set_content(docs.join("img").join("a.png"), png(8, 6));
        fs.set_content(docs.join("b.png"), png(4, 4));
        fs.set_content("up.png", png(4, 4));
        fs.set_content(r"C:\abs.png", png(4, 4));
        fs.set_content(docs.join("broken.png"), b"not a picture".to_vec());
        fs.set_content(
            docs.join("huge.png"),
            vec![0; arke_core::filetype::MAX_THUMBNAIL_SOURCE as usize + 1],
        );
        let (tx, rx) = flume::unbounded();
        for src in [
            "img/a.png",
            "../up.png",
            r"C:\abs.png",
            "//srv/share/n.png",
            "https://example.com/w.png",
            "gone.png",
            "broken.png",
            "huge.png",
        ] {
            tx.send(String::from(src)).unwrap();
        }
        let found = RefCell::new(Vec::new());
        // The last one ends it: the view is gone once it is in.
        let sender = RefCell::new(Some(tx.clone()));
        tx.send("b.png".into()).unwrap();
        drop(tx);
        read_pictures(&*fs, docs, &rx, |src, image| {
            if src == "b.png" {
                sender.take();
            }
            found.borrow_mut().push((src, image.width, image.height));
        });
        assert_eq!(
            *found.borrow(),
            [("img/a.png".into(), 8, 6), ("b.png".into(), 4, 4)]
        );
    }

    /// A long document keeps only so many pictures decoded: the ones out of view longest go, and
    /// their room stays until they are read again. The ones on screen all stay, however many.
    #[test]
    fn pictures_out_of_view_are_let_go() {
        let mut pictures = Pictures::default();
        let picture = || MdImage {
            image: Arc::new(RenderImage::new(Vec::new())),
            width: 30,
            height: 20,
        };
        let name = |ix: usize| format!("{ix}.png");
        // One frame draws them all, each asked for once.
        for ix in 0..PICTURES_KEPT + 5 {
            assert!(matches!(pictures.draw(&name(ix)), (None, true)));
            assert!(matches!(pictures.draw(&name(ix)), (None, false)));
        }
        for ix in 0..PICTURES_KEPT + 5 {
            assert!(pictures.add(name(ix), picture()).is_empty());
        }
        // The first is still on screen some frames later.
        for _ in 0..5 {
            pictures.tick += 1;
            pictures.draw("0.png");
        }
        assert_eq!(pictures.add("new.png".into(), picture()).len(), 6);
        assert!(matches!(
            pictures.draw("0.png"),
            (Some(Shown::Picture(_)), false)
        ));
        let away = (1..PICTURES_KEPT + 5)
            .filter(|&ix| {
                let room = matches!(pictures.draw(&name(ix)), (Some(Shown::Room(30, 20)), true));
                let again = matches!(pictures.draw(&name(ix)), (Some(Shown::Room(..)), false));
                room && again
            })
            .count();
        assert_eq!(away, 6);
    }

    /// A picture that may not be read is never asked for, and keeps its description.
    #[test]
    fn a_picture_from_elsewhere_is_not_asked_for() {
        let mut pictures = Pictures::default();
        for src in ["../up.png", "https://example.com/w.png"] {
            assert!(matches!(pictures.draw(src), (None, false)));
        }
    }
}
