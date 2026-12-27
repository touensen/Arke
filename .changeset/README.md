# Changesets

One file per user-visible change (the changesets and knope format), in English with a
Traditional and a Simplified Chinese translation, since Arke shows the notes in the user's
language (Settings › About › What's new):

```md
---
default: minor
area: tabs
issues: [312, 1199]
---

Tabs can be reordered by dragging

<!-- zh-TW -->
分頁可以拖曳排序

<!-- zh-CN -->
标签页可以拖动排序
```

People look through the notes to find out whether the problem they had is fixed, so each text is
one short sentence in the words they would look for, about one thing: no internals, no list of
details, no way through the settings unless the change is useless without it. Two things people
would look for separately are two changesets.

- `default` is `patch` (fix), `minor` (feature) or `major` (breaking). The notes mark the line as
  fixed or new accordingly.
- `area` is the part of the notes it is listed in, one of:

  | `area` | Heading | What belongs there |
  | --- | --- | --- |
  | `sidebar` | Sidebar and Home | favorites, workspaces, drives, the Shelf |
  | `tabs` | Tabs, panes and windows | |
  | `menu` | Context menu | |
  | `views` | Views, icons and appearance | the file list, columns, sorting, tags, the status row |
  | `preview` | Preview | the preview pane and Quick Look |
  | `search` | Search | |
  | `files` | File operations and archives | also discs, sharing, the Recycle Bin |
  | `network` | Network locations | |
  | `shortcuts` | Keyboard shortcuts | |
  | `access` | Touch and screen readers | |
  | `settings` | Settings, updates and more | also what fits nowhere else |
  | `linux` | Linux | whatever only Linux users see |

- `issues` are the GitHub issues it is about, if any. They never go in the text: the release
  workflow reads them from here (through a comment in the notes) to tell the reporters and close
  the issues, and the notes don't show them.
- `behavior: true` marks what works differently after the update, for someone who does what they
  always did. These lines come first in the notes, under "What works differently now" instead of
  their area, so keep it for changes people have to know about.

Create one with

```bash
cargo xtask change minor "..." --area tabs --issues 312,1199 --zh-TW "..." --zh-CN "..."
```

(and `--behavior`). `cargo xtask status` lists the ones still missing a translation. It fails, as
`cargo xtask version` and the tests do, when a changeset has no area or an unknown one, a line in
the front matter nothing reads, an issue number in a text, or a text of more than one sentence.
`cargo xtask version` (which needs every translation) writes them into `CHANGELOG.md`,
`CHANGELOG.zh-TW.md` and `CHANGELOG.zh-CN.md` and deletes them.

## Highlights

Up to four changes of a feature release are its highlights: cards at the top of What's new, the
first one large and the others under it. `highlight` is the card's place (1 to 4), `media` the
name of its picture, and each language starts with the card's title as a `# Title` line (the
changelog lists the text alone, as usual). The text is one sentence here too, drawn on the
picture. A version with highlights folds its areas on the release page; without any, as in a fix
release, they are listed openly:

```md
---
default: minor
area: views
issues: [388]
highlight: 1
media: top-layout
---

# Top layouts
Choose how the top of the window looks: Arke's own, like File Explorer, or compact

<!-- zh-TW -->
# 三種頂部版面
視窗頂部可以選三種排法：Arke 預設、像檔案總管、精簡

<!-- zh-CN -->
# 三种顶部布局
窗口顶部可以选三种排法：Arke 默认、像文件资源管理器、精简
```

The picture is two files in `.changeset/media/`, `top-layout.webp` for the light theme and
`top-layout-dark.webp` for the dark, each at most 500 KB. It is the whole card's background, drawn
at 1.5x: 1426 x 630 for the first card, 702 x 668 for the second, 700 x 322 for the third and
fourth. The card's text goes on the left 34% of the first and 41% of the third and fourth, so leave
that calm, and on a plate along the bottom of the second. In a small window the left side is cut
off and the text goes under the picture. `media` is optional.

### In steps

Highlights can be shown a page each instead, in a tab that opens once after the update, with a
few steps and a picture or a clip for every one. Give each language block `## Step` lines after
its text, each with one or two sentences under it, the same number in every language:

```md
# Tags
Files and folders can have tags, which the search finds too.

## Drag a tag onto a file
Take one from the bottom right corner and drop it on a file or a folder.

## Search by tag
Search for "tag:" and its name, or click the tag.
```

`media: tags` then names a picture for each step: `tags-1.webp` and `tags-1-dark.webp` for the
first, `tags-2.webp` and so on, each at most 500 KB. A picture is 1224 x 912 with a clear
background (the page draws its own under it), an animated WebP for a clip, which plays over and
over; let its last frame stay for a second or so. With animations turned off the last frame is
what people see, so end on the result. Give all of a release's highlights steps or none. What a
highlight's "Try it" button does goes by its picture's name (`try_it` in
`crates/app/src/workspace/highlights_page.rs`); without an entry there it has none.

`cargo xtask change minor "..." --area views --highlight 1 --media top-layout` writes the front
matter; `cargo xtask status` checks the titles, the pictures and that there are at most four,
and `cargo xtask version` adds a `### Highlights` section to the version in the changelogs and
moves the pictures into `crates/app/assets/whats_new/` in place of the last ones. A version
without highlights keeps them: someone who updates past the feature release to a fix release
still gets its cards.
