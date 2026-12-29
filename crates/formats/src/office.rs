// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Office Open XML previews: the text of `.docx` documents, the cells of `.xlsx` sheets and the
//! slides of `.pptx` presentations, read straight from the package (a zip of XML parts).
//!
//! Only what a preview needs is read, and every part is decompressed up to a cap, so a zip bomb
//! or a huge part ends in a truncated preview instead of unbounded memory or time. XML is read
//! with a streaming parser that never expands DTD entities. The old binary formats (`.doc`,
//! `.xls`, `.ppt`) aren't read at all. A password-protected OOXML file is an OLE compound file
//! wrapping the encrypted package, reported as [`OfficeError::Protected`].

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{self, Read, Seek, SeekFrom};

use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// Largest file previewed.
pub const MAX_FILE: u64 = 50 * 1024 * 1024;
/// Decompressed bytes read from a main part (document body, sheet, shared strings).
const MAX_PART: u64 = 4 * 1024 * 1024;
/// Decompressed bytes read from relationship, workbook and presentation parts.
const MAX_META: u64 = 1024 * 1024;
/// Decompressed bytes read from style parts.
const MAX_STYLES: u64 = 2 * 1024 * 1024;
/// Decompressed bytes read from one slide.
const MAX_SLIDE: u64 = 1024 * 1024;
/// Decompressed bytes read from all slides together.
const MAX_SLIDES_TOTAL: u64 = 16 * 1024 * 1024;
/// Largest embedded thumbnail read.
const MAX_THUMBNAIL: u64 = 4 * 1024 * 1024;
/// More parts than this isn't an Office document worth listing.
const MAX_PARTS: usize = 50_000;
/// Blocks kept from a document.
pub const MAX_BLOCKS: usize = 800;
/// Characters of text kept from a document.
const MAX_TEXT: usize = 200_000;
/// Rows kept from a document table.
const MAX_TABLE_ROWS: usize = 300;
/// Characters kept per table or sheet cell.
const MAX_CELL: usize = 500;
/// Rows of a sheet shown.
pub const SHEET_ROWS: u32 = 200;
/// Columns of a sheet shown.
pub const SHEET_COLS: u32 = 40;
/// Slides read from a presentation.
pub const MAX_SLIDES: usize = 300;
/// Text lines kept per slide.
const MAX_SLIDE_LINES: usize = 60;
/// Signature of an OLE compound file (old binary formats and encrypted OOXML).
const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Kind of Office Open XML file, by extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfficeKind {
    /// Word document (`.docx`, `.docm`, `.dotx`, `.dotm`)
    Document,
    /// Excel workbook (`.xlsx`, `.xlsm`, `.xltx`, `.xltm`)
    Workbook,
    /// PowerPoint presentation (`.pptx`, `.pptm`, `.ppsx`, `.ppsm`, `.potx`, `.potm`)
    Presentation,
}

/// The Office Open XML kind of a file name. The old binary formats (`.doc`, `.xls`, `.ppt`)
/// aren't included.
pub fn office_kind(name: &str) -> Option<OfficeKind> {
    let (_, ext) = name.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "docx" | "docm" | "dotx" | "dotm" => Some(OfficeKind::Document),
        "xlsx" | "xlsm" | "xltx" | "xltm" => Some(OfficeKind::Workbook),
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Some(OfficeKind::Presentation),
        _ => None,
    }
}

/// Why an Office file can't be previewed.
#[derive(Debug, thiserror::Error)]
pub enum OfficeError {
    /// Larger than [`MAX_FILE`].
    #[error("the file is too large to preview")]
    TooLarge,
    /// An encrypted package (an OLE compound file instead of a zip).
    #[error("the document is password-protected")]
    Protected,
    /// Not a zip, a required part is missing, or its XML is broken.
    #[error("not a readable Office Open XML package")]
    Malformed,
    /// Reading the file failed.
    #[error("can't read the file: {0}")]
    Io(#[from] io::Error),
}

// ───────────────────────── Package ─────────────────────────

/// A part's decompressed bytes, and whether the cap cut it short.
struct Part {
    bytes: Vec<u8>,
    truncated: bool,
}

/// A relationship from one part to another.
struct Rel {
    id: String,
    kind: String,
    /// Absolute part name (no leading slash)
    target: String,
}

struct Package<R: Read + Seek> {
    zip: zip::ZipArchive<R>,
}

impl<R: Read + Seek> Package<R> {
    fn open(mut reader: R) -> Result<Self, OfficeError> {
        let len = reader.seek(SeekFrom::End(0))?;
        if len > MAX_FILE {
            return Err(OfficeError::TooLarge);
        }
        Self::open_any_size(reader)
    }

    fn open_any_size(mut reader: R) -> Result<Self, OfficeError> {
        reader.seek(SeekFrom::Start(0))?;
        let mut magic = [0_u8; 8];
        let mut got = 0;
        while got < magic.len() {
            match reader.read(&mut magic[got..])? {
                0 => break,
                n => got += n,
            }
        }
        if got == magic.len() && magic == OLE_MAGIC {
            return Err(OfficeError::Protected);
        }
        reader.seek(SeekFrom::Start(0))?;
        let zip = zip::ZipArchive::new(reader).map_err(|e| {
            log::debug!("office: not a readable zip: {e}");
            OfficeError::Malformed
        })?;
        if zip.len() > MAX_PARTS {
            return Err(OfficeError::Malformed);
        }
        Ok(Self { zip })
    }

    /// Index of a part (OPC part names compare case-insensitively).
    fn find(&self, name: &str) -> Option<usize> {
        self.zip.index_for_name(name).or_else(|| {
            self.zip
                .file_names()
                .position(|n| n.is_ok_and(|n| n.eq_ignore_ascii_case(name)))
        })
    }

    /// A part decompressed up to `cap` bytes, or `None` if the package doesn't have it.
    fn read(&mut self, name: &str, cap: u64) -> Result<Option<Part>, OfficeError> {
        let Some(ix) = self.find(name) else {
            return Ok(None);
        };
        let file = self.zip.by_index(ix).map_err(|e| {
            log::debug!("office: part {ix} unreadable: {e}");
            OfficeError::Malformed
        })?;
        let mut bytes = Vec::new();
        file.take(cap + 1).read_to_end(&mut bytes).map_err(|e| {
            log::debug!("office: part {ix} unreadable: {e}");
            OfficeError::Malformed
        })?;
        let truncated = bytes.len() as u64 > cap;
        bytes.truncate(usize::try_from(cap).unwrap_or(usize::MAX));
        Ok(Some(Part { bytes, truncated }))
    }

    /// Relationships of `part` ("" for the package's own).
    fn rels(&mut self, part: &str) -> Result<Vec<Rel>, OfficeError> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let name = if dir.is_empty() {
            format!("_rels/{file}.rels")
        } else {
            format!("{dir}/_rels/{file}.rels")
        };
        let Some(xml) = self.read(&name, MAX_META)? else {
            return Ok(Vec::new());
        };
        let mut rels = Vec::new();
        let mut reader = Xml::new(&xml);
        while let Some(event) = reader.next()? {
            let (Event::Start(e) | Event::Empty(e)) = event else {
                continue;
            };
            if e.local_name().as_ref() != "Relationship"
                || attr(&e, "TargetMode").is_some_and(|m| m.eq_ignore_ascii_case("external"))
            {
                continue;
            }
            if let (Some(id), Some(target)) = (attr(&e, "Id"), attr(&e, "Target")) {
                rels.push(Rel {
                    id,
                    kind: attr(&e, "Type").unwrap_or_default(),
                    target: resolve(dir, &target),
                });
            }
        }
        Ok(rels)
    }

    /// The main part (`officeDocument` relationship of the package), or `default`.
    fn main_part(&mut self, default: &str) -> Result<String, OfficeError> {
        let rels = self.rels("")?;
        Ok(rel_of(&rels, "/officeDocument").unwrap_or_else(|| default.to_owned()))
    }
}

/// Target of the first relationship whose type ends with `suffix`.
fn rel_of(rels: &[Rel], suffix: &str) -> Option<String> {
    rels.iter()
        .find(|r| r.kind.ends_with(suffix))
        .map(|r| r.target.clone())
}

/// A relationship target as an absolute part name (`..` resolved, no leading slash).
pub(crate) fn resolve(dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let joined;
    let path = if let Some(abs) = target.strip_prefix('/') {
        abs
    } else {
        joined = if dir.is_empty() {
            target.to_owned()
        } else {
            format!("{dir}/{target}")
        };
        &joined
    };
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            seg => parts.push(seg),
        }
    }
    parts.join("/")
}

/// Streaming XML events from a part. A syntax or UTF-8 error in a part the cap cut short is just
/// the cut (which may split a character), so it ends the part; in a complete part it's
/// [`OfficeError::Malformed`].
struct Xml<'a> {
    reader: Reader<&'a [u8]>,
    truncated: bool,
}

impl<'a> Xml<'a> {
    fn new(part: &'a Part) -> Self {
        let bytes = part
            .bytes
            .strip_prefix(&[0xEF, 0xBB, 0xBF])
            .unwrap_or(&part.bytes);
        Self {
            reader: Reader::from_reader(bytes),
            truncated: part.truncated,
        }
    }

    fn next(&mut self) -> Result<Option<Event<'a>>, OfficeError> {
        match self.reader.read_event() {
            Ok(Event::Eof) => Ok(None),
            Ok(event) => Ok(Some(event)),
            Err(_) if self.truncated => Ok(None),
            Err(_) => Err(OfficeError::Malformed),
        }
    }
}

/// An attribute by local name (the prefix is ignored), unescaped.
pub(crate) fn attr(e: &BytesStart, name: &str) -> Option<String> {
    let mut attrs = e.attributes();
    attrs.with_checks(false);
    attrs
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(Cow::into_owned)
        })
}

/// A WordprocessingML toggle (`<w:b/>`, `<w:b w:val="0"/>`).
fn toggle(e: &BytesStart) -> bool {
    attr(e, "val").is_none_or(|v| !matches!(v.as_str(), "0" | "false" | "off" | "none"))
}

/// The character a reference (`&amp;`, `&#x41;`) stands for; unknown entities are dropped.
fn ref_char(r: &BytesRef) -> Option<char> {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return Some(c);
    }
    match &**r {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "apos" => Some('\''),
        "quot" => Some('"'),
        _ => None,
    }
}

/// Text of a text or reference event, if it is one.
fn event_text(event: &Event) -> Option<String> {
    match event {
        Event::Text(t) => Some(t.xml10_content().into_owned()),
        Event::CData(t) => Some((**t).to_owned()),
        Event::GeneralRef(r) => ref_char(r).map(String::from),
        _ => None,
    }
}

/// Appends up to `max` characters in total.
fn push_capped(out: &mut String, text: &str, max: usize) {
    let have = out.chars().count();
    if have < max {
        out.extend(text.chars().take(max - have));
    }
}

// ───────────────────────── Documents ─────────────────────────

/// A run of text with one formatting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The text (line breaks as `\n`, tabs as spaces)
    pub text: String,
    /// Bold
    pub bold: bool,
    /// Italic
    pub italic: bool,
}

/// A block of a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// A heading, level 1 (title, Heading 1) and deeper
    Heading {
        /// 1-based level
        level: u8,
        /// The text
        spans: Vec<Span>,
    },
    /// A paragraph; empty for a blank line
    Paragraph(Vec<Span>),
    /// A bulleted or numbered list item (both shown as bullets)
    ListItem {
        /// Nesting depth, 0 for the outermost
        depth: u8,
        /// The text
        spans: Vec<Span>,
    },
    /// A table: rows of cell texts
    Table(Vec<Vec<String>>),
    /// An explicit page break
    PageBreak,
    /// An image or other drawing (not rendered)
    Image,
}

/// What a document preview shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// The blocks in order
    pub blocks: Vec<Block>,
    /// The body was longer than the preview reads
    pub truncated: bool,
}

/// What a paragraph style contributes.
#[derive(Clone, Debug, Default)]
struct ParaStyle {
    heading: Option<u8>,
    list: Option<bool>,
    based_on: Option<String>,
}

/// Heading level from a style name ("heading 2", "Title").
fn heading_from_name(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_lowercase();
    if name == "title" {
        return Some(1);
    }
    let rest = name.strip_prefix("heading")?.trim_start();
    rest.parse::<u8>().ok().filter(|l| (1..=9).contains(l))
}

/// Paragraph styles from `styles.xml` by style id.
fn parse_styles(part: &Part) -> Result<HashMap<String, ParaStyle>, OfficeError> {
    let mut styles = HashMap::new();
    let mut current: Option<(String, ParaStyle)> = None;
    let mut in_numpr = false;
    let mut xml = Xml::new(part);
    while let Some(event) = xml.next()? {
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                let name = e.local_name();
                match name.as_ref() {
                    "style" => {
                        let paragraph = attr(e, "type").is_none_or(|t| t == "paragraph");
                        current = attr(e, "styleId")
                            .filter(|_| paragraph)
                            .map(|id| (id, ParaStyle::default()));
                    }
                    "name" => {
                        if let Some((_, style)) = current.as_mut()
                            && let Some(level) = attr(e, "val").and_then(|n| heading_from_name(&n))
                        {
                            style.heading = Some(level);
                        }
                    }
                    "basedOn" => {
                        if let Some((_, style)) = current.as_mut() {
                            style.based_on = attr(e, "val");
                        }
                    }
                    "outlineLvl" => {
                        if let Some((_, style)) = current.as_mut()
                            && let Some(level) = outline_level(e)
                        {
                            style.heading.get_or_insert(level);
                        }
                    }
                    "numPr" => {
                        in_numpr = !empty;
                        if let Some((_, style)) = current.as_mut() {
                            style.list = Some(true);
                        }
                    }
                    "numId" if in_numpr => {
                        if let Some((_, style)) = current.as_mut()
                            && attr(e, "val").as_deref() == Some("0")
                        {
                            style.list = Some(false);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "style" => {
                    if let Some((id, style)) = current.take() {
                        styles.insert(id, style);
                    }
                }
                "numPr" => in_numpr = false,
                _ => {}
            },
            _ => {}
        }
    }
    Ok(styles)
}

/// `<w:outlineLvl w:val="0"/>` as a 1-based heading level (9 is body text).
fn outline_level(e: &BytesStart) -> Option<u8> {
    attr(e, "val")?
        .parse::<u8>()
        .ok()
        .filter(|&v| v < 9)
        .map(|v| v + 1)
}

/// Heading level and list flag of a style, following `basedOn`.
fn style_info(styles: &HashMap<String, ParaStyle>, id: &str) -> (Option<u8>, bool) {
    let mut heading = None;
    let mut list = None;
    let mut next = Some(id.to_owned());
    for _ in 0..8 {
        let Some(id) = next.take() else { break };
        let Some(style) = styles.get(&id) else {
            // No styles part: the built-in ids ("Heading1", "Title") still say enough.
            heading = heading.or_else(|| heading_from_name(&id));
            break;
        };
        heading = heading.or(style.heading);
        list = list.or(style.list);
        next.clone_from(&style.based_on);
    }
    (heading, list.unwrap_or(false))
}

#[derive(Default)]
struct Para {
    spans: Vec<Span>,
    style: Option<String>,
    outline: Option<u8>,
    list: Option<u8>,
    no_list: bool,
    image: bool,
    break_before: bool,
}

#[derive(Default)]
struct TableBuild {
    rows: Vec<Vec<String>>,
    row: Option<Vec<String>>,
    cell: Option<String>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "The flags track where the reader is (inside pPr, rPr, numPr, w:t) and the run's toggles"
)]
struct DocParser<'s> {
    styles: &'s HashMap<String, ParaStyle>,
    blocks: Vec<Block>,
    text_len: usize,
    full: bool,
    para: Option<Para>,
    tables: Vec<TableBuild>,
    in_ppr: bool,
    in_rpr: bool,
    in_numpr: bool,
    in_t: bool,
    bold: bool,
    italic: bool,
    /// Depth inside a subtree being skipped (drawings, fallbacks, section properties)
    skip: usize,
}

impl DocParser<'_> {
    fn start(&mut self, e: &BytesStart, empty: bool) {
        let name = e.local_name();
        match name.as_ref() {
            "p" => {
                self.para = Some(Para::default());
                self.in_ppr = false;
            }
            "pPr" => self.in_ppr = !empty,
            "pStyle" if self.in_ppr => {
                if let Some(para) = self.para.as_mut() {
                    para.style = attr(e, "val");
                }
            }
            "outlineLvl" if self.in_ppr => {
                if let Some(para) = self.para.as_mut() {
                    para.outline = outline_level(e);
                }
            }
            "numPr" if self.in_ppr => {
                self.in_numpr = !empty;
                if let Some(para) = self.para.as_mut() {
                    para.list.get_or_insert(0);
                }
            }
            "ilvl" if self.in_numpr => {
                if let Some(para) = self.para.as_mut() {
                    let level = attr(e, "val").and_then(|v| v.parse::<u8>().ok());
                    para.list = Some(level.unwrap_or(0).min(8));
                }
            }
            "numId" if self.in_numpr => {
                if let Some(para) = self.para.as_mut()
                    && attr(e, "val").as_deref() == Some("0")
                {
                    para.no_list = true;
                }
            }
            "pageBreakBefore" if self.in_ppr => {
                if let Some(para) = self.para.as_mut() {
                    para.break_before = toggle(e);
                }
            }
            "rPr" => self.in_rpr = !empty,
            "r" => {
                self.bold = false;
                self.italic = false;
            }
            "b" if self.in_rpr && !self.in_ppr => self.bold = toggle(e),
            "i" if self.in_rpr && !self.in_ppr => self.italic = toggle(e),
            "t" if !self.in_ppr => self.in_t = !empty,
            "tab" | "ptab" if !self.in_ppr => self.push_text("    "),
            "br" if !self.in_ppr => {
                if attr(e, "type").as_deref() == Some("page") {
                    self.page_break();
                } else {
                    self.push_text("\n");
                }
            }
            "cr" if !self.in_ppr => self.push_text("\n"),
            "noBreakHyphen" => self.push_text("-"),
            "drawing" | "pict" | "object" => {
                if let Some(para) = self.para.as_mut() {
                    para.image = true;
                }
                if !empty {
                    self.skip = 1;
                }
            }
            "Fallback" | "sectPr" | "txbxContent" if !empty => self.skip = 1,
            "tbl" => self.tables.push(TableBuild::default()),
            "tr" => {
                if let Some(table) = self.tables.last_mut() {
                    table.row = Some(Vec::new());
                }
            }
            "tc" => {
                if let Some(table) = self.tables.last_mut() {
                    table.cell = Some(String::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        match name {
            "pPr" => self.in_ppr = false,
            "rPr" => self.in_rpr = false,
            "numPr" => self.in_numpr = false,
            "t" => self.in_t = false,
            "p" => self.finish_para(),
            "tc" => {
                if let Some(table) = self.tables.last_mut()
                    && let Some(cell) = table.cell.take()
                {
                    table.row.get_or_insert_default().push(cell);
                }
            }
            "tr" => {
                if let Some(table) = self.tables.last_mut()
                    && let Some(row) = table.row.take()
                {
                    if table.rows.len() < MAX_TABLE_ROWS {
                        table.rows.push(row);
                    } else {
                        self.full = true;
                    }
                }
            }
            "tbl" => {
                let Some(table) = self.tables.pop() else {
                    return;
                };
                if let Some(outer) = self.tables.last_mut() {
                    // A table in a cell: its text goes into the outer cell.
                    let text: Vec<String> = table.rows.iter().map(|r| r.join(" ")).collect();
                    let cell = outer.cell.get_or_insert_default();
                    if !cell.is_empty() {
                        cell.push('\n');
                    }
                    push_capped(cell, &text.join("\n"), MAX_CELL);
                } else if !table.rows.is_empty() {
                    self.push(Block::Table(table.rows));
                }
            }
            _ => {}
        }
    }

    fn push(&mut self, block: Block) {
        if self.blocks.len() >= MAX_BLOCKS {
            self.full = true;
        } else {
            self.blocks.push(block);
        }
    }

    fn push_text(&mut self, text: &str) {
        let Some(para) = self.para.as_mut() else {
            return;
        };
        self.text_len += text.len();
        if self.text_len > MAX_TEXT {
            self.full = true;
            return;
        }
        let (bold, italic) = (self.bold, self.italic);
        match para.spans.last_mut() {
            Some(last) if last.bold == bold && last.italic == italic => last.text.push_str(text),
            _ => para.spans.push(Span {
                text: text.to_owned(),
                bold,
                italic,
            }),
        }
    }

    /// `<w:br w:type="page"/>`: the text so far becomes its own block, then the break.
    fn page_break(&mut self) {
        if !self.tables.is_empty() {
            return;
        }
        let Some(para) = self.para.as_mut() else {
            return;
        };
        let spans = std::mem::take(&mut para.spans);
        if spans.iter().any(|s| !s.text.trim().is_empty()) {
            let block = self.block_for(spans);
            self.push(block);
        }
        if self.blocks.last().is_some_and(|b| *b != Block::PageBreak) {
            self.push(Block::PageBreak);
        }
    }

    /// The block for the current paragraph's properties and `spans`.
    fn block_for(&self, spans: Vec<Span>) -> Block {
        let Some(para) = self.para.as_ref() else {
            return Block::Paragraph(spans);
        };
        let (style_heading, style_list) = para
            .style
            .as_deref()
            .map_or((None, false), |id| style_info(self.styles, id));
        if let Some(level) = para.outline.or(style_heading) {
            return Block::Heading { level, spans };
        }
        let depth = para.list.or_else(|| style_list.then_some(0));
        match depth {
            Some(depth) if !para.no_list => Block::ListItem { depth, spans },
            _ => Block::Paragraph(spans),
        }
    }

    fn finish_para(&mut self) {
        let Some(mut para) = self.para.take() else {
            return;
        };
        let spans = std::mem::take(&mut para.spans);
        if let Some(table) = self.tables.last_mut() {
            let cell = table.cell.get_or_insert_default();
            let text: String = spans.iter().map(|s| s.text.as_str()).collect();
            if !cell.is_empty() {
                cell.push('\n');
            }
            push_capped(cell, text.trim_end(), MAX_CELL);
            return;
        }
        if para.break_before && self.blocks.last().is_some_and(|b| *b != Block::PageBreak) {
            self.push(Block::PageBreak);
        }
        let blank = spans.iter().all(|s| s.text.trim().is_empty());
        let image = para.image;
        self.para = Some(para);
        if !blank {
            let block = self.block_for(spans);
            self.push(block);
        } else if !image
            && self
                .blocks
                .last()
                .is_some_and(|b| !matches!(b, Block::Paragraph(s) if s.is_empty()))
        {
            // Blank lines keep their spacing, but only one in a row and none at the start.
            self.push(Block::Paragraph(Vec::new()));
        }
        if image {
            self.push(Block::Image);
        }
        self.para = None;
    }
}

/// Reads the body of a `.docx` (or `.docm`, `.dotx`).
pub fn read_document(reader: impl Read + Seek) -> Result<Document, OfficeError> {
    let mut pkg = Package::open(reader)?;
    let main = pkg.main_part("word/document.xml")?;
    let rels = pkg.rels(&main)?;
    let styles_part = rel_of(&rels, "/styles").unwrap_or_else(|| "word/styles.xml".to_owned());
    // Broken styles only lose heading levels; the text still shows.
    let styles = pkg
        .read(&styles_part, MAX_STYLES)?
        .and_then(|part| parse_styles(&part).ok())
        .unwrap_or_default();
    let part = pkg.read(&main, MAX_PART)?.ok_or(OfficeError::Malformed)?;
    let mut doc = parse_document(&part, &styles)?;
    doc.truncated |= part.truncated;
    Ok(doc)
}

fn parse_document(
    part: &Part,
    styles: &HashMap<String, ParaStyle>,
) -> Result<Document, OfficeError> {
    let mut p = DocParser {
        styles,
        blocks: Vec::new(),
        text_len: 0,
        full: false,
        para: None,
        tables: Vec::new(),
        in_ppr: false,
        in_rpr: false,
        in_numpr: false,
        in_t: false,
        bold: false,
        italic: false,
        skip: 0,
    };
    let mut xml = Xml::new(part);
    while let Some(event) = xml.next()? {
        if p.full {
            break;
        }
        if p.skip > 0 {
            match event {
                Event::Start(_) => p.skip += 1,
                Event::End(_) => p.skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) => p.start(e, false),
            Event::Empty(e) => {
                p.start(e, true);
                p.end(e.local_name().as_ref());
            }
            Event::End(e) => p.end(e.local_name().as_ref()),
            _ if p.in_t => {
                if let Some(text) = event_text(&event) {
                    p.push_text(&text);
                }
            }
            _ => {}
        }
    }
    while matches!(p.blocks.last(), Some(Block::Paragraph(s)) if s.is_empty()) {
        p.blocks.pop();
    }
    Ok(Document {
        blocks: p.blocks,
        truncated: p.full,
    })
}

// ───────────────────────── Workbooks ─────────────────────────

/// One cell's display text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cell {
    /// The text, formatted for display (one line, unless its look wraps)
    pub text: String,
    /// A number (shown right-aligned unless its look says otherwise)
    pub numeric: bool,
    /// How it is drawn: an index into [`Sheet::looks`] (0: the plain look)
    pub look: u16,
}

/// How a border line is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineKind {
    /// One continuous line
    #[default]
    Solid,
    /// Dashes (the dash-dot styles too)
    Dashed,
    /// Dots
    Dotted,
    /// Two thin lines
    Double,
}

/// One side of a cell's border.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// Width in pixels: 1 (thin, hair, dashed, dotted), 2 (medium), 3 (thick, double)
    pub width: u8,
    /// Solid, dashed, dotted or double
    pub kind: LineKind,
    /// The color as 0xRRGGBB; `None` for the automatic color
    pub color: Option<u32>,
}

impl Line {
    /// The heavier of a border two cells set for the edge they share (Excel usually stores it
    /// on both).
    pub fn heavier(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) => Some(if b.width > a.width { b } else { a }),
            (a, b) => a.or(b),
        }
    }
}

/// A cell's border, by side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Borders {
    /// Left edge
    pub left: Option<Line>,
    /// Right edge
    pub right: Option<Line>,
    /// Top edge
    pub top: Option<Line>,
    /// Bottom edge
    pub bottom: Option<Line>,
}

/// Where a cell's text sits across the cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HAlign {
    /// Excel's default: numbers to the right, text to the left
    #[default]
    General,
    /// Left (also "fill" and "justify")
    Left,
    /// Centered (also "center across selection" and "distributed")
    Center,
    /// Right
    Right,
}

/// Where a cell's text sits from top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VAlign {
    /// At the top
    Top,
    /// In the middle (also "justify" and "distributed")
    Center,
    /// At the bottom
    Bottom,
}

/// How a cell is drawn: its font, fill, border and alignment, as the sheet sets them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent font switches, as the sheet stores them"
)]
pub struct CellLook {
    /// Bold font
    pub bold: bool,
    /// Italic font
    pub italic: bool,
    /// Underlined
    pub underline: bool,
    /// Struck through
    pub strike: bool,
    /// Font size in percent of the workbook's normal font (100: the same)
    pub size: u16,
    /// Font color as 0xRRGGBB; `None` for the automatic color
    pub color: Option<u32>,
    /// Background color as 0xRRGGBB; `None` without a fill
    pub fill: Option<u32>,
    /// Border lines
    pub borders: Borders,
    /// Alignment across the cell
    pub horizontal: HAlign,
    /// Alignment from top to bottom; `None` when not set (Excel puts the text at the bottom)
    pub vertical: Option<VAlign>,
    /// Text wraps within the cell (at its line breaks too) instead of staying on one line
    pub wrap: bool,
}

/// The look of a cell without a style of its own.
const PLAIN_LOOK: CellLook = CellLook {
    bold: false,
    italic: false,
    underline: false,
    strike: false,
    size: 100,
    color: None,
    fill: None,
    borders: Borders {
        left: None,
        right: None,
        top: None,
        bottom: None,
    },
    horizontal: HAlign::General,
    vertical: None,
    wrap: false,
};

/// [`PLAIN_LOOK`] as a place to point to.
static PLAIN: CellLook = PLAIN_LOOK;

impl Default for CellLook {
    fn default() -> Self {
        PLAIN_LOOK
    }
}

impl CellLook {
    /// Whether it shows on a cell without text: a border or a fill (an empty box of a form).
    pub fn marks_empty(&self) -> bool {
        self.fill.is_some() || self.borders != Borders::default()
    }
}

/// Excel's default column width in hundredths of a character (9.140625, the 64 px column).
const DEFAULT_COL_WIDTH: u32 = 914;
/// Excel's default row height in hundredths of a point (15 pt, the 20 px row).
const DEFAULT_ROW_HEIGHT: u32 = 1500;
/// Widest column or tallest row read, so a corrupt value can't push everything off the screen
/// (255 characters and 409 points are Excel's own limits).
const MAX_COL_WIDTH: u32 = 25_500;
const MAX_ROW_HEIGHT: u32 = 40_900;

/// A range of merged cells (more than one), drawn as one, all within the cells shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Merge {
    /// Its first row, from 0
    pub row: u32,
    /// Its first column, from 0
    pub col: u32,
    /// Rows it spans
    pub rows: u32,
    /// Columns it spans
    pub cols: u32,
}

/// Most merged ranges kept from a sheet, so a corrupt list can't grow without bound.
const MAX_MERGES: usize = 4_000;

/// The top-left part of a sheet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "What the sheet has past the part read, and how it is drawn: unrelated yes/no facts"
)]
pub struct Sheet {
    /// Rows from row 1, each with cells from column A, up to the last used row and column
    /// (at most [`SHEET_ROWS`] × [`SHEET_COLS`])
    pub rows: Vec<Vec<Cell>>,
    /// The sheet has rows past [`SHEET_ROWS`]
    pub more_rows: bool,
    /// The sheet has columns past [`SHEET_COLS`]
    pub more_cols: bool,
    /// Rows in the sheet per its stored dimension, when known
    pub total_rows: Option<u32>,
    /// A part was larger than the preview reads (cells may be missing)
    pub truncated: bool,
    /// Widths the sheet sets for its columns from A, in hundredths of a character (0: not set;
    /// at most [`SHEET_COLS`] entries)
    pub col_widths: Vec<u32>,
    /// The width of the columns it sets none for, in hundredths of a character (0: not set)
    pub default_col_width: u32,
    /// Heights the sheet sets for its rows from 1, in hundredths of a point (0: not set; at most
    /// one per row shown)
    pub row_heights: Vec<u32>,
    /// The height of the rows it sets none for, in hundredths of a point (0: not set)
    pub default_row_height: u32,
    /// Merged ranges, cut to the cells shown; the text is the top-left cell's
    pub merges: Vec<Merge>,
    /// The looks [`Cell::look`] points to; the first is the plain look (empty when no cell has a
    /// style)
    pub looks: Vec<CellLook>,
    /// The sheet hides Excel's gridlines (`showGridLines="0"`): only its own borders are drawn
    pub no_gridlines: bool,
}

/// The ranges a sheet part merges (`<mergeCells>`, which follows the cells), as 0-based
/// [`Merge`]s cut to [`SHEET_ROWS`] × [`SHEET_COLS`]; one outside them, or of a single cell, is
/// left out. The list is found from the end of the part, where it is, so a sheet whose cells
/// weren't all read (more rows than shown) isn't read through again for it.
fn parse_merges(bytes: &[u8]) -> Vec<Merge> {
    let rfind = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).rposition(|w| w == needle);
    let Some(last) = rfind(bytes, b"mergeCells") else {
        return Vec::new();
    };
    // The opening tag is the one before the closing tag's name (a list with no cells is empty).
    let Some(open) = rfind(&bytes[..last], b"mergeCells") else {
        return Vec::new();
    };
    let from = bytes[..open].iter().rposition(|&b| b == b'<').unwrap_or(0);
    let mut reader = Reader::from_reader(&bytes[from..]);
    let mut merges = Vec::new();
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(e) | Event::Empty(e) => {
                if !matches!(e.local_name().as_ref(), "mergeCell") {
                    continue;
                }
                let Some(range) = attr(&e, "ref") else {
                    continue;
                };
                let (first, end) = range.split_once(':').unwrap_or((range.as_str(), ""));
                let (Some(col), Some(row)) = parse_ref(first) else {
                    continue;
                };
                let (Some(end_col), Some(end_row)) = parse_ref(end) else {
                    continue;
                };
                if row == 0 || col == 0 || row > SHEET_ROWS || col > SHEET_COLS {
                    continue;
                }
                let rows = end_row.min(SHEET_ROWS).saturating_sub(row) + 1;
                let cols = end_col.min(SHEET_COLS).saturating_sub(col) + 1;
                if rows * cols > 1 && merges.len() < MAX_MERGES {
                    merges.push(Merge {
                        row: row - 1,
                        col: col - 1,
                        rows,
                        cols,
                    });
                }
            }
            Event::End(e) if matches!(e.local_name().as_ref(), "mergeCells") => break,
            Event::Eof => break,
            _ => {}
        }
    }
    merges
}

impl Sheet {
    /// Columns shown (the widest row).
    pub fn columns(&self) -> usize {
        self.rows.iter().map(Vec::len).max().unwrap_or(0)
    }

    /// Width of 0-based column `col` in hundredths of a character, as the sheet sets it. `None`
    /// when the sheet says nothing about widths at all (made by a tool that leaves them to the
    /// reader), so the caller can size columns by their text.
    pub fn col_width(&self, col: usize) -> Option<u32> {
        let set = self.col_widths.get(col).copied().filter(|&w| w > 0);
        set.or_else(|| (self.default_col_width > 0).then_some(self.default_col_width))
            .or_else(|| {
                self.col_widths
                    .iter()
                    .any(|&w| w > 0)
                    .then_some(DEFAULT_COL_WIDTH)
            })
    }

    /// Height of 0-based row `row` in hundredths of a point, as the sheet sets it. `None` when
    /// the sheet sets no heights at all.
    pub fn row_height(&self, row: usize) -> Option<u32> {
        let set = self.row_heights.get(row).copied().filter(|&h| h > 0);
        set.or_else(|| (self.default_row_height > 0).then_some(self.default_row_height))
            .or_else(|| {
                self.row_heights
                    .iter()
                    .any(|&h| h > 0)
                    .then_some(DEFAULT_ROW_HEIGHT)
            })
    }

    /// How a cell is drawn.
    pub fn look(&self, cell: &Cell) -> &CellLook {
        self.looks.get(usize::from(cell.look)).unwrap_or(&PLAIN)
    }

    /// How the cell at 0-based `row` and `col` is drawn (the plain look past the cells).
    pub fn look_at(&self, row: usize, col: usize) -> &CellLook {
        self.rows
            .get(row)
            .and_then(|r| r.get(col))
            .map_or(&PLAIN, |cell| self.look(cell))
    }
}

/// An Excel size attribute ("12.75") in hundredths, capped at `max`. `None` for what isn't a
/// positive number.
fn hundredths(value: &str, max: u32) -> Option<u32> {
    let v: f64 = value.trim().parse().ok()?;
    (v.is_finite() && v > 0.).then(|| ((v * 100.).round() as u32).min(max))
}

/// A workbook's sheet names and one sheet's cells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Workbook {
    /// Names of the visible sheets, in tab order
    pub names: Vec<String>,
    /// Which of them `sheet` is
    pub index: usize,
    /// The cells of sheet `index`
    pub sheet: Sheet,
}

/// Column letters for a 0-based column index (0 → A, 26 → AA).
pub fn column_name(index: u32) -> String {
    let mut n = index + 1;
    let mut out = Vec::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        out.push(char::from(b'A' + u8::try_from(rem).unwrap_or(0)));
        n = (n - 1) / 26;
    }
    out.iter().rev().collect()
}

/// A cell reference ("B12") as 1-based (column, row); either may be missing ("B", "12").
fn parse_ref(r: &str) -> (Option<u32>, Option<u32>) {
    let r = r.trim_start_matches('$');
    let split = r
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(r.len());
    let (letters, digits) = r.split_at(split);
    let col = if letters.is_empty() || letters.len() > 3 {
        None
    } else {
        letters.bytes().try_fold(0_u32, |acc, b| {
            Some(acc * 26 + u32::from(b.to_ascii_uppercase().checked_sub(b'A')?) + 1)
        })
    };
    (col, digits.trim_start_matches('$').parse().ok())
}

/// How a cell's number is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Format {
    /// As stored
    General,
    /// Times 100 with a percent sign and this many decimals
    Percent(usize),
    /// A date and/or time of day
    Date {
        date: bool,
        time: bool,
        seconds: bool,
    },
    /// Fixed decimals, thousands separators and text around the number; the second section,
    /// when the code has one, shows negative numbers (without their minus sign)
    Number(Box<(NumberFormat, Option<NumberFormat>)>),
}

/// One section of a number format ("#,##0.00", "\"¥\"0.0", "(#,##0)").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct NumberFormat {
    /// Digits after the decimal point
    decimals: u8,
    /// Thousands separators in the whole part
    thousands: bool,
    /// Commas after the last digit, each dividing by 1000
    scale: u8,
    /// Text before and after the number
    prefix: String,
    suffix: String,
}

/// A number format without text around it.
fn plain_number(decimals: u8, thousands: bool, parens: bool) -> Format {
    let number = NumberFormat {
        decimals,
        thousands,
        ..NumberFormat::default()
    };
    let negative = parens.then(|| NumberFormat {
        prefix: "(".into(),
        suffix: ")".into(),
        ..number.clone()
    });
    Format::Number(Box::new((number, negative)))
}

/// Built-in number format ids (ECMA-376 §18.8.30, plus the East Asian date ids). The currency
/// ids (5 to 8) depend on the system's locale, so they keep only their digits.
fn builtin_format(id: u32) -> Format {
    const DATE: Format = Format::Date {
        date: true,
        time: false,
        seconds: false,
    };
    match id {
        1 => plain_number(0, false, false),
        2 => plain_number(2, false, false),
        3 => plain_number(0, true, false),
        4 => plain_number(2, true, false),
        5 | 6 | 37 | 38 => plain_number(0, true, true),
        7 | 8 | 39 | 40 => plain_number(2, true, true),
        9 => Format::Percent(0),
        10 => Format::Percent(2),
        14..=17 | 27..=31 | 36 | 50..=58 => DATE,
        22 => Format::Date {
            date: true,
            time: true,
            seconds: false,
        },
        18 | 20 | 32 | 33 => Format::Date {
            date: false,
            time: true,
            seconds: false,
        },
        19 | 21 | 34 | 35 | 45..=47 => Format::Date {
            date: false,
            time: true,
            seconds: true,
        },
        _ => Format::General,
    }
}

/// Classifies a custom format code ("yyyy-mm-dd", "0.0%", "#,##0.00").
fn classify_format(code: &str) -> Format {
    // First section only; drop quoted text, escapes, fills and [color]/[$-locale] brackets.
    let mut plain = String::new();
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c {
            ';' => break,
            '"' => {
                for q in chars.by_ref() {
                    if q == '"' {
                        break;
                    }
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            '[' => {
                let inner: String = chars.by_ref().take_while(|&b| b != ']').collect();
                // Elapsed time ([h]:mm) keeps its letter.
                if inner
                    .chars()
                    .all(|c| matches!(c.to_ascii_lowercase(), 'h' | 'm' | 's'))
                {
                    plain.push_str(&inner);
                }
            }
            c => plain.push(c.to_ascii_lowercase()),
        }
    }
    if plain.contains("general") || plain.trim() == "@" {
        return Format::General;
    }
    let has = |c: char| plain.contains(c);
    let digits = has('0') || has('#') || has('?');
    let date = has('y') || has('d') || (has('m') && !has('h') && !has('s') && !digits);
    let time = has('h') || has('s');
    if date || time {
        return Format::Date {
            date,
            time,
            seconds: has('s'),
        };
    }
    if let Some(pct) = plain.find('%') {
        let decimals = plain[..pct].rsplit_once('.').map_or(0, |(_, d)| {
            d.chars().filter(|&c| c == '0' || c == '#').count()
        });
        return Format::Percent(decimals.min(10));
    }
    // Scientific and fraction formats are shown as stored.
    if digits && !has('e') && !has('/') {
        let mut sections = split_sections(code).into_iter();
        if let Some(positive) = sections.next().and_then(number_section) {
            let negative = sections.next().and_then(number_section);
            return Format::Number(Box::new((positive, negative)));
        }
    }
    Format::General
}

/// A format code's sections (positive; negative; zero; text), split at the semicolons that
/// aren't quoted, escaped or in brackets.
fn split_sections(code: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut bracket, mut escaped) = (0, false, false, false);
    for (i, c) in code.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if !quoted => escaped = true,
            '"' => quoted = !quoted,
            '[' if !quoted => bracket = true,
            ']' if !quoted => bracket = false,
            ';' if !quoted && !bracket => {
                out.push(&code[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&code[start..]);
    out
}

/// One section of a number format: its digits and the text around them (quoted, escaped, a
/// `[$¥-804]` currency or a plain symbol). `None` for what it can't show: text between digits
/// ("000-0000"), a text section, or no digits at all.
fn number_section(section: &str) -> Option<NumberFormat> {
    let mut out = NumberFormat::default();
    let mut text = String::new();
    let (mut seen_digit, mut after_point, mut commas) = (false, false, 0_u8);
    let mut chars = section.chars();
    while let Some(c) = chars.next() {
        match c {
            '0' | '#' | '?' => {
                if !seen_digit {
                    out.prefix = std::mem::take(&mut text);
                    seen_digit = true;
                } else if !text.is_empty() {
                    return None;
                }
                if commas > 0 && !after_point {
                    out.thousands = true;
                }
                commas = 0;
                if after_point {
                    out.decimals = (out.decimals + 1).min(15);
                }
            }
            '.' if !after_point => {
                if !seen_digit {
                    out.prefix = std::mem::take(&mut text);
                    seen_digit = true;
                }
                after_point = true;
            }
            ',' if seen_digit && text.is_empty() => commas = commas.saturating_add(1),
            '"' => text.extend(chars.by_ref().take_while(|&q| q != '"')),
            '\\' => text.extend(chars.next()),
            // A space as wide as the next character, and a fill: neither is text.
            '_' | '*' => {
                chars.next();
            }
            '[' => {
                let inner: String = chars.by_ref().take_while(|&b| b != ']').collect();
                if let Some(currency) = inner.strip_prefix('$') {
                    text.push_str(currency.split('-').next().unwrap_or_default());
                }
            }
            '@' | '%' | 'E' | 'e' | '/' => return None,
            c => text.push(c),
        }
    }
    if !seen_digit {
        return None;
    }
    out.scale = commas.min(4);
    out.suffix = text;
    Some(out)
}

/// A number shown with one section of its format; `signed` puts a minus sign before a negative
/// one (the first section; a negative section has its own text instead).
fn show_number(value: f64, format: &NumberFormat, signed: bool) -> String {
    let scaled = value / 1000_f64.powi(i32::from(format.scale));
    let decimals = usize::from(format.decimals);
    let digits = format!("{:.decimals$}", scaled.abs());
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits.as_str(), ""));
    let zero = digits.bytes().all(|b| matches!(b, b'0' | b'.'));
    let mut out =
        String::with_capacity(digits.len() + format.prefix.len() + format.suffix.len() + 8);
    if signed && scaled < 0. && !zero {
        out.push('-');
    }
    out.push_str(&format.prefix);
    if format.thousands {
        let len = whole.len();
        for (i, digit) in whole.chars().enumerate() {
            if i > 0 && (len - i) % 3 == 0 {
                out.push(',');
            }
            out.push(digit);
        }
    } else {
        out.push_str(whole);
    }
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    out.push_str(&format.suffix);
    out
}

/// Most fonts, fills, borders and cell styles read from `styles.xml` (Excel's own limit is
/// 64,000 cell styles), so a corrupt list can't grow without bound.
const MAX_STYLE_ITEMS: usize = 65_536;

/// A color as a style part gives it, before the theme is known.
#[derive(Clone, Copy, Debug, PartialEq)]
enum RawColor {
    /// 0xRRGGBB
    Rgb(u32),
    /// A theme color (by Excel's index, see [`OFFICE_THEME`]) lightened or darkened by a tint
    /// (-1 to 1)
    Theme(usize, f64),
    /// The legacy palette (64 and 65 are the system's text and window colors: automatic)
    Indexed(usize),
    /// The automatic color
    Auto,
}

/// Excel's theme colors in the order its `theme` attributes count them: lt1, dk1, lt2, dk2,
/// accent1 to accent6, hlink, folHlink. Light and dark are swapped against the order the theme
/// part lists them in (dk1, lt1, dk2, lt2): `theme="1"`, the default font's color, is dk1, the
/// text color, and `theme="0"` the white background. These are the Office theme's, used for a
/// workbook without a theme part.
const OFFICE_THEME: [u32; 12] = [
    0xFFFFFF, 0x000000, 0xE7E6E6, 0x44546A, 0x4472C4, 0xED7D31, 0xA5A5A5, 0xFFC000, 0x5B9BD5,
    0x70AD47, 0x0563C1, 0x954F72,
];

/// The legacy indexed palette (ECMA-376 §18.8.27), for `indexed` colors a workbook doesn't
/// redefine.
const INDEXED: [u32; 64] = [
    0x000000, 0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF, 0x000000,
    0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF, 0x800000, 0x008000,
    0x000080, 0x808000, 0x800080, 0x008080, 0xC0C0C0, 0x808080, 0x9999FF, 0x993366, 0xFFFFCC,
    0xCCFFFF, 0x660066, 0xFF8080, 0x0066CC, 0xCCCCFF, 0x000080, 0xFF00FF, 0xFFFF00, 0x00FFFF,
    0x800080, 0x800000, 0x008080, 0x0000FF, 0x00CCFF, 0xCCFFFF, 0xCCFFCC, 0xFFFF99, 0x99CCFF,
    0xFF99CC, 0xCC99FF, 0xFFCC99, 0x3366FF, 0x33CCCC, 0x99CC00, 0xFFCC00, 0xFF9900, 0xFF6600,
    0x666699, 0x969696, 0x003366, 0x339966, 0x003300, 0x333300, 0x993300, 0x993366, 0x333399,
    0x333333,
];

/// A hex color ("FF1F497D" ARGB, or "1F497D") as 0xRRGGBB; the alpha is ignored, as Excel does.
fn hex_rgb(value: &str) -> Option<u32> {
    let value = value.trim();
    let digits = value.get(value.len().saturating_sub(6)..)?;
    u32::from_str_radix(digits, 16).ok().map(|v| v & 0xFF_FFFF)
}

/// The color a `<color>`, `<fgColor>` or `<bgColor>` element names.
fn raw_color(e: &BytesStart) -> Option<RawColor> {
    if attr(e, "auto").is_some_and(|v| v == "1" || v == "true") {
        return Some(RawColor::Auto);
    }
    if let Some(rgb) = attr(e, "rgb") {
        return hex_rgb(&rgb).map(RawColor::Rgb);
    }
    if let Some(theme) = attr(e, "theme").and_then(|v| v.parse().ok()) {
        let tint = attr(e, "tint")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|t| t.is_finite())
            .unwrap_or(0.);
        return Some(RawColor::Theme(theme, tint.clamp(-1., 1.)));
    }
    attr(e, "indexed")
        .and_then(|v| v.parse().ok())
        .map(RawColor::Indexed)
}

/// Red, green and blue (0 to 1) as hue (0 to 1), lightness and saturation.
fn to_hls(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = f64::midpoint(max, min);
    let d = max - min;
    if d <= f64::EPSILON {
        return (0., l, 0.);
    }
    let s = if l > 0.5 {
        d / (2. - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() <= f64::EPSILON {
        ((g - b) / d).rem_euclid(6.)
    } else if (max - g).abs() <= f64::EPSILON {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    (h / 6., l, s)
}

/// [`to_hls`] the other way.
fn from_hls(h: f64, l: f64, s: f64) -> (f64, f64, f64) {
    if s <= f64::EPSILON {
        return (l, l, l);
    }
    let q = if l < 0.5 { l * (1. + s) } else { l + s - l * s };
    let p = 2. * l - q;
    let channel = |t: f64| {
        let t = t.rem_euclid(1.);
        if t < 1. / 6. {
            p + (q - p) * 6. * t
        } else if t < 0.5 {
            q
        } else if t < 2. / 3. {
            p + (q - p) * (2. / 3. - t) * 6.
        } else {
            p
        }
    };
    (channel(h + 1. / 3.), channel(h), channel(h - 1. / 3.))
}

/// A color lightened (tint above 0) or darkened (below) the way Excel does: in lightness, toward
/// white or black.
fn tinted(rgb: u32, tint: f64) -> u32 {
    if tint.abs() < 1e-6 {
        return rgb;
    }
    let [_, r, g, b] = rgb.to_be_bytes();
    let unit = |v: u8| f64::from(v) / 255.;
    let (h, l, s) = to_hls(unit(r), unit(g), unit(b));
    let l = if tint < 0. {
        l * (1. + tint)
    } else {
        l * (1. - tint) + tint
    };
    let (r, g, b) = from_hls(h, l.clamp(0., 1.), s);
    let byte = |v: f64| (v * 255.).round().clamp(0., 255.) as u32;
    (byte(r) << 16) | (byte(g) << 8) | byte(b)
}

/// A color as 0xRRGGBB; `None` for the automatic one.
fn resolve_color(color: RawColor, theme: &[u32; 12], palette: &[u32]) -> Option<u32> {
    match color {
        RawColor::Rgb(rgb) => Some(rgb),
        RawColor::Theme(ix, tint) => theme.get(ix).map(|&c| tinted(c, tint)),
        RawColor::Indexed(ix) => palette.get(ix).or_else(|| INDEXED.get(ix)).copied(),
        RawColor::Auto => None,
    }
}

/// How much of a pattern fill is its foreground color (0: no fill). Patterns other than the
/// solid and gray ones (stripes, hatches) are drawn as an even mix.
fn pattern_share(pattern: &str) -> f64 {
    match pattern {
        "none" | "" => 0.,
        "solid" => 1.,
        "darkGray" => 0.75,
        "lightGray" => 0.25,
        "gray125" => 0.125,
        "gray0625" => 0.0625,
        _ => 0.5,
    }
}

/// A border side's `style` as a width in pixels and a kind; `None` for no line.
fn line_style(style: &str) -> Option<(u8, LineKind)> {
    Some(match style {
        "thin" | "hair" => (1, LineKind::Solid),
        "medium" => (2, LineKind::Solid),
        "thick" => (3, LineKind::Solid),
        "dashed" | "dashDot" | "dashDotDot" => (1, LineKind::Dashed),
        "mediumDashed" | "mediumDashDot" | "mediumDashDotDot" | "slantDashDot" => {
            (2, LineKind::Dashed)
        }
        "dotted" => (1, LineKind::Dotted),
        "double" => (3, LineKind::Double),
        _ => return None,
    })
}

/// One `<font>`: its switches (carried in a look), size and color.
#[derive(Clone, Copy, Default)]
struct FontRaw {
    look: CellLook,
    /// Hundredths of a point (0: not set)
    size: u32,
    color: Option<RawColor>,
}

/// One `<fill>`: a pattern's colors and how much of it is the foreground.
#[derive(Clone, Copy, Default)]
struct FillRaw {
    fg: Option<RawColor>,
    bg: Option<RawColor>,
    share: f64,
}

/// One `<border>`: left, right, top and bottom, each a line style and its color.
#[derive(Clone, Copy, Default)]
struct BorderRaw {
    sides: [Option<(u8, LineKind)>; 4],
    colors: [Option<RawColor>; 4],
}

/// One `cellXfs` entry: what a cell's `s` points to.
#[derive(Clone, Copy, Default)]
struct XfRaw {
    format: u32,
    font: usize,
    fill: usize,
    border: usize,
    horizontal: HAlign,
    vertical: Option<VAlign>,
    wrap: bool,
}

/// What `styles.xml` says about each cell style, read once. A style's colors and format are
/// worked out only when a cell uses it ([`Styles::style`]).
#[derive(Default)]
struct Styles {
    /// Custom number format codes by id
    custom: HashMap<u32, String>,
    fonts: Vec<FontRaw>,
    fills: Vec<FillRaw>,
    borders: Vec<BorderRaw>,
    xfs: Vec<XfRaw>,
    /// The workbook's own indexed palette, if it redefines it
    palette: Vec<u32>,
}

impl Styles {
    /// Whether a cell style in `used` has a theme color other than the first two, so the theme
    /// part is worth reading. Those two are the system's window and text colors, white and black
    /// in practically every theme, so a sheet in the default font needs no theme part.
    fn needs_theme(&self, used: &BTreeSet<usize>) -> bool {
        let themed = |c: Option<RawColor>| matches!(c, Some(RawColor::Theme(ix, _)) if ix >= 2);
        used.iter().filter_map(|&s| self.xfs.get(s)).any(|xf| {
            self.fonts.get(xf.font).is_some_and(|f| themed(f.color))
                || self
                    .fills
                    .get(xf.fill)
                    .is_some_and(|f| themed(f.fg) || themed(f.bg))
                || self
                    .borders
                    .get(xf.border)
                    .is_some_and(|b| b.colors.iter().any(|&c| themed(c)))
        })
    }

    /// Cell style `ix`'s number format and look (the theme resolving its theme colors).
    fn style(&self, ix: usize, theme: &[u32; 12]) -> (Format, CellLook) {
        let Some(xf) = self.xfs.get(ix) else {
            return (Format::General, CellLook::default());
        };
        let format = self
            .custom
            .get(&xf.format)
            .map_or_else(|| builtin_format(xf.format), |c| classify_format(c));
        let color = |c: Option<RawColor>| c.and_then(|c| resolve_color(c, theme, &self.palette));
        let mut look = CellLook {
            horizontal: xf.horizontal,
            vertical: xf.vertical,
            wrap: xf.wrap,
            ..CellLook::default()
        };
        if let Some(font) = self.fonts.get(xf.font) {
            look.bold = font.look.bold;
            look.italic = font.look.italic;
            look.underline = font.look.underline;
            look.strike = font.look.strike;
            look.color = color(font.color);
            // Relative to the normal style's font, the first.
            let normal = self.fonts.first().map_or(0, |f| f.size);
            if font.size > 0 && normal > 0 {
                look.size = (font.size * 100 / normal).clamp(50, 400) as u16;
            }
        }
        if let Some(fill) = self.fills.get(xf.fill).filter(|f| f.share > 0.)
            && let Some(fg) = color(fill.fg)
        {
            let bg = color(fill.bg).unwrap_or(0xFF_FFFF);
            look.fill = Some(if fill.share >= 1. {
                fg
            } else {
                mix(fg, bg, fill.share)
            });
        }
        if let Some(border) = self.borders.get(xf.border) {
            let line = |side: usize| {
                border.sides[side].map(|(width, kind)| Line {
                    width,
                    kind,
                    color: color(border.colors[side]),
                })
            };
            look.borders = Borders {
                left: line(0),
                right: line(1),
                top: line(2),
                bottom: line(3),
            };
        }
        (format, look)
    }
}

/// `share` of `fg` over `bg` (both 0xRRGGBB).
fn mix(fg: u32, bg: u32, share: f64) -> u32 {
    let (fg, bg) = (fg.to_be_bytes(), bg.to_be_bytes());
    let channel = |i: usize| {
        let v = f64::from(fg[i]) * share + f64::from(bg[i]) * (1. - share);
        u32::from(v.round().clamp(0., 255.) as u8)
    };
    (channel(1) << 16) | (channel(2) << 8) | channel(3)
}

/// The list in `styles.xml` being read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StyleList {
    Fonts,
    Fills,
    Borders,
    CellXfs,
    IndexedColors,
}

/// The side of a `<border>` an element is (0 left, 1 right, 2 top, 3 bottom).
fn border_side(name: &str) -> Option<usize> {
    match name {
        "left" | "start" => Some(0),
        "right" | "end" => Some(1),
        "top" => Some(2),
        "bottom" => Some(3),
        _ => None,
    }
}

/// Reads `styles.xml`: number formats, fonts, fills, borders, the cell styles that combine them,
/// and a redefined palette. Conditional formats' own fonts and fills (`<dxfs>`) are left out.
fn parse_cell_styles(part: &Part) -> Result<Styles, OfficeError> {
    let mut styles = Styles::default();
    let mut list: Option<StyleList> = None;
    // The border side whose `<color>` comes next
    let mut side: Option<usize> = None;
    let mut xml = Xml::new(part);
    while let Some(event) = xml.next()? {
        match event {
            Event::Start(e) => {
                let name = e.local_name();
                if list.is_none() {
                    list = match name.as_ref() {
                        "fonts" => Some(StyleList::Fonts),
                        "fills" => Some(StyleList::Fills),
                        "borders" => Some(StyleList::Borders),
                        "cellXfs" => Some(StyleList::CellXfs),
                        "indexedColors" => Some(StyleList::IndexedColors),
                        _ => None,
                    };
                }
                if list == Some(StyleList::Borders) {
                    side = border_side(name.as_ref()).or(side);
                }
                style_item(&mut styles, list, side, &e);
            }
            Event::Empty(e) => style_item(&mut styles, list, side, &e),
            Event::End(e) => match e.local_name().as_ref() {
                "fonts" | "fills" | "borders" | "cellXfs" | "indexedColors" => list = None,
                name if border_side(name).is_some() => side = None,
                _ => {}
            },
            _ => {}
        }
    }
    Ok(styles)
}

/// One element of `styles.xml`, inside `list` (and inside a border's `side`).
fn style_item(styles: &mut Styles, list: Option<StyleList>, side: Option<usize>, e: &BytesStart) {
    let name = e.local_name();
    let name = name.as_ref();
    let room = |len: usize| len < MAX_STYLE_ITEMS;
    match (list, name) {
        (_, "numFmt") => {
            if let (Some(id), Some(code)) = (
                attr(e, "numFmtId").and_then(|v| v.parse().ok()),
                attr(e, "formatCode"),
            ) {
                styles.custom.insert(id, code);
            }
        }
        (Some(StyleList::Fonts), "font") if room(styles.fonts.len()) => {
            styles.fonts.push(FontRaw::default());
        }
        (Some(StyleList::Fills), "fill") if room(styles.fills.len()) => {
            styles.fills.push(FillRaw::default());
        }
        (Some(StyleList::Borders), "border") if room(styles.borders.len()) => {
            styles.borders.push(BorderRaw::default());
        }
        (Some(StyleList::CellXfs), "xf") if room(styles.xfs.len()) => {
            let id = |key: &str| attr(e, key).and_then(|v| v.parse().ok()).unwrap_or(0);
            styles.xfs.push(XfRaw {
                format: attr(e, "numFmtId")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                font: id("fontId"),
                fill: id("fillId"),
                border: id("borderId"),
                ..XfRaw::default()
            });
        }
        (Some(StyleList::IndexedColors), "rgbColor") if room(styles.palette.len()) => {
            styles
                .palette
                .push(attr(e, "rgb").and_then(|v| hex_rgb(&v)).unwrap_or(0));
        }
        (Some(StyleList::Fonts), _) => {
            if let Some(font) = styles.fonts.last_mut() {
                font_item(font, name, e);
            }
        }
        (Some(StyleList::Fills), "patternFill" | "fgColor" | "bgColor" | "color") => {
            let raw = raw_color(e);
            if let Some(fill) = styles.fills.last_mut() {
                match name {
                    "patternFill" => {
                        fill.share = pattern_share(&attr(e, "patternType").unwrap_or_default());
                    }
                    "fgColor" => fill.fg = raw,
                    "bgColor" => fill.bg = raw,
                    // A gradient's first stop stands for the gradient.
                    _ if fill.fg.is_none() => {
                        fill.fg = raw;
                        fill.share = 1.;
                    }
                    _ => {}
                }
            }
        }
        (Some(StyleList::Borders), _) => {
            let Some(border) = styles.borders.last_mut() else {
                return;
            };
            if let Some(at) = border_side(name) {
                border.sides[at] = attr(e, "style").and_then(|s| line_style(&s));
            } else if name == "color"
                && let Some(at) = side
            {
                border.colors[at] = raw_color(e);
            }
        }
        (Some(StyleList::CellXfs), "alignment") => {
            if let Some(xf) = styles.xfs.last_mut() {
                alignment(xf, e);
            }
        }
        _ => {}
    }
}

/// A child of `<font>`: bold, italic, underline, strikethrough, size or color.
fn font_item(font: &mut FontRaw, name: &str, e: &BytesStart) {
    match name {
        "b" => font.look.bold = toggle(e),
        "i" => font.look.italic = toggle(e),
        "strike" => font.look.strike = toggle(e),
        "u" => font.look.underline = attr(e, "val").is_none_or(|v| v != "none"),
        "sz" => {
            font.size = attr(e, "val")
                .and_then(|v| hundredths(&v, 40_900))
                .unwrap_or(0);
        }
        "color" => font.color = raw_color(e),
        _ => {}
    }
}

/// A cell style's `<alignment>`.
fn alignment(xf: &mut XfRaw, e: &BytesStart) {
    let horizontal = attr(e, "horizontal").unwrap_or_default();
    let vertical = attr(e, "vertical").unwrap_or_default();
    xf.horizontal = match horizontal.as_str() {
        "left" | "fill" | "justify" => HAlign::Left,
        "center" | "centerContinuous" | "distributed" => HAlign::Center,
        "right" => HAlign::Right,
        _ => HAlign::General,
    };
    xf.vertical = match vertical.as_str() {
        "top" => Some(VAlign::Top),
        "center" | "justify" | "distributed" => Some(VAlign::Center),
        "bottom" => Some(VAlign::Bottom),
        _ => None,
    };
    // Justified text is wrapped text.
    xf.wrap = attr(e, "wrapText").is_some_and(|v| v == "1" || v == "true")
        || matches!(horizontal.as_str(), "justify" | "distributed")
        || matches!(vertical.as_str(), "justify" | "distributed");
}

/// The color a theme slot of a theme part's `<clrScheme>` is, by Excel's index (see
/// [`OFFICE_THEME`]).
fn theme_slot(name: &str) -> Option<usize> {
    Some(match name {
        "lt1" => 0,
        "dk1" => 1,
        "lt2" => 2,
        "dk2" => 3,
        "accent1" => 4,
        "accent2" => 5,
        "accent3" => 6,
        "accent4" => 7,
        "accent5" => 8,
        "accent6" => 9,
        "hlink" => 10,
        "folHlink" => 11,
        _ => return None,
    })
}

/// A theme part's colors (`<a:clrScheme>`) in Excel's index order; the Office theme's for those
/// it doesn't set.
fn parse_theme(part: &Part) -> [u32; 12] {
    let mut colors = OFFICE_THEME;
    let mut slot: Option<usize> = None;
    let mut xml = Xml::new(part);
    while let Ok(Some(event)) = xml.next() {
        match event {
            Event::Start(e) | Event::Empty(e) => {
                let name = e.local_name();
                if let Some(at) = theme_slot(name.as_ref()) {
                    slot = Some(at);
                    continue;
                }
                let value = match name.as_ref() {
                    "srgbClr" => attr(&e, "val"),
                    // The system's colors, as they were when the file was saved
                    "sysClr" => attr(&e, "lastClr"),
                    _ => None,
                };
                if let (Some(at), Some(rgb)) = (slot, value.and_then(|v| hex_rgb(&v))) {
                    colors[at] = rgb;
                    slot = None;
                }
            }
            Event::End(e) if e.local_name().as_ref() == "clrScheme" => break,
            _ => {}
        }
    }
    colors
}

/// The calendar date `days` after `base` (an Excel serial's day count). `None` past year 9999.
fn serial_date(base: jiff::civil::Date, days: i64) -> Option<jiff::civil::Date> {
    base.checked_add(jiff::Span::new().try_days(days).ok()?)
        .ok()
}

/// A date serial as "2024-03-15", "13:45" or both. `None` for values no date format shows.
fn format_date(
    value: f64,
    date1904: bool,
    (date, time, seconds): (bool, bool, bool),
) -> Option<String> {
    // Excel shows #### for negative dates and anything past 9999-12-31.
    if !value.is_finite() || !(0.0..2_958_466.0).contains(&value) {
        return None;
    }
    let mut days = value.floor() as i64;
    let mut secs = ((value - value.floor()) * 86_400.0).round() as i64;
    if secs >= 86_400 {
        days += 1;
        secs -= 86_400;
    }
    let mut out = String::new();
    if date {
        let (y, m, d) = if date1904 {
            let date = serial_date(jiff::civil::date(1904, 1, 1), days)?;
            (i32::from(date.year()), date.month(), date.day())
        } else if days == 60 {
            // Lotus' phantom 1900-02-29, kept by Excel
            (1900, 2, 29)
        } else if days == 0 {
            (1900, 1, 0)
        } else {
            // Serials before the phantom day count from 1899-12-31, later ones from 1899-12-30.
            let base = if days < 60 {
                jiff::civil::date(1899, 12, 31)
            } else {
                jiff::civil::date(1899, 12, 30)
            };
            let date = serial_date(base, days)?;
            (i32::from(date.year()), date.month(), date.day())
        };
        let _ = write!(out, "{y:04}-{m:02}-{d:02}");
    }
    if time {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(out, "{:02}:{:02}", secs / 3600, secs / 60 % 60);
        if seconds {
            let _ = write!(out, ":{:02}", secs % 60);
        }
    }
    Some(out)
}

/// A stored number shown with its cell's format.
fn format_number(raw: &str, format: &Format, date1904: bool) -> String {
    let Ok(value) = raw.trim().parse::<f64>() else {
        return raw.to_owned();
    };
    match format {
        Format::Percent(decimals) => format!("{:.*}%", *decimals, value * 100.0),
        Format::Date {
            date,
            time,
            seconds,
        } => {
            format_date(value, date1904, (*date, *time, *seconds)).unwrap_or_else(|| raw.to_owned())
        }
        Format::Number(sections) if value.is_finite() => match &**sections {
            (_, Some(negative)) if value < 0. => show_number(-value, negative, false),
            (positive, _) => show_number(value, positive, true),
        },
        Format::General | Format::Number(_) => raw.to_owned(),
    }
}

/// A cell as stored.
enum RawValue {
    Number(String),
    Shared(usize),
    Text(String),
    /// No value, only a style (kept when the style draws a border or a fill)
    Empty,
}

struct RawCell {
    row: u32,
    col: u32,
    value: RawValue,
    style: usize,
}

/// Cells of a sheet part in the first [`SHEET_ROWS`] × [`SHEET_COLS`].
#[expect(clippy::too_many_lines, reason = "one pass over the sheet XML")]
fn parse_sheet(part: &Part, sheet: &mut Sheet) -> Result<Vec<RawCell>, OfficeError> {
    struct Pending {
        row: u32,
        col: u32,
        kind: Option<String>,
        style: usize,
        value: String,
        inline: String,
    }
    let mut cells = Vec::new();
    let mut row = 0_u32;
    let mut col = 0_u32;
    let mut cell: Option<Pending> = None;
    let (mut in_v, mut in_is, mut in_t) = (false, false, false);
    let mut skip = 0_usize;
    let mut xml = Xml::new(part);
    // A cell without a value is kept only when it has a style: its border or fill may show
    // (which `read_workbook` finds out, once it has read the styles).
    let finish = |cell: Pending, cells: &mut Vec<RawCell>| {
        let value = match cell.kind.as_deref() {
            Some("s") => match cell.value.trim().parse() {
                Ok(ix) => RawValue::Shared(ix),
                Err(_) => RawValue::Empty,
            },
            Some("inlineStr") => RawValue::Text(cell.inline),
            Some("b") => RawValue::Text(
                if cell.value.trim() == "1" {
                    "TRUE"
                } else {
                    "FALSE"
                }
                .to_owned(),
            ),
            Some("str" | "e") => RawValue::Text(cell.value),
            Some("d") => RawValue::Text(cell.value.trim_end_matches("T00:00:00").to_owned()),
            _ if cell.value.trim().is_empty() => RawValue::Empty,
            _ => RawValue::Number(cell.value),
        };
        let value = match value {
            RawValue::Text(t) if t.is_empty() => RawValue::Empty,
            value => value,
        };
        if matches!(value, RawValue::Empty) && cell.style == 0 {
            return;
        }
        cells.push(RawCell {
            row: cell.row,
            col: cell.col,
            value,
            style: cell.style,
        });
    };
    while let Some(event) = xml.next()? {
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    "dimension" => {
                        if let Some(r) = attr(e, "ref") {
                            let last = r.rsplit(':').next().unwrap_or(&r);
                            sheet.total_rows = parse_ref(last).1;
                        }
                    }
                    "sheetView" => {
                        if attr(e, "showGridLines").is_some_and(|v| v == "0" || v == "false") {
                            sheet.no_gridlines = true;
                        }
                    }
                    "sheetFormatPr" => {
                        sheet.default_col_width = attr(e, "defaultColWidth")
                            .and_then(|w| hundredths(&w, MAX_COL_WIDTH))
                            .unwrap_or(0);
                        sheet.default_row_height = attr(e, "defaultRowHeight")
                            .and_then(|h| hundredths(&h, MAX_ROW_HEIGHT))
                            .unwrap_or(0);
                    }
                    // `<col min="2" max="4" width="12.7"/>`: one entry for a run of columns.
                    "col" => {
                        let first = attr(e, "min").and_then(|v| v.parse::<u32>().ok());
                        let last = attr(e, "max").and_then(|v| v.parse::<u32>().ok());
                        if let (Some(first), Some(width)) = (
                            first.filter(|&c| c >= 1),
                            attr(e, "width").and_then(|w| hundredths(&w, MAX_COL_WIDTH)),
                        ) {
                            let last = last.unwrap_or(first).min(SHEET_COLS);
                            if sheet.col_widths.len() < last as usize {
                                sheet.col_widths.resize(last as usize, 0);
                            }
                            for c in first..=last {
                                sheet.col_widths[c as usize - 1] = width;
                            }
                        }
                    }
                    "row" => {
                        row = attr(e, "r").and_then(|r| r.parse().ok()).unwrap_or(row + 1);
                        col = 0;
                        if row > SHEET_ROWS {
                            sheet.more_rows = true;
                            break;
                        }
                        if let Some(height) =
                            attr(e, "ht").and_then(|h| hundredths(&h, MAX_ROW_HEIGHT))
                            && row >= 1
                        {
                            if sheet.row_heights.len() < row as usize {
                                sheet.row_heights.resize(row as usize, 0);
                            }
                            sheet.row_heights[row as usize - 1] = height;
                        }
                    }
                    "c" => {
                        let (c, r) = attr(e, "r").map_or((None, None), |r| parse_ref(&r));
                        col = c.unwrap_or(col + 1);
                        let at_row = r.unwrap_or(row);
                        if col > SHEET_COLS {
                            sheet.more_cols = true;
                            cell = None;
                        } else if at_row <= SHEET_ROWS && at_row > 0 {
                            let pending = Pending {
                                row: at_row,
                                col,
                                kind: attr(e, "t"),
                                style: attr(e, "s").and_then(|s| s.parse().ok()).unwrap_or(0),
                                value: String::new(),
                                inline: String::new(),
                            };
                            if empty {
                                finish(pending, &mut cells);
                            } else {
                                cell = Some(pending);
                            }
                        }
                    }
                    "v" if !empty => in_v = cell.is_some(),
                    "is" if !empty => in_is = cell.is_some(),
                    "t" if in_is && !empty => in_t = true,
                    "rPh" if !empty => skip = 1,
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "v" => in_v = false,
                "is" => in_is = false,
                "t" => in_t = false,
                "c" => {
                    if let Some(pending) = cell.take() {
                        finish(pending, &mut cells);
                    }
                }
                "sheetData" => break,
                _ => {}
            },
            _ => {
                if let Some(pending) = cell.as_mut()
                    && (in_v || in_t)
                    && let Some(text) = event_text(&event)
                {
                    let target = if in_t {
                        &mut pending.inline
                    } else {
                        &mut pending.value
                    };
                    push_capped(target, &text, MAX_CELL);
                }
            }
        }
    }
    Ok(cells)
}

/// The shared strings with the given indices.
fn parse_shared_strings(
    part: &Part,
    wanted: &BTreeSet<usize>,
) -> Result<HashMap<usize, String>, OfficeError> {
    let mut found = HashMap::new();
    let Some(&last) = wanted.last() else {
        return Ok(found);
    };
    let mut ix = 0_usize;
    let mut current: Option<String> = None;
    let mut in_t = false;
    let mut skip = 0_usize;
    let mut xml = Xml::new(part);
    while let Some(event) = xml.next()? {
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) => match e.local_name().as_ref() {
                "si" => current = Some(String::new()),
                "t" => in_t = current.is_some(),
                "rPh" => skip = 1,
                _ => {}
            },
            Event::Empty(e) if e.local_name().as_ref() == "si" => {
                ix += 1;
            }
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "si" => {
                    if let Some(text) = current.take()
                        && wanted.contains(&ix)
                    {
                        found.insert(ix, text);
                    }
                    if ix >= last {
                        break;
                    }
                    ix += 1;
                }
                _ => {}
            },
            _ if in_t => {
                if let (Some(current), Some(text)) = (current.as_mut(), event_text(&event)) {
                    push_capped(current, &text, MAX_CELL);
                }
            }
            _ => {}
        }
    }
    Ok(found)
}

/// One sheet entry of `workbook.xml`.
struct SheetRef {
    name: String,
    rel: String,
    hidden: bool,
}

/// Reads a workbook's sheet names and the cells of visible sheet `index` (the first if out of
/// range).
#[expect(
    clippy::too_many_lines,
    reason = "One pass: sheet list, the sheet's cells, then only the styles and shared strings it uses"
)]
pub fn read_workbook(reader: impl Read + Seek, index: usize) -> Result<Workbook, OfficeError> {
    let mut pkg = Package::open(reader)?;
    let main = pkg.main_part("xl/workbook.xml")?;
    let part = pkg.read(&main, MAX_META)?.ok_or(OfficeError::Malformed)?;
    let mut sheet_refs = Vec::new();
    let mut date1904 = false;
    let mut xml = Xml::new(&part);
    while let Some(event) = xml.next()? {
        let (Event::Start(e) | Event::Empty(e)) = event else {
            continue;
        };
        match e.local_name().as_ref() {
            "sheet" => {
                if let (Some(name), Some(rel)) = (attr(&e, "name"), attr(&e, "id")) {
                    let hidden = attr(&e, "state").is_some_and(|s| s != "visible");
                    sheet_refs.push(SheetRef { name, rel, hidden });
                }
            }
            "workbookPr" => {
                date1904 = attr(&e, "date1904").is_some_and(|v| v == "1" || v == "true");
            }
            _ => {}
        }
    }
    if sheet_refs.iter().any(|s| !s.hidden) {
        sheet_refs.retain(|s| !s.hidden);
    }
    let mut book = Workbook {
        names: sheet_refs.iter().map(|s| s.name.clone()).collect(),
        index: index.min(sheet_refs.len().saturating_sub(1)),
        sheet: Sheet::default(),
    };
    let Some(sheet_ref) = sheet_refs.get(book.index) else {
        return Ok(book);
    };
    let rels = pkg.rels(&main)?;
    let Some(target) = rels.iter().find(|r| r.id == sheet_ref.rel) else {
        return Ok(book);
    };
    let target = target.target.clone();
    let Some(part) = pkg.read(&target, MAX_PART)? else {
        return Ok(book);
    };
    let mut sheet = Sheet {
        truncated: part.truncated,
        ..Sheet::default()
    };
    let cells = parse_sheet(&part, &mut sheet)?;
    sheet.merges = parse_merges(&part.bytes);
    drop(part);
    let styles = match rel_of(&rels, "/styles") {
        Some(styles) => pkg
            .read(&styles, MAX_STYLES)?
            .and_then(|part| parse_cell_styles(&part).ok())
            .unwrap_or_default(),
        None => Styles::default(),
    };
    // The theme part only matters to the cells' theme colors; one that can't be read leaves
    // Office's.
    let used: BTreeSet<usize> = cells.iter().map(|c| c.style).collect();
    let theme = if styles.needs_theme(&used)
        && let Some(target) = rel_of(&rels, "/theme")
        && let Ok(Some(part)) = pkg.read(&target, MAX_STYLES)
    {
        parse_theme(&part)
    } else {
        OFFICE_THEME
    };
    let wanted: BTreeSet<usize> = cells
        .iter()
        .filter_map(|c| match c.value {
            RawValue::Shared(ix) => Some(ix),
            _ => None,
        })
        .collect();
    let mut shared = HashMap::new();
    if !wanted.is_empty()
        && let Some(sst) = rel_of(&rels, "/sharedStrings")
        && let Some(part) = pkg.read(&sst, MAX_PART)?
    {
        sheet.truncated |= part.truncated;
        shared = parse_shared_strings(&part, &wanted)?;
    }
    // Each style the cells use is worked out once, and its look kept once (0: the plain look).
    let mut looks = vec![CellLook::default()];
    let mut worked_out: HashMap<usize, (Format, u16)> = HashMap::new();
    // Dense grid up to the last used row and column.
    let mut grid: BTreeMap<u32, BTreeMap<u32, Cell>> = BTreeMap::new();
    for cell in cells {
        let (format, look_ix) = worked_out.entry(cell.style).or_insert_with(|| {
            let (format, look) = styles.style(cell.style, &theme);
            let ix = if look == CellLook::default() {
                0
            } else {
                looks.push(look);
                u16::try_from(looks.len() - 1).unwrap_or(0)
            };
            (format, ix)
        });
        let look_ix = *look_ix;
        let look = looks.get(usize::from(look_ix)).copied().unwrap_or_default();
        let (text, numeric) = match cell.value {
            RawValue::Number(raw) => (format_number(&raw, format, date1904), true),
            RawValue::Shared(ix) => (shared.get(&ix).cloned().unwrap_or_default(), false),
            RawValue::Text(text) => (text, false),
            RawValue::Empty => (String::new(), false),
        };
        // Wrapped text keeps its line breaks.
        let text = if look.wrap {
            text.replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\t', " ")
        } else {
            text.replace(['\r', '\n', '\t'], " ")
        };
        if text.is_empty() && !look.marks_empty() {
            continue;
        }
        let cell_at = grid.entry(cell.row).or_default();
        cell_at.insert(
            cell.col,
            Cell {
                text,
                numeric,
                look: look_ix,
            },
        );
    }
    if looks.len() > 1 {
        sheet.looks = looks;
    }
    let last_row = grid.keys().next_back().copied().unwrap_or(0);
    let last_col = grid
        .values()
        .filter_map(|r| r.keys().next_back().copied())
        .max()
        .unwrap_or(0);
    let width = usize::try_from(last_col).unwrap_or(0);
    sheet.rows = (1..=last_row)
        .map(|r| {
            let mut row = vec![Cell::default(); width];
            if let Some(cells) = grid.remove(&r) {
                for (c, cell) in cells {
                    if let Some(slot) = usize::try_from(c - 1).ok().and_then(|c| row.get_mut(c)) {
                        *slot = cell;
                    }
                }
            }
            row
        })
        .collect();
    sheet.row_heights.resize(sheet.rows.len(), 0);
    // A merge reaches no further than the cells there are to draw.
    let shown = (
        u32::try_from(sheet.rows.len()).unwrap_or(0),
        u32::try_from(width).unwrap_or(0),
    );
    sheet.merges.retain_mut(|m| {
        if m.row >= shown.0 || m.col >= shown.1 {
            return false;
        }
        m.rows = m.rows.min(shown.0 - m.row);
        m.cols = m.cols.min(shown.1 - m.col);
        m.rows * m.cols > 1
    });
    book.sheet = sheet;
    Ok(book)
}

// ───────────────────────── Presentations ─────────────────────────

/// One slide's text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Slide {
    /// The title placeholder's text (empty without one)
    pub title: String,
    /// Other text paragraphs with their indent level (0 outermost)
    pub lines: Vec<(u8, String)>,
}

/// What a presentation preview shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presentation {
    /// Slides in show order (at most [`MAX_SLIDES`])
    pub slides: Vec<Slide>,
    /// Slides in the presentation
    pub count: usize,
    /// The embedded thumbnail (usually a JPEG of the first slide)
    pub thumbnail: Option<Vec<u8>>,
    /// Some slides or text weren't read (caps)
    pub truncated: bool,
}

/// Text of one slide part.
fn parse_slide(part: &Part) -> Result<(Slide, bool), OfficeError> {
    struct Shape {
        title: bool,
        paras: Vec<(u8, String)>,
    }
    let mut slide = Slide::default();
    let mut shape: Option<Shape> = None;
    let mut paragraph: Option<(u8, String)> = None;
    let mut in_t = false;
    let mut skip = 0_usize;
    let mut full = false;
    let mut xml = Xml::new(part);
    let mut add = |slide: &mut Slide, lines: Vec<(u8, String)>, title: bool| {
        if title && slide.title.is_empty() {
            let text: Vec<String> = lines.into_iter().map(|(_, t)| t).collect();
            slide.title = text.join(" ").replace('\n', " ");
            return;
        }
        for line in lines {
            if slide.lines.len() >= MAX_SLIDE_LINES {
                full = true;
                return;
            }
            slide.lines.push(line);
        }
    };
    while let Some(event) = xml.next()? {
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    "sp" if !empty => {
                        shape = Some(Shape {
                            title: false,
                            paras: Vec::new(),
                        });
                    }
                    "ph" => {
                        if let Some(shape) = shape.as_mut() {
                            shape.title =
                                matches!(attr(e, "type").as_deref(), Some("title" | "ctrTitle"));
                        }
                    }
                    "p" if !empty => paragraph = Some((0, String::new())),
                    "pPr" => {
                        if let Some(paragraph) = paragraph.as_mut() {
                            paragraph.0 = attr(e, "lvl")
                                .and_then(|l| l.parse::<u8>().ok())
                                .unwrap_or(0)
                                .min(8);
                        }
                    }
                    "t" if !empty => in_t = paragraph.is_some(),
                    "br" => {
                        if let Some(paragraph) = paragraph.as_mut() {
                            paragraph.1.push('\n');
                        }
                    }
                    "Fallback" if !empty => skip = 1,
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "p" => {
                    if let Some((level, text)) = paragraph.take() {
                        let text = text.trim().to_owned();
                        if !text.is_empty() {
                            match shape.as_mut() {
                                Some(shape) => shape.paras.push((level, text)),
                                None => add(&mut slide, vec![(level, text)], false),
                            }
                        }
                    }
                }
                "sp" => {
                    if let Some(shape) = shape.take() {
                        add(&mut slide, shape.paras, shape.title);
                    }
                }
                _ => {}
            },
            _ if in_t => {
                if let (Some(paragraph), Some(text)) = (paragraph.as_mut(), event_text(&event)) {
                    push_capped(&mut paragraph.1, &text, MAX_CELL * 4);
                }
            }
            _ => {}
        }
    }
    Ok((slide, full))
}

/// Reads a presentation's slide text (in show order) and its embedded thumbnail.
pub fn read_presentation(reader: impl Read + Seek) -> Result<Presentation, OfficeError> {
    let mut pkg = Package::open(reader)?;
    let root = pkg.rels("")?;
    let main = rel_of(&root, "/officeDocument").unwrap_or_else(|| "ppt/presentation.xml".into());
    let thumb = rel_of(&root, "/thumbnail").unwrap_or_else(|| "docProps/thumbnail.jpeg".into());
    let thumbnail = pkg
        .read(&thumb, MAX_THUMBNAIL)?
        .filter(|p| !p.truncated)
        .map(|p| p.bytes);
    let part = pkg.read(&main, MAX_META)?.ok_or(OfficeError::Malformed)?;
    let mut ids = Vec::new();
    let mut xml = Xml::new(&part);
    while let Some(event) = xml.next()? {
        if let Event::Start(e) | Event::Empty(e) = event
            && e.local_name().as_ref() == "sldId"
            && let Some(rel) = rel_attr(&e)
        {
            ids.push(rel);
        }
    }
    let rels = pkg.rels(&main)?;
    let mut deck = Presentation {
        count: ids.len(),
        thumbnail,
        truncated: part.truncated || ids.len() > MAX_SLIDES,
        ..Presentation::default()
    };
    let mut budget = MAX_SLIDES_TOTAL;
    for id in ids.iter().take(MAX_SLIDES) {
        let Some(target) = rels.iter().find(|r| r.id == *id) else {
            deck.slides.push(Slide::default());
            continue;
        };
        let target = target.target.clone();
        let Some(part) = pkg.read(&target, MAX_SLIDE.min(budget))? else {
            deck.slides.push(Slide::default());
            continue;
        };
        budget = budget.saturating_sub(part.bytes.len() as u64);
        let (slide, full) = parse_slide(&part)?;
        deck.truncated |= full || part.truncated;
        deck.slides.push(slide);
        if budget == 0 {
            deck.truncated = true;
            break;
        }
    }
    Ok(deck)
}

/// The relationship id of a `<p:sldId id="256" r:id="rId2"/>` (the `id` attribute with a prefix).
fn rel_attr(e: &BytesStart) -> Option<String> {
    let mut attrs = e.attributes();
    attrs.with_checks(false);
    attrs
        .flatten()
        .find(|a| a.key.local_name().as_ref() == "id" && a.key.prefix().is_some())
        .and_then(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(Cow::into_owned)
        })
}

// ───────────────────────── Text search ─────────────────────────

/// Decompressed bytes a quick text search reads from one package, over all its parts.
const SEARCH_BUDGET: u64 = 64 * 1024 * 1024;
/// Decompressed bytes a quick text search reads from one part; any search, for one tag or run of
/// text, which is held in memory (a cell holds 32,767 characters).
const SEARCH_PART: u64 = 16 * 1024 * 1024;
/// Bytes a line of text grows to before it is checked in pieces.
const SEARCH_LINE: usize = 64 * 1024;
/// XML events between two polls of the stop check.
const STOP_EVERY: u32 = 2048;

/// Which elements of one kind of part hold searchable text.
struct TextSpec {
    /// The element whose text is one line: a paragraph, a shared string, a cell
    line: &'static str,
    /// Elements holding text
    text: &'static [&'static str],
    /// Empty elements that stand for a space (tabs, line breaks)
    space: &'static [&'static str],
    /// Subtrees skipped (phonetic guides, fallback copies of the same text)
    skip: &'static [&'static str],
    /// Lines whose text isn't text: a cell holding a shared-string index
    shared_index: bool,
}

/// Paragraphs of WordprocessingML (and DrawingML text boxes inside it).
const WORD_TEXT: TextSpec = TextSpec {
    line: "p",
    text: &["t"],
    space: &["tab", "br", "cr"],
    skip: &["Fallback"],
    shared_index: false,
};
/// Paragraphs of a slide.
const SLIDE_TEXT: TextSpec = TextSpec {
    line: "p",
    text: &["t"],
    space: &["br", "tab"],
    skip: &["Fallback"],
    shared_index: false,
};
/// Entries of the shared string table.
const SHARED_TEXT: TextSpec = TextSpec {
    line: "si",
    text: &["t"],
    space: &[],
    skip: &["rPh"],
    shared_index: false,
};
/// Cell values and inline strings of a sheet.
const CELL_TEXT: TextSpec = TextSpec {
    line: "c",
    text: &["v", "t"],
    space: &[],
    skip: &["rPh", "f"],
    shared_index: true,
};

/// What a search of a document's text came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Searched<T> {
    /// What the search was for.
    Found(T),
    /// All of the text was read, without it.
    Nothing,
    /// It ended before the text did, as it was told to or at the cap of a quick search.
    Cut,
    /// Some of the text can't be read; it isn't in the rest.
    Broken,
}

impl<T> Searched<T> {
    /// What was found.
    pub fn line(self) -> Option<T> {
        match self {
            Self::Found(line) => Some(line),
            Self::Nothing | Self::Cut | Self::Broken => None,
        }
    }
}

/// Searches the text of an Office Open XML file: a document's paragraphs and table cells (and
/// its headers, footers and notes), a workbook's shared strings and the values of every sheet,
/// a presentation's slides in show order. `found` gets each line until it returns `Some`;
/// `stop` is polled while reading and ends the search.
///
/// Parts are streamed, never held whole. A quick search decompresses each part and all of them
/// together only up to a cap; a `whole` one reads them to their end. Either way a zip bomb costs a
/// bounded amount of memory, and no more time than the file's own size can unpack to: parts that
/// share their compressed bytes, which make a small file unpack without end, end the search.
pub fn search_text<T>(
    mut reader: impl Read + Seek,
    kind: OfficeKind,
    whole: bool,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Result<Searched<T>, OfficeError> {
    let len = reader.seek(SeekFrom::End(0))?;
    let mut pkg = Package::open_any_size(reader)?;
    let parts: Vec<(String, &TextSpec)> = match kind {
        OfficeKind::Document => {
            let main = pkg.main_part("word/document.xml")?;
            let rels = pkg.rels(&main)?;
            let extra = rels.iter().filter(|r| {
                ["/header", "/footer", "/footnotes", "/endnotes"]
                    .iter()
                    .any(|k| r.kind.ends_with(k))
            });
            std::iter::once(main.clone())
                .chain(extra.map(|r| r.target.clone()))
                .map(|p| (p, &WORD_TEXT))
                .collect()
        }
        OfficeKind::Workbook => {
            let main = pkg.main_part("xl/workbook.xml")?;
            let rels = pkg.rels(&main)?;
            // Most text lives in the shared strings, so they go first.
            let shared = rel_of(&rels, "/sharedStrings").map(|p| (p, &SHARED_TEXT));
            let sheets = rels
                .iter()
                .filter(|r| r.kind.ends_with("/worksheet"))
                .map(|r| (r.target.clone(), &CELL_TEXT));
            shared.into_iter().chain(sheets).collect()
        }
        OfficeKind::Presentation => {
            let main = pkg.main_part("ppt/presentation.xml")?;
            let part = pkg.read(&main, MAX_META)?.ok_or(OfficeError::Malformed)?;
            let mut ids = Vec::new();
            let mut xml = Xml::new(&part);
            while let Some(event) = xml.next()? {
                if let Event::Start(e) | Event::Empty(e) = event
                    && e.local_name().as_ref() == "sldId"
                    && let Some(rel) = rel_attr(&e)
                {
                    ids.push(rel);
                }
            }
            let rels = pkg.rels(&main)?;
            ids.iter()
                .filter_map(|id| rels.iter().find(|r| r.id == *id))
                .map(|r| (r.target.clone(), &SLIDE_TEXT))
                .collect()
        }
    };
    let mut budget = SEARCH_BUDGET;
    let mut broken = false;
    let mut cut = false;
    // The parts of a file lie one after another in it: together they take no more than it has.
    let mut packed = 0_u64;
    let mut read = BTreeSet::new();
    for (part, spec) in parts {
        if stop() || (!whole && budget == 0) {
            return Ok(Searched::Cut);
        }
        let Some(ix) = pkg.find(&part).filter(|ix| read.insert(*ix)) else {
            continue;
        };
        let Ok(file) = pkg.zip.by_index(ix) else {
            broken = true;
            continue;
        };
        packed = packed.saturating_add(file.compressed_size());
        if packed > len {
            return Ok(Searched::Broken);
        }
        let cap = budget.min(SEARCH_PART);
        let mut limited = file.take(cap);
        let searched = scan_text(&mut limited, spec, whole, stop, found);
        let at_cap = limited.limit() == 0;
        if !whole {
            budget -= cap - limited.limit();
        }
        match searched {
            Searched::Found(hit) => return Ok(Searched::Found(hit)),
            Searched::Cut => return Ok(Searched::Cut),
            // The rest is past the cap: there to be read by a search of the whole.
            _ if at_cap && !whole => cut = true,
            Searched::Broken => broken = true,
            Searched::Nothing => {}
        }
    }
    Ok(if cut {
        Searched::Cut
    } else if broken {
        Searched::Broken
    } else {
        Searched::Nothing
    })
}

/// Streams one part's lines of text to `found`. A syntax error ends the part, as does the limit
/// of `src`: that is for all of it, or when `whole`, for each tag and run of text.
fn scan_text<T>(
    src: &mut io::Take<impl Read>,
    spec: &TextSpec,
    whole: bool,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Searched<T> {
    let mut reader = Reader::from_reader(io::BufReader::new(src));
    let mut buf = Vec::new();
    let mut line = String::new();
    // Paragraphs nest (a text box inside a paragraph): the inner one is its own line.
    let mut line_depth = 0_usize;
    let mut text_depth = 0_usize;
    let mut skip = 0_usize;
    let mut shared_index = false;
    let mut events = 0_u32;
    // Text longer than the limit: the parser takes where it ends for the end of the part.
    let mut too_long = false;
    let broken = loop {
        buf.clear();
        if whole {
            too_long |= reader.get_ref().get_ref().limit() == 0;
            reader.get_mut().get_mut().set_limit(SEARCH_PART);
        }
        let event = match reader.read_event_into(&mut buf) {
            Ok(Event::Eof) => break too_long,
            Err(_) => break true,
            Ok(event) => event,
        };
        events = events.wrapping_add(1);
        if events.is_multiple_of(STOP_EVERY) && stop() {
            return Searched::Cut;
        }
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if spec.skip.contains(&name) {
                    skip = 1;
                } else if name == spec.line {
                    if let Some(hit) = flush_line(&mut line, found) {
                        return Searched::Found(hit);
                    }
                    line_depth += 1;
                    shared_index = spec.shared_index && attr(e, "t").as_deref() == Some("s");
                } else if spec.text.contains(&name) {
                    text_depth += 1;
                }
            }
            Event::Empty(e) => {
                if line_depth > 0 && spec.space.contains(&e.local_name().as_ref()) {
                    line.push(' ');
                }
            }
            Event::End(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if name == spec.line {
                    if let Some(hit) = flush_line(&mut line, found) {
                        return Searched::Found(hit);
                    }
                    line_depth = line_depth.saturating_sub(1);
                    shared_index = false;
                } else if spec.text.contains(&name) {
                    text_depth = text_depth.saturating_sub(1);
                }
            }
            _ if line_depth > 0 && text_depth > 0 && !shared_index => {
                if let Some(text) = event_text(&event) {
                    line.push_str(&text);
                    if line.len() > SEARCH_LINE {
                        // A huge paragraph: check it so far, keep a tail for a match across the cut.
                        if let Some(hit) = found(&line) {
                            return Searched::Found(hit);
                        }
                        let mut cut = line.len() - 1024;
                        while !line.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        line.drain(..cut);
                    }
                }
            }
            _ => {}
        }
    };
    match flush_line(&mut line, found) {
        Some(hit) => Searched::Found(hit),
        None if broken => Searched::Broken,
        None => Searched::Nothing,
    }
}

/// Hands a finished line to `found` and clears it.
fn flush_line<T>(line: &mut String, found: &mut dyn FnMut(&str) -> Option<T>) -> Option<T> {
    let hit = if line.trim().is_empty() {
        None
    } else {
        found(line)
    };
    line.clear();
    hit
}

// ───────────────────────── Test fixtures ─────────────────────────

/// Builds small Office packages for tests (no binary fixtures in the repository).
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::expect_used,
    reason = "test fixtures: a broken fixture should stop the test"
)]
pub mod fixtures {
    use std::fmt::Write as _;
    use std::io::{Cursor, Write as _};

    use zip::write::SimpleFileOptions;

    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

    /// A zip with these parts (deflated).
    pub fn package(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in parts {
            zip.start_file(*name, options).expect("start part");
            zip.write_all(bytes).expect("write part");
        }
        zip.finish().expect("finish zip").into_inner()
    }

    fn rels(items: &[(&str, &str, &str)]) -> String {
        let mut out = format!(r#"<?xml version="1.0"?><Relationships xmlns="{PKG_REL}">"#);
        for (id, kind, target) in items {
            let _ = write!(
                out,
                r#"<Relationship Id="{id}" Type="{REL}/{kind}" Target="{target}"/>"#
            );
        }
        out.push_str("</Relationships>");
        out
    }

    /// A `.docx` whose `<w:body>` holds `body`, with Heading1–3 styles (style ids "h1"–"h3", as
    /// localized Word names them by number) and a "ListBullet" style.
    pub fn docx(body: &str) -> Vec<u8> {
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="{W}" xmlns:r="{REL}"><w:body>{body}<w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:body></w:document>"#
        );
        let mut styles = format!(r#"<?xml version="1.0"?><w:styles xmlns:w="{W}">"#);
        for n in 1..=3 {
            let _ = write!(
                styles,
                r#"<w:style w:type="paragraph" w:styleId="h{n}"><w:name w:val="heading {n}"/><w:basedOn w:val="Normal"/><w:pPr><w:outlineLvl w:val="{}"/></w:pPr></w:style>"#,
                n - 1
            );
        }
        styles.push_str(
            r#"<w:style w:type="paragraph" w:styleId="ListBullet"><w:name w:val="List Bullet"/><w:pPr><w:numPr><w:numId w:val="3"/></w:numPr></w:pPr></w:style><w:style w:type="character" w:styleId="h9"><w:name w:val="heading 9 Char"/></w:style></w:styles>"#,
        );
        package(&[
            (
                "_rels/.rels",
                rels(&[("rId1", "officeDocument", "word/document.xml")]).as_bytes(),
            ),
            (
                "word/_rels/document.xml.rels",
                rels(&[("rId1", "styles", "styles.xml")]).as_bytes(),
            ),
            ("word/document.xml", doc.as_bytes()),
            ("word/styles.xml", styles.as_bytes()),
        ])
    }

    /// An `.xlsx` with these sheets (name, `<sheetData>` contents), shared strings and extra
    /// `styles.xml` content (`<numFmts>` and `<cellXfs>`).
    pub fn xlsx(sheets: &[(&str, &str)], shared: &[&str], styles: &str) -> Vec<u8> {
        xlsx_with(sheets, shared, styles, "")
    }

    /// [`xlsx`] with `before_data` (`<sheetFormatPr>`, `<cols>`) ahead of every `<sheetData>`.
    pub fn xlsx_with(
        sheets: &[(&str, &str)],
        shared: &[&str],
        styles: &str,
        before_data: &str,
    ) -> Vec<u8> {
        xlsx_around(sheets, shared, styles, (before_data, ""))
    }

    /// [`xlsx_with`], and `after_data` (`<mergeCells>`) after every `</sheetData>`.
    pub fn xlsx_around(
        sheets: &[(&str, &str)],
        shared: &[&str],
        styles: &str,
        (before_data, after_data): (&str, &str),
    ) -> Vec<u8> {
        const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
        let mut book = format!(
            r#"<?xml version="1.0"?><workbook xmlns="{S}" xmlns:r="{REL}"><workbookPr/><sheets>"#
        );
        let mut book_rels = vec![
            ("rIdS".to_owned(), "styles", "styles.xml".to_owned()),
            (
                "rIdT".to_owned(),
                "sharedStrings",
                "sharedStrings.xml".to_owned(),
            ),
        ];
        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        for (i, (name, data)) in sheets.iter().enumerate() {
            let n = i + 1;
            let _ = write!(
                book,
                r#"<sheet name="{name}" sheetId="{n}" r:id="rId{n}"/>"#
            );
            book_rels.push((
                format!("rId{n}"),
                "worksheet",
                format!("worksheets/sheet{n}.xml"),
            ));
            parts.push((
                format!("xl/worksheets/sheet{n}.xml"),
                format!(
                    r#"<?xml version="1.0"?><worksheet xmlns="{S}">{before_data}<sheetData>{data}</sheetData>{after_data}</worksheet>"#
                )
                .into_bytes(),
            ));
        }
        book.push_str("</sheets></workbook>");
        let mut sst = format!(r#"<?xml version="1.0"?><sst xmlns="{S}">"#);
        for s in shared {
            let _ = write!(sst, "<si><t>{s}</t></si>");
        }
        sst.push_str("</sst>");
        let styles =
            format!(r#"<?xml version="1.0"?><styleSheet xmlns="{S}">{styles}</styleSheet>"#);
        let book_rels: Vec<(&str, &str, &str)> = book_rels
            .iter()
            .map(|(id, kind, target)| (id.as_str(), *kind, target.as_str()))
            .collect();
        let root = rels(&[("rId1", "officeDocument", "xl/workbook.xml")]);
        let book_rels = rels(&book_rels);
        let mut all: Vec<(&str, &[u8])> = vec![
            ("_rels/.rels", root.as_bytes()),
            ("xl/workbook.xml", book.as_bytes()),
            ("xl/_rels/workbook.xml.rels", book_rels.as_bytes()),
            ("xl/sharedStrings.xml", sst.as_bytes()),
            ("xl/styles.xml", styles.as_bytes()),
        ];
        all.extend(parts.iter().map(|(n, b)| (n.as_str(), b.as_slice())));
        package(&all)
    }

    /// A `.pptx` whose slides each have a title and these bullet lines, listed in
    /// `presentation.xml` in reverse part order (so show order differs from file names), with
    /// an optional thumbnail.
    pub fn pptx(slides: &[(&str, &[&str])], thumbnail: Option<&[u8]>) -> Vec<u8> {
        const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
        const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
        let count = slides.len();
        let mut pres = format!(
            r#"<?xml version="1.0"?><p:presentation xmlns:p="{P}" xmlns:r="{REL}"><p:sldIdLst>"#
        );
        let mut pres_rels = Vec::new();
        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        for (i, (title, lines)) in slides.iter().enumerate() {
            // Slide i is stored as part number count - i.
            let file = count - i;
            let _ = write!(pres, r#"<p:sldId id="{}" r:id="rId{file}"/>"#, 256 + i);
            pres_rels.push((format!("rId{file}"), format!("slides/slide{file}.xml")));
            let mut body = String::new();
            for line in *lines {
                let (level, text) = line.strip_prefix("  ").map_or((0, *line), |rest| (1, rest));
                let _ = write!(
                    body,
                    r#"<a:p><a:pPr lvl="{level}"/><a:r><a:t>{text}</a:t></a:r></a:p>"#
                );
            }
            parts.push((
                format!("ppt/slides/slide{file}.xml"),
                format!(
                    r#"<?xml version="1.0"?><p:sld xmlns:p="{P}" xmlns:a="{A}"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:txBody>{body}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
                )
                .into_bytes(),
            ));
        }
        pres.push_str("</p:sldIdLst></p:presentation>");
        let pres_rels: Vec<(&str, &str, &str)> = pres_rels
            .iter()
            .map(|(id, target)| (id.as_str(), "slide", target.as_str()))
            .collect();
        let pres_rels = rels(&pres_rels);
        let root = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="{PKG_REL}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="ppt/presentation.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail" Target="docProps/thumbnail.jpeg"/></Relationships>"#
        );
        let mut all: Vec<(&str, &[u8])> = vec![
            ("_rels/.rels", root.as_bytes()),
            ("ppt/presentation.xml", pres.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
        ];
        if let Some(thumb) = thumbnail {
            all.push(("docProps/thumbnail.jpeg", thumb));
        }
        all.extend(parts.iter().map(|(n, b)| (n.as_str(), b.as_slice())));
        package(&all)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn doc(body: &str) -> Document {
        read_document(Cursor::new(fixtures::docx(body))).unwrap()
    }

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    fn para(style: &str, runs: &str) -> String {
        format!(r#"<w:p><w:pPr><w:pStyle w:val="{style}"/></w:pPr>{runs}</w:p>"#)
    }

    fn run(text: &str) -> String {
        format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
    }

    #[test]
    fn office_kinds_by_extension() {
        assert_eq!(office_kind("Report.DOCX"), Some(OfficeKind::Document));
        assert_eq!(office_kind("a.xlsm"), Some(OfficeKind::Workbook));
        assert_eq!(office_kind("deck.ppsx"), Some(OfficeKind::Presentation));
        // The binary formats are deliberately not parsed.
        assert_eq!(office_kind("old.doc"), None);
        assert_eq!(office_kind("old.xls"), None);
        assert_eq!(office_kind("old.ppt"), None);
        assert_eq!(office_kind("docx"), None);
    }

    #[test]
    fn document_headings_runs_and_lists() {
        let body = [
            para("h1", &run("Title")),
            para("h2", &run("Sub")),
            r#"<w:p><w:r><w:t>plain </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r><w:r><w:rPr><w:i/><w:b w:val="0"/></w:rPr><w:t> it&amp;al</w:t></w:r></w:p>"#.to_owned(),
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="7"/></w:numPr></w:pPr><w:r><w:t>nested</w:t></w:r></w:p>"#.to_owned(),
            para("ListBullet", &run("styled bullet")),
            r#"<w:p><w:pPr><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>outline</w:t></w:r></w:p>"#.to_owned(),
            para("Heading3", &run("by id")),
        ]
        .concat();
        let doc = doc(&body);
        assert!(!doc.truncated);
        let b = &doc.blocks;
        assert!(matches!(&b[0], Block::Heading { level: 1, spans } if text(spans) == "Title"));
        assert!(matches!(&b[1], Block::Heading { level: 2, .. }));
        let Block::Paragraph(spans) = &b[2] else {
            panic!("paragraph expected, got {:?}", b[2]);
        };
        assert_eq!(
            spans,
            &[
                Span {
                    text: "plain ".into(),
                    bold: false,
                    italic: false
                },
                Span {
                    text: "bold".into(),
                    bold: true,
                    italic: false
                },
                Span {
                    text: " it&al".into(),
                    bold: false,
                    italic: true
                },
            ]
        );
        assert!(matches!(&b[3], Block::ListItem { depth: 1, spans } if text(spans) == "nested"));
        assert!(matches!(&b[4], Block::ListItem { depth: 0, .. }));
        assert!(matches!(&b[5], Block::Heading { level: 3, .. }));
        // Without a style entry, the built-in id still reads as a heading.
        assert!(matches!(&b[6], Block::Heading { level: 3, .. }));
    }

    #[test]
    fn document_text_resolves_references_cdata_and_cjk() {
        let p = |runs: &str| format!("<w:p>{runs}</w:p>");
        let body = [
            p(&run(
                "a &lt;b&gt; &quot;c&quot; &apos;d&apos; &#x41;&#66; &#x4E2D;&#25991;",
            )),
            p(&run("中文 テキスト 한국어")),
            p("<w:r><w:t><![CDATA[x < y & z]]></w:t></w:r>"),
            // DTD entities are never expanded: an unknown one is dropped.
            p(&run("before &custom; after")),
        ]
        .concat();
        let doc = doc(&body);
        let texts: Vec<String> = doc
            .blocks
            .iter()
            .map(|b| match b {
                Block::Paragraph(spans) => text(spans),
                other => panic!("paragraph expected, got {other:?}"),
            })
            .collect();
        assert_eq!(
            texts,
            [
                "a <b> \"c\" 'd' AB 中文",
                "中文 テキスト 한국어",
                "x < y & z",
                "before  after",
            ]
        );
    }

    #[test]
    fn invalid_utf8_in_a_complete_part_is_malformed() {
        let mut xml = b"<w:document><w:body><w:p><w:r><w:t>bad ".to_vec();
        xml.extend_from_slice(&[0xFF, 0xFE]);
        xml.extend_from_slice(b"</w:t></w:r></w:p></w:body></w:document>");
        let part = Part {
            bytes: xml,
            truncated: false,
        };
        assert!(matches!(
            parse_document(&part, &HashMap::new()),
            Err(OfficeError::Malformed)
        ));
    }

    #[test]
    fn a_cap_inside_a_multibyte_character_ends_the_part() {
        let xml = "<w:document><w:body><w:p><w:r><w:t>first</w:t></w:r></w:p><w:p><w:r><w:t>中文";
        // Cut after the first byte of the last character.
        let cut = xml.len() - "文".len() + 1;
        let part = Part {
            bytes: xml.as_bytes()[..cut].to_vec(),
            truncated: true,
        };
        let doc = parse_document(&part, &HashMap::new()).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(&doc.blocks[0], Block::Paragraph(spans) if text(spans) == "first"));
    }

    #[test]
    fn document_tables_breaks_and_images() {
        let cell = |t: &str| format!("<w:tc><w:p>{}</w:p></w:tc>", run(t));
        let body = [
            format!(
                "<w:tbl><w:tr>{}{}</w:tr><w:tr>{}<w:tc><w:p>{}</w:p><w:p>{}</w:p></w:tc></w:tr></w:tbl>",
                cell("a"),
                cell("b"),
                cell("c"),
                run("d1"),
                run("d2")
            ),
            format!(
                r#"<w:p>{}<w:r><w:br w:type="page"/></w:r>{}</w:p>"#,
                run("before"),
                run("after")
            ),
            // The drawing's text box text is skipped, and the drawing shows as an image.
            r#"<w:p><w:r><w:drawing><wp:inline xmlns:wp="x"><w:txbxContent><w:p><w:r><w:t>hidden</w:t></w:r></w:p></w:txbxContent></wp:inline></w:drawing></w:r></w:p>"#.to_owned(),
            r"<w:p/><w:p/><w:p/>".to_owned(),
            r"<w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>new page</w:t><w:tab/><w:t>x</w:t></w:r></w:p>".to_owned(),
            r"<w:p/>".to_owned(),
        ]
        .concat();
        let doc = doc(&body);
        let b = &doc.blocks;
        assert_eq!(
            b[0],
            Block::Table(vec![
                vec!["a".into(), "b".into()],
                vec!["c".into(), "d1\nd2".into()]
            ])
        );
        assert!(matches!(&b[1], Block::Paragraph(s) if text(s) == "before"));
        assert_eq!(b[2], Block::PageBreak);
        assert!(matches!(&b[3], Block::Paragraph(s) if text(s) == "after"));
        assert_eq!(b[4], Block::Image);
        // Three blank paragraphs collapse to one; trailing blanks go.
        assert_eq!(b[5], Block::Paragraph(Vec::new()));
        assert_eq!(b[6], Block::PageBreak);
        assert!(matches!(&b[7], Block::Paragraph(s) if text(s) == "new page    x"));
        assert_eq!(b.len(), 8);
    }

    #[test]
    fn long_documents_are_truncated() {
        let body = para("Normal", &run("line")).repeat(MAX_BLOCKS + 10);
        let doc = doc(&body);
        assert_eq!(doc.blocks.len(), MAX_BLOCKS);
        assert!(doc.truncated);
    }

    #[test]
    fn broken_and_protected_files_are_reported() {
        // Not a zip
        assert!(matches!(
            read_document(Cursor::new(b"hello world".to_vec())),
            Err(OfficeError::Malformed)
        ));
        // Encrypted OOXML is an OLE compound file.
        let mut ole = OLE_MAGIC.to_vec();
        ole.resize(4096, 0);
        assert!(matches!(
            read_workbook(Cursor::new(ole), 0),
            Err(OfficeError::Protected)
        ));
        // Broken XML in a complete part
        let bad = fixtures::package(&[("word/document.xml", b"<w:document><w:body><w:p></w:x>")]);
        assert!(matches!(
            read_document(Cursor::new(bad)),
            Err(OfficeError::Malformed)
        ));
        // A zip without the main part
        let empty = fixtures::package(&[("other.txt", b"x")]);
        assert!(matches!(
            read_presentation(Cursor::new(empty)),
            Err(OfficeError::Malformed)
        ));
    }

    #[test]
    fn zip_bombs_stop_at_the_cap() {
        // 16 MB of text inside a few dozen KB: reading stops at the cap and the preview says
        // it's truncated.
        let mut huge = br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>start</w:t></w:r></w:p><w:p><w:r><w:t>"#.to_vec();
        huge.resize(16 * 1024 * 1024, b'a');
        let bomb = fixtures::package(&[("word/document.xml", &huge)]);
        assert!(bomb.len() < 1024 * 1024);
        let doc = read_document(Cursor::new(bomb)).unwrap();
        assert!(doc.truncated);
        assert!(matches!(&doc.blocks[0], Block::Paragraph(s) if text(s) == "start"));
    }

    #[test]
    fn workbook_names_and_strings_are_unescaped() {
        let data = r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="inlineStr"><is><t>&#x4E2D;&amp;文</t></is></c></row>"#;
        let bytes = fixtures::xlsx(&[("R&amp;D &#x4E2D;文", data)], &["売上 &lt;合計&gt;"], "");
        let book = read_workbook(Cursor::new(bytes), 0).unwrap();
        assert_eq!(book.names, ["R&D 中文"]);
        let row: Vec<&str> = book.sheet.rows[0].iter().map(|c| c.text.as_str()).collect();
        assert_eq!(row, ["売上 <合計>", "中&文"]);
    }

    #[test]
    fn workbook_cells_and_formats() {
        let styles = r#"<numFmts><numFmt numFmtId="164" formatCode="yyyy/mm/dd"/><numFmt numFmtId="165" formatCode="0.0%"/><numFmt numFmtId="166" formatCode="&quot;$&quot;#,##0.00"/><numFmt numFmtId="167" formatCode="[h]:mm:ss"/></numFmts><cellStyleXfs><xf numFmtId="14"/></cellStyleXfs><cellXfs><xf numFmtId="0"/><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="166"/><xf numFmtId="9"/><xf numFmtId="14"/><xf numFmtId="22"/><xf numFmtId="167"/></cellXfs>"#;
        let data = r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="inlineStr"><is><t>inline</t></is></c></row><row r="2"><c r="A2" s="1"><v>45366</v></c><c r="B2" s="2"><v>0.125</v></c><c r="C2" s="3"><v>1234.5</v></c><c r="D2" s="4"><v>0.5</v></c></row><row r="4"><c r="A4" s="5"><v>60</v></c><c r="B4" s="6"><v>45366.5</v></c><c r="C4" s="7"><v>0.75</v></c><c r="D4" t="b"><v>1</v></c><c r="E4" t="e"><v>#DIV/0!</v></c><c r="F4" t="s"><v>1</v></c></row>"#;
        let bytes = fixtures::xlsx(
            &[
                ("First", data),
                ("Second", r#"<row r="1"><c r="B1"><v>7</v></c></row>"#),
            ],
            &["hello", "x&lt;y"],
            styles,
        );
        let book = read_workbook(Cursor::new(bytes.clone()), 0).unwrap();
        assert_eq!(book.names, ["First", "Second"]);
        let rows: Vec<Vec<&str>> = book
            .sheet
            .rows
            .iter()
            .map(|r| r.iter().map(|c| c.text.as_str()).collect())
            .collect();
        assert_eq!(
            rows,
            [
                vec!["hello", "", "inline", "", "", ""],
                vec!["2024-03-15", "12.5%", "$1,234.50", "50%", "", ""],
                vec![""; 6],
                vec![
                    "1900-02-29",
                    "2024-03-15 12:00",
                    "18:00:00",
                    "TRUE",
                    "#DIV/0!",
                    "x<y"
                ],
            ]
        );
        assert!(book.sheet.rows[1][2].numeric);
        assert!(!book.sheet.rows[0][0].numeric);
        assert!(!book.sheet.more_rows && !book.sheet.more_cols);
        let second = read_workbook(Cursor::new(bytes), 1).unwrap();
        assert_eq!(second.index, 1);
        assert_eq!(
            second.sheet.rows,
            [vec![
                Cell::default(),
                Cell {
                    text: "7".into(),
                    numeric: true,
                    look: 0
                }
            ]]
        );
    }

    /// #1402: the widths and heights a sheet sets reach the preview, with the default for the rest.
    #[test]
    fn workbook_column_widths_and_row_heights() {
        let before = r#"<sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="1" width="4.5" customWidth="1"/><col min="3" max="4" width="20" customWidth="1"/><col min="9000" max="9100" width="50"/></cols>"#;
        let data = r#"<row r="1" ht="30" customHeight="1"><c r="A1"><v>1</v></c><c r="E1"><v>2</v></c></row><row r="2"><c r="A2"><v>3</v></c></row><row r="3" ht="12.75"><c r="A3"><v>4</v></c></row>"#;
        let bytes = fixtures::xlsx_with(&[("S", data)], &[], "", before);
        let sheet = read_workbook(Cursor::new(bytes), 0).unwrap().sheet;
        assert_eq!(sheet.columns(), 5);
        assert_eq!(sheet.col_width(0), Some(450));
        // Not set: the default column
        assert_eq!(sheet.col_width(1), Some(DEFAULT_COL_WIDTH));
        assert_eq!(sheet.col_width(2), Some(2000));
        assert_eq!(sheet.col_width(3), Some(2000));
        assert_eq!(sheet.col_width(4), Some(DEFAULT_COL_WIDTH));
        // A run far past the columns shown is cut, not stored
        assert!(sheet.col_widths.len() <= SHEET_COLS as usize);
        assert_eq!(sheet.row_heights, [3000, 0, 1275]);
        assert_eq!(sheet.row_height(0), Some(3000));
        // Not set: `defaultRowHeight`
        assert_eq!(sheet.row_height(1), Some(1500));
        assert_eq!(sheet.row_height(2), Some(1275));
    }

    /// #1402: merged ranges are read from the list that follows the cells, cut to the cells
    /// shown; one cell, or one outside them, isn't a merge.
    #[test]
    fn workbook_merged_cells() {
        let data = r#"<row r="1"><c r="A1" t="inlineStr"><is><t>Title</t></is></c></row><row r="2"><c r="A2"><v>1</v></c><c r="D2"><v>2</v></c></row><row r="3"><c r="A3"><v>3</v></c></row>"#;
        let merges = r#"<mergeCells count="5"><mergeCell ref="A1:C1"/><mergeCell ref="B2:B3"/><mergeCell ref="C2:C2"/><mergeCell ref="D3:F9"/><mergeCell ref="AZ1:BA2"/></mergeCells>"#;
        let bytes = fixtures::xlsx_around(&[("S", data)], &[], "", ("", merges));
        let sheet = read_workbook(Cursor::new(bytes), 0).unwrap().sheet;
        let merge = |row, col, rows, cols| Merge {
            row,
            col,
            rows,
            cols,
        };
        // D3:F9 is cut to the last row and column with cells (3 × 4): one cell is no merge.
        assert_eq!(sheet.merges, [merge(0, 0, 1, 3), merge(1, 1, 2, 1)]);
        assert_eq!(sheet.rows.len(), 3);
        assert_eq!(sheet.columns(), 4);
        let none = fixtures::xlsx(&[("S", data)], &[], "");
        assert!(
            read_workbook(Cursor::new(none), 0)
                .unwrap()
                .sheet
                .merges
                .is_empty()
        );
    }

    #[test]
    fn a_sheet_without_sizes_leaves_them_to_the_reader() {
        let data = r#"<row r="1"><c r="A1"><v>1</v></c></row>"#;
        let sheet = read_workbook(Cursor::new(fixtures::xlsx(&[("S", data)], &[], "")), 0)
            .unwrap()
            .sheet;
        assert_eq!(sheet.col_width(0), None);
        assert_eq!(sheet.row_height(0), None);
        // A default column width alone is a width for every column.
        let bytes = fixtures::xlsx_with(
            &[("S", data)],
            &[],
            "",
            r#"<sheetFormatPr defaultColWidth="12.5" defaultRowHeight="18"/>"#,
        );
        let sheet = read_workbook(Cursor::new(bytes), 0).unwrap().sheet;
        assert_eq!(sheet.col_width(7), Some(1250));
        assert_eq!(sheet.row_height(0), Some(1800));
        // Nonsense sizes are ignored or capped.
        let bytes = fixtures::xlsx_with(
            &[("S", r#"<row r="1" ht="-3"><c r="A1"><v>1</v></c></row>"#)],
            &[],
            "",
            r#"<cols><col min="1" max="1" width="99999"/><col min="2" max="2" width="x"/></cols>"#,
        );
        let sheet = read_workbook(Cursor::new(bytes), 0).unwrap().sheet;
        assert_eq!(sheet.col_width(0), Some(MAX_COL_WIDTH));
        assert_eq!(sheet.row_height(0), None);
    }

    #[test]
    fn bold_cells_follow_their_font() {
        let styles = r#"<fonts><font><sz val="11"/></font><font><b/></font><font><b val="0"/></font></fonts><cellXfs><xf numFmtId="0" fontId="0"/><xf numFmtId="0" fontId="1"/><xf numFmtId="0" fontId="2"/></cellXfs>"#;
        let data = r#"<row r="1"><c r="A1" s="0"><v>1</v></c><c r="B1" s="1"><v>2</v></c><c r="C1" s="2"><v>3</v></c><c r="D1"><v>4</v></c></row>"#;
        let bytes = fixtures::xlsx(&[("S", data)], &[], styles);
        let sheet = read_workbook(Cursor::new(bytes), 0).unwrap().sheet;
        let bold: Vec<bool> = sheet.rows[0].iter().map(|c| sheet.look(c).bold).collect();
        assert_eq!(bold, [false, true, false, false]);
    }

    /// The `styles.xml` of the look tests: fonts, fills, borders and the cell styles combining
    /// them (index: what it shows).
    const LOOK_STYLES: &str = concat!(
        r#"<numFmts count="3"><numFmt numFmtId="164" formatCode="&quot;¥&quot;#,##0.00"/><numFmt numFmtId="165" formatCode="[$€-2] #,##0.0;(#,##0.0)"/><numFmt numFmtId="166" formatCode="0.000"/></numFmts>"#,
        r#"<fonts count="5"><font><sz val="11"/><color theme="1"/><name val="Calibri"/></font>"#,
        r#"<font><i/><u/><strike/><sz val="22"/><color rgb="FFFF0000"/></font>"#,
        r#"<font><color theme="4" tint="0.5"/></font><font><color indexed="10"/></font><font><color indexed="64"/></font></fonts>"#,
        r#"<fills count="4"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill>"#,
        r#"<fill><patternFill patternType="solid"><fgColor theme="0" tint="-0.1499984740745262"/><bgColor indexed="64"/></patternFill></fill>"#,
        r#"<fill><patternFill patternType="solid"><fgColor rgb="FFFFFF00"/></patternFill></fill></fills>"#,
        r#"<borders count="3"><border><left/><right/><top/><bottom/><diagonal/></border>"#,
        r#"<border><left style="thin"><color indexed="64"/></left><right style="medium"><color rgb="FF0000FF"/></right><top style="dashed"><color auto="1"/></top><bottom style="double"><color theme="4"/></bottom><diagonal style="thick"><color rgb="FF00FF00"/></diagonal></border>"#,
        r#"<border><left style="dotted"/><right/><top style="hair"/><bottom style="thick"/></border></borders>"#,
        r#"<cellStyleXfs count="1"><xf numFmtId="0" fontId="1" fillId="3" borderId="1"/></cellStyleXfs>"#,
        r#"<cellXfs count="9"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/>"#,
        r#"<xf numFmtId="0" fontId="0" fillId="0" borderId="1" applyBorder="1"/>"#,
        r#"<xf numFmtId="0" fontId="1" fillId="2" borderId="2"/>"#,
        r#"<xf numFmtId="0" fontId="2" fillId="3" borderId="0"><alignment horizontal="center" vertical="top" wrapText="1"/></xf>"#,
        r#"<xf numFmtId="164" fontId="3" fillId="0" borderId="0"><alignment horizontal="right" vertical="center"/></xf>"#,
        r#"<xf numFmtId="165" fontId="4" fillId="0" borderId="0"><alignment horizontal="centerContinuous"/></xf>"#,
        r#"<xf numFmtId="166" fontId="0" fillId="1" borderId="0"><alignment horizontal="justify"/></xf>"#,
        r#"<xf numFmtId="4" fontId="0" fillId="0" borderId="0"/>"#,
        r#"<xf numFmtId="3" fontId="0" fillId="0" borderId="0"/></cellXfs>"#,
        r#"<dxfs count="1"><dxf><font><b/><color rgb="FF9C0006"/></font><fill><patternFill><bgColor rgb="FFFFC7CE"/></patternFill></fill><border><left style="thick"/></border></dxf></dxfs>"#,
    );

    fn look_sheet(data: &str) -> Sheet {
        let bytes = fixtures::xlsx(&[("S", data)], &[], LOOK_STYLES);
        read_workbook(Cursor::new(bytes), 0).unwrap().sheet
    }

    /// #1402: borders by side, with their kinds, widths and colors; Excel's automatic color and
    /// the system text color (indexed 64) are automatic. Conditional formats don't count.
    #[test]
    fn borders_by_side() {
        let sheet = look_sheet(
            r#"<row r="1"><c r="A1" s="1" t="inlineStr"><is><t>box</t></is></c><c r="B1" s="2"><v>1</v></c></row>"#,
        );
        let line = |width, kind, color| Some(Line { width, kind, color });
        assert_eq!(
            sheet.look_at(0, 0).borders,
            Borders {
                left: line(1, LineKind::Solid, None),
                right: line(2, LineKind::Solid, Some(0x0000FF)),
                top: line(1, LineKind::Dashed, None),
                // Theme 4 is accent1.
                bottom: line(3, LineKind::Double, Some(0x4472C4)),
            }
        );
        assert_eq!(
            sheet.look_at(0, 1).borders,
            Borders {
                left: line(1, LineKind::Dotted, None),
                right: None,
                top: line(1, LineKind::Solid, None),
                bottom: line(3, LineKind::Solid, None),
            }
        );
        // The cell style list's own, and the conditional format's, aren't a cell's.
        assert_eq!(sheet.look_at(5, 5).borders, Borders::default());
        assert_eq!(
            Line::heavier(
                line(1, LineKind::Solid, None),
                line(2, LineKind::Dashed, None)
            ),
            line(2, LineKind::Dashed, None)
        );
        assert_eq!(
            Line::heavier(None, line(1, LineKind::Solid, Some(1))),
            line(1, LineKind::Solid, Some(1))
        );
    }

    /// #1402: solid fills by rgb and by theme color and tint; the gray125 pattern every
    /// workbook lists second names no color, so it draws nothing. Font colors by rgb, theme and
    /// tint, and the indexed palette.
    #[test]
    fn fills_and_font_colors() {
        let sheet = look_sheet(
            r#"<row r="1"><c r="A1" s="2"><v>1</v></c><c r="B1" s="3"><v>2</v></c><c r="C1" s="4"><v>3</v></c><c r="D1" s="5"><v>4</v></c><c r="E1" s="6"><v>5</v></c><c r="F1"><v>6</v></c></row>"#,
        );
        // White (lt1, theme 0) darkened by 15%
        assert_eq!(sheet.look_at(0, 0).fill, Some(0xD9D9D9));
        assert_eq!(sheet.look_at(0, 1).fill, Some(0xFFFF00));
        assert_eq!(sheet.look_at(0, 2).fill, None);
        assert_eq!(sheet.look_at(0, 4).fill, None);
        // Patterns mix their colors.
        assert_eq!(mix(0x000000, 0xFFFFFF, 0.5), 0x808080);
        assert_eq!(mix(0xFF0000, 0x0000FF, 1.), 0xFF0000);
        // Font colors: rgb, theme 1 (dk1, black), indexed 10 (red), indexed 64 (automatic)
        assert_eq!(sheet.look_at(0, 0).color, Some(0xFF0000));
        assert_eq!(sheet.look_at(0, 2).color, Some(0xFF0000));
        assert_eq!(sheet.look_at(0, 3).color, None);
        assert_eq!(sheet.look_at(0, 4).color, Some(0x000000));
        // A cell without a style has the first cell style's look.
        assert_eq!(sheet.look_at(0, 5).color, Some(0x000000));
        // Accent1 (4472C4) lightened by half
        let light = sheet.look_at(0, 1).color.unwrap();
        let [_, r, g, b] = light.to_be_bytes();
        assert!(r > 0x90 && g > 0xB0 && b > 0xD8 && b > r, "{light:06X}");
        assert_eq!(tinted(0x000000, 0.5), 0x808080);
        assert_eq!(tinted(0xFFFFFF, -0.5), 0x808080);
        assert_eq!(tinted(0x4472C4, 0.), 0x4472C4);
    }

    /// #1402: italic, underline, strikethrough and size against the normal font; alignment and
    /// wrapping, which keeps a cell's line breaks.
    #[test]
    fn fonts_and_alignment() {
        let sheet = look_sheet(
            r#"<row r="1"><c r="A1" s="2" t="inlineStr"><is><t>big</t></is></c><c r="B1" s="3" t="inlineStr"><is><t>two&#10;lines</t></is></c><c r="C1" s="4"><v>1</v></c><c r="D1" s="5"><v>1</v></c><c r="E1" s="6" t="inlineStr"><is><t>a&#10;b</t></is></c><c r="F1" t="inlineStr"><is><t>one&#10;line</t></is></c></row>"#,
        );
        let big = sheet.look_at(0, 0);
        assert!(big.italic && big.underline && big.strike && !big.bold);
        assert_eq!(big.size, 200);
        assert_eq!(sheet.look_at(0, 2).size, 100);
        let wrapped = sheet.look_at(0, 1);
        assert_eq!(wrapped.horizontal, HAlign::Center);
        assert_eq!(wrapped.vertical, Some(VAlign::Top));
        assert!(wrapped.wrap);
        assert_eq!(sheet.rows[0][1].text, "two\nlines");
        assert_eq!(
            (sheet.look_at(0, 2).horizontal, sheet.look_at(0, 2).vertical),
            (HAlign::Right, Some(VAlign::Center))
        );
        assert_eq!(sheet.look_at(0, 3).horizontal, HAlign::Center);
        assert_eq!(sheet.look_at(0, 3).vertical, None);
        // Justified text wraps.
        assert!(sheet.look_at(0, 4).wrap);
        assert_eq!(sheet.look_at(0, 4).horizontal, HAlign::Left);
        assert_eq!(sheet.rows[0][4].text, "a\nb");
        // Not wrapped: one line.
        assert_eq!(sheet.rows[0][5].text, "one line");
        assert_eq!(sheet.look_at(0, 5).horizontal, HAlign::General);
    }

    /// #1402: thousands separators, fixed decimals, currency symbols in quotes and brackets, and
    /// a negative section in parentheses.
    #[test]
    fn number_formats() {
        let sheet = look_sheet(
            r#"<row r="1"><c r="A1" s="4"><v>1234567.891</v></c><c r="B1" s="5"><v>-1234.56</v></c><c r="C1" s="5"><v>98.76</v></c><c r="D1" s="6"><v>3.14159</v></c><c r="E1" s="7"><v>-1234.5</v></c><c r="F1" s="8"><v>999999.5</v></c><c r="G1" s="7"><v>-0.001</v></c></row>"#,
        );
        let texts: Vec<&str> = sheet.rows[0].iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "¥1,234,567.89",
                "(1,234.6)",
                "€ 98.8",
                "3.142",
                "-1,234.50",
                "1,000,000",
                "0.00"
            ]
        );
        assert!(sheet.rows[0].iter().all(|c| c.numeric));
        let number = |code: &str, value: &str| format_number(value, &classify_format(code), false);
        assert_eq!(number("#,##0", "1234"), "1,234");
        assert_eq!(number("#,##0", "-999"), "-999");
        assert_eq!(number("0.0", "2"), "2.0");
        assert_eq!(number("#,##0.00_);[Red](#,##0.00)", "-5"), "(5.00)");
        assert_eq!(number("#,##0,\"K\"", "1234567"), "1,235K");
        assert_eq!(number("\"days\" 0", "5"), "days 5");
        assert_eq!(number("$#,##0.00", "-1234.5"), "-$1,234.50");
        // Text between the digits, a fraction or a text section: shown as stored.
        assert_eq!(number("000-0000", "1234567"), "1234567");
        assert_eq!(number("# ?/?", "1.5"), "1.5");
        assert_eq!(number("@", "12"), "12");
    }

    /// #1402: an empty cell with a border or a fill is kept (a form's empty box), one with only
    /// a font isn't, and the sheet's rows reach the last kept cell.
    #[test]
    fn styled_empty_cells_are_kept() {
        let sheet = look_sheet(
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1" s="1"/><c r="C1" s="5"/></row><row r="3"><c r="A3" s="3"><v></v></c><c r="D3" s="1" t="s"><v></v></c></row><row r="4"><c r="A4" s="0"/></row>"#,
        );
        assert_eq!(sheet.rows.len(), 3);
        assert_eq!(sheet.columns(), 4);
        assert!(sheet.rows[0][1].text.is_empty());
        assert!(sheet.look_at(0, 1).borders.left.is_some());
        // Font only: dropped, so it has the plain look.
        assert_eq!(sheet.look_at(0, 2), &CellLook::default());
        assert_eq!(sheet.look_at(2, 0).fill, Some(0xFFFF00));
        assert!(sheet.look_at(2, 3).borders.bottom.is_some());
    }

    /// #1402: a sheet that hides Excel's gridlines says so; a plain one draws them, and its
    /// cells have the plain look.
    #[test]
    fn gridlines_can_be_hidden() {
        let data = r#"<row r="1"><c r="A1"><v>1</v></c></row>"#;
        let bytes = fixtures::xlsx_with(
            &[("S", data)],
            &[],
            "",
            r#"<sheetViews><sheetView showGridLines="0" tabSelected="1" workbookViewId="0"/></sheetViews>"#,
        );
        let sheet = read_workbook(Cursor::new(bytes), 0).unwrap().sheet;
        assert!(sheet.no_gridlines);
        let sheet = read_workbook(Cursor::new(fixtures::xlsx(&[("S", data)], &[], "")), 0)
            .unwrap()
            .sheet;
        assert!(!sheet.no_gridlines);
        assert!(sheet.looks.is_empty());
        assert_eq!(sheet.look(&sheet.rows[0][0]), &CellLook::default());
    }

    /// #1402: theme colors come from the workbook's theme part, in Excel's order (light and dark
    /// swapped against the part's).
    #[test]
    fn theme_colors_follow_the_theme_part() {
        let theme = r#"<?xml version="1.0"?><a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:themeElements><a:clrScheme name="Mine"><a:dk1><a:sysClr val="windowText" lastClr="111111"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FEFEFE"/></a:lt1><a:dk2><a:srgbClr val="1F497D"/></a:dk2><a:lt2><a:srgbClr val="EEECE1"/></a:lt2><a:accent1><a:srgbClr val="4F81BD"/></a:accent1></a:clrScheme><a:fontScheme name="x"><a:majorFont><a:latin typeface="Cambria"/></a:majorFont></a:fontScheme><a:fmtScheme name="x"><a:fillStyleLst><a:solidFill><a:srgbClr val="ABCDEF"/></a:solidFill></a:fillStyleLst></a:fmtScheme></a:themeElements></a:theme>"#;
        let colors = parse_theme(&Part {
            bytes: theme.as_bytes().to_vec(),
            truncated: false,
        });
        assert_eq!(colors[0], 0xFEFEFE);
        assert_eq!(colors[1], 0x111111);
        assert_eq!(colors[2], 0xEEECE1);
        assert_eq!(colors[3], 0x1F497D);
        assert_eq!(colors[4], 0x4F81BD);
        // Not in the part: the Office theme's
        assert_eq!(colors[5], OFFICE_THEME[5]);
        // The part is read only for cells whose colors need more than white and black.
        let styles = parse_cell_styles(&Part {
            bytes: format!("<styleSheet>{LOOK_STYLES}</styleSheet>").into_bytes(),
            truncated: false,
        })
        .unwrap();
        assert!(!styles.needs_theme(&BTreeSet::from([0, 2, 99])));
        assert!(styles.needs_theme(&BTreeSet::from([0, 1])));
        assert!(styles.needs_theme(&BTreeSet::from([3])));
    }

    #[test]
    fn large_sheets_show_the_top_left() {
        let mut data = String::new();
        for r in 1..=SHEET_ROWS + 5 {
            let _ = write!(
                data,
                r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="AZ{r}"><v>1</v></c></row>"#
            );
        }
        let book = read_workbook(Cursor::new(fixtures::xlsx(&[("S", &data)], &[], "")), 0).unwrap();
        assert_eq!(book.sheet.rows.len(), SHEET_ROWS as usize);
        assert_eq!(book.sheet.columns(), 1);
        assert!(book.sheet.more_rows);
        assert!(book.sheet.more_cols);
    }

    #[test]
    fn column_names_and_refs() {
        assert_eq!(column_name(0), "A");
        assert_eq!(column_name(25), "Z");
        assert_eq!(column_name(26), "AA");
        assert_eq!(column_name(701), "ZZ");
        assert_eq!(column_name(702), "AAA");
        assert_eq!(parse_ref("AB12"), (Some(28), Some(12)));
        assert_eq!(parse_ref("$C$3"), (Some(3), Some(3)));
        assert_eq!(parse_ref("7"), (None, Some(7)));
    }

    #[test]
    fn format_codes_are_classified() {
        let date = |time, seconds| Format::Date {
            date: true,
            time,
            seconds,
        };
        assert_eq!(classify_format("yyyy-mm-dd"), date(false, false));
        assert_eq!(classify_format("[$-404]e/m/d"), date(false, false));
        assert_eq!(classify_format("m/d/yy h:mm"), date(true, false));
        assert_eq!(classify_format("mmm"), date(false, false));
        assert_eq!(classify_format("0.00%"), Format::Percent(2));
        assert_eq!(classify_format("[Red]0%;-0%"), Format::Percent(0));
        assert_eq!(classify_format("0.00E+00"), Format::General);
        let days = NumberFormat {
            prefix: "days ".into(),
            ..NumberFormat::default()
        };
        assert_eq!(
            classify_format("\"days\" 0"),
            Format::Number(Box::new((days, None)))
        );
        assert_eq!(
            classify_format("#,##0.00_);[Red](#,##0.00)"),
            plain_number(2, true, true)
        );
        assert_eq!(classify_format("General"), Format::General);
        assert_eq!(
            classify_format("mm:ss"),
            Format::Date {
                date: false,
                time: true,
                seconds: true
            }
        );
        // 1904 date system and out-of-range serials
        assert_eq!(
            format_date(0.0, true, (true, false, false)).as_deref(),
            Some("1904-01-01")
        );
        assert_eq!(
            format_date(1.0, false, (true, false, false)).as_deref(),
            Some("1900-01-01")
        );
        assert_eq!(
            format_date(61.0, false, (true, false, false)).as_deref(),
            Some("1900-03-01")
        );
        assert_eq!(format_date(-1.0, false, (true, false, false)), None);
        assert_eq!(format_number("abc", &Format::Percent(1), false), "abc");
    }

    #[test]
    fn presentation_slides_in_show_order() {
        let thumb = [0xFF_u8, 0xD8, 0xFF, 0xE0];
        let bytes = fixtures::pptx(
            &[
                ("Intro", &["Point one", "  sub point"]),
                ("Second", &[]),
                ("Third &amp; last", &["Done"]),
            ],
            Some(&thumb),
        );
        let deck = read_presentation(Cursor::new(bytes)).unwrap();
        assert_eq!(deck.count, 3);
        assert!(!deck.truncated);
        assert_eq!(deck.thumbnail.as_deref(), Some(&thumb[..]));
        let titles: Vec<&str> = deck.slides.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Intro", "Second", "Third & last"]);
        assert_eq!(
            deck.slides[0].lines,
            [(0, "Point one".to_owned()), (1, "sub point".to_owned())]
        );
        assert!(deck.slides[1].lines.is_empty());
        let none = read_presentation(Cursor::new(fixtures::pptx(&[("A", &[])], None))).unwrap();
        assert_eq!(none.thumbnail, None);
    }

    #[test]
    fn relationship_targets_resolve() {
        assert_eq!(resolve("ppt", "slides/slide1.xml"), "ppt/slides/slide1.xml");
        assert_eq!(
            resolve("xl/worksheets", "../sharedStrings.xml"),
            "xl/sharedStrings.xml"
        );
        assert_eq!(resolve("word", "/word/styles.xml"), "word/styles.xml");
        assert_eq!(resolve("", "xl/workbook.xml"), "xl/workbook.xml");
    }

    #[test]
    fn oversized_files_are_refused() {
        struct Huge(u64);
        impl Read for Huge {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
        }
        impl Seek for Huge {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                Ok(match pos {
                    SeekFrom::End(_) => self.0,
                    _ => 0,
                })
            }
        }
        assert!(matches!(
            read_document(Huge(MAX_FILE + 1)),
            Err(OfficeError::TooLarge)
        ));
    }
    /// Every line a text search sees, in order.
    fn search_lines(bytes: Vec<u8>, kind: OfficeKind) -> Vec<String> {
        let mut lines = Vec::new();
        for whole in [false, true] {
            lines.clear();
            let bytes = Cursor::new(bytes.as_slice());
            let searched = search_text::<()>(bytes, kind, whole, &mut || false, &mut |line| {
                lines.push(line.to_owned());
                None
            });
            assert_eq!(searched.unwrap(), Searched::Nothing);
        }
        lines
    }

    #[test]
    fn search_reads_document_paragraphs_tables_and_text_boxes() {
        let body = format!(
            "{}{}<w:tbl><w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>{}",
            para(
                "h1",
                "<w:r><w:t>Invoice </w:t></w:r><w:r><w:t>No. 7</w:t></w:r>"
            ),
            para(
                "",
                "<w:r><w:t>before</w:t><w:tab/><w:t>tab</w:t></w:r><w:r><mc:AlternateContent><mc:Choice><w:drawing><w:txbxContent><w:p><w:r><w:t>in a box</w:t></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><w:p><w:r><w:t>in a box</w:t></w:r></w:p></w:pict></mc:Fallback></mc:AlternateContent></w:r><w:r><w:t>after</w:t></w:r>",
            ),
            para("", &run("cell &amp; one")),
            para("", &run("總金額 1,200")),
            para(
                "",
                "<w:r><w:delText>deleted</w:delText><w:instrText>PAGE</w:instrText><w:t>kept</w:t></w:r>"
            ),
        );
        assert_eq!(
            search_lines(fixtures::docx(&body), OfficeKind::Document),
            [
                "Invoice No. 7",
                "before tab",
                "in a box",
                "after",
                "cell & one",
                "總金額 1,200",
                "kept"
            ],
            "the fallback copy, deleted text and field codes are skipped"
        );
    }

    #[test]
    fn search_reads_shared_strings_and_every_sheets_values() {
        let book = fixtures::xlsx(
            &[
                (
                    "One",
                    r#"<row r="1"><c r="A1" t="s"><v>1</v></c><c r="B1"><f>SUM(C1)</f><v>3.5</v></c></row>"#,
                ),
                (
                    "Two",
                    r#"<row r="900"><c r="ZZ900" t="inlineStr"><is><t>far away</t></is></c><c r="A1" t="str"><v>formula text</v></c></row>"#,
                ),
            ],
            &["first", "second<rPh><t>ruby</t></rPh>"],
            "",
        );
        assert_eq!(
            search_lines(book, OfficeKind::Workbook),
            ["first", "second", "3.5", "far away", "formula text"],
            "shared-string indices and formulas aren't text; sheets aren't cut at the preview size"
        );
    }

    #[test]
    fn search_reads_slides_in_show_order() {
        let deck = fixtures::pptx(&[("Intro", &["hello"]), ("Second", &["world"])], None);
        assert_eq!(
            search_lines(deck, OfficeKind::Presentation),
            ["Intro", "hello", "Second", "world"]
        );
    }

    /// What a search for `needle` comes to.
    fn needle(bytes: &[u8], kind: OfficeKind, whole: bool) -> Searched<()> {
        search_text(
            Cursor::new(bytes),
            kind,
            whole,
            &mut || false,
            &mut |line| line.contains("needle").then_some(()),
        )
        .unwrap()
    }

    #[test]
    fn a_search_of_the_whole_reads_past_the_caps_of_a_quick_one() {
        // A sheet of many cells, longer than one part's cap.
        let mut rows = String::from(r#"<row r="1">"#);
        while rows.len() as u64 <= SEARCH_PART {
            rows.push_str(r#"<c r="A1" t="str"><v>another cell with some text in it</v></c>"#);
        }
        rows.push_str(r#"<c r="A1" t="str"><v>needle</v></c></row>"#);
        let book = fixtures::xlsx(&[("One", &rows)], &[], "");
        assert_eq!(needle(&book, OfficeKind::Workbook, false), Searched::Cut);
        assert_eq!(
            needle(&book, OfficeKind::Workbook, true),
            Searched::Found(())
        );

        // Slides past the ones a preview shows.
        let mut slides: Vec<(&str, &[&str])> = vec![("Slide", &["text"]); MAX_SLIDES];
        slides.push(("Last", &["needle"]));
        let deck = fixtures::pptx(&slides, None);
        for whole in [false, true] {
            assert_eq!(
                needle(&deck, OfficeKind::Presentation, whole),
                Searched::Found(())
            );
        }
    }

    #[test]
    fn a_part_that_ends_early_is_told_from_one_without_the_text() {
        let cut_off = fixtures::package(&[(
            "word/document.xml",
            br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>text</w:t></w:r></w:p><w:p <"#,
        )]);
        for whole in [false, true] {
            assert_eq!(
                needle(&cut_off, OfficeKind::Document, whole),
                Searched::Broken
            );
        }
    }

    #[test]
    fn search_stops_on_a_hit_on_stop_and_at_the_budget() {
        let deck = fixtures::pptx(&[("Intro", &["hello"]), ("Second", &["world"])], None);
        let mut seen = 0;
        let hit = search_text(
            Cursor::new(deck.clone()),
            OfficeKind::Presentation,
            false,
            &mut || false,
            &mut |line| {
                seen += 1;
                (line == "hello").then_some(line.len())
            },
        )
        .unwrap();
        assert_eq!((hit, seen), (Searched::Found(5), 2));
        let stopped = search_text(
            Cursor::new(deck),
            OfficeKind::Presentation,
            true,
            &mut || true,
            &mut |_| Some(()),
        )
        .unwrap();
        assert_eq!(stopped, Searched::Cut);
        // A zip bomb: 80 MB of one paragraph inside a small file ends at the part cap, which is
        // also the most of one run of text a search of the whole holds.
        let mut huge = br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>"#.to_vec();
        huge.resize(80 * 1024 * 1024, b'a');
        huge.extend_from_slice(b"needle</w:t></w:r></w:p></w:body></w:document>");
        let bomb = fixtures::package(&[("word/document.xml", &huge)]);
        assert_eq!(needle(&bomb, OfficeKind::Document, false), Searched::Cut);
        assert_eq!(needle(&bomb, OfficeKind::Document, true), Searched::Broken);
        // Encrypted packages and broken files are errors.
        let mut ole = OLE_MAGIC.to_vec();
        ole.resize(4096, 0);
        assert!(matches!(
            search_text::<()>(
                Cursor::new(ole),
                OfficeKind::Document,
                false,
                &mut || false,
                &mut |_| None
            ),
            Err(OfficeError::Protected)
        ));
    }
}
