// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! arke-notes: release notes in English, Traditional and Simplified Chinese, the changeset format
//! and the `CHANGELOG*.md` files. Shared by xtask (which writes them) and Arke's What's new page
//! (`crates/app/src/whats_new.rs`, which reads them), so both agree on the format.
//!
//! A changeset is English first, then a block per translation:
//!
//! ```md
//! ---
//! default: minor
//! area: tabs
//! issues: [312, 1199]
//! ---
//!
//! Tabs can be reordered by dragging
//!
//! <!-- zh-TW -->
//! 分頁可以拖曳排序
//!
//! <!-- zh-CN -->
//! 标签页可以拖动排序
//! ```
//!
//! `area` is the part of the notes it is listed in ([`Area`]), `issues` the GitHub issues it is
//! about, and `behavior: true` says that something works differently after the update. The text
//! is one sentence without issue numbers: people look through the notes for what they ran into
//! ([`ChangeText::problems`]).
//!
//! In the changelogs each line is marked as new, fixed or changed (`` `New` ``) and ends with its
//! issues in a comment the web page doesn't show (`<!-- issues: 312, 1199 -->`), which
//! `.github/release-notice.sh` reads ([`section`] writes them, [`parse_line`] reads them back).
//! Versions up to 0.14 have the older form: "Features" and "Fixes", with `(#312)` in the text.
//!
//! A change can be one of its version's highlights, a card at the top of What's new: the front
//! matter gives its place (`highlight: 1` to `4`) and, optionally, its picture (`media: name`, the
//! files `.changeset/media/<name>.webp` and `<name>-dark.webp`), and each language block starts
//! with the card's title as a `# Title` line. The title is the card's only; the changelog keeps the text alone,
//! plus a `### Highlights` section at the top of the version ([`section`]).
//!
//! A highlight can be shown in steps, on a page of its own after the update: each language block
//! goes on with a `## Step` line and what it says, for each step, and step N's picture is
//! `<name>-N.webp` ([`pictures`]). The changelogs keep the steps in comments the web page doesn't
//! show (`<!-- step: Step | what it says -->`).

use std::fmt::Write as _;

/// Languages of the notes. English is the source and the fallback. Not the interface's languages
/// (`arke_lang::LANGS`): a language added there needs no release notes of its own, and a test of
/// `cargo xtask i18n` checks that each of these is one of those.
pub const LANGS: [&str; 3] = ["en", "zh-TW", "zh-CN"];

/// How big a change is, as in semver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bump {
    /// A fix.
    Patch,
    /// A feature.
    Minor,
    /// A breaking change.
    Major,
}

impl Bump {
    /// Reads `patch`, `minor` or `major`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "patch" => Some(Self::Patch),
            "minor" => Some(Self::Minor),
            "major" => Some(Self::Major),
            _ => None,
        }
    }

    /// The word [`Self::parse`] reads.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Patch => "patch",
            Self::Minor => "minor",
            Self::Major => "major",
        }
    }

    /// The heading of this kind of change in the changelogs of versions up to 0.14.
    pub fn heading(self, lang: &str) -> &'static str {
        match (self, lang) {
            (Self::Major, "zh-TW") => "重大變更",
            (Self::Major, "zh-CN") => "重大变更",
            (Self::Major, _) => "Breaking changes",
            (Self::Minor, "zh-TW" | "zh-CN") => "新功能",
            (Self::Minor, _) => "Features",
            (Self::Patch, "zh-TW") => "修正",
            (Self::Patch, "zh-CN") => "修复",
            (Self::Patch, _) => "Fixes",
        }
    }
}

/// The part of Arke a change is about: the notes list the changes by it, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Area {
    /// The sidebar (favorites, workspaces, drives, the shelf) and Home.
    Sidebar,
    /// Tabs, split panes and windows.
    Tabs,
    /// The context menu.
    Menu,
    /// The file list's views, icons, tags and how Arke looks.
    Views,
    /// The preview pane and Quick Look.
    Preview,
    /// Search.
    Search,
    /// What is done with files, archives and discs.
    Files,
    /// Network drives, shares and servers.
    Network,
    /// Keyboard shortcuts.
    Shortcuts,
    /// Touch and screen readers.
    Access,
    /// Settings, updates and whatever has no area of its own.
    Settings,
    /// Only on Linux.
    Linux,
}

impl Area {
    /// Every area, in the order the notes list them.
    pub const ALL: [Self; 12] = [
        Self::Sidebar,
        Self::Tabs,
        Self::Menu,
        Self::Views,
        Self::Preview,
        Self::Search,
        Self::Files,
        Self::Network,
        Self::Shortcuts,
        Self::Access,
        Self::Settings,
        Self::Linux,
    ];

    /// What a changeset calls it (`area: sidebar`).
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::Tabs => "tabs",
            Self::Menu => "menu",
            Self::Views => "views",
            Self::Preview => "preview",
            Self::Search => "search",
            Self::Files => "files",
            Self::Network => "network",
            Self::Shortcuts => "shortcuts",
            Self::Access => "access",
            Self::Settings => "settings",
            Self::Linux => "linux",
        }
    }

    /// The area `slug` names.
    pub fn parse(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.slug() == slug.trim())
    }

    /// The slugs, for a message ("sidebar, tabs, …").
    pub fn slugs() -> String {
        Self::ALL.map(Self::slug).join(", ")
    }

    /// Its heading in the notes in `lang`.
    pub fn heading(self, lang: &str) -> &'static str {
        // English, Traditional Chinese, Simplified Chinese.
        let [en, tw, cn] = match self {
            Self::Sidebar => ["Sidebar and Home", "側邊欄與首頁", "侧边栏与主页"],
            Self::Tabs => [
                "Tabs, panes and windows",
                "分頁、窗格與視窗",
                "标签页、窗格与窗口",
            ],
            Self::Menu => ["Context menu", "右鍵選單", "右键菜单"],
            Self::Views => [
                "Views, icons and appearance",
                "檢視、圖示與外觀",
                "视图、图标与外观",
            ],
            Self::Preview => ["Preview", "預覽", "预览"],
            Self::Search => ["Search", "搜尋", "搜索"],
            Self::Files => [
                "File operations and archives",
                "檔案操作與壓縮檔",
                "文件操作与压缩文件",
            ],
            Self::Network => ["Network locations", "網路位置", "网络位置"],
            Self::Shortcuts => ["Keyboard shortcuts", "快速鍵", "快捷键"],
            Self::Access => [
                "Touch and screen readers",
                "觸控與螢幕閱讀器",
                "触屏与屏幕阅读器",
            ],
            Self::Settings => [
                "Settings, updates and more",
                "設定、更新與其他",
                "设置、更新与其他",
            ],
            Self::Linux => ["Linux", "Linux", "Linux"],
        };
        in_lang(lang, en, tw, cn)
    }

    /// Whether `heading` is an area's, in any language.
    fn is_heading(heading: &str) -> bool {
        Self::ALL
            .iter()
            .any(|a| LANGS.iter().any(|l| a.heading(l) == heading.trim()))
    }
}

/// The one of the three texts that is in `lang`.
fn in_lang(lang: &str, en: &'static str, tw: &'static str, cn: &'static str) -> &'static str {
    match lang {
        "zh-TW" => tw,
        "zh-CN" => cn,
        _ => en,
    }
}

/// What a change is to someone reading the notes: the mark in front of its line. In the order the
/// lines of an area are listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Something Arke couldn't do before.
    New,
    /// Something that didn't work right before.
    Fixed,
    /// Something that works differently after the update.
    Changed,
}

impl Kind {
    /// The mark in `lang`.
    pub fn label(self, lang: &str) -> &'static str {
        match self {
            Self::New => in_lang(lang, "New", "新增", "新增"),
            Self::Fixed => in_lang(lang, "Fixed", "修正", "修复"),
            Self::Changed => in_lang(lang, "Changed", "改變", "改变"),
        }
    }

    /// The kind `label` marks in some language, with the mark as written.
    fn read(label: &str) -> Option<(Self, &'static str)> {
        [Self::New, Self::Fixed, Self::Changed]
            .into_iter()
            .flat_map(|kind| LANGS.map(|l| (kind, kind.label(l))))
            .find(|(_, l)| *l == label)
    }
}

/// Front matter key of the part of the notes a change is listed in (`area: sidebar`).
pub const AREA_KEY: &str = "area";
/// Front matter key of a change that makes something work differently (`behavior: true`).
pub const BEHAVIOR_KEY: &str = "behavior";
/// Front matter key of the GitHub issues a change is about (`issues: [312, 1199]`), and what the
/// comment at the end of its line in the changelogs starts with.
pub const ISSUES_KEY: &str = "issues";
/// Front matter key of a highlight's place among its version's cards (`highlight: 1`).
pub const HIGHLIGHT_KEY: &str = "highlight";
/// Front matter key of a highlight's picture (`media: top-layout`).
pub const MEDIA_KEY: &str = "media";
/// The most highlights a version has.
pub const MAX_HIGHLIGHTS: u8 = 4;
/// What the comment of a highlight's step in the changelogs starts with.
const STEP_KEY: &str = "step";
/// Between a step's title and its text there.
const STEP_SEPARATOR: &str = " | ";

/// One step of a highlight: what to do, and more about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// What to do, in a few words.
    pub title: String,
    /// What it says once it is the one shown.
    pub text: String,
}

/// The names of a highlight's pictures, `media` in its front matter: one for each of its steps, or
/// the one of a highlight without any.
pub fn pictures(media: &str, steps: usize) -> Vec<String> {
    if steps == 0 {
        return vec![media.to_owned()];
    }
    (1..=steps).map(|n| format!("{media}-{n}")).collect()
}

/// A changeset's front matter, for writing one.
#[derive(Clone, Copy, Debug)]
pub struct Front<'a> {
    /// How big the change is.
    pub bump: Bump,
    /// The part of the notes it is listed in.
    pub area: Area,
    /// Whether something works differently after the update.
    pub behavior: bool,
    /// The GitHub issues it is about.
    pub issues: &'a [u64],
    /// Its place among the version's highlights, if it is one.
    pub highlight: Option<u8>,
    /// The name of its picture, if it has one.
    pub media: Option<&'a str>,
}

impl Front<'_> {
    /// The changeset file's contents, with `texts` (`(language, text)`, English first).
    pub fn to_file(&self, texts: &[(&str, &str)]) -> String {
        let mut out = format!(
            "---\ndefault: {}\n{AREA_KEY}: {}\n",
            self.bump.name(),
            self.area.slug()
        );
        if self.behavior {
            let _ = writeln!(out, "{BEHAVIOR_KEY}: true");
        }
        if !self.issues.is_empty() {
            let _ = writeln!(out, "{ISSUES_KEY}: [{}]", listed(self.issues));
        }
        if let Some(place) = self.highlight {
            let _ = writeln!(out, "{HIGHLIGHT_KEY}: {place}");
        }
        if let Some(media) = self.media {
            let _ = writeln!(out, "{MEDIA_KEY}: {media}");
        }
        out.push_str("---\n");
        for (lang, text) in texts {
            if *lang != "en" {
                let _ = write!(out, "\n<!-- {lang} -->");
            }
            let _ = write!(out, "\n{}\n", text.trim());
        }
        out
    }
}

/// `312, 1199`
fn listed(issues: &[u64]) -> String {
    let numbers: Vec<String> = issues.iter().map(u64::to_string).collect();
    numbers.join(", ")
}

/// Reads `312, 1199` or `312 1199`; `None` when something else is in it.
pub fn parse_issues(list: &str) -> Option<Vec<u64>> {
    list.split([',', ' '])
        .filter(|n| !n.is_empty())
        .map(|n| n.parse::<u64>().ok())
        .collect()
}

/// One changeset: its bump and its text in each language it was written in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeText {
    /// How big the change is.
    pub bump: Bump,
    /// The part of the notes it is listed in; `None` when it names none there is.
    pub area: Option<Area>,
    /// Whether something works differently after the update.
    pub behavior: bool,
    /// The GitHub issues it is about.
    pub issues: Vec<u64>,
    /// Its place among the version's highlights (1 first), or `None` for an ordinary change.
    pub highlight: Option<u8>,
    /// The name of its picture (`.changeset/media/<name>.webp`, `<name>-dark.webp`), if any.
    pub media: Option<String>,
    /// Front matter lines that say nothing Arke knows.
    unread: Vec<String>,
    /// `(language, text)`, English first.
    texts: Vec<(String, String)>,
    /// `(language, card title)`: the `# Title` lines.
    titles: Vec<(String, String)>,
    /// `(language, steps)`: the `## Step` lines and what is under each.
    steps: Vec<(String, Vec<Step>)>,
}

impl ChangeText {
    /// Reads `---\ndefault: minor\n---\ntext`; with several packages the largest bump wins.
    /// The keys above (`area`, `media`, …) aren't packages: they never bump a version. What is
    /// wrong in the rest is for [`Self::problems`] to tell.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let rest = text.strip_prefix("---\n")?;
        let (front, body) = rest.split_once("\n---")?;
        let mut bump = None;
        let mut area = None;
        let mut behavior = false;
        let mut issues = Vec::new();
        let mut highlight = None;
        let mut media = None;
        let mut unread = Vec::new();
        for line in front.lines() {
            let Some((key, value)) = line.split_once(':') else {
                if !line.trim().is_empty() {
                    unread.push(line.trim().to_owned());
                }
                continue;
            };
            // A `#` starts a comment, as in YAML.
            let value = value.split('#').next().unwrap_or_default().trim();
            let value = value.trim_matches(['"', '\'']);
            let read = match key.trim() {
                AREA_KEY => {
                    area = Area::parse(value);
                    // `problems` says which there are.
                    true
                }
                BEHAVIOR_KEY => {
                    behavior = value == "true";
                    behavior || value == "false"
                }
                ISSUES_KEY => {
                    let list = value
                        .strip_prefix('[')
                        .and_then(|v| v.strip_suffix(']'))
                        .and_then(parse_issues);
                    let read = list.is_some();
                    issues = list.unwrap_or_default();
                    read
                }
                HIGHLIGHT_KEY => {
                    highlight = value.parse::<u8>().ok();
                    highlight.is_some()
                }
                MEDIA_KEY => {
                    media = (!value.is_empty()).then(|| value.to_string());
                    true
                }
                _ => {
                    let package = Bump::parse(value);
                    bump = bump.max(package);
                    package.is_some()
                }
            };
            if !read {
                unread.push(line.trim().to_owned());
            }
        }
        let bump = bump?;
        let mut texts: Vec<(String, String)> = vec![("en".into(), String::new())];
        for line in body.trim_start_matches('-').lines() {
            if let Some(lang) = marker(line) {
                texts.push((lang.into(), String::new()));
            } else if let Some((_, text)) = texts.last_mut() {
                text.push_str(line);
                text.push('\n');
            }
        }
        let mut titles = Vec::new();
        let mut steps = Vec::new();
        for (lang, text) in &mut texts {
            let own = take_steps(text);
            if !own.is_empty() {
                steps.push((lang.clone(), own));
            }
            let trimmed = text.trim();
            *text = match trimmed.strip_prefix("# ") {
                Some(after_hash) => {
                    let (title, rest) = after_hash.split_once('\n').unwrap_or((after_hash, ""));
                    if !title.trim().is_empty() {
                        titles.push((lang.clone(), title.trim().to_string()));
                    }
                    rest.trim().to_string()
                }
                None => trimmed.to_string(),
            };
        }
        texts.retain(|(lang, text)| lang == "en" || !text.is_empty());
        Some(Self {
            bump,
            area,
            behavior,
            issues,
            highlight,
            media,
            unread,
            texts,
            titles,
            steps,
        })
    }

    /// The mark in front of its line in the notes.
    pub fn kind(&self) -> Kind {
        if self.behavior || self.bump == Bump::Major {
            Kind::Changed
        } else if self.bump == Bump::Minor {
            Kind::New
        } else {
            Kind::Fixed
        }
    }

    /// The area it is listed in. One that names none (a release refuses it, a build before that
    /// doesn't) goes with whatever has no area of its own.
    fn listed_in(&self) -> Area {
        self.area.unwrap_or(Area::Settings)
    }

    /// What keeps it out of a release, besides a missing translation: no area or an unknown one,
    /// a front matter line nothing reads, and a text that is missing, isn't one sentence or has
    /// an issue number in it.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.area.is_none() {
            out.push(format!(
                "{AREA_KEY}: is missing or unknown; use one of {}",
                Area::slugs()
            ));
        }
        if !self.has("en") {
            out.push("no text".to_owned());
        }
        for line in &self.unread {
            out.push(format!("\"{line}\" isn't understood"));
        }
        for (lang, text) in &self.texts {
            if !one_sentence(text) {
                out.push(format!("the {lang} text is more than one sentence"));
            }
        }
        for (lang, text) in self.texts.iter().chain(&self.titles) {
            if has_issue_number(text) {
                out.push(format!(
                    "the {lang} text has an issue number: put it in {ISSUES_KEY}: [N]"
                ));
            }
        }
        for (lang, steps) in &self.steps {
            for Step { title, text } in steps {
                if title.is_empty() || text.is_empty() {
                    out.push(format!("a step in {lang} has no title or no text"));
                }
                if [title, text].iter().any(|s| has_issue_number(s)) {
                    out.push(format!(
                        "the {lang} steps have an issue number: put it in {ISSUES_KEY}: [N]"
                    ));
                }
                // Neither would read back from the changelogs' comment.
                if title.contains('|') || [title, text].iter().any(|s| s.contains("--")) {
                    out.push(format!("a step in {lang} has a | in its title, or a --"));
                }
            }
            if self.highlight.is_none() {
                out.push(format!("steps in {lang} without {HIGHLIGHT_KEY}: N"));
            }
        }
        if !self.steps.is_empty() {
            let count = |lang: &str| {
                (self.steps.iter())
                    .find(|(l, _)| l == lang)
                    .map(|s| s.1.len())
            };
            if LANGS.iter().any(|lang| count(lang) != count("en")) {
                out.push("not as many steps in every language".to_owned());
            }
        }
        out
    }

    /// The names of its pictures (`.changeset/media/<name>.webp`, `<name>-dark.webp`), one for each
    /// step if it has any; none without `media`.
    pub fn pictures(&self) -> Vec<String> {
        let media = self.media.as_deref();
        media.map_or_default(|media| pictures(media, self.steps("en").len()))
    }

    /// The steps it is shown in, in `lang`, or the English ones when they weren't translated;
    /// empty for a change without any.
    pub fn steps(&self, lang: &str) -> &[Step] {
        self.steps
            .iter()
            .find(|(l, _)| l == lang)
            .or_else(|| self.steps.iter().find(|(l, _)| l == "en"))
            .map_or(&[], |(_, steps)| steps)
    }

    /// The card title in `lang`, or the English one when it wasn't translated; `None` without
    /// any.
    pub fn title(&self, lang: &str) -> Option<&str> {
        self.titles
            .iter()
            .find(|(l, _)| l == lang)
            .or_else(|| self.titles.iter().find(|(l, _)| l == "en"))
            .map(|(_, t)| t.as_str())
    }

    /// Whether the card title was written in `lang`.
    pub fn has_title(&self, lang: &str) -> bool {
        self.titles.iter().any(|(l, _)| l == lang)
    }

    /// The text in `lang`, or the English one when it wasn't translated.
    pub fn text(&self, lang: &str) -> &str {
        self.texts
            .iter()
            .find(|(l, _)| l == lang)
            .or_else(|| self.texts.first())
            .map_or("", |(_, t)| t.as_str())
    }

    /// Whether the change was written in `lang`.
    pub fn has(&self, lang: &str) -> bool {
        self.texts.iter().any(|(l, t)| l == lang && !t.is_empty())
    }
}

/// Takes the steps off the end of a language block: each `## Step` line, and what is under it up to
/// the next one, on one line.
fn take_steps(text: &mut String) -> Vec<Step> {
    let mut before = String::new();
    let mut steps: Vec<Step> = Vec::new();
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            steps.push(Step {
                title: title.trim().to_owned(),
                text: String::new(),
            });
        } else if let Some(step) = steps.last_mut() {
            if !line.trim().is_empty() {
                join(&mut step.text, line.trim());
            }
        } else {
            before.push_str(line);
            before.push('\n');
        }
    }
    *text = before;
    steps
}

/// Whether `text` is a single sentence: none of its full stops, exclamation or question marks has
/// another sentence after it. A dot inside a word (`.py`, 0.15) and a mark inside quotes don't end
/// one.
fn one_sentence(text: &str) -> bool {
    let text = text.trim();
    let ends = text.char_indices().any(|(at, c)| {
        let after = &text[at + c.len_utf8()..];
        match c {
            '.' | '!' | '?' => after.starts_with(char::is_whitespace),
            '。' | '！' | '？' => {
                !after.is_empty() && !after.starts_with(['」', '』', '”', '）'])
            }
            _ => false,
        }
    });
    !ends && !text.contains("\n\n")
}

/// Whether `text` has a `#123` in it.
fn has_issue_number(text: &str) -> bool {
    text.split('#')
        .skip(1)
        .any(|after| after.starts_with(|c: char| c.is_ascii_digit()))
}

/// `<!-- zh-TW -->` starts the Traditional Chinese text.
fn marker(line: &str) -> Option<&'static str> {
    let inner = line
        .trim()
        .strip_prefix("<!--")?
        .strip_suffix("-->")?
        .trim();
    LANGS[1..].iter().copied().find(|l| *l == inner)
}

/// File name of the changelog in `lang`.
pub fn changelog_file(lang: &str) -> &'static str {
    match lang {
        "zh-TW" => "CHANGELOG.zh-TW.md",
        "zh-CN" => "CHANGELOG.zh-CN.md",
        _ => "CHANGELOG.md",
    }
}

/// What a new changelog in `lang` starts with.
pub fn changelog_header(lang: &str) -> &'static str {
    match lang {
        "zh-TW" => {
            "# 更新紀錄\n\n由 `cargo xtask version` 從 `.changeset/` 的檔案產生；英文版是 [CHANGELOG.md](CHANGELOG.md)。\n\n"
        }
        "zh-CN" => {
            "# 更新日志\n\n由 `cargo xtask version` 根据 `.changeset/` 中的文件生成；英文版是 [CHANGELOG.md](CHANGELOG.md)。\n\n"
        }
        _ => {
            "# Changelog\n\nGenerated by `cargo xtask version` from the files in `.changeset/`.\n\n"
        }
    }
}

/// The heading of a version's highlights in `lang`.
pub fn highlights_heading(lang: &str) -> &'static str {
    in_lang(lang, "Highlights", "重點", "重点")
}

/// The heading of what works differently after the update in `lang`.
pub fn behavior_heading(lang: &str) -> &'static str {
    in_lang(
        lang,
        "What works differently now",
        "用起來不一樣的地方",
        "用起来不一样的地方",
    )
}

/// The heading over a feature release's folded areas in `lang`, and the line under it. For the
/// web page: Arke's own page lists the areas without them.
fn areas_heading(lang: &str) -> (&'static str, &'static str) {
    (
        in_lang(
            lang,
            "Find the problem you had",
            "找你遇到的問題",
            "找你遇到的问题",
        ),
        in_lang(
            lang,
            "Open a part below, or press Ctrl+F and search for a word.",
            "打開下面的分區看，或按 Ctrl+F 搜尋關鍵字。",
            "打开下面的分区看，或按 Ctrl+F 搜索关键字。",
        ),
    )
}

/// Whether `heading` is the highlights' heading, in any language (the GitHub release is English
/// whatever language Arke shows).
pub fn is_highlights_heading(heading: &str) -> bool {
    LANGS
        .iter()
        .any(|l| highlights_heading(l) == heading.trim())
}

/// What goes between a highlight's title and its text in `lang`.
fn title_separator(lang: &str) -> &'static str {
    match lang {
        "zh-TW" | "zh-CN" => "：",
        _ => ": ",
    }
}

/// `text` as a list item goes on after `- `: wrapped lines indented under the first.
fn wrapped(text: &str) -> String {
    text.lines().collect::<Vec<_>>().join("\n  ")
}

/// A highlight's line in the changelog: `- **Title**: text`, and at the end, in comments the web
/// page doesn't show, its picture (`<!-- media: name -->`) and its steps
/// (`<!-- step: Step | what it says -->`).
fn highlight_line(change: &ChangeText, lang: &str) -> String {
    let text = wrapped(change.text(lang));
    let mut out = match change.title(lang) {
        Some(title) => format!("- **{title}**{}{text}", title_separator(lang)),
        None => format!("- {text}"),
    };
    if let Some(media) = &change.media {
        let _ = write!(out, " <!-- {MEDIA_KEY}: {media} -->");
    }
    for Step { title, text } in change.steps(lang) {
        let _ = write!(out, " <!-- {STEP_KEY}: {title}{STEP_SEPARATOR}{text} -->");
    }
    out.push('\n');
    out
}

/// A change's line in the changelog: `` - `New` text ``, and the issues it is about at the end in
/// a comment the web page doesn't show (`<!-- issues: 312, 1199 -->`).
fn change_line(change: &ChangeText, lang: &str) -> String {
    let mut out = format!(
        "- `{}` {}",
        change.kind().label(lang),
        wrapped(change.text(lang))
    );
    if !change.issues.is_empty() {
        let _ = write!(out, " <!-- {ISSUES_KEY}: {} -->", listed(&change.issues));
    }
    out.push('\n');
    out
}

/// How many of an area's changes are new and how many fixed, in `lang` ("10 new, 4 fixed").
fn counts_text(changes: &[&ChangeText], lang: &str) -> String {
    let count = |kind| changes.iter().filter(|c| c.kind() == kind).count();
    let parts: Vec<String> = [Kind::New, Kind::Fixed]
        .into_iter()
        .map(|kind| (count(kind), kind))
        .filter(|(n, _)| *n > 0)
        .map(|(n, kind)| match (kind, lang) {
            (_, "zh-TW") => format!("{n} 項{}", kind.label(lang)),
            (_, "zh-CN") => format!("{n} 项{}", kind.label(lang)),
            (Kind::Fixed, _) => format!("{n} fixed"),
            _ => format!("{n} new"),
        })
        .collect();
    parts.join(in_lang(lang, ", ", "、", "、"))
}

/// `changes` as a version's notes in `lang`: the highlights in their order, then what works
/// differently now, then the areas, each with what is new before what is fixed. A version with
/// highlights, a feature release, folds its areas, each under a line with its counts; the few
/// lines of a fix release are listed openly, as folding them only hides them. A highlight is
/// listed in its area too: the changelog stays complete without the cards.
pub fn section(changes: &[&ChangeText], lang: &str) -> String {
    let mut out = String::new();
    let mut highlights: Vec<&ChangeText> = changes
        .iter()
        .copied()
        .filter(|c| c.highlight.is_some())
        .collect();
    let folded = !highlights.is_empty();
    // Stable: two at the same place keep the order of their files.
    highlights.sort_by_key(|c| c.highlight);
    if folded {
        let _ = write!(out, "### {}\n\n", highlights_heading(lang));
        for c in highlights {
            out.push_str(&highlight_line(c, lang));
        }
        out.push('\n');
    }
    let (behavior, mut rest): (Vec<&ChangeText>, Vec<&ChangeText>) = changes
        .iter()
        .copied()
        .partition(|c| c.kind() == Kind::Changed);
    if !behavior.is_empty() {
        let _ = write!(out, "### {}\n\n", behavior_heading(lang));
        for c in behavior {
            out.push_str(&change_line(c, lang));
        }
        out.push('\n');
    }
    if folded && !rest.is_empty() {
        let (heading, hint) = areas_heading(lang);
        let _ = write!(out, "### {heading}\n\n{hint}\n\n");
    }
    // Stable: the changes of a kind keep the order of their files.
    rest.sort_by_key(|c| (c.listed_in(), c.kind()));
    for changes in rest.chunk_by(|a, b| a.listed_in() == b.listed_in()) {
        let Some(heading) = changes.first().map(|c| c.listed_in().heading(lang)) else {
            continue;
        };
        if folded {
            let _ = write!(
                out,
                "{FOLD_START}{heading}</b> {}</summary>\n\n",
                counts_text(changes, lang)
            );
        } else {
            let _ = write!(out, "### {heading}\n\n");
        }
        for c in changes {
            out.push_str(&change_line(c, lang));
        }
        out.push('\n');
        if folded {
            let _ = write!(out, "{FOLD_END}\n\n");
        }
    }
    out.trim_end().to_string()
}

/// A folded area on the web page, up to its heading; its counts and `</summary>` follow.
const FOLD_START: &str = "<details><summary><b>";
/// The end of a folded area.
const FOLD_END: &str = "</details>";

/// One version in a changelog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Its version, as in the heading (`0.10.2`).
    pub version: String,
    /// Its release date, if the heading has one.
    pub date: Option<String>,
    /// Its notes.
    pub blocks: Vec<Block>,
}

/// A piece of a version's notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// `### Features`
    Heading(String),
    /// `- item`, continuation lines joined
    Item(String),
    /// Any other paragraph
    Text(String),
}

/// The versions in a changelog, newest first as written: `## 0.3.0 (2026-11-13)` sections.
pub fn parse_changelog(md: &str) -> Vec<Release> {
    let md = md.replace("\r\n", "\n");
    let mut out = Vec::new();
    for part in md.split("\n## ").skip(1) {
        let (head, body) = part.split_once('\n').unwrap_or((part, ""));
        let (version, date) = match head.split_once(" (") {
            Some((v, d)) => (v.trim(), Some(d.trim_end_matches(')').trim().to_string())),
            None => (head.trim(), None),
        };
        out.push(Release {
            version: version.to_string(),
            date,
            blocks: parse_blocks(body),
        });
    }
    out
}

/// `md` (notes or a whole changelog) without what [`section`] writes for the web page: a folded
/// area becomes a heading, and the line that says how to look through them goes. Arke reads its
/// notes this way, and gets them this way for an update: versions up to 0.14 know headings and
/// list items only.
pub fn unfolded(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    for line in md.lines() {
        let trimmed = line.trim();
        if let Some((heading, _)) = trimmed
            .strip_prefix(FOLD_START)
            .and_then(|rest| rest.split_once("</b>"))
        {
            let _ = writeln!(out, "### {heading}");
            continue;
        }
        let web_only = trimmed == FOLD_END
            || LANGS.iter().any(|lang| {
                let (heading, hint) = areas_heading(lang);
                trimmed == hint || trimmed.strip_prefix("### ") == Some(heading)
            });
        if !web_only {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Headings, items and paragraphs of a notes body (a changelog section or a GitHub release),
/// folded areas as headings like the open ones.
pub fn parse_blocks(body: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    // Whether the last block can take a continuation line.
    let mut open = false;
    for line in unfolded(body).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            open = false;
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            out.push(Block::Heading(h.trim().to_string()));
            open = false;
        } else if let Some(item) = trimmed.strip_prefix("- ") {
            out.push(Block::Item(item.trim().to_string()));
            open = true;
        } else if open && let Some(Block::Item(text) | Block::Text(text)) = out.last_mut() {
            join(text, trimmed);
        } else {
            out.push(Block::Text(trimmed.to_string()));
            open = true;
        }
    }
    out
}

/// Appends a wrapped line: a space between words, nothing between CJK characters.
fn join(text: &mut String, line: &str) {
    let ascii_edge = text.chars().last().is_some_and(|c| c.is_ascii())
        || line.starts_with(|c: char| c.is_ascii());
    if ascii_edge && !text.is_empty() {
        text.push(' ');
    }
    text.push_str(line);
}

/// One of a version's highlights, read back from its changelog line (see [`section`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Highlight {
    /// The card's title (empty when the line has none).
    pub title: String,
    /// What it says, as the change's own line in the changelog says it.
    pub text: String,
    /// The name of its picture, if it has one.
    pub media: Option<String>,
    /// The steps it is shown in; empty for one that is a card only.
    pub steps: Vec<Step>,
}

/// `text` without its HTML comments (trimmed when it had any), and what each comment said.
fn without_comments(text: &str) -> (String, Vec<&str>) {
    if !text.contains("<!--") {
        return (text.to_string(), Vec::new());
    }
    let mut out = String::with_capacity(text.len());
    let mut said = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("<!--") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 4..];
        let Some(close) = after.find("-->") else {
            // Not closed: not a comment.
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        said.push(after[..close].trim());
        rest = &after[close + 3..];
    }
    out.push_str(rest);
    (out.trim().to_string(), said)
}

/// A highlight's changelog item (`**Title**: text <!-- media: name -->`, the `- ` taken off).
pub fn parse_highlight(item: &str) -> Highlight {
    let (item, said) = without_comments(item);
    let media = said
        .iter()
        .find_map(|c| c.strip_prefix(MEDIA_KEY)?.strip_prefix(':'))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty());
    let steps = said
        .iter()
        .filter_map(|c| c.strip_prefix(STEP_KEY)?.strip_prefix(':'))
        .filter_map(|step| step.split_once(STEP_SEPARATOR))
        .map(|(title, text)| Step {
            title: title.trim().to_owned(),
            text: text.trim().to_owned(),
        })
        .collect();
    let item = item.trim();
    if let Some(titled) = item.strip_prefix("**")
        && let Some((title, text)) = titled.split_once("**")
    {
        return Highlight {
            title: title.trim().to_string(),
            text: text.trim_start_matches([':', '：']).trim().to_string(),
            media,
            steps,
        };
    }
    Highlight {
        title: String::new(),
        text: item.to_string(),
        media,
        steps,
    }
}

/// A change's line in the notes, read back from its changelog item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// What it is marked as, with the mark as written; `None` in the notes of versions up to
    /// 0.14, whose headings say it.
    pub mark: Option<(Kind, &'static str)>,
    /// What it says, without the mark, the comments and the issue numbers at its end.
    pub text: String,
    /// The GitHub issues it is about.
    pub issues: Vec<u64>,
}

/// Reads a changelog item, the `- ` taken off: `` `New` text <!-- issues: 312, 1199 --> ``, or as
/// versions up to 0.14 have it, `text (#312, #1199)`.
pub fn parse_line(item: &str) -> Line {
    let (text, said) = without_comments(item);
    let mut issues: Vec<u64> = said
        .iter()
        .filter_map(|c| parse_issues(c.strip_prefix(ISSUES_KEY)?.strip_prefix(':')?))
        .flatten()
        .collect();
    let mut text = text.trim();
    let mark = text
        .strip_prefix('`')
        .and_then(|rest| rest.split_once('`'))
        .and_then(|(label, rest)| Some((Kind::read(label)?, rest)));
    if let Some((_, rest)) = mark {
        text = rest.trim_start();
    }
    // "(#1, #2) (#3)" at the end.
    while let Some(inside) = text.strip_suffix(')')
        && let Some((before, numbers)) = inside.rsplit_once('(')
        && let Some(numbers) = numbers
            .split([',', ' '])
            .filter(|n| !n.is_empty())
            .map(|n| n.strip_prefix('#')?.parse::<u64>().ok())
            .collect::<Option<Vec<u64>>>()
        && !numbers.is_empty()
    {
        issues.extend(numbers);
        text = before.trim_end();
    }
    Line {
        mark: mark.map(|(mark, _)| mark),
        text: text.to_string(),
        issues,
    }
}

/// The items under one heading of a version's notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// The heading.
    pub heading: String,
    /// Its items.
    pub blocks: Vec<Block>,
}

/// A version's notes by area (see [`by_area`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByArea {
    /// What works differently now, when anything does.
    pub behavior: Option<Group>,
    /// The areas, in the order of the notes.
    pub areas: Vec<Group>,
}

/// The notes in `blocks` (without the highlights, see [`split_highlights`]) by area; `None` for
/// those of versions up to 0.14, which list features and fixes.
pub fn by_area(blocks: &[Block]) -> Option<ByArea> {
    let is_behavior = |h: &str| LANGS.iter().any(|l| behavior_heading(l) == h.trim());
    if !blocks
        .iter()
        .any(|b| matches!(b, Block::Heading(h) if is_behavior(h) || Area::is_heading(h)))
    {
        return None;
    }
    let mut areas: Vec<Group> = Vec::new();
    for block in blocks {
        match block {
            Block::Heading(heading) => areas.push(Group {
                heading: heading.clone(),
                blocks: Vec::new(),
            }),
            Block::Item(_) => {
                if let Some(group) = areas.last_mut() {
                    group.blocks.push(block.clone());
                }
            }
            // Nothing the notes have: `section` writes only headings and items.
            Block::Text(_) => {}
        }
    }
    areas.retain(|g| !g.blocks.is_empty());
    let behavior = areas
        .iter()
        .position(|g| is_behavior(&g.heading))
        .map(|at| areas.remove(at));
    Some(ByArea { behavior, areas })
}

/// A version's notes taken apart for What's new: its highlights, in order, and the rest without
/// the highlights' section.
pub fn split_highlights(blocks: &[Block]) -> (Vec<Highlight>, Vec<Block>) {
    let mut highlights = Vec::new();
    let mut rest = Vec::new();
    let mut inside = false;
    for block in blocks {
        match block {
            Block::Heading(heading) => {
                inside = is_highlights_heading(heading);
                if !inside {
                    rest.push(block.clone());
                }
            }
            Block::Item(item) if inside => highlights.push(parse_highlight(item)),
            Block::Text(_) if inside => {}
            _ => rest.push(block.clone()),
        }
    }
    (highlights, rest)
}

/// `rest` (see [`split_highlights`]) without the items a highlight already says, and without a
/// heading whose items were all highlights: what What's new lists under the cards.
pub fn without_highlighted(rest: &[Block], highlights: &[Highlight]) -> Vec<Block> {
    /// Drops the group's heading when it had items and none is left.
    fn close(out: &mut Vec<Block>, group: Option<(usize, bool, bool)>) {
        if let Some((at, had, has)) = group
            && had
            && !has
        {
            out.remove(at);
        }
    }
    // Without the mark and the issues, which only the change's own line has.
    let highlighted: Vec<String> = highlights
        .iter()
        .map(|h| parse_line(&h.text).text)
        .collect();
    let said = |item: &str| highlighted.contains(&parse_line(item).text);
    let mut out: Vec<Block> = Vec::new();
    // Where the current heading is in `out`, and whether its group had items and still has.
    let mut group: Option<(usize, bool, bool)> = None;
    for block in rest {
        match block {
            Block::Heading(_) => {
                close(&mut out, group.take());
                group = Some((out.len(), false, false));
                out.push(block.clone());
            }
            Block::Item(item) => {
                let kept = !said(item);
                if let Some((_, had, has)) = &mut group {
                    *had = true;
                    *has |= kept;
                }
                if kept {
                    out.push(block.clone());
                }
            }
            Block::Text(_) => {
                if let Some((_, _, has)) = &mut group {
                    *has = true;
                }
                out.push(block.clone());
            }
        }
    }
    close(&mut out, group);
    out
}

/// Markdown inline markup dropped for display: `**bold**`, `` `code` `` and `[text](url)`, and
/// HTML comments (a highlight's `<!-- media: name -->`).
pub fn plain(text: &str) -> String {
    let (text, _) = without_comments(text);
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after
            .split_once("](")
            .and_then(|(label, tail)| tail.find(')').map(|close| (label, &tail[close + 1..])))
        {
            Some((label, tail)) if !label.contains('[') => {
                out.push_str(label);
                rest = tail;
            }
            _ => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace("**", "").replace('`', "")
}

/// `0.3.0`, `0.4.0-rc.1` -> `((0, 3, 0), stable?)`.
pub fn triple(version: &str) -> Option<((u64, u64, u64), bool)> {
    let (base, pre) = match version.split_once('-') {
        Some((b, _)) => (b, true),
        None => (version, false),
    };
    let mut parts = base.trim().split('.').map(|p| p.parse::<u64>().ok());
    let t = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some((t, !pre))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    #[test]
    fn reads_changesets_like_knope() {
        let c =
            ChangeText::parse("---\ndefault: minor\n---\n\nTabs can be reordered by dragging\n")
                .unwrap();
        assert_eq!(c.bump, Bump::Minor);
        assert_eq!(c.text("en"), "Tabs can be reordered by dragging");
        assert!(ChangeText::parse("no front matter").is_none());
        // Windows line endings; with several packages the largest bump wins.
        let c = ChangeText::parse("---\r\na: patch\r\nb: major\r\n---\r\nx\r\n").unwrap();
        assert_eq!(c.bump, Bump::Major);
    }

    #[test]
    fn changesets_carry_translations_and_fall_back_to_english() {
        let front = Front {
            bump: Bump::Patch,
            area: Area::Menu,
            behavior: false,
            issues: &[],
            highlight: None,
            media: None,
        };
        let file = front.to_file(&[
            ("en", "Fixed it"),
            ("zh-TW", "修好了"),
            ("zh-CN", "修好了 "),
        ]);
        assert!(
            file.starts_with("---\ndefault: patch\narea: menu\n---\n\nFixed it\n"),
            "{file}"
        );
        let c = ChangeText::parse(&file).unwrap();
        assert_eq!((c.bump, c.area), (Bump::Patch, Some(Area::Menu)));
        assert_eq!(c.text("en"), "Fixed it");
        assert_eq!(c.text("zh-TW"), "修好了");
        assert_eq!(c.text("zh-CN"), "修好了");
        let only_en = ChangeText::parse("---\ndefault: patch\n---\n\nFixed it\n").unwrap();
        assert!(!only_en.has("zh-TW"));
        assert_eq!(only_en.text("zh-TW"), "Fixed it");
        // An empty translation block counts as missing.
        let empty = ChangeText::parse("---\ndefault: patch\n---\nA\n\n<!-- zh-CN -->\n\n").unwrap();
        assert!(!empty.has("zh-CN"));
    }

    /// A change with `front` (its lines after `default`) and `text`.
    fn change(bump: &str, front: &str, text: &str) -> ChangeText {
        ChangeText::parse(&format!("---\ndefault: {bump}\n{front}\n---\n{text}\n")).unwrap()
    }

    #[test]
    fn the_front_matter_says_where_a_change_belongs() {
        let c = change(
            "minor",
            "area: sidebar # the shelf\nbehavior: true\nissues: [312, 1199]",
            "Pin it",
        );
        assert_eq!(c.area, Some(Area::Sidebar));
        assert!(c.behavior);
        assert_eq!(c.issues, [312, 1199]);
        assert_eq!(c.kind(), Kind::Changed);
        assert_eq!(c.problems(), Vec::<String>::new());
        // Written by xtask and read again.
        let file = Front {
            bump: c.bump,
            area: Area::Sidebar,
            behavior: c.behavior,
            issues: &c.issues,
            highlight: None,
            media: None,
        }
        .to_file(&[("en", "Pin it")]);
        assert_eq!(ChangeText::parse(&file).unwrap(), c);
        let kind = |bump| change(bump, "area: menu", "X").kind();
        assert_eq!(
            [kind("minor"), kind("patch"), kind("major")],
            [Kind::New, Kind::Fixed, Kind::Changed]
        );
    }

    #[test]
    fn what_a_release_refuses_is_told() {
        let told = |front: &str, text: &str| change("patch", front, text).problems().join("\n");
        assert_eq!(told("area: menu\nissues: []", "A fix"), "");
        let missing = told("", "A fix");
        assert!(missing.contains("area") && missing.contains("sidebar, tabs"));
        assert!(told("area: side", "A fix").contains("unknown"));
        // A key or a value nobody reads would otherwise be lost without a word.
        assert!(told("area: menu\nbehaviour: true", "A fix").contains("behaviour: true"));
        assert!(told("area: menu\nbehavior: yes", "A fix").contains("behavior: yes"));
        assert!(told("area: menu\nbehavior", "A fix").contains("\"behavior\""));
        assert!(told("area: menu\nissues: #12", "A fix").contains("issues: #12"));
        assert!(told("area: menu\nissues: [#12]", "A fix").contains("issues: [#12]"));
        assert!(told("area: menu", "").contains("no text"));
        assert!(told("area: menu", "A fix (#12)").contains("issue number"));
        assert!(told("area: menu", "# As in #12\nA fix").contains("issue number"));
        assert!(told("area: menu", "A fix. And more").contains("en text is more than one"));
        assert!(
            told("area: menu", "A fix\n<!-- zh-TW -->\n修好了。還有別的")
                .contains("zh-TW text is more than one")
        );
    }

    #[test]
    fn one_sentence_is_told_from_two() {
        for one in [
            "Drop files on a .py or .js script",
            "Arke 0.15 is out.",
            "Wrapped\nover two lines",
            "修好了。",
            "會先問「要取代嗎？」再繼續",
            "Open with… asks once",
        ] {
            assert!(one_sentence(one), "{one}");
        }
        for two in [
            "One. Two",
            "One?\nTwo",
            "第一句。第二句",
            "真的嗎？是的",
            "A paragraph\n\nAnother",
        ] {
            assert!(!one_sentence(two), "{two}");
        }
    }

    #[test]
    fn areas_have_a_slug_and_a_heading_of_their_own() {
        for area in Area::ALL {
            assert_eq!(Area::parse(area.slug()), Some(area));
        }
        assert_eq!(Area::parse("Sidebar"), None);
        for lang in LANGS {
            let headings: std::collections::BTreeSet<_> =
                Area::ALL.iter().map(|a| a.heading(lang)).collect();
            assert_eq!(headings.len(), Area::ALL.len(), "{lang}");
        }
        assert!(Area::ALL.is_sorted(), "listed in the order of `ALL`");
        assert!(Area::is_heading("側邊欄與首頁") && !Area::is_heading("Fixes"));
    }

    /// A fix release: its areas are listed openly, in the order of the areas, what is new first,
    /// each line with its mark and its issues.
    #[test]
    fn a_fix_release_lists_its_areas_openly() {
        let fix = change(
            "patch",
            "area: menu\nissues: [2436, 7]",
            "A fix\n<!-- zh-TW -->\n修正一項",
        );
        let feat = change("minor", "area: menu", "A feature");
        let other = change("patch", "area: sidebar", "Wrapped\nline");
        assert_eq!(
            section(&[&fix, &feat, &other], "en"),
            "### Sidebar and Home\n\n- `Fixed` Wrapped\n  line\n\n### Context menu\n\n- `New` A feature\n- `Fixed` A fix <!-- issues: 2436, 7 -->"
        );
        assert_eq!(
            section(&[&fix, &feat], "zh-TW"),
            "### 右鍵選單\n\n- `新增` A feature\n- `修正` 修正一項 <!-- issues: 2436, 7 -->"
        );
        let nowhere = change("patch", "", "Lost?");
        assert_eq!(
            section(&[&nowhere], "en"),
            "### Settings, updates and more\n\n- `Fixed` Lost?",
            "a change without an area is still listed"
        );
    }

    /// A feature release: its highlights, what works differently now, then the areas folded.
    const FEATURE: &str = "### Highlights\n\n- **Tags**: Tag anything <!-- media: tags -->\n\n### What works differently now\n\n- `Changed` Swipes select <!-- issues: 2409 -->\n\n### Find the problem you had\n\nOpen a part below, or press Ctrl+F and search for a word.\n\n<details><summary><b>Context menu</b> 1 fixed</summary>\n\n- `Fixed` A fix\n\n</details>\n\n<details><summary><b>Views, icons and appearance</b> 2 new, 1 fixed</summary>\n\n- `New` Tag anything <!-- issues: 312 -->\n- `New` Black\n- `Fixed` Bigger icons\n\n</details>";

    #[test]
    fn a_feature_release_folds_its_areas() {
        let changes = [
            change("patch", "area: views", "Bigger icons"),
            change(
                "minor",
                "area: views\nissues: [312]\nhighlight: 1\nmedia: tags",
                "# Tags\nTag anything",
            ),
            change("minor", "area: views", "Black"),
            change("patch", "area: menu", "A fix"),
            change(
                "patch",
                "area: access\nbehavior: true\nissues: [2409]",
                "Swipes select",
            ),
        ];
        let changes: Vec<&ChangeText> = changes.iter().collect();
        assert_eq!(section(&changes, "en"), FEATURE);
        let tw = section(&changes, "zh-TW");
        assert!(
            tw.contains("<summary><b>檢視、圖示與外觀</b> 2 項新增、1 項修正</summary>"),
            "{tw}"
        );
        assert!(tw.contains("### 用起來不一樣的地方\n\n- `改變` "), "{tw}");
    }

    /// Folded or open, the notes read back the same: what works differently and the areas, each
    /// line taken apart.
    #[test]
    fn the_areas_read_back() {
        let (highlights, rest) = split_highlights(&parse_blocks(FEATURE));
        assert_eq!(highlights[0].media.as_deref(), Some("tags"));
        let whole = by_area(&rest).unwrap();
        let behavior = whole.behavior.unwrap();
        assert_eq!(behavior.heading, "What works differently now");
        let lines: Vec<Line> = behavior
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Item(item) => Some(parse_line(item)),
                _ => None,
            })
            .collect();
        assert_eq!(
            lines,
            [Line {
                mark: Some((Kind::Changed, "Changed")),
                text: "Swipes select".into(),
                issues: vec![2409],
            }]
        );
        let areas = |by_area: &ByArea| -> Vec<(String, usize)> {
            by_area
                .areas
                .iter()
                .map(|g| (g.heading.clone(), g.blocks.len()))
                .collect()
        };
        assert_eq!(
            areas(&by_area(&rest).unwrap()),
            [
                ("Context menu".to_owned(), 1),
                ("Views, icons and appearance".to_owned(), 3)
            ]
        );
        // Under the cards, without what they say.
        let others = by_area(&without_highlighted(&rest, &highlights)).unwrap();
        assert_eq!(areas(&others)[1].1, 2);
        // The older form has none.
        assert_eq!(by_area(&parse_blocks("### Fixes\n\n- A fix (#1)")), None);
    }

    /// Versions up to 0.14 read headings and items only: what they get has no other markup.
    #[test]
    fn unfolded_notes_are_headings_and_items() {
        let notes = unfolded(FEATURE);
        assert!(!notes.contains("<details>") && !notes.contains("</details>"));
        assert!(!notes.contains("Ctrl+F") && !notes.contains("Find the problem"));
        assert!(
            notes.contains("### Context menu\n\n- `Fixed` A fix\n"),
            "{notes}"
        );
        assert_eq!(parse_blocks(&notes), parse_blocks(FEATURE));
        let old = "# Changelog\n\n## 0.3.0 (2026-11-13)\n\n### Fixes\n\n- A fix\n";
        assert_eq!(unfolded(old), old);
    }

    #[test]
    fn lines_read_back_in_both_forms() {
        let line = |mark, text: &str, issues: &[u64]| Line {
            mark,
            text: text.into(),
            issues: issues.to_vec(),
        };
        assert_eq!(
            parse_line("`新增` 可以拖曳 <!-- issues: 312, 1199 -->"),
            line(Some((Kind::New, "新增")), "可以拖曳", &[312, 1199])
        );
        assert_eq!(
            parse_line("Pick one. (#1, #2) (#3 #4)"),
            line(None, "Pick one.", &[3, 4, 1, 2])
        );
        // Code at the start is no mark, a number inside no issue list.
        assert_eq!(
            parse_line("`tag:work` finds them, as in #5 (or so)"),
            line(None, "`tag:work` finds them, as in #5 (or so)", &[])
        );
        assert_eq!(parse_line("(#1)"), line(None, "", &[1]));
    }

    #[test]
    fn changelogs_read_back_as_versions_and_blocks() {
        let md = "# Changelog\n\nIntro.\n\n## 0.3.0 (2026-11-13)\n\n### Features\n\n- One\n- Two\n  wrapped\n\n## 0.1.0\n\nFirst release.\n\n- **Bold** item\n";
        let releases = parse_changelog(md);
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].version, "0.3.0");
        assert_eq!(releases[0].date.as_deref(), Some("2026-11-13"));
        assert_eq!(
            releases[0].blocks,
            [
                Block::Heading("Features".into()),
                Block::Item("One".into()),
                Block::Item("Two wrapped".into()),
            ]
        );
        assert_eq!(releases[1].date, None);
        assert_eq!(
            releases[1].blocks,
            [
                Block::Text("First release.".into()),
                Block::Item("**Bold** item".into()),
            ]
        );
    }

    #[test]
    fn wrapped_chinese_lines_join_without_a_space() {
        let blocks = parse_blocks("- 第一行\n  第二行\n- word\n  next");
        assert_eq!(
            blocks,
            [
                Block::Item("第一行第二行".into()),
                Block::Item("word next".into())
            ]
        );
    }

    #[test]
    fn markup_is_dropped_for_display() {
        assert_eq!(
            plain("**Never freezes.** Run `arke --uninstall`"),
            "Never freezes. Run arke --uninstall"
        );
        assert_eq!(
            plain("[arke.exe](https://example.com/x) · [b](u)"),
            "arke.exe · b"
        );
        assert_eq!(plain("a [bracket] stays"), "a [bracket] stays");
    }

    #[test]
    fn versions_compare_by_triple_and_prerelease() {
        assert_eq!(triple("0.3.0"), Some(((0, 3, 0), true)));
        assert_eq!(triple("0.4.0-rc.1"), Some(((0, 4, 0), false)));
        assert_eq!(triple("0.4"), None);
        assert_eq!(triple("x.y.z"), None);
    }

    const HIGHLIGHTED: &str = "---\ndefault: minor\narea: views\nissues: [388]\nhighlight: 2\nmedia: top-layout # beside it\n---\n\n# Top layouts\nChoose how the top of the window looks\n\n<!-- zh-TW -->\n# 三種頂部版面\n視窗頂部可以選三種排法\n\n<!-- zh-CN -->\n# 三种顶部布局\n窗口顶部可以选三种排法\n";

    #[test]
    fn highlight_keys_never_bump_the_version() {
        let c = ChangeText::parse(HIGHLIGHTED).unwrap();
        assert_eq!(c.bump, Bump::Minor);
        assert_eq!(c.highlight, Some(2));
        assert_eq!(c.media.as_deref(), Some("top-layout"));
        let fix =
            ChangeText::parse("---\ndefault: patch\nhighlight: 1\nmedia: major\n---\nA fix\n")
                .unwrap();
        assert_eq!(
            fix.bump,
            Bump::Patch,
            "a picture named like a bump is still a picture"
        );
        assert_eq!(fix.media.as_deref(), Some("major"));
        assert!(
            ChangeText::parse("---\nhighlight: 1\nmedia: x\n---\nNo bump\n").is_none(),
            "only a highlight's keys: no package to bump"
        );
        let plain = ChangeText::parse("---\ndefault: patch\n---\nA fix\n").unwrap();
        assert_eq!((plain.highlight, plain.media), (None, None));
    }

    #[test]
    fn card_titles_are_the_cards_only() {
        let c = ChangeText::parse(HIGHLIGHTED).unwrap();
        assert_eq!(c.title("en"), Some("Top layouts"));
        assert_eq!(c.title("zh-TW"), Some("三種頂部版面"));
        assert_eq!(c.text("en"), "Choose how the top of the window looks");
        assert_eq!(c.text("zh-CN"), "窗口顶部可以选三种排法");
        assert!(c.has_title("zh-CN"));
        let untitled = ChangeText::parse(
            "---\ndefault: minor\nhighlight: 1\n---\nA thing\n<!-- zh-TW -->\n# 標題\n一件事\n",
        )
        .unwrap();
        assert!(!untitled.has_title("en") && untitled.has_title("zh-TW"));
        assert_eq!(untitled.text("zh-TW"), "一件事");
        assert_eq!(
            untitled.title("zh-CN"),
            None,
            "no English title to fall back on"
        );
        // A `#123` at the start is no title.
        let issue = ChangeText::parse("---\ndefault: patch\n---\n#123 is fixed\n").unwrap();
        assert_eq!(
            (issue.title("en"), issue.text("en")),
            (None, "#123 is fixed")
        );
        // Written by xtask and read again.
        let file = Front {
            bump: Bump::Minor,
            area: Area::Settings,
            behavior: false,
            issues: &[],
            highlight: Some(1),
            media: Some("cards"),
        }
        .to_file(&[("en", "# Cards\nWhat's new has cards")]);
        let again = ChangeText::parse(&file).unwrap();
        assert_eq!(
            (
                again.highlight,
                again.media.as_deref(),
                again.title("en"),
                again.text("en")
            ),
            (
                Some(1),
                Some("cards"),
                Some("Cards"),
                "What's new has cards"
            )
        );
    }

    #[test]
    fn highlights_lead_the_section_and_stay_in_their_group() {
        let first = change(
            "minor",
            "area: views\nhighlight: 1",
            "# Cards\nWhat's new has cards\nwrapped\n<!-- zh-TW -->\n# 卡片\n新功能頁有卡片",
        );
        let second = ChangeText::parse(HIGHLIGHTED).unwrap();
        let fix = change("patch", "area: views", "A fix");
        let notes = section(&[&fix, &second, &first], "en");
        assert!(
            notes.starts_with("### Highlights\n\n- **Cards**: What's new has cards\n  wrapped\n- **Top layouts**: Choose how the top of the window looks <!-- media: top-layout -->\n\n### "),
            "{notes}"
        );
        assert!(
            notes.contains("\n- `New` Choose how the top of the window looks <!-- issues: 388 -->\n- `New` What's new has cards\n  wrapped\n- `Fixed` A fix\n"),
            "{notes}"
        );
        assert!(section(&[&second], "zh-TW").starts_with(
            "### 重點\n\n- **三種頂部版面**：視窗頂部可以選三種排法 <!-- media: top-layout -->\n"
        ));
        assert!(!section(&[&fix], "en").contains("Highlights"));
    }

    #[test]
    fn the_highlights_read_back_from_a_changelog() {
        // As 0.12.0 has it, in the form of versions up to 0.14.
        let md = "# Changelog\n\n## 0.12.0 (2026-12-10)\n\n### Highlights\n\n- **Cards**: What's new has cards\n  wrapped\n- **Top layouts**: Choose how the top of the window looks (#388) <!-- media: top-layout -->\n\n### Features\n\n- Choose how the top of the window looks (#388)\n- What's new has cards\n  wrapped\n- Another feature\n\n### Fixes\n\n- A fix\n";
        let release = &parse_changelog(md)[0];
        let (highlights, rest) = split_highlights(&release.blocks);
        assert_eq!(
            highlights,
            [
                Highlight {
                    title: "Cards".into(),
                    text: "What's new has cards wrapped".into(),
                    media: None,
                    steps: vec![],
                },
                Highlight {
                    title: "Top layouts".into(),
                    text: "Choose how the top of the window looks (#388)".into(),
                    media: Some("top-layout".into()),
                    steps: vec![],
                },
            ]
        );
        // The rest is the changelog as before; under the cards, without what they say.
        assert_eq!(rest[0], Block::Heading("Features".into()));
        assert_eq!(rest.len(), 6);
        assert_eq!(
            without_highlighted(&rest, &highlights),
            [
                Block::Heading("Features".into()),
                Block::Item("Another feature".into()),
                Block::Heading("Fixes".into()),
                Block::Item("A fix".into()),
            ]
        );
        // A group that was all highlights goes with them.
        let only = without_highlighted(
            &[
                Block::Heading("Features".into()),
                Block::Item("What's new has cards wrapped".into()),
                Block::Heading("Fixes".into()),
                Block::Item("A fix".into()),
            ],
            &highlights,
        );
        assert_eq!(
            only,
            [Block::Heading("Fixes".into()), Block::Item("A fix".into())]
        );
        // Without highlights, nothing is taken.
        let (none, same) = split_highlights(&rest);
        assert!(none.is_empty());
        assert_eq!(same, rest);
    }

    #[test]
    fn a_highlight_line_without_a_title_or_picture_reads_as_text() {
        assert_eq!(
            parse_highlight("Just text"),
            Highlight {
                title: String::new(),
                text: "Just text".into(),
                media: None,
                steps: vec![],
            }
        );
        assert_eq!(
            parse_highlight("**標題**：說明 <!-- media: a-b -->"),
            Highlight {
                title: "標題".into(),
                text: "說明".into(),
                media: Some("a-b".into()),
                steps: vec![],
            }
        );
        assert!(is_highlights_heading("重点") && !is_highlights_heading("Features"));
    }

    const STEPS: &str = "---\ndefault: minor\narea: files\nhighlight: 1\nmedia: tags\n---\n\n# Tags\nFiles can have tags\n\n## Drag a tag onto a file\nIt gets the tag.\nIt keeps it when it moves.\n\n## Search by tag\nType tag: and its name.\n\n<!-- zh-TW -->\n# 標籤\n檔案可以貼標籤\n\n## 把標籤拖到檔案上\n就貼好了。\n搬走也還在。\n\n## 用標籤搜尋\n輸入 tag: 和名稱。\n\n<!-- zh-CN -->\n# 标签\n文件可以贴标签\n\n## 把标签拖到文件上\n就贴好了。\n\n## 用标签搜索\n输入 tag: 和名称。\n";

    #[test]
    fn a_highlight_can_have_steps() {
        let step = |title: &str, text: &str| Step {
            title: title.into(),
            text: text.into(),
        };
        let c = ChangeText::parse(STEPS).unwrap();
        assert_eq!(c.problems(), Vec::<String>::new());
        assert_eq!(
            c.text("en"),
            "Files can have tags",
            "the text is without them"
        );
        let en = [
            step(
                "Drag a tag onto a file",
                "It gets the tag. It keeps it when it moves.",
            ),
            step("Search by tag", "Type tag: and its name."),
        ];
        assert_eq!(c.steps("en"), en);
        assert_eq!(
            c.steps("zh-TW")[0],
            step("把標籤拖到檔案上", "就貼好了。搬走也還在。")
        );
        // In the changelog they are in comments: the page shows the text alone, and they read back.
        let notes = section(&[&c], "en");
        let (highlights, rest) = split_highlights(&parse_blocks(&notes));
        assert_eq!(highlights[0].steps, en);
        assert_eq!(highlights[0].text, "Files can have tags");
        assert_eq!(highlights[0].media.as_deref(), Some("tags"));
        assert!(!format!("{rest:?}").contains("Search by tag"), "{rest:?}");
        assert_eq!(pictures("tags", en.len()), ["tags-1", "tags-2"]);
        assert_eq!(pictures("tags", 0), ["tags"]);
    }

    #[test]
    fn steps_that_would_not_read_back_are_refused() {
        let problems = |from: &str, to: &str| {
            let changed = STEPS.replacen(from, to, 1);
            assert_ne!(changed, STEPS, "{from}");
            ChangeText::parse(&changed).unwrap().problems().join("; ")
        };
        assert!(problems("## 用标签搜索\n输入 tag: 和名称。\n", "").contains("every language"));
        assert!(problems("Type tag: and its name.", "").contains("no text"));
        assert!(problems("Search by tag", "Search | tag").contains("a | in its title"));
        assert!(problems("Type tag:", "Type --> tag:").contains("or a --"));
        assert!(problems("its name.", "its name (#12).").contains("issue number"));
        assert!(problems("highlight: 1\n", "").contains("without highlight"));
    }

    #[test]
    fn comments_are_dropped_for_display() {
        assert_eq!(
            plain("**Top layouts**: Pick one (#388) <!-- media: top-layout -->"),
            "Top layouts: Pick one (#388)"
        );
        assert_eq!(plain("a <!-- open"), "a <!-- open");
    }

    /// The changelogs in the repo parse, every version is in all three, and the Chinese ones use
    /// their own headings.
    #[test]
    fn the_changelogs_in_the_repo_match() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |lang: &str| {
            parse_changelog(&std::fs::read_to_string(root.join(changelog_file(lang))).unwrap())
        };
        let en = read("en");
        assert!(!en.is_empty());
        for lang in &LANGS[1..] {
            let other = read(lang);
            let versions = |r: &[Release]| r.iter().map(|r| r.version.clone()).collect::<Vec<_>>();
            assert_eq!(versions(&other), versions(&en), "{lang}");
            for (a, b) in en.iter().zip(&other) {
                let shape = |r: &Release| {
                    r.blocks
                        .iter()
                        .map(|b| matches!(b, Block::Item(_)))
                        .collect::<Vec<_>>()
                };
                assert_eq!(shape(b), shape(a), "{lang} {}: same items", a.version);
                for block in &b.blocks {
                    if let Block::Heading(h) = block {
                        assert!(
                            highlights_heading(lang) == h
                                || behavior_heading(lang) == h
                                || Area::ALL.iter().any(|a| a.heading(lang) == h)
                                || [Bump::Major, Bump::Minor, Bump::Patch]
                                    .iter()
                                    .any(|k| k.heading(lang) == h),
                            "{lang} {}: heading {h}",
                            a.version
                        );
                    }
                }
            }
        }
    }
}
