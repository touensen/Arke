// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Text of PDF files for content search (`content:` in the search box, see [`crate::content`]).
//!
//! The file is parsed with `lopdf` (pure Rust), then each page's content stream is walked for
//! its text-showing operators, decoded through the page's fonts (`/ToUnicode` CMaps included,
//! so CJK text set in Identity-H fonts is found). Text in form XObjects is read too.
//!
//! - The file is held in memory while it is searched, its images only until it is parsed: the
//!   caller sees to it that there is room.
//! - Every stream is decompressed up to a cap, so a decompression bomb fails instead of
//!   exhausting memory; images are dropped while loading.
//! - Files that need a password can't be searched. Files encrypted only to restrict printing or
//!   copying (an empty user password, which any viewer opens without asking) are.
//! - `stop` is polled while reading the file, between pages and while walking a page, so a slow
//!   file ends at the caller's deadline. Parsing itself can't be interrupted; callers run this
//!   on a reader thread and catch panics (see [`crate::content`]).
//!
//! Text lines follow the text's vertical position. Words set apart only by positioning (no space
//! character, no large gap in a `TJ` array) run together, so a single word is always found but a
//! phrase may not be.

use std::collections::BTreeMap;
use std::io::Read;
use std::rc::Rc;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Encoding, LoadOptions, Object, ObjectId, Stream};

use crate::office::Searched;

/// Bytes of the file read between two polls of the stop check.
const READ_STEP: u64 = 1024 * 1024;
/// Bytes any one stream (object stream, font CMap, form) may decompress to.
const MAX_STREAM: usize = 16 * 1024 * 1024;
/// Bytes a page's content streams may decompress to together.
const MAX_PAGE_CONTENT: usize = 32 * 1024 * 1024;
/// Nesting of form XObjects followed.
const MAX_FORM_DEPTH: usize = 4;
/// Operators between two polls of the stop check.
const STOP_EVERY: usize = 4096;
/// A gap in a `TJ` array wider than this (thousandths of a text space unit) is a word break.
const TJ_SPACE: f32 = 200.0;
/// Vertical moves smaller than this (text space units) stay on the same line.
const SAME_LINE: f32 = 0.5;

/// When the stop check is polled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// Another piece of the file is read, or another page done.
    Step,
    /// Still on the same page.
    Within,
}

/// Searches a PDF's text: `found` gets each line until it returns `Some`; `stop` is polled as
/// [`At`] says and ends the search.
pub fn search_text<T>(
    mut reader: impl Read,
    stop: &mut dyn FnMut(At) -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Searched<T> {
    let mut bytes = Vec::new();
    loop {
        match reader.by_ref().take(READ_STEP).read_to_end(&mut bytes) {
            Ok(n) if (n as u64) < READ_STEP => break,
            Ok(_) => {}
            Err(_) => return Searched::Broken,
        }
        if stop(At::Step) {
            return Searched::Cut;
        }
    }
    if !is_pdf(&bytes) {
        return Searched::Broken;
    }
    if stop(At::Step) {
        return Searched::Cut;
    }
    let options = LoadOptions {
        filter: Some(drop_images),
        max_decompressed_size: Some(MAX_STREAM),
        ..LoadOptions::default()
    };
    let Ok(doc) = Document::load_mem_with_options(&bytes, options) else {
        return Searched::Broken;
    };
    drop(bytes);
    // Still encrypted after loading: the empty password didn't open it.
    if doc.is_encrypted() {
        return Searched::Broken;
    }
    let mut broken = false;
    let mut fonts = FontCache::default();
    for page in doc.get_pages().into_values() {
        if stop(At::Step) {
            return Searched::Cut;
        }
        let mut within = || stop(At::Within);
        let text = match page_text(&doc, page, &mut fonts, &mut within) {
            PageText::Read(text) => text,
            PageText::Partly(text) => {
                broken = true;
                text
            }
            PageText::Stopped => return Searched::Cut,
        };
        if let Some(hit) = text.lines().find_map(|line| {
            let line = line.trim();
            if line.is_empty() { None } else { found(line) }
        }) {
            return Searched::Found(hit);
        }
    }
    if broken {
        Searched::Broken
    } else {
        Searched::Nothing
    }
}

/// A PDF header in the first kilobyte (some writers put junk before it).
fn is_pdf(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(1024)]
        .windows(5)
        .any(|w| w == b"%PDF-")
}

/// Load filter: image streams are the bulk of most PDFs and hold no text.
///
/// lopdf keeps `object` itself for objects stored directly in the file and only uses the
/// returned copy for objects inside object streams, which are never streams. So a stream (often
/// megabytes) isn't copied here; the tests notice if that ever changes.
fn drop_images(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    match object {
        Object::Stream(stream) => {
            let image = stream
                .dict
                .get(b"Subtype")
                .and_then(Object::as_name)
                .is_ok_and(|n| n == b"Image");
            (!image).then_some((id, Object::Null))
        }
        other => Some((id, other.clone())),
    }
}

/// The text of one page, lines separated by `\n`.
enum PageText {
    Read(String),
    /// Some of it can't be read.
    Partly(String),
    /// `stop` fired.
    Stopped,
}

fn page_text<'a>(
    doc: &'a Document,
    page: ObjectId,
    cache: &mut FontCache<'a>,
    stop: &mut dyn FnMut() -> bool,
) -> PageText {
    read_page(doc, page, cache, stop).unwrap_or_else(|| PageText::Partly(String::new()))
}

/// `None` if the page can't be read.
fn read_page<'a>(
    doc: &'a Document,
    page: ObjectId,
    cache: &mut FontCache<'a>,
    stop: &mut dyn FnMut() -> bool,
) -> Option<PageText> {
    cache.next_page();
    let fonts: Fonts = doc
        .get_page_fonts(page)
        .ok()?
        .into_iter()
        .filter_map(|(name, font)| Some((name, cache.get(doc, font)?)))
        .collect();
    let (own, inherited) = doc.get_page_resources(page).ok()?;
    let mut resources: Vec<&Dictionary> = own.into_iter().collect();
    resources.extend(
        inherited
            .iter()
            .filter_map(|id| doc.get_dictionary(*id).ok()),
    );
    let content = doc
        .get_page_content_with_limit(page, MAX_PAGE_CONTENT)
        .ok()?;
    let content = Content::decode(&content).ok()?;
    let mut walker = Walker {
        doc,
        cache,
        fonts: vec![fonts],
        text: String::new(),
        state: TextState::default(),
        ops: 0,
        stop,
        stopped: false,
        partly: false,
    };
    walker.walk(&content.operations, &resources, 0);
    Some(if walker.stopped {
        PageText::Stopped
    } else if walker.partly {
        PageText::Partly(walker.text)
    } else {
        PageText::Read(walker.text)
    })
}

/// Fonts by resource name.
type Fonts<'a> = BTreeMap<Vec<u8>, Rc<Font<'a>>>;

/// Where text is being set, as far as line breaks go.
#[derive(Default)]
struct TextState {
    /// Font resource name set by `Tf`
    font: Option<Vec<u8>>,
    /// Vertical position of the line matrix
    y: f32,
    /// Vertical scale of the text matrix (`Td` moves are in text space)
    scale: f32,
    /// Position of the last text shown, `None` right after a line break
    shown_y: Option<f32>,
}

struct Walker<'a, 's> {
    doc: &'a Document,
    cache: &'s mut FontCache<'a>,
    /// Font scopes, innermost last (a form's own fonts over the page's)
    fonts: Vec<Fonts<'a>>,
    text: String,
    state: TextState,
    ops: usize,
    stop: &'s mut dyn FnMut() -> bool,
    stopped: bool,
    /// A form couldn't be read.
    partly: bool,
}

impl<'a> Walker<'a, '_> {
    fn walk(&mut self, ops: &[Operation], resources: &[&'a Dictionary], depth: usize) {
        for op in ops {
            self.ops += 1;
            if self.ops.is_multiple_of(STOP_EVERY) && (self.stop)() {
                self.stopped = true;
            }
            if self.stopped {
                return;
            }
            let float = |i: usize| op.operands.get(i).and_then(|o| o.as_float().ok());
            match op.operator.as_str() {
                "BT" => {
                    self.state.y = 0.0;
                    self.state.scale = 1.0;
                }
                "Tf" => {
                    self.state.font = op
                        .operands
                        .first()
                        .and_then(|o| o.as_name().ok())
                        .map(<[u8]>::to_vec);
                }
                "Td" | "TD" => {
                    if let Some(ty) = float(1) {
                        self.state.y += ty * self.scale();
                    }
                }
                "Tm" => {
                    if let (Some(d), Some(f)) = (float(3), float(5)) {
                        self.state.scale = d;
                        self.state.y = f;
                    }
                }
                "T*" => self.line_break(),
                "Tj" => self.show(&op.operands),
                "'" => {
                    self.line_break();
                    self.show(&op.operands);
                }
                "\"" => {
                    self.line_break();
                    self.show(op.operands.get(2..).unwrap_or_default());
                }
                "TJ" => {
                    if let Some(Ok(items)) = op.operands.first().map(Object::as_array) {
                        self.show(items);
                    }
                }
                "Do" if depth < MAX_FORM_DEPTH => {
                    if let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) {
                        self.form(name, resources, depth);
                    }
                }
                _ => {}
            }
        }
    }

    fn scale(&self) -> f32 {
        let scale = self.state.scale.abs();
        if scale < f32::EPSILON { 1.0 } else { scale }
    }

    fn line_break(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
        self.state.shown_y = None;
    }

    /// Appends the strings among `items` (and word gaps between them) in the current font.
    fn show(&mut self, items: &[Object]) {
        let y = self.state.y;
        if self
            .state
            .shown_y
            .is_some_and(|shown| (shown - y).abs() > SAME_LINE)
        {
            self.line_break();
        }
        self.state.shown_y = Some(y);
        for item in items {
            match item {
                Object::String(bytes, _) => self.decode(bytes),
                Object::Integer(_) | Object::Real(_)
                    if item.as_float().is_ok_and(|gap| -gap > TJ_SPACE)
                        && !self.text.ends_with(char::is_whitespace) =>
                {
                    self.text.push(' ');
                }
                _ => {}
            }
        }
    }

    fn decode(&mut self, bytes: &[u8]) {
        let font = self
            .state
            .font
            .as_ref()
            .and_then(|name| self.fonts.iter().rev().find_map(|f| f.get(name)));
        match font {
            Some(font) => font.decode(bytes, &mut self.text),
            // No usable font: plain bytes are most likely Latin text.
            None => self.text.extend(bytes.iter().map(|&b| {
                if b.is_ascii_graphic() {
                    char::from(b)
                } else {
                    ' '
                }
            })),
        }
    }

    /// Walks the form XObject `name` with its own resources over the current ones.
    fn form(&mut self, name: &[u8], resources: &[&'a Dictionary], depth: usize) {
        let Some(stream) = resources
            .iter()
            .find_map(|res| form_named(self.doc, res, name))
        else {
            return;
        };
        let content = stream
            .decompressed_content_with_limit(MAX_STREAM)
            .and_then(|bytes| Content::decode(&bytes));
        let Ok(content) = content else {
            self.partly = true;
            return;
        };
        let own = stream
            .dict
            .get_deref(b"Resources", self.doc)
            .and_then(Object::as_dict)
            .ok();
        let mut scope: Vec<&'a Dictionary> = own.into_iter().collect();
        scope.extend_from_slice(resources);
        let fonts = own.map_or_default(|res| self.cache.of(self.doc, res));
        self.fonts.push(fonts);
        // A form's text is its own text object; the page's position resumes after it.
        let saved = std::mem::take(&mut self.state);
        self.line_break();
        self.walk(&content.operations, &scope, depth + 1);
        self.state = saved;
        self.state.shown_y = None;
        self.fonts.pop();
    }
}

/// A form XObject named in a resource dictionary.
fn form_named<'a>(doc: &'a Document, resources: &'a Dictionary, name: &[u8]) -> Option<&'a Stream> {
    let xobjects = resources
        .get_deref(b"XObject", doc)
        .and_then(Object::as_dict)
        .ok()?;
    let stream = xobjects
        .get_deref(name, doc)
        .and_then(Object::as_stream)
        .ok()?;
    stream
        .dict
        .get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"Form")
        .then_some(stream)
}

/// How a font's text reads.
enum Font<'a> {
    /// A simple font with a `/ToUnicode` CMap: what each byte says.
    Bytes(Vec<String>),
    /// A composite font with a `/ToUnicode` CMap, and the named encoding it has besides, for text
    /// the CMap doesn't cover.
    Codes {
        unicode: CMap,
        named: Option<Encoding<'a>>,
    },
    /// No `/ToUnicode`: the font's encoding alone.
    Encoded(Encoding<'a>),
}

impl<'a> Font<'a> {
    /// `None` if nothing tells how it reads.
    ///
    /// The `/ToUnicode` CMap comes first, as in the viewers' own search: a subset font's
    /// `/Encoding` often names glyphs after nothing but their number, and the text is only in the
    /// CMap. `lopdf` looks at the CMap only when there is no `/Encoding`, and gives up on one
    /// written a little differently than usual (#2970), so it is read here ([`CMap`]).
    fn read(doc: &'a Document, font: &'a Dictionary) -> Option<Self> {
        let encoding = || font.get_font_encoding_with_limit(doc, MAX_STREAM).ok();
        let Some(mut unicode) = CMap::of(doc, font) else {
            return encoding().map(Self::Encoded);
        };
        let is = |key: &[u8], names: &[&[u8]]| {
            font.get_deref(key, doc)
                .and_then(Object::as_name)
                .is_ok_and(|name| names.contains(&name))
        };
        if is(b"Subtype", &[b"Type0"]) {
            // Identity says nothing more than the CMap, only that every code is two bytes, which
            // some writers' CMaps get wrong.
            if is(b"Encoding", &[b"Identity-H", b"Identity-V"]) {
                unicode.spaces.clear();
                let named = None;
                return Some(Self::Codes { unicode, named });
            }
            let named = encoding().filter(|e| matches!(e, Encoding::SimpleEncoding(_)));
            return Some(Self::Codes { unicode, named });
        }
        let encoding = encoding();
        let bytes = (0..=u8::MAX)
            .map(|byte| {
                let mut text = String::new();
                if !unicode.say(u32::from(byte), &mut text)
                    && let Some(encoding) = &encoding
                {
                    text = Document::decode_text(encoding, &[byte]).unwrap_or_default();
                }
                text
            })
            .collect();
        Some(Self::Bytes(bytes))
    }

    /// Appends what `bytes` say to `out`.
    fn decode(&self, bytes: &[u8], out: &mut String) {
        let mut add = |text: &str| {
            out.extend(
                text.chars()
                    .map(|c| if c.is_control() && c != '\n' { ' ' } else { c }),
            );
        };
        let decoded = |encoding: &Encoding<'_>| Document::decode_text(encoding, bytes).ok();
        match self {
            Self::Bytes(table) => {
                for text in bytes.iter().filter_map(|b| table.get(usize::from(*b))) {
                    add(text);
                }
            }
            Self::Codes { unicode, named } => {
                let (text, whole) = unicode.decode(bytes);
                let named = if whole { None } else { named.as_ref() };
                add(&named.and_then(decoded).unwrap_or(text));
            }
            Self::Encoded(encoding) => {
                if let Some(text) = decoded(encoding) {
                    add(&text);
                }
            }
        }
    }
}

/// A font's `/ToUnicode` CMap: what its codes say. Only the mappings are looked at, whatever is
/// written around them.
#[derive(Default)]
struct CMap {
    /// By their first code; of those starting at the same one, the last holds.
    maps: Vec<Mapped>,
    /// The UTF-16 the mappings give, one after another.
    units: Vec<u16>,
    /// How long the codes are: the length in bytes of a range, its first and its last code.
    spaces: Vec<(usize, u32, u32)>,
}

/// Codes `lo..=hi`: the first says `units[at..at + len]`, each further one a last unit one higher.
struct Mapped {
    lo: u32,
    hi: u32,
    at: usize,
    len: usize,
}

/// What of a CMap's PostScript its mappings are made of.
enum CMapToken<'a> {
    /// `<…>`: the bytes.
    Hex(Vec<u8>),
    Open,
    Close,
    Word(&'a [u8]),
}

impl CMap {
    /// `None` if `font` has none, or one that maps nothing.
    fn of(doc: &Document, font: &Dictionary) -> Option<Self> {
        let stream = font
            .get_deref(b"ToUnicode", doc)
            .and_then(Object::as_stream)
            .ok()?;
        let bytes = stream.decompressed_content_with_limit(MAX_STREAM).ok()?;
        let map = Self::parse(&bytes);
        (!map.maps.is_empty()).then_some(map)
    }

    fn parse(bytes: &[u8]) -> Self {
        let mut map = Self::default();
        let mut rest = bytes;
        // The section read, the codes read in it that wait for what they say, and in a list of
        // one text for each code of a range, how many have theirs.
        let mut section: &[u8] = b"";
        let mut codes: Vec<Vec<u8>> = Vec::new();
        let mut listed: Option<u32> = None;
        while let Some(token) = cmap_token(&mut rest) {
            match token {
                CMapToken::Word(word) => {
                    if word.starts_with(b"begin") || word.starts_with(b"end") {
                        section = word;
                        listed = None;
                    }
                    // Else a glyph's name, which says no text.
                    codes.clear();
                }
                CMapToken::Open => listed = Some(0),
                CMapToken::Close => {
                    codes.clear();
                    listed = None;
                }
                CMapToken::Hex(text) => match (section, codes.as_slice(), &mut listed) {
                    (b"begincodespacerange", [first], _) => {
                        if (1..=4).contains(&first.len()) {
                            map.spaces.push((first.len(), code(first), code(&text)));
                        }
                        codes.clear();
                    }
                    (b"beginbfchar", [one], _) => {
                        map.add(code(one), code(one), &text);
                        codes.clear();
                    }
                    (b"beginbfrange", [lo, hi], None) => {
                        map.add(code(lo), code(hi), &text);
                        codes.clear();
                    }
                    (b"beginbfrange", [lo, hi], Some(nth)) => {
                        let at = code(lo).saturating_add(*nth);
                        *nth += 1;
                        if at <= code(hi) {
                            map.add(at, at, &text);
                        }
                    }
                    _ => codes.push(text),
                },
            }
        }
        map.maps.sort_by_key(|m| m.lo);
        map
    }

    fn add(&mut self, lo: u32, hi: u32, text: &[u8]) {
        let at = self.units.len();
        // Two bytes a unit; one alone is a unit of its own.
        let pairs = text.chunks(2);
        self.units
            .extend(pairs.map(|p| p.iter().fold(0, |unit, b| (unit << 8) | u16::from(*b))));
        let len = self.units.len() - at;
        self.maps.push(Mapped { lo, hi, at, len });
    }

    /// Appends what `code` says to `out`; false where that is nothing of use.
    fn say(&self, code: u32, out: &mut String) -> bool {
        let after = self.maps.partition_point(|m| m.lo <= code);
        let Some(m) = after.checked_sub(1).map(|ix| &self.maps[ix]) else {
            return false;
        };
        let units = &self.units[m.at..m.at + m.len];
        let Some((last, before)) = units.split_last().filter(|_| code <= m.hi) else {
            return false;
        };
        let Some(last) = u16::try_from(code - m.lo)
            .ok()
            .and_then(|step| last.checked_add(step))
        else {
            return false;
        };
        let start = out.len();
        for c in char::decode_utf16(before.iter().copied().chain([last])) {
            match c {
                Ok('\0' | char::REPLACEMENT_CHARACTER | '\u{E000}'..='\u{F8FF}') | Err(_) => {
                    out.truncate(start);
                    return false;
                }
                Ok(c) => out.push(c),
            }
        }
        true
    }

    /// What `bytes`, text in a composite font, say, and whether every code of theirs says
    /// something.
    fn decode(&self, mut bytes: &[u8]) -> (String, bool) {
        let mut text = String::new();
        let mut whole = true;
        while !bytes.is_empty() {
            let (one, rest) = bytes.split_at(self.length(bytes).min(bytes.len()));
            if !self.say(code(one), &mut text) {
                text.push(char::REPLACEMENT_CHARACTER);
                whole = false;
            }
            bytes = rest;
        }
        (text, whole)
    }

    /// How many bytes the code at the start of `bytes` has: two unless the CMap says otherwise.
    fn length(&self, bytes: &[u8]) -> usize {
        let holds = |&&(len, lo, hi): &&(usize, u32, u32)| {
            // Each byte is within its own bounds.
            bytes.get(..len).is_some_and(|b| {
                let within = |(n, b): (usize, &u8)| {
                    let shift = 8 * (len - 1 - n);
                    let bound = |code: u32| (code >> shift) & 0xFF;
                    (bound(lo)..=bound(hi)).contains(&u32::from(*b))
                };
                b.iter().enumerate().all(within)
            })
        };
        let fitting = self.spaces.iter().filter(holds).map(|space| space.0);
        fitting.min().unwrap_or(2)
    }
}

/// The number `bytes` are, of the last four of them.
fn code(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |code, b| (code << 8) | u32::from(*b))
}

/// The next token of a CMap, taken off `rest`.
fn cmap_token<'a>(rest: &mut &'a [u8]) -> Option<CMapToken<'a>> {
    loop {
        let all: &'a [u8] = rest;
        let (&first, after) = all.split_first()?;
        let upto = |end: &dyn Fn(u8) -> bool| {
            let n = after.iter().position(|b| end(*b)).unwrap_or(after.len());
            after.split_at(n)
        };
        match first {
            b'%' => *rest = upto(&|b| matches!(b, b'\r' | b'\n')).1,
            b'(' => *rest = upto(&|b| b == b')').1,
            // A dictionary's.
            b'<' if after.first() == Some(&b'<') => *rest = &after[1..],
            b'<' => {
                let (inside, end) = upto(&|b| b == b'>');
                *rest = end;
                let digits: Vec<u8> = inside
                    .iter()
                    .filter_map(|b| char::from(*b).to_digit(16))
                    .filter_map(|digit| u8::try_from(digit).ok())
                    .collect();
                // A last digit alone counts as if a zero followed.
                let pairs = digits.chunks(2);
                let bytes = pairs.map(|p| (p[0] << 4) | p.get(1).unwrap_or(&0));
                return Some(CMapToken::Hex(bytes.collect()));
            }
            b'[' => {
                *rest = after;
                return Some(CMapToken::Open);
            }
            b']' => {
                *rest = after;
                return Some(CMapToken::Close);
            }
            _ if first.is_ascii_alphabetic() => {
                let word = all.iter().take_while(|b| b.is_ascii_alphanumeric());
                let (word, end) = all.split_at(word.count());
                *rest = end;
                return Some(CMapToken::Word(word));
            }
            _ => *rest = after,
        }
    }
}

/// The fonts of this page and the last one, read once however many pages set text in them. The
/// document holds each dictionary in place, so its address tells it.
#[derive(Default)]
struct FontCache<'a> {
    page: BTreeMap<*const Dictionary, Option<Rc<Font<'a>>>>,
    last: BTreeMap<*const Dictionary, Option<Rc<Font<'a>>>>,
}

impl<'a> FontCache<'a> {
    /// Another page starts: fonts the last one didn't use go.
    fn next_page(&mut self) {
        self.last = std::mem::take(&mut self.page);
    }

    fn get(&mut self, doc: &'a Document, font: &'a Dictionary) -> Option<Rc<Font<'a>>> {
        let key = std::ptr::from_ref(font);
        if let Some(font) = self.page.get(&key) {
            return font.clone();
        }
        let font = self
            .last
            .remove(&key)
            .unwrap_or_else(|| Font::read(doc, font).map(Rc::new));
        self.page.insert(key, font.clone());
        font
    }

    /// The fonts of a resource dictionary.
    fn of(&mut self, doc: &'a Document, resources: &'a Dictionary) -> Fonts<'a> {
        let Ok(fonts) = resources.get_deref(b"Font", doc).and_then(Object::as_dict) else {
            return Fonts::new();
        };
        fonts
            .iter()
            .filter_map(|(name, font)| {
                let font = doc.dereference(font).ok()?.1.as_dict().ok()?;
                Some((name.clone(), self.get(doc, font)?))
            })
            .collect()
    }
}

// ───────────────────────── Test fixtures ─────────────────────────

/// Builds small PDFs for tests (no binary fixtures in the repository).
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::expect_used,
    reason = "test fixtures: a broken fixture should stop the test"
)]
pub mod fixtures {
    use std::fmt::Write as _;
    use std::io::Write as _;

    /// A PDF with one page per entry, each with these lines of text. ASCII is set in Helvetica;
    /// other characters in a Type0 font (Identity-H) whose `/ToUnicode` CMap maps them back,
    /// as CJK PDFs do. With `compress`, content streams are FlateDecode.
    pub fn pdf(pages: &[&[&str]], compress: bool) -> Vec<u8> {
        build(pages, compress, false)
    }

    /// Like [`pdf`], with an `/Encrypt` entry whose password checks fail for the empty
    /// password (the text itself stays plain).
    pub fn protected_pdf(pages: &[&[&str]]) -> Vec<u8> {
        build(pages, false, true)
    }

    /// Characters not set in Helvetica get CIDs from 1 in order of appearance.
    fn cids(pages: &[&[&str]]) -> Vec<char> {
        let mut out: Vec<char> = Vec::new();
        for c in pages.iter().flat_map(|p| p.iter()).flat_map(|l| l.chars()) {
            if !c.is_ascii() && !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    fn content(lines: &[&str], cids: &[char]) -> String {
        let mut out = String::from("BT\n72 720 Td\n");
        for line in lines {
            let mut rest = *line;
            while !rest.is_empty() {
                let ascii = rest.chars().next().is_some_and(|c| c.is_ascii());
                let end = rest
                    .find(|c: char| c.is_ascii() != ascii)
                    .unwrap_or(rest.len());
                let (run, tail) = rest.split_at(end);
                if ascii {
                    let escaped = run
                        .replace('\\', "\\\\")
                        .replace('(', "\\(")
                        .replace(')', "\\)");
                    let _ = writeln!(out, "/F1 12 Tf ({escaped}) Tj");
                } else {
                    out.push_str("/F2 12 Tf <");
                    for c in run.chars() {
                        let cid = cids.iter().position(|x| *x == c).unwrap_or(0) + 1;
                        let _ = write!(out, "{cid:04X}");
                    }
                    out.push_str("> Tj\n");
                }
                rest = tail;
            }
            out.push_str("0 -16 Td\n");
        }
        out.push_str("ET\n");
        out
    }

    fn cmap(cids: &[char]) -> String {
        let mut out = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        for (block, chunk) in cids.chunks(100).enumerate() {
            let _ = writeln!(out, "{} beginbfchar", chunk.len());
            for (i, c) in chunk.iter().enumerate() {
                let mut units = [0_u16; 2];
                let hex = c
                    .encode_utf16(&mut units)
                    .iter()
                    .fold(String::new(), |mut hex, u| {
                        let _ = write!(hex, "{u:04X}");
                        hex
                    });
                let _ = writeln!(out, "<{:04X}> <{hex}>", block * 100 + i + 1);
            }
            out.push_str("endbfchar\n");
        }
        out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        out
    }

    fn stream(data: &[u8], compress: bool) -> Vec<u8> {
        let (data, filter) = if compress {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(data).expect("deflate");
            (z.finish().expect("deflate"), " /Filter /FlateDecode")
        } else {
            (data.to_vec(), "")
        };
        let mut out = format!("<< /Length {}{filter} >>\nstream\n", data.len()).into_bytes();
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\nendstream");
        out
    }

    fn build(pages: &[&[&str]], compress: bool, encrypt: bool) -> Vec<u8> {
        let cids = cids(pages);
        let first_page = 7;
        let kids: Vec<String> = (0..pages.len())
            .map(|i| format!("{} 0 R", first_page + 2 * i))
            .collect();
        let mut objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages.len()
            )
            .into_bytes(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
            b"<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode 6 0 R >>"
                .to_vec(),
            b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /MingLiU /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> >>"
                .to_vec(),
            stream(cmap(&cids).as_bytes(), compress),
        ];
        for (i, lines) in pages.iter().enumerate() {
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {} 0 R >>",
                    first_page + 2 * i + 1
                )
                .into_bytes(),
            );
            objects.push(stream(content(lines, &cids).as_bytes(), compress));
        }
        if encrypt {
            objects.push(
                format!(
                    "<< /Filter /Standard /V 1 /R 2 /Length 40 /P -4 /O <{o}> /U <{u}> >>",
                    o = "7A".repeat(32),
                    u = "3C".repeat(32)
                )
                .into_bytes(),
            );
        }
        let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for offset in offsets {
            let _ = writeln!(table, "{offset:010} 00000 n ");
        }
        let encrypt = if encrypt {
            format!(
                " /Encrypt {} 0 R /ID [<{id}> <{id}>]",
                objects.len(),
                id = "01".repeat(16)
            )
        } else {
            String::new()
        };
        let _ = write!(
            table,
            "trailer\n<< /Size {} /Root 1 0 R{encrypt} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        );
        out.extend_from_slice(table.as_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn lines(bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let none = search_text::<()>(bytes, &mut |_| false, &mut |line| {
            out.push(line.to_owned());
            None
        });
        assert_eq!(none, Searched::Nothing);
        out
    }

    fn search(bytes: &[u8], needle: &str) -> Searched<String> {
        search_text(bytes, &mut |_| false, &mut |line| {
            line.contains(needle).then(|| line.to_owned())
        })
    }

    fn find(bytes: &[u8], needle: &str) -> Option<String> {
        search(bytes, needle).line()
    }

    #[test]
    fn plain_and_compressed_pages_read_line_by_line() {
        let pages: &[&[&str]] = &[
            &["Quarterly report", "Total due: 42 (EUR)"],
            &["second page", "the needle is here"],
        ];
        for compress in [false, true] {
            let bytes = fixtures::pdf(pages, compress);
            assert_eq!(
                lines(&bytes),
                [
                    "Quarterly report",
                    "Total due: 42 (EUR)",
                    "second page",
                    "the needle is here"
                ],
                "compress {compress}"
            );
            assert_eq!(
                find(&bytes, "needle").as_deref(),
                Some("the needle is here")
            );
        }
    }

    #[test]
    fn cjk_text_maps_back_through_to_unicode() {
        let bytes = fixtures::pdf(&[&["發票 Invoice 2024", "總金額：新台幣 1,200 元"]], true);
        assert_eq!(
            find(&bytes, "總金額").as_deref(),
            Some("總金額：新台幣 1,200 元")
        );
        assert_eq!(
            find(&bytes, "發票").as_deref(),
            Some("發票 Invoice 2024"),
            "font switches inside a line stay on the line"
        );
    }

    #[test]
    fn password_protected_broken_and_non_pdf_files_cant_be_searched() {
        let protected = fixtures::protected_pdf(&[&["secret text"]]);
        assert_eq!(search(&protected, "secret"), Searched::Broken);
        let mut broken = fixtures::pdf(&[&["needle"]], true);
        broken.truncate(broken.len() / 2);
        let _ = search(&broken, "needle");
        for bytes in [
            &b"needle in plain text"[..],
            b"%PDF-1.7\n garbage needle",
            b"",
        ] {
            assert_eq!(search(bytes, "needle"), Searched::Broken);
        }
    }

    #[test]
    fn stop_ends_the_search() {
        let bytes = fixtures::pdf(&[&["needle"]], false);
        let hit = search_text(&bytes[..], &mut |_| true, &mut |_| Some(()));
        assert_eq!(hit, Searched::Cut);
    }

    #[test]
    fn every_page_is_searched() {
        let mut pages: Vec<&[&str]> = vec![&["filler"]; 400];
        pages.push(&["needle"]);
        let bytes = fixtures::pdf(&pages, true);
        let mut steps = 0;
        let hit = search_text(
            &bytes[..],
            &mut |at| {
                steps += usize::from(at == At::Step);
                false
            },
            &mut |line| line.contains("needle").then_some(()),
        );
        assert_eq!(hit, Searched::Found(()));
        assert!(steps > pages.len(), "each page is a step");
    }

    #[test]
    fn tj_gaps_become_spaces_and_forms_are_read() {
        let page = b"BT /F1 12 Tf 72 700 Td [(Hello)-20(World)-450(again)] TJ ET /X1 Do";
        let form = b"BT /F1 12 Tf 10 10 Td (inside a form) Tj ET";
        let mut doc = Document::with_version("1.7");
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let form = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            },
            form.to_vec(),
        ));
        let content = doc.add_object(Stream::new(Dictionary::new(), page.to_vec()));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font },
                "XObject" => dictionary! { "X1" => form },
            },
        });
        doc.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert_eq!(lines(&bytes), ["HelloWorld again", "inside a form"]);
    }

    /// A page setting `text` (a PDF string) in `font`, whose `/ToUnicode` is `cmap`'s mappings of
    /// codes in `space`.
    fn set_in(mut font: Dictionary, space: &str, cmap: &str, text: &str) -> Vec<String> {
        let mut doc = Document::with_version("1.7");
        let cmap = format!(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapType 2 def\n1 begincodespacerange\n{space}\nendcodespacerange\n{cmap}\nendcmap\nend\nend\n"
        );
        let cmap = doc.add_object(Stream::new(Dictionary::new(), cmap.into_bytes()));
        font.set("Type", "Font");
        font.set("ToUnicode", cmap);
        let font = doc.add_object(font);
        let content = format!("BT /F1 12 Tf 72 700 Td {text} Tj ET").into_bytes();
        let content = doc.add_object(Stream::new(Dictionary::new(), content));
        let pages = doc.new_object_id();
        let resources = dictionary! { "Font" => dictionary! { "F1" => font } };
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content, "Resources" => resources,
        });
        let kids = dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
        };
        doc.objects.insert(pages, Object::Dictionary(kids));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        lines(&bytes)
    }

    /// #2970: a subset font's `/Encoding` gives its glyphs numbers for names; only its
    /// `/ToUnicode` tells the letters. A code that isn't in there reads by the encoding.
    #[test]
    fn to_unicode_comes_before_the_encoding() {
        let differences = |names: Vec<Object>| {
            let mut all = vec![Object::Integer(1)];
            all.extend(names);
            dictionary! {
                "Subtype" => "Type1", "BaseFont" => "ABCDEF+Subset",
                "Encoding" => dictionary! { "Type" => "Encoding", "Differences" => all },
            }
        };
        let numbered = differences(vec!["g17".into(), "g18".into()]);
        let cmap = "2 beginbfchar\n<01> <0048>\n<02> <00660069>\nendbfchar";
        assert_eq!(set_in(numbered, "<00> <FF>", cmap, "<010241>"), ["HfiA"]);

        // Names that say other letters than the text's.
        let shifted = differences(vec!["B".into(), "C".into()]);
        let cmap = "1 beginbfrange\n<01> <02> <0041>\nendbfrange";
        assert_eq!(set_in(shifted, "<00> <FF>", cmap, "<0102>"), ["AB"]);

        // Codes given as two bytes, and one that maps to nothing of use.
        let win = dictionary! {
            "Subtype" => "TrueType", "BaseFont" => "Arial", "Encoding" => "WinAnsiEncoding",
        };
        let cmap = "2 beginbfchar\n<0041> <005A>\n<0042> <F042>\nendbfchar";
        assert_eq!(set_in(win, "<0000> <FFFF>", cmap, "(ABC)"), ["ZBC"]);
    }

    /// A composite font with a named encoding `lopdf` can't read has its text in `/ToUnicode`;
    /// with one it can, that reads what the CMap leaves out.
    #[test]
    fn composite_fonts_read_by_to_unicode_then_their_named_encoding() {
        let font = |encoding: &str| {
            dictionary! {
                "Subtype" => "Type0", "BaseFont" => "SimSun", "Encoding" => encoding,
            }
        };
        let cmap = "1 beginbfchar\n<B0A1> <554A>\nendbfchar";
        assert_eq!(
            set_in(font("GBK-EUC-H"), "<8140> <FEFE>", cmap, "<B0A1>"),
            ["啊"]
        );
        let cmap = "1 beginbfchar\n<4E2D> <4E2D>\nendbfchar";
        assert_eq!(
            set_in(font("UniGB-UCS2-H"), "<0000> <FFFF>", cmap, "<4E2D6587>"),
            ["中文"]
        );
    }

    /// CMaps as writers other than the usual ones put them: no space between the codes, comments,
    /// a text for each code of a range, code lengths that don't fit the font.
    #[test]
    fn a_cmap_is_read_however_it_is_written() {
        let font = || dictionary! { "Subtype" => "Type0", "Encoding" => "Identity-H" };
        let cmap = "3 beginbfrange %<0001><0001><0058>\r<0001><0003>[<0041><00660069>\n<D835DC00>]<0010><0012><4E00>endbfrange\n2 beginbfchar<0020>/space<0021><42>endbfchar";
        assert_eq!(
            set_in(font(), "<00> <FF>", cmap, "<00010002000300120021>"),
            ["Afi\u{1D400}\u{4E02}B"]
        );
        // One and two bytes long, each in its own range.
        let mixed = dictionary! { "Subtype" => "Type0", "Encoding" => "GBK-EUC-H" };
        let cmap = "2 beginbfchar\n<41> <0041>\n<B0A1> <554A>\nendbfchar";
        assert_eq!(
            set_in(mixed, "<00> <80>\n<8140> <FEFE>", cmap, "<41B0A141>"),
            ["A啊A"]
        );
    }

    #[test]
    fn a_font_is_read_once_for_pages_in_a_row() {
        let doc = Document::with_version("1.7");
        let font = dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "Encoding" => "WinAnsiEncoding",
        };
        let mut cache = FontCache::default();
        let first = cache.get(&doc, &font).unwrap();
        cache.next_page();
        let second = cache.get(&doc, &font).unwrap();
        assert!(Rc::ptr_eq(&first, &second), "kept from the last page");
        cache.next_page();
        cache.next_page();
        let later = cache.get(&doc, &font).unwrap();
        assert!(!Rc::ptr_eq(&first, &later), "gone after a page without it");
    }

    /// How long a PDF of 300 full pages takes to search to its end, in Latin letters and in CJK
    /// characters. In release; `lopdf` built for size takes half as long again.
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(clippy::print_stderr, reason = "the result")]
    fn search_speed() {
        for (what, line) in [
            (
                "latin",
                "The quick brown fox jumps over the lazy dog, 1234567890.",
            ),
            (
                "cjk",
                "敏捷的棕色狐狸跳過了那隻懶惰的狗，一二三四五六七八九十。",
            ),
        ] {
            let page = vec![line; 60];
            let bytes = fixtures::pdf(&vec![page.as_slice(); 300], true);
            let mut took: Vec<_> = (0..15)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let found = search_text(&bytes[..], &mut |_| false, &mut |_| None::<()>);
                    assert_eq!(found, Searched::Nothing);
                    started.elapsed()
                })
                .collect();
            took.sort();
            eprintln!("{what}: median {:?}, best {:?}", took[7], took[0]);
        }
    }
}
