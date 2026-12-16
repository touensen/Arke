//! GPUI tests: checks over the source: design tokens, UI text and which layer code is in.

use super::*;

/// Design system check: outside `theme.rs` (arke-ui), no literal colors or ad hoc radii, shadows,
/// font sizes or Tailwind-style spacing shortcuts, in the app or the widgets. Everything goes
/// through `theme` tokens. Test code (`tests.rs`, `tests/`) is exempt.
#[test]
fn ui_code_uses_theme_tokens() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let sources = rust_sources(&crates.join("app").join("src"))
        .into_iter()
        .filter(|(name, _)| name != "tests.rs" && !name.starts_with("tests/"))
        .map(|(name, path)| (format!("app/{name}"), path))
        .chain(
            rust_sources(&crates.join("ui").join("src"))
                .into_iter()
                .filter(|(name, _)| name != "theme.rs")
                .map(|(name, path)| (format!("ui/{name}"), path)),
        );
    let forbidden = [
        ("rgb(0x", "literal color: use a theme semantic color"),
        ("rgba(0x", "literal color: use a theme semantic color"),
        ("hsla(", "literal color: use a theme semantic color"),
        (".rounded_", "radius: use .rounded(theme::R_*)"),
        (".shadow_sm(", "shadow: use theme::elev_*"),
        (".shadow_md(", "shadow: use theme::elev_*"),
        (".shadow_lg(", "shadow: use theme::elev_*"),
        ("text_size(px(", "font size: use theme::FS_*"),
    ];
    let spacing = [
        "gap_", "px_", "py_", "pl_", "pr_", "pt_", "pb_", "mx_", "my_", "ml_", "mr_", "mt_", "mb_",
        "p_", "m_",
    ];
    let mut problems = Vec::new();
    for (name, path) in sources {
        let source = std::fs::read_to_string(&path).unwrap();
        for (no, line) in source.lines().enumerate() {
            for (pattern, why) in forbidden {
                if line.contains(pattern) {
                    problems.push(format!("{name}:{} {why}: {}", no + 1, line.trim()));
                }
            }
            // Shortcuts like `.gap_2()`: an underscore followed by a digit.
            for prefix in spacing {
                let needle = format!(".{prefix}");
                if let Some(at) = line.find(&needle)
                    && line[at + needle.len()..].starts_with(|c: char| c.is_ascii_digit())
                {
                    problems.push(format!(
                        "{name}:{} spacing: use theme::S_*: {}",
                        no + 1,
                        line.trim()
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// i18n checks:
/// 1. No hard-coded UI text (string literals with CJK characters); it belongs in `locales/*.yml`.
///    Developer-facing text (comments, logs, assertions, panic messages) and tests are exempt.
/// 2. Every locale key used in code, tests in `tests/` included, exists in the yml for every
///    language.
#[test]
#[expect(clippy::too_many_lines, reason = "checks every locale key in one pass")]
fn ui_text_comes_from_locales() {
    use std::collections::{BTreeMap, BTreeSet};
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let is_cjk = |c: char| matches!(c, '\u{3000}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}');
    let dev_only = [
        "log::",
        "debug_assert",
        "assert!",
        "assert_eq!",
        "panic!",
        "expect(",
    ];
    let mut hardcoded = Vec::new();
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut defined: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for krate in ["app", "core", "formats", "platform", "ui"] {
        let dir = crates.join(krate);
        for (name, path) in rust_sources(&dir.join("src")) {
            if name == "tests.rs" {
                continue;
            }
            // Test code may spell out the text it expects; its keys must still exist. That
            // includes a module's own `tests.rs` and `tests/` folder.
            let test_code = name.starts_with("tests/")
                || name.ends_with("/tests.rs")
                || name.contains("/tests/");
            let source = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = source.lines().collect();
            let mut in_dev_macro = false;
            // `tn!(` ended the previous line, so the key is this line's first literal.
            let mut counted_key_next = false;
            for (no, line) in lines.iter().enumerate() {
                let trimmed = line.trim_start();
                // A trailing `#[cfg(test)] mod tests` counts as test code.
                if trimmed.starts_with("#[cfg(")
                    && trimmed.contains("test")
                    && lines
                        .get(no + 1)
                        .is_some_and(|l| l.trim_start().starts_with("mod "))
                {
                    break;
                }
                if trimmed.starts_with("//") {
                    continue;
                }
                if dev_only.iter().any(|m| line.contains(m)) {
                    in_dev_macro = !line.trim_end().ends_with(';');
                    continue;
                }
                if in_dev_macro {
                    in_dev_macro = !line.trim_end().ends_with(';');
                    continue;
                }
                let code = line.split(" // ").next().unwrap_or(line);
                // String literals.
                let mut rest = code;
                while let Some(start) = rest.find('"') {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find('"') else { break };
                    let literal = &after[..end];
                    if !test_code && literal.chars().any(is_cjk) {
                        hardcoded.push(format!("{krate}/{name}:{} {literal}", no + 1));
                    }
                    // A key prefix ("op.", to match keys by) is no key.
                    let key_like = literal.contains('.')
                        && !literal.ends_with('.')
                        && !literal.contains(['/', ' ', '{'])
                        && literal.chars().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.'
                        });
                    let before = rest[..start].trim_end();
                    // Counted messages (`tn!`) need both forms.
                    let counted = before.ends_with("tn!(")
                        || (counted_key_next && before.is_empty() && rest.len() == code.len());
                    let in_t = before.ends_with("t!(");
                    let dynamic = ["op.", "type.", "place.", "drive."]
                        .iter()
                        .any(|p| literal.starts_with(p));
                    if key_like && counted {
                        used.insert(format!("{literal}_one"));
                        used.insert(format!("{literal}_other"));
                    } else if key_like && (in_t || dynamic) {
                        used.insert(literal.to_owned());
                    }
                    rest = &after[end + 1..];
                }
                counted_key_next = code.trim_end().ends_with("tn!(");
            }
        }
        // arke-ui and arke-platform have no strings of their own: the app hands them the few
        // they show, and words the platform's errors itself.
        if dir.join("locales").is_dir() {
            read_locale_keys(&dir.join("locales"), &mut defined);
        }
    }
    assert!(
        hardcoded.is_empty(),
        "UI text hard-coded in source:\n{}",
        hardcoded.join("\n")
    );
    let languages: BTreeSet<String> = [
        "en", "zh-TW", "zh-CN", "ja", "de", "es", "pt-BR", "ru", "fr", "ko", "th",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let missing: Vec<String> = used
        .iter()
        .filter(|k| {
            defined
                .get(*k)
                .is_none_or(|langs| !languages.is_subset(langs))
        })
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "keys missing from the locale files (or missing a language): {missing:?}"
    );
    let incomplete: Vec<&String> = defined
        .iter()
        .filter(|(_, langs)| !languages.is_subset(langs))
        .map(|(k, _)| k)
        .collect();
    assert!(
        incomplete.is_empty(),
        "keys missing a language: {incomplete:?}"
    );
}

/// Layer checks over every crate's source (`crates/*/src`, `tools/*/src`):
/// 1. The app reaches the operating system through `arke-platform` or its own `platform/` glue:
///    elsewhere it names neither the `windows` crate nor `platform::windows`, so a port to another
///    system has one place to look. Modules that only exist on Windows are listed as exceptions.
/// 2. Modules are `foo.rs` beside `foo/`: no `#[path]` (`mod_module_files` rules out `mod.rs`).
/// 3. NUL-terminated UTF-16 for the Windows API comes from `arke_core::wide`, not another copy.
/// 4. Nothing starts PowerShell but "Open in Terminal": it is slow to start, and some antivirus
///    blocks it, which failed tests that used it to hold a file open.
#[test]
fn code_stays_in_its_layer() {
    // Declared under `#[cfg(windows)]` (or testing Windows behavior) and calling the Windows layer
    // directly by nature: the uninstaller, the legacy tools, the conversion of the windows crate's
    // error, and tests of the Windows code.
    const WINDOWS_ONLY: &[&str] = &[
        "app/legacy_tools.rs",
        "app/uninstall.rs",
        "app/shell.rs",
        "app/tests/live_preview_save.rs",
        "app/tests/live_recycle.rs",
        "app/tests/virtual_drop.rs",
    ];
    // "Open in Terminal" starts the user's PowerShell; that is the feature, not a helper.
    const STARTS_POWERSHELL: &str = "app/platform/windows.rs";
    let sources = workspace_sources();
    let mut problems = Vec::new();
    for (name, path) in &sources {
        // This file spells out the patterns it looks for.
        if name == "app/tests/source_checks.rs" {
            continue;
        }
        let source = std::fs::read_to_string(path).unwrap();
        let shared_app = name.starts_with("app/")
            && !name.starts_with("app/platform")
            && !WINDOWS_ONLY.contains(&name.as_str());
        let lines: Vec<&str> = source.lines().collect();
        let mut utf16_before = false;
        for (no, line) in lines.iter().enumerate() {
            let code = line.split("//").next().unwrap_or(line);
            let mut problem = |why: &str| {
                problems.push(format!("{name}:{} {why}: {}", no + 1, line.trim()));
            };
            if shared_app && names_windows_crate(code) {
                problem("the windows crate outside platform/: call arke-platform");
            }
            if shared_app && code.contains("platform::windows::") {
                problem("platform::windows outside platform/: add a neutral facade");
            }
            if code.trim_start().starts_with("#[path") {
                problem("#[path]: name the file after its module");
            }
            if (code.contains("Command::new(\"powershell") || code.contains("Command::new(\"pwsh"))
                && name != STARTS_POWERSHELL
            {
                problem("PowerShell: use another process");
            }
            let utf16 = code.contains("encode_wide()") || code.contains("encode_utf16()");
            let nul = ["once(0)", "chain([0])", "chain(Some(0))", "chain([0u16])"]
                .iter()
                .any(|n| code.contains(n));
            let collected = code.contains(".collect")
                || lines
                    .get(no + 1)
                    .is_some_and(|next| next.trim_start().starts_with(".collect"));
            let copy = nul && collected && (utf16 || utf16_before);
            if name != "core/wide.rs"
                && (copy || (code.contains("fn wide(") && code.contains("Vec<u16>")))
            {
                problem("a copy of wide(): use arke_core::wide");
            }
            utf16_before = utf16;
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// The controls that stay local ("file function"), each with why it isn't a component.
const STAYS_LOCAL: &[&str] = &[
    // The layout editor's choices of the pane bar's states: one stop of its own keyboard walk
    // each (the editor takes every key), lit by its cursor, not focusable controls.
    "workspace/edit_layout.rs chip",
    // A pane bar button as the layout editor draws it, a picture to drag (its handle is the
    // editor's), never pressed.
    "workspace/edit_layout.rs bar_button",
    // Not a switch control: a text field row for the message sent on a selection change (the
    // external previewer's "Switch" line), drawn with the same command field as its neighbours.
    "workspace/settings_panel/files.rs external_preview_switch",
    // A row of the network dialog's chips read as one radio group, one Tab stop whose arrows
    // pick (#795): the chips are the dialog's own, and the settings' radio group draws tiles.
    "net_dialog.rs chip_group",
    // The open menu's rows as a screen reader is told them, never drawn: the menu draws its
    // rows with MenuRow in its own window.
    "workspace/sidebar/menu.rs told_menu_rows",
    // The list's check boxes show only on hover or while something is checked, inside the
    // row's own hit area (the row takes the click); Checkbox draws a box that is always there.
    "explorer/checks.rs item_checkbox",
    "explorer/checks.rs header_checkbox",
    // Groups of components laid out for one bar (the context bar's chip and toggles, the
    // folder's and the selection's buttons): the controls inside are Button, Toggle and
    // IconButton.
    "explorer/compare.rs render_compare_chip",
    "explorer/view/context_bar.rs render_folder_buttons",
    // Shorthands for `compare::toggle`, `action_button` and `ghost_button`, which draw the
    // Toggle and IconButton components: one per button of the pane bar the user arranges.
    "explorer/compare.rs render_sync_toggle",
    "explorer/compare.rs render_compare_toggle",
    "explorer/view/context_bar.rs selection_button",
    "explorer/bar_layout.rs edit_layout_button",
    // Named like a control, but only lays out a version's highlight cards in What's new (one
    // large, the others under it); `highlight_view` draws each card.
    "workspace/whats_new_page.rs cards",
    // Shorthands for `view::buttons::ghost_button_inked`, which draws an IconButton.
    "explorer/view/buttons.rs ghost_button",
    "explorer/view/buttons.rs ghost_button_turned",
    "explorer/view/buttons.rs ghost_button_signal",
    // The context menu's rows carry access-key underlines, a pin that shows on hover, and
    // submenus that open after a pause; MenuRow is the same look without them.
    "explorer/menu/render.rs pin_button",
    "explorer/menu/render.rs render_menu_row",
    // The top bar's operations button: a progress ring while something runs, a check when
    // it is done, a dot when something finished out of sight.
    "explorer/op_view.rs button",
    // Shorthands for `op_view::text_button`, which draws a subtle Button.
    "explorer/op_view.rs failures_toggle",
    "explorer/op_view.rs clear_button",
    "explorer/op_view.rs cancel_button",
    "explorer/op_view.rs retry_button",
    "explorer/op_view.rs undo_button",
    "explorer/op_view.rs redo_button",
    "explorer/op_view.rs pause_button",
    "explorer/op_view.rs pause_job_button",
    // Names the › for screen readers and hands it to `chevron`, which draws an IconButton.
    "explorer/path_bar.rs chevron_button",
    // A slide of a presentation, not a control.
    "explorer/preview/office.rs slide_card",
    "explorer/preview/office.rs slide_card_at",
    // The video player's controls are drawn on the video, in its own colors (the video
    // tokens), whatever the theme.
    "explorer/preview/video.rs player_button",
    // Quick Look's zoom readouts are pills floating over the preview (R_FULL, overlay),
    // a number that resets the zoom when clicked.
    "explorer/preview/quick_look.rs doc_zoom_chip",
    "explorer/preview/quick_look.rs zoom_chip",
    // The search box's scope: a part of the text box, not a button beside it.
    "explorer/scope.rs render_scope_chip",
    "page_filter.rs scope_chip",
    // A list of failures in a toast, not a card component.
    "explorer/view/toasts.rs failure_list_card",
    // Lays a toast's buttons out in a row; each is a components Button (`toast_button`).
    "explorer/view/toasts.rs toast_buttons",
    // The other pane's button carries that pane's accent edge (signal_line and signal_wash)
    // to say which pane it acts on.
    "explorer/view/context_bar.rs peer_button",
    // The window's buttons: the system takes their clicks (for maximize's snap layouts),
    // and maximized they reach the screen's edge and corner (`caption.rs`).
    "explorer/view/buttons.rs caption_buttons",
    // Home's cards are tiles you open, drag and reorder: their own surface and sizes.
    "home.rs card_label",
    "home.rs card_actions",
    "home.rs quick_card",
    "home.rs place_card",
    // Radio choices in a row, the chosen one filled with the accent (drive letters,
    // protocol): no component has that look.
    "net_dialog.rs chip",
    // Properties' cards report their height for the window's two-column layout, and their
    // rows are aligned label and value columns.
    "properties/cards.rs card",
    "properties/cards.rs general_card",
    "properties/cards.rs time_card",
    "properties/cards.rs security_card",
    "properties/cards.rs space_card",
    "properties/cards.rs space_card_counting",
    // Navigation rows at the sidebar's foot (Home, Settings): a sidebar row's look, with the
    // current place's selection.
    "workspace/home_page.rs render_home_button",
    "workspace/settings_panel.rs render_settings_button",
    // The collapsed sidebar's rail: square buttons the rail's width, named on hover.
    "workspace/rail.rs rail_button",
    "workspace/rail.rs sidebar_toggle",
    // Settings sections and rows built from the components (Card, Switch, Button and the
    // dropdown); `card` and `wrapping_card` are a settings row, not the Card component.
    "workspace/report_page.rs report_card",
    "workspace/settings_panel/rows.rs card",
    "workspace/settings_panel/rows.rs wrapping_card",
    "workspace/settings_panel/appearance.rs font_card",
    "workspace/settings_panel/search_page.rs search_history_card",
    "workspace/update_page.rs update_card",
    // Columns as toggled chips filled with the accent: no component has that look.
    "workspace/settings_panel/sorting.rs column_toggles",
    // Shorthands for `switch_with`, which draws the Switch component.
    "workspace/settings_panel/rows.rs switch",
    "workspace/settings_panel/rows.rs flyout_switch",
    // The dragged tab beside the pointer: a drag preview, not a control.
    "workspace/tabghost.rs ghost_chip",
    // As tall as the tab strip and narrower than any IconButton (24 by 32).
    "workspace/tabstrip.rs strip_scroll_button",
    // The bubble every tooltip draws in: a tooltip, not a control.
    "workspace/tooltips.rs tooltip_card",
];
/// What drawing through a component looks like in a function's body.
const COMPONENTS: &[&str] = &[
    "components::",
    "Button::new",
    "IconButton::new",
    "Toggle::new",
    "Switch::",
    "Checkbox::new",
    "Card::new",
    "MenuRow::new",
    "Keycap::new",
    "Segmented::new",
    "segment(",
    "Link::new",
    "Dropdown::new",
    "DropdownOption::new",
    "Dialog::new",
];
/// The words of a control's name.
const WORDS: &[&str] = &[
    "button",
    "btn",
    "toggle",
    "switch",
    "checkbox",
    "card",
    "chip",
    "menu_row",
    "dialog_button",
    "keycap",
    "segment",
];
/// What a function that draws returns.
const ELEMENTS: &[&str] = &["Div", "AnyElement", "IntoElement", "Stateful", "Svg"];

/// The functions of a trait or an `impl` (the item that starts with `start` in `file`, relative
/// to `crates/`), each with its body as text without whitespace.
fn item_functions(file: &str, start: &str) -> std::collections::BTreeMap<String, String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(file);
    let source = std::fs::read_to_string(&path).unwrap();
    let body = source.split_once(start).expect(start).1;
    let mut out = std::collections::BTreeMap::new();
    let mut current = None;
    // Up to the closing brace of the trait or `impl`, the first one at the margin.
    for line in body.lines().take_while(|line| *line != "}") {
        if let Some(rest) = line.strip_prefix("    fn ") {
            let name = rest.split(['(', '<']).next().unwrap().to_owned();
            out.insert(name.clone(), String::new());
            current = Some(name);
        }
        if let Some(text) = current.as_ref().and_then(|name| out.get_mut(name)) {
            text.extend(line.chars().filter(|c| !c.is_whitespace()));
        }
    }
    out
}

/// A wrapper that sends what it doesn't handle itself on to the object inside (`via`, as in
/// `self.inner`) has every function of the trait, and each one calls the inside's function of the
/// same name, except those in `own`, with the reason they don't. One it leaves out answers with
/// the trait's default, silently; one that doesn't call through (`self.inner.other()` by mistake)
/// is no better. `own` names only functions that really don't call through.
fn assert_passes_everything_on(
    (trait_file, trait_start): (&str, &str),
    (impl_file, impl_start): (&str, &str),
    via: &str,
    own: &[(&str, &str)],
) {
    let all = item_functions(trait_file, trait_start);
    let wrapper = item_functions(impl_file, impl_start);
    let missing: Vec<&String> = all.keys().filter(|f| !wrapper.contains_key(*f)).collect();
    assert!(missing.is_empty(), "{impl_start} leaves out {missing:?}");
    let own_names: Vec<&str> = own.iter().map(|(name, _)| *name).collect();
    let not_through: Vec<&String> = all
        .keys()
        .filter(|f| !own_names.contains(&f.as_str()))
        .filter(|f| !wrapper[*f].contains(&format!("{via}.{f}(")))
        .collect();
    assert!(
        not_through.is_empty(),
        "{impl_start} doesn't call {via}.<the same name> in {not_through:?}: call it, or list the \
         function with the reason it doesn't"
    );
    let stale: Vec<&str> = own_names
        .into_iter()
        .filter(|f| {
            wrapper
                .get(*f)
                .is_none_or(|body| body.contains(&format!("{via}.{f}(")))
        })
        .collect();
    assert!(stale.is_empty(), "listed, but they call through: {stale:?}");
}

/// Arke only ever asks the system through `RemoteShell`, which sends what isn't on a server on to
/// the system's own `Shell`. A function it leaves out answers with the trait's default there,
/// silently: no thumbnail was ever asked of OneDrive in 0.13.0 (#1626), while the system's own
/// answered in every test of it. So it has every one, also those the default would do for.
#[test]
fn the_remote_shell_passes_everything_on() {
    assert!(
        item_functions("app/src/shell.rs", "pub(crate) trait Shell:").len() > 100,
        "found too few functions"
    );
    assert_passes_everything_on(
        ("app/src/shell.rs", "pub(crate) trait Shell:"),
        ("app/src/remote_shell.rs", "impl Shell for RemoteShell {"),
        "self.inner",
        &[(
            "device_thumbnail",
            "only a phone or camera has one, and the default for any other item is none as well",
        )],
    );
}

/// The same for `RoutingFs`, which `Fs` goes through: it forgot `scan_sizes`, so every folder
/// size walk of a local folder ran the trait's slow default.
#[test]
fn the_routing_fs_passes_everything_on() {
    assert_passes_everything_on(
        ("core/src/fs.rs", "pub trait Fs:"),
        ("remote/src/routing.rs", "impl Fs for RoutingFs {"),
        "self.local",
        &[],
    );
}

/// Controls come from `arke_ui::components` (`docs/design.md`): a function in the app named like
/// a control (`...button`, `...toggle`, `...switch`, `...checkbox`, `...card`, `...chip`,
/// `...menu_row`, `...dialog_button`, `...keycap`, `...segment`) that returns an element draws
/// one of the components, or is listed in `STAYS_LOCAL` with the reason it stays local. A new
/// local copy of a control fails here; so does a listed one that is gone (take it off the list).
/// Test code (`tests.rs`, `tests/`, a trailing `mod tests`) is exempt.
#[test]
fn controls_come_from_the_components() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (name, path) in rust_sources(&dir) {
        if name == "tests.rs" || name.starts_with("tests/") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        for (no, line) in lines.iter().enumerate() {
            let code = line.trim_start();
            if code.starts_with("#[cfg(")
                && code.contains("test")
                && lines
                    .get(no + 1)
                    .is_some_and(|l| l.trim_start().starts_with("mod "))
            {
                break;
            }
            let Some(function) = control_fn_name(code, WORDS) else {
                continue;
            };
            // The signature runs to the line that opens the body.
            let opens = (no..lines.len())
                .find(|&i| lines[i].trim_end().ends_with('{') || lines[i].trim_end().ends_with(';'))
                .unwrap_or(no);
            let signature = lines[no..=opens].join(" ");
            let returns = signature.split_once("->").map_or("", |(_, r)| r);
            if !ELEMENTS.iter().any(|e| returns.contains(e)) {
                continue;
            }
            let entry = format!("{name} {function}");
            if STAYS_LOCAL.contains(&entry.as_str()) {
                seen.insert(entry);
                continue;
            }
            // The body ends at the closing brace at the function's indentation.
            let indent = line.len() - code.len();
            let closes = (opens + 1..lines.len())
                .find(|&i| {
                    lines[i].trim() == "}" && lines[i].len() - lines[i].trim_start().len() == indent
                })
                .unwrap_or(lines.len());
            let body = lines[opens + 1..closes].join("\n");
            if !COMPONENTS.iter().any(|c| body.contains(c)) {
                problems.push(format!(
                    "app/{name}:{} {function}: draw it with arke_ui::components, or list it in \
                     STAYS_LOCAL with the reason it stays local",
                    no + 1
                ));
            }
        }
    }
    for entry in STAYS_LOCAL {
        if !seen.contains(*entry) {
            problems.push(format!(
                "{entry}: listed as staying local, but there is no such control: take it off the \
                 list"
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// The name of the function `code` (a line, indentation removed) declares, when it is named like
/// a control: one of `words` in it.
fn control_fn_name<'a>(code: &'a str, words: &[&str]) -> Option<&'a str> {
    if code.starts_with("//") {
        return None;
    }
    let at = code.find("fn ")?;
    // `fn` as a word: at the start, or after `pub(crate) `, `const ` and the like.
    if at > 0 && !code[..at].ends_with(' ') {
        return None;
    }
    let rest = &code[at + 3..];
    let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))?;
    let name = &rest[..end];
    let declares = rest[end..].starts_with(['(', '<']);
    (declares && words.iter().any(|w| name.contains(w))).then_some(name)
}

/// Arke's code isn't written for one third party: no source, tests included, names a particular
/// sync client or office suite, let alone checks for one by name (a sync provider's name, a
/// ProgID). What a fix does for one program it does for every program that behaves the same way
/// (#319). The names are spelled in pieces so that this file doesn't name them either.
#[test]
fn no_code_is_written_for_one_third_party() {
    // A word that starts with the one (`C:\Name`, `Name.Docx.6`, `NameCloudProvider`), the other
    // anywhere.
    let (prefix, anywhere) = (["w", "ps"].concat(), ["king", "soft"].concat());
    let mut problems = Vec::new();
    for (name, path) in workspace_sources() {
        let source = std::fs::read_to_string(&path).unwrap();
        for (no, line) in source.lines().enumerate() {
            let lower = line.to_lowercase();
            let named = lower.contains(anywhere.as_str())
                || lower
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.starts_with(prefix.as_str()));
            if named {
                problems.push(format!(
                    "{name}:{} names one third party: {}",
                    no + 1,
                    line.trim()
                ));
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Every crate's and tool's Rust source (`crates/*/src`, `tools/*/src`), named `crate/path`.
fn workspace_sources() -> Vec<(String, PathBuf)> {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut sources = Vec::new();
    for group in ["crates", "tools"] {
        for entry in std::fs::read_dir(workspace.join(group)).unwrap() {
            let dir = entry.unwrap().path();
            let src = dir.join("src");
            if src.is_dir() {
                let krate = dir.file_name().unwrap().to_string_lossy().into_owned();
                sources.extend(
                    rust_sources(&src)
                        .into_iter()
                        .map(|(name, path)| (format!("{krate}/{name}"), path)),
                );
            }
        }
    }
    sources
}

/// Whether `code` names the `windows` or `windows_core` crate (`windows::Win32::...`,
/// `::windows::core::...`), not a module of that name (`platform::windows::...`) or another
/// crate ending in it (`gpui_windows::...`).
fn names_windows_crate(code: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    ["windows::", "windows_core::"].iter().any(|needle| {
        code.match_indices(needle).any(|(at, _)| {
            let before = &code[..at];
            match before.strip_suffix("::") {
                Some(path) => !path.ends_with(ident),
                None => !before.ends_with(|c: char| ident(c) || c == ':'),
            }
        })
    })
}

/// Every place that takes file drags does what the drop policy (`explorer/drop_policy.rs`) says,
/// through the one helper in `explorer/dnd.rs` (`TakesDrops::drop_target`): a place describes
/// itself there and nothing else. So outside those two files (and `explorer/dnd/`), no code:
/// 1. takes a file drag in a drop handler (`on_drop` with `DraggedFiles` or `ExternalPaths`);
/// 2. decides whether a place takes a drag (`can_drop`);
/// 3. highlights a place for a file drag (`drag_over` or `group_drag_over` of `DraggedFiles` or
///    `ExternalPaths`);
/// 4. calls a decider the policy replaced, by its old name.
///
/// Drops of the drags that carry no files (tabs, favorites, Home cards, menu rows reordering)
/// stay their places' own: they are reorders, not drops of files. There is no other exception.
#[test]
fn every_file_drop_asks_the_drop_policy() {
    const DROP_CODE: &[&str] = &["app/explorer/dnd.rs", "app/explorer/drop_policy.rs"];
    const FILE_DRAGS: [&str; 2] = ["DraggedFiles", "ExternalPaths"];
    // The per-surface decisions `decide()` replaced.
    const REPLACED: &[&str] = &[
        "drop_is_move(",
        "drop_links(",
        "external_effect(",
        "accepts_drop(",
        "report_drop_target(",
        "report_external_target(",
        "drop_external_into(",
        "drop_into(",
        "drop_files_to_pin(",
        "drop_external_to_pin(",
        "pindrop::inserting(",
        "drop_target_at(",
    ];
    let mut problems = Vec::new();
    for (name, path) in workspace_sources() {
        // This file spells out the patterns it looks for.
        if name == "app/tests/source_checks.rs"
            || DROP_CODE.contains(&name.as_str())
            || name.starts_with("app/explorer/dnd/")
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        let code_of = |line: &str| line.split("//").next().unwrap_or(line).to_owned();
        for (no, line) in lines.iter().enumerate() {
            let code = code_of(line);
            let mut problem = |why: &str| {
                problems.push(format!("{name}:{} {why}: {}", no + 1, line.trim()));
            };
            if code.contains(".can_drop(") {
                problem("can_drop: describe the place to dnd's drop_target instead");
            }
            for drag in FILE_DRAGS {
                if code.contains(&format!("drag_over::<{drag}>"))
                    || code.contains(&format!("drag_over::<gpui::{drag}>"))
                {
                    problem("a file drag's highlight: the drop policy's, through drop_target");
                }
                // A drop handler names what it takes as its closure's argument's type, on the
                // line of `on_drop` or one of the two after it.
                let handler = code.contains(&format!("on_drop::<{drag}>"))
                    || (code.contains("on_drop(")
                        && lines[no..(no + 3).min(lines.len())].iter().any(|l| {
                            let l = code_of(l);
                            l.contains(&format!(": &{drag}"))
                                || l.contains(&format!(": &gpui::{drag}"))
                                || l.contains(&format!(": &crate::explorer::{drag}"))
                        }));
                if handler {
                    problem("a drop of files: the drop policy's, through drop_target");
                }
            }
            for old in REPLACED {
                let called = code.match_indices(old).any(|(at, _)| {
                    // Not the end of a longer name (`drop_for_test(`).
                    code[..at]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
                });
                if called {
                    problem("a decider the drop policy replaced");
                }
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Every place in the app something can be let go on, by file: the drop handlers the file has of
/// its own, the places it describes to the drop policy (`DropPlace`), and what they are. The
/// first kind is only for drags that carry no files, which reorder something.
const DROPS: &[(&str, usize, usize, &str)] = &[
    (
        "explorer/columns.rs",
        0,
        1,
        "the columns view: a row, a drive, the blank space",
    ),
    (
        "explorer/details.rs",
        1,
        0,
        "a column's heading, moved among the headings",
    ),
    (
        "explorer/path_bar.rs",
        0,
        2,
        "the path bar: \"...\", and a folder in the bar or its menu",
    ),
    ("explorer/view.rs", 0, 1, "the list's background"),
    ("explorer/view/list.rs", 0, 2, "a row and a tile"),
    (
        "explorer/view/photos.rs",
        0,
        1,
        "a folder on the photo wall",
    ),
    (
        "home.rs",
        1,
        1,
        "a favorite's card: files into its folder; cards reordered",
    ),
    ("spring.rs", 0, 1, "the Back buttons"),
    (
        "workspace/edit_layout.rs",
        3,
        0,
        "the layout editor's pieces",
    ),
    (
        "workspace/menuprefs.rs",
        1,
        0,
        "Settings' context menu rows",
    ),
    (
        "workspace/panes.rs",
        1,
        0,
        "a tab on the half of the window that splits",
    ),
    ("workspace/pindrop.rs", 1, 0, "a tab on the favorites"),
    (
        "workspace/rail.rs",
        0,
        2,
        "the collapsed sidebar's folders and its Recycle Bin",
    ),
    ("workspace/render.rs", 1, 0, "a tab after the last one"),
    ("workspace/sidebar.rs", 0, 1, "the shelf"),
    (
        "workspace/sidebar/favorites.rs",
        3,
        3,
        "a favorite's folder, the gaps between favorites, the Recycle Bin; favorites reordered",
    ),
    (
        "workspace/sidebar/layout.rs",
        2,
        0,
        "a tab after the last one",
    ),
    (
        "workspace/sidebar/tabs.rs",
        1,
        0,
        "a tab after the last one",
    ),
    ("workspace/sidebar/tiles.rs", 2, 0, "favorites reordered"),
    ("workspace/sidebar/tree.rs", 0, 1, "a folder in the tree"),
    (
        "workspace/tabdrag.rs",
        2,
        2,
        "a tab showing a folder, or a page; tabs reordered",
    ),
    ("workspace/title_bar.rs", 1, 0, "a tab after the last one"),
];

/// [`every_file_drop_asks_the_drop_policy`] knows a file drop by the type its handler names, which
/// a handler passed by name (`Self::dropped`) doesn't show. So every place that takes any drop is
/// in [`DROPS`]: a new one fails here until it is described to the policy, or listed as one that
/// takes no files.
#[test]
fn every_place_that_takes_a_drop_is_listed() {
    const DROP_CODE: &[&str] = &["explorer/dnd.rs", "explorer/drop_policy.rs"];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (name, path) in rust_sources(&dir) {
        if name == "tests.rs"
            || name.starts_with("tests/")
            || name.ends_with("/tests.rs")
            || name.starts_with("explorer/dnd/")
            || DROP_CODE.contains(&name.as_str())
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let count = |needles: &[&str]| {
            non_test_lines(&source)
                .into_iter()
                .filter(|(_, code, _)| needles.iter().any(|needle| code.contains(needle)))
                .count()
        };
        let own = count(&[".on_drop(", ".on_drop::<"]);
        let places = count(&["DropPlace::new(", "DropPlace::folder("]);
        let listed = DROPS
            .iter()
            .find(|(file, ..)| *file == name)
            .map_or((0, 0), |(_, own, places, _)| (*own, *places));
        if listed != (0, 0) {
            seen.insert(name.clone());
        }
        if (own, places) != listed {
            problems.push(format!(
                "app/{name}: {own} drop handlers and {places} drop places, listed {listed:?}. A \
                 place files can be dropped on describes itself with a DropPlace and takes them \
                 through drop_target; then list it in DROPS"
            ));
        }
    }
    for (file, ..) in DROPS {
        if !seen.contains(*file) {
            problems.push(format!(
                "{file}: listed in DROPS, but there is no such file"
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// What views draw from, besides their own state, has to tell them when it changes: with view
/// caching a view is drawn again only when it was notified (`redraw.rs`). Statics that can change
/// at run time are the easiest way around that, so each one is listed here with why it is safe:
/// not drawn, or drawn and changed only in ways that redraw what shows it. Keys are
/// `path NAME`; a key covers every static of that name in the file.
const SHARED_STATE: &[(&str, &str)] = &[
    (
        "api.rs WINDOWS",
        "what the integration API reports of each window; never drawn",
    ),
    ("brand.rs LARGE", "the logo, decoded once; never changes"),
    ("brand.rs SMALL", "the logo, decoded once; never changes"),
    (
        "caption.rs CLOSE_EDGE_HOVERED",
        "drawn by Close; a change refreshes the window (`caption.rs`)",
    ),
    ("crashlog.rs LOG_PATH", "where the crash log goes; set once"),
    (
        "crashlog.rs QUEUE",
        "the crash log writer's queue; never drawn",
    ),
    (
        "explorer.rs CLAIMED",
        "cold-start timing logged once; never drawn",
    ),
    (
        "explorer.rs PROCESS_START",
        "process start time for timing logs; set once",
    ),
    (
        "explorer/columns.rs NEXT_LISTING",
        "id counter; never drawn",
    ),
    (
        "explorer/copying.rs NEWEST",
        "which copy is on the clipboard, so a later one isn't overwritten; never drawn",
    ),
    ("explorer/copying.rs NEXT", "id counter; never drawn"),
    ("explorer/dnd.rs DRAG_ID", "id counter; never drawn"),
    (
        "explorer/dnd/hold.rs DROPPED",
        "where dropped files came from, for their transfer to wait for; never drawn",
    ),
    ("explorer/dnd/hold.rs NEXT", "id counter; never drawn"),
    ("explorer/menu/archive.rs NEXT", "id counter; never drawn"),
    (
        "explorer/menu/windows_menu.rs EVERY_FILE",
        "which packaged commands the classic menu brings, learned from each; never drawn",
    ),
    (
        "explorer/menu/windows_menu.rs WINDOWS_OWN",
        "what Windows calls its \"New\" and \"Open with\", learned to filter the Windows menu; \
         never drawn",
    ),
    ("explorer/menu.rs NEXT_MENU", "id counter; never drawn"),
    ("explorer/menu.rs NEXT_REQUEST", "id counter; never drawn"),
    ("explorer/path_bar.rs NEXT", "id counter; never drawn"),
    (
        "explorer/preview/load.rs MEDIA_DETAILS",
        "cache of read media details; results reach the preview through its load events",
    ),
    (
        "explorer/preview/load.rs PDF_PAGES",
        "cache of rendered PDF pages; results reach the preview through its load events",
    ),
    (
        "explorer/preview/video.rs NEXT_RING",
        "id counter; never drawn",
    ),
    (
        "explorer/toolbar.rs ROW",
        "the toolbar row being drawn, filled and read within one draw",
    ),
    ("external.rs NEXT", "id counter for list files; never drawn"),
    (
        "locked_drives.rs LOCKED",
        "drawn as the lock on drive icons; every change is followed by cx.notify() \
         (LockedDrivesChanged, DriveLocked, DriveUnlocked)",
    ),
    (
        "net_space.rs SLOW",
        "network drives whose free-space read is still running, so it isn't started twice; \
         never drawn (the spaces reach the sidebar through the pane's events)",
    ),
    (
        "layout/marks.rs MARKS",
        "where the layout editor's items were drawn, set only while it is open; a change \
         redraws the window it is open in",
    ),
    (
        "explorer/ops.rs NEXT_FLASH",
        "id counter for copy flashes; never drawn",
    ),
    (
        "media.rs THUMBNAIL_HANDLERS",
        "which extensions have a Windows thumbnail handler, read once in the background; the \
         window draws again when the answer comes",
    ),
    (
        "media.rs HANDLER_PROBE",
        "whether the thumbnail handler probe has started; never drawn",
    ),
    (
        "search_history.rs PUBLISHED",
        "a snapshot of the visit history the integration API's search ranks with (#432); never \
         drawn",
    ),
    (
        "search_history.rs USED",
        "whether the visit history ranks searches, for the integration API's search (#432); \
         never drawn",
    ),
    (
        "layout/marks.rs BAR_ROOM",
        "how tall the layout editor's own pane bar was drawn, read only while it is open; a \
         change redraws the window",
    ),
    ("external.rs SID", "the user's SID, read once; never drawn"),
    ("frame_probe.rs PROBE", "frame timing log; never drawn"),
    (
        "global_search.rs FOLDERS",
        "known folders for ranking, read once",
    ),
    (
        "global_search.rs FROM_CONFIG",
        "whether this is NixOS, read once; doesn't change while Arke runs",
    ),
    (
        "global_search.rs LOCAL_SERVICE",
        "index handle for background searches; views draw the GlobalSearch store",
    ),
    (
        "global_search.rs NET_SERVICES",
        "index handles for background searches; views draw the GlobalSearch store",
    ),
    (
        "media.rs CACHE",
        "thumbnail cache; loads reach the views through the media store's events",
    ),
    (
        "media.rs NO_PREVIEW",
        "design files without a thumbnail; read when loading, not while drawing",
    ),
    (
        "media.rs ASK_WINDOWS",
        "images and PDFs Windows makes the thumbnail of; the failed load that adds one redraws",
    ),
    (
        "media/cloud.rs NONE_UNTIL",
        "online-only files with no cloud thumbnail; the failed load that adds one redraws",
    ),
    (
        "media/cloud.rs LONGEST",
        "the longest wait logged so far; never drawn",
    ),
    (
        "explorer/menu/side.rs KEPT",
        "each distinct shortcut text kept once for the menu rows; it only grows, and a menu reads \
         it as it is built",
    ),
    (
        "thumb_host.rs CLOUD_STATE",
        "the host process for online-only files; pictures reach the views through the media store",
    ),
    (
        "media.rs PER_FILE_ICONS",
        "icon lookup cache; an answer calls the probe's `changed`, which redraws",
    ),
    (
        "media.rs PROBE",
        "the icon probe thread's queue; never drawn",
    ),
    (
        "media.rs PREVIEW_IMAGES",
        "which decoded images are a photo's EXIF preview; changes with the media store's images, \
         whose events redraw the views that draw them",
    ),
    (
        "layout.rs ORDERS",
        "memo of the regions' stored orders, which come from the settings",
    ),
    (
        "menu_order.rs RANKS",
        "memo of the ranks of the stored order, which comes from the settings",
    ),
    (
        "menu_pin_looks.rs LOOKS",
        "pinned commands' last look, read when a menu is built; known gap: Settings' menu \
         preview doesn't follow it",
    ),
    (
        "menu_pin_looks.rs SAVING",
        "a write in progress; never drawn",
    ),
    (
        "finish_first.rs TABLESS",
        "where operations report once their tab closed; set once, never drawn",
    ),
    (
        "op_queue.rs QUEUE",
        "file operation queues; views draw the OpCenter global",
    ),
    (
        "platform/linux/clipboard.rs JOBS",
        "the clipboard's channel to the UI thread; set once, never drawn",
    ),
    (
        "platform/linux/clipboard.rs LOOK_ASKED",
        "a look at the clipboard is queued; never drawn",
    ),
    (
        "platform/linux/clipboard.rs SNAPSHOT",
        "what the clipboard offers, for Paste rows; a change refreshes the windows \
         (`platform/linux/clipboard.rs`)",
    ),
    (
        "platform/linux/clipboard.rs UI_THREAD",
        "the UI thread's id; set once, never drawn",
    ),
    (
        "platform/linux/icons.rs MENU_ICON_PX",
        "the size More options' icons are made at, read when they are made; never drawn",
    ),
    (
        "platform/linux/instance.rs ACTIVATION_TOKEN",
        "the token of the request being served, handed to GPUI; never drawn",
    ),
    (
        "platform/linux/shell.rs ACTIONS",
        "other file managers' actions, read when a menu is built; never drawn",
    ),
    (
        "platform/linux/shell.rs NEXT_SESSION",
        "id counter; never drawn",
    ),
    (
        "platform/linux/shell.rs SESSIONS",
        "what More options' rows start; never drawn",
    ),
    (
        "platform/linux/shell.rs STARTED",
        "start-once guard; never drawn",
    ),
    (
        "platform/linux/sys.rs HANDLER",
        "the crash handler, set once at start; never drawn",
    ),
    (
        "platform/linux/sys.rs POINTS",
        "the mount table a drag compares volumes by, read again every two seconds; never drawn",
    ),
    (
        "platform/linux/sys.rs READING",
        "a read of the desktop's settings is under way; never drawn",
    ),
    (
        "platform/linux/sys.rs READ",
        "the desktop's fonts were read once; never drawn",
    ),
    (
        "platform/linux/takeover.rs LAST_CALL",
        "idle timer of an Arke that only passes calls on; never drawn",
    ),
    (
        "platform/linux/takeover.rs OWN_NAME",
        "the channel to the thread that holds the bus name; set once, never drawn",
    ),
    (
        "platform/windows.rs IDENTITY",
        "the taskbar identity, read once",
    ),
    ("platform/windows.rs LAST", "log-once guard; never drawn"),
    (
        "platform/windows.rs ROOTS",
        "OneDrive's sync roots for the thumbnail thread, read again every five minutes; never drawn",
    ),
    ("platform/windows.rs LOGGED", "log-once guard; never drawn"),
    (
        "platform/windows.rs UNELEVATED",
        "whether Arke runs elevated, read once",
    ),
    (
        "platform/windows/folder_com.rs LAST_CALL_MS",
        "COM server idle timer; never drawn",
    ),
    (
        "platform/windows/folder_com.rs QUEUE",
        "COM server worker's queue; never drawn",
    ),
    (
        "platform/windows/folder_com.rs START",
        "COM server start time; never drawn",
    ),
    (
        "platform/windows/remote_clip.rs FORMATS",
        "clipboard format ids, registered once",
    ),
    (
        "platform/windows/remote_clip.rs HOST",
        "clipboard stream thread's queue; never drawn",
    ),
    (
        "platform/windows/remote_clip.rs OLE",
        "OLE started on the clipboard thread; never drawn",
    ),
    (
        "platform/windows/remote_clip.rs ON_CLIPBOARD",
        "Arke's data object on the clipboard; never drawn",
    ),
    (
        "platform/windows/remote_clip.rs PLACED",
        "clipboard ownership check; never drawn",
    ),
    (
        "prefs.rs FULL_DATES",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs ORDER",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs POINT_TO_SELECT",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs LOOK_H",
        "display preference: set only through its setter, which bumps prefs::Revision",
    ),
    (
        "prefs.rs LOOK_W",
        "display preference: set only through its setter, which bumps prefs::Revision",
    ),
    (
        "prefs.rs PREVIEW_INFO_HIDDEN",
        "display preference: set only by its setter and prefs::apply, which bump prefs::Revision",
    ),
    (
        "prefs.rs PREVIEW_SPLIT",
        "display preference: set only through its setter, which bumps prefs::Revision",
    ),
    (
        "prefs.rs PREVIEW_W",
        "display preference: set only through its setter, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_ATTRIBUTES",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_CREATED",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_DIMENSIONS",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_EXTENSION",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_LINK_TARGET",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_MODIFIED",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_SIZE",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SHOW_TYPE",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs SINGLE_CLICK",
        "display preference: set only in prefs::apply, which bumps prefs::Revision",
    ),
    (
        "prefs.rs VIEW_COLUMN_W",
        "display preference: set only through its setter, which bumps prefs::Revision",
    ),
    (
        "prefs.rs WIDTHS",
        "display preference: set only through its setter, which bumps prefs::Revision",
    ),
    (
        "remote_shell.rs CHANGED",
        "queue of folders changed remotely; never drawn",
    ),
    (
        "remote_shell.rs NEXT",
        "id counter for staging folders; never drawn",
    ),
    (
        "remote_shell.rs PHONES",
        "phones last read; the sidebar reloads its places when a new list is in",
    ),
    (
        "resident.rs RESIDENT",
        "whether this process stays in the background; never drawn",
    ),
    (
        "shell_host.rs ASKED",
        "shell helper process: request watcher; never drawn",
    ),
    (
        "shell_host.rs FORCED_OFF",
        "shell helper process: turned off, read once",
    ),
    (
        "shell_host.rs HOST",
        "shell helper process handle; never drawn",
    ),
    (
        "shell_host.rs LOW",
        "shell helper process: memory priority; never drawn",
    ),
    (
        "shell_host.rs NEXT",
        "shell helper process: the spare's handle; never drawn",
    ),
    (
        "shell_host.rs NEXT_GENERATION",
        "shell helper process: id counter; never drawn",
    ),
    (
        "shell_host.rs NEXT_ID",
        "shell helper process: id counter; never drawn",
    ),
    (
        "shell_host.rs RETIRED",
        "shell helper process: the last one's handle; never drawn",
    ),
    (
        "shell_host.rs SPARE_STARTING",
        "shell helper process: a spare starting; never drawn",
    ),
    (
        "shell_host.rs SPAWN_FAILED",
        "shell helper process: retry back-off; never drawn",
    ),
    (
        "shell_host.rs STATE",
        "shell helper process: who serves menus; never drawn",
    ),
    (
        "shell_host/again.rs READ",
        "shell helper process: what open menus were read from; never drawn",
    ),
    (
        "texts.rs LINUX",
        "which keys have a Linux wording, worked out once; never changes",
    ),
    (
        "texts.rs PLACES",
        "where each text is, unpacked once; never changes",
    ),
    (
        "texts.rs TABLES",
        "a language's texts, unpacked once; never change",
    ),
    (
        "thumb_host.rs PDF_NEXT",
        "thumbnail helper process: which to wait for; never drawn",
    ),
    (
        "thumb_host.rs PDF_STATES",
        "thumbnail helper process handles; never drawn",
    ),
    (
        "thumb_host.rs STATE",
        "thumbnail helper process handle; never drawn",
    ),
    ("update.rs FOUND", "how Arke was installed, read once"),
    (
        "update.rs MISSING",
        "whether a package install has Arke's repository, read once",
    ),
    (
        "update.rs JUST_UPDATED",
        "this process is the new version; read at startup",
    ),
    (
        "update.rs SETUP_RUNNING",
        "an installer is running; read on a click, never drawn",
    ),
    (
        "update.rs FAILED_SETUPS",
        "installers that failed before this start; read before an update goes in, never drawn",
    ),
    (
        "update_quiet.rs HEAD_START",
        "started at sign-in; read at startup, never drawn",
    ),
    (
        "update_quiet.rs QUIT_REASON",
        "why the process quits; never drawn",
    ),
    (
        "update_quiet.rs RESIDENT",
        "whether this process stays in the background; never drawn",
    ),
    (
        "update_quiet.rs WINDOW_WANTED",
        "stops an update going in by itself, read on its background thread; never drawn",
    ),
    (
        "update_quiet.rs WRITABLE",
        "whether the install folder is writable, read once",
    ),
    (
        "update_route.rs CURRENT",
        "the update route, kept in step with the settings, which Settings follows",
    ),
    (
        "update_route.rs LAST",
        "the last update request's route, shown after UpdateState::set, which notifies",
    ),
    (
        "video_host.rs BLOCKED_UNTIL",
        "video helper process: retry back-off; never drawn",
    ),
    (
        "video_host.rs INSTALLED",
        "whether Linux's video host program is installed, read once; never drawn (Quick Look \
         asks when it opens a video)",
    ),
    (
        "video_host.rs NEXT_SESSION",
        "video helper process: id counter; never drawn",
    ),
    (
        "video_host.rs SPARE",
        "video helper process handle; never drawn",
    ),
    (
        "video_host.rs UNAVAILABLE",
        "a video host found GStreamer missing; never drawn (Quick Look asks when it opens a \
         video)",
    ),
    (
        "workspace/requests.rs EARLY_MARKS",
        "order of tabs opened early; never drawn",
    ),
    (
        "workspace/tooltips.rs MENU_OPEN",
        "read when a tooltip is about to show, not while a view draws",
    ),
    (
        "workspace.rs PIN_FLASH",
        "set with the settings change the sidebar follows; the flash then animates itself",
    ),
    (
        "workspace.rs PIN_FLASH_SERIAL",
        "set with the settings change the sidebar follows; the flash then animates itself",
    ),
    (
        "workspace/menuprefs.rs ORIGIN",
        "a menu row drag's starting order, read on Esc; never drawn",
    ),
    (
        "workspace/menuprefs.rs REORDER",
        "a menu row drag in Settings; GPUI refreshes the window on every move of a drag",
    ),
    (
        "workspace/menuprefs.rs ROW_W",
        "a menu row drag in Settings; GPUI refreshes the window on every move of a drag",
    ),
    (
        "workspace/settings_panel/registry.rs DEFAULTS",
        "Settings::default(), made once; never changes",
    ),
    (
        "workspace/settings_panel/reset.rs MARK",
        "the Settings row being drawn, set and read within one draw",
    ),
    (
        "workspace/settings_panel/search.rs BUILD",
        "the Settings search's rows, filled and read within one draw",
    ),
    (
        "workspace/settings_panel/search.rs ENGLISH",
        "cache of English UI text per language; never changes for one language",
    ),
    (
        "workspace/settings_panel/search.rs REVEAL",
        "set by the Settings page's own handlers, which notify it",
    ),
    (
        "workspace/grain.rs TILE_CACHE",
        "the frame's grain tile for the frame color drawn; the color comes from the theme, which \
         redraws the window, and the tile is only made again for it",
    ),
    ("workspace/tabdrag.rs NEXT", "id counter; never drawn"),
    (
        "workspace/tabghost.rs SHOWN",
        "a tab drag; GPUI refreshes the window on every move of a drag",
    ),
];

/// Every static in the app's code outside tests that can change at run time (interior
/// mutability, `static mut`, or in a `thread_local!`) is listed in [`SHARED_STATE`] with why it is
/// safe for views that are drawn only when notified. A new one fails here until it is listed;
/// so does a listed one that is gone (take it off the list).
#[test]
fn shared_state_is_listed() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (name, path) in rust_sources(&dir) {
        if name == "tests.rs" || name.starts_with("tests/") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for (line, static_name) in mutable_statics(&source) {
            let entry = format!("{name} {static_name}");
            if SHARED_STATE.iter().any(|(listed, _)| *listed == entry) {
                seen.insert(entry);
            } else {
                problems.push(format!(
                    "app/{name}:{line} static {static_name} can change while the app runs. If a \
                     view draws from it, keep it in a store or a global instead, changed through \
                     cx so that it notifies, and have the view follow it (redraw::follow); if no \
                     view draws from it, list \"{entry}\" in SHARED_STATE with the reason"
                ));
            }
        }
    }
    for (entry, _) in SHARED_STATE {
        if !seen.contains(*entry) {
            problems.push(format!(
                "{entry}: listed in SHARED_STATE, but there is no such static: take it off \
                 the list"
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// GPUI globals no view follows, each with why: not drawn, or drawn only when the window is
/// refreshed anyway. Keys are `path Type`.
const NOT_DRAWN: &[(&str, &str)] = &[
    (
        "file_icons.rs Drawn",
        "type icons already drawn, filled in as a view draws; the same look always gives the \
         same picture",
    ),
    (
        "quick_access.rs DefaultFolders",
        "set as the places are read and read by the Favorites heading's menu as it opens",
    ),
    (
        "finish_first.rs Waiting",
        "a quit waiting for file operations; nothing draws from it",
    ),
    (
        "explorer/top_bar.rs AdminAlone",
        "set before the first window opens, if at all, and never changed",
    ),
    (
        "open_request.rs RecentRequests",
        "counts open requests that keep coming back (#913); nothing draws from it",
    ),
    (
        "explorer/copying.rs Copying",
        "copies on their way to the clipboard and the pastes waiting for them; nothing draws \
         from it",
    ),
    (
        "explorer/dnd.rs RecycledDragStart",
        "Recycle Bin items a drag is starting with, read once when the drag begins and removed \
         when it ends; nothing draws from it",
    ),
    (
        "explorer/ops.rs CopyFlash",
        "the rows to flash after a copy, read as the list draws; set with the notify that \
         redraws the pane and cleared by its own timer, which notifies too",
    ),
    (
        "recycle_bin.rs BinCut",
        "the bin items cut to the clipboard; the page that cut them notifies when it changes, \
         and the clipboard sequence decides whether it still holds",
    ),
    (
        "explorer/top_bar.rs PathBoxSlot",
        "where a folder's path box was drawn, noted as it is drawn; a page reads it while it \
         shows instead of the folder, which isn't drawn then, so it doesn't change meanwhile",
    ),
    (
        "commands.rs Applied",
        "the shortcuts last applied; read when the settings change",
    ),
    (
        "explorer/dnd.rs DraggingOutside",
        "set and removed with a window refresh (`Workspace`'s hand-off to Windows)",
    ),
    (
        "explorer/dnd.rs DropHover",
        "a drag; GPUI refreshes the window on every move of a drag",
    ),
    (
        "explorer/dnd.rs EdgeScrolling",
        "an edge scroll running; never drawn",
    ),
    (
        "explorer/dnd.rs ListDragStart",
        "what a list drag carries; read by the drop",
    ),
    (
        "explorer/dnd.rs PendingDragOut",
        "what a drag hands to Windows; never drawn",
    ),
    (
        "explorer/dnd.rs RightDrag",
        "a drag; GPUI refreshes the window on every move of a drag",
    ),
    (
        "explorer/menu/new_types.rs Known",
        "the file types under \"New\": copied into a menu as it opens; an open one is updated \
         by its pane's event, which notifies",
    ),
    (
        "explorer/sizes.rs SizeCache",
        "folder sizes; results reach the lists through their own events",
    ),
    (
        "folder_views.rs GlobalFolderViews",
        "holds the FolderViewStore entity, which views follow",
    ),
    (
        "global_search.rs GlobalSearchHandle",
        "holds the GlobalSearch entity, which views follow",
    ),
    (
        "media.rs GlobalMedia",
        "holds the media store entity, which views observe",
    ),
    (
        "op_center.rs ToastDelays",
        "progress toast delays; each one's timer notifies its view",
    ),
    (
        "quick_access.rs State",
        "when Quick Access was last read; never drawn",
    ),
    (
        "saved_workspaces.rs GlobalWorkspaces",
        "holds the WorkspaceStore entity, which views follow",
    ),
    (
        "search_history.rs GlobalHistory",
        "holds the SearchHistory entity, which views follow",
    ),
    (
        "session.rs OpenWindows",
        "the session's windows, for saving; never drawn",
    ),
    (
        "settings.rs GlobalSettings",
        "holds the SettingsStore entity, which views follow",
    ),
    (
        "shelf.rs GlobalShelf",
        "holds the ShelfStore entity, which views follow",
    ),
    (
        "spring.rs SpringState",
        "a change that shows refreshes the window; the rest happens during a drag",
    ),
    (
        "touch_hold.rs TouchPress",
        "a press comes from a finger; read when a drag starts",
    ),
    (
        "update_quiet.rs HostGlobal",
        "the updater's system access; never drawn",
    ),
    (
        "workspace.rs LastActiveWindow",
        "where folders from other programs open; never drawn",
    ),
    (
        "workspace/pindrop.rs PinDrop",
        "a drag; GPUI refreshes the window on every move, and the folder check refreshes too",
    ),
    (
        "workspace/welcome.rs WelcomeDecided",
        "the first run's welcome page was decided on at startup; never drawn",
    ),
    (
        "workspace/whats_new_page.rs StartupDone",
        "What's new was decided on at startup; never drawn",
    ),
];

/// Every GPUI global in the app's code outside tests (`impl Global for T`) is followed by the
/// views that draw from it (`observe_global::<T>`, mostly through `redraw::follow`), or listed in
/// [`NOT_DRAWN`] with why it needn't be. Changes to a global notify its observers only when made
/// through `cx` (`set_global`, `update_global`, `global_mut`), never through interior mutability.
#[test]
fn drawn_globals_are_observed() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    // (file, type, line) of each global, and (file, path) of each type observed.
    let mut globals = Vec::new();
    let mut observed = Vec::new();
    for (name, path) in rust_sources(&dir) {
        if name == "tests.rs" || name.starts_with("tests/") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for (no, line, _) in non_test_lines(&source) {
            let code = line.trim();
            if let Some(global) = global_impl(code) {
                globals.push((name.clone(), global, no + 1));
            }
            let mut rest = code;
            while let Some(at) = rest.find("observe_global::<") {
                rest = &rest[at + "observe_global::<".len()..];
                let observed_path: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
                    .collect();
                observed.push((name.clone(), observed_path));
            }
        }
    }
    // The module a file is, as a path would name it last (`workspace/welcome.rs`: `welcome`).
    let module = |file: &str| {
        file.trim_end_matches(".rs")
            .rsplit('/')
            .next()
            .unwrap()
            .to_owned()
    };
    let mut problems = Vec::new();
    for (file, global, line) in &globals {
        let namesakes = globals.iter().filter(|(_, g, _)| g == global).count();
        let is_observed = observed.iter().any(|(at, observed_path)| {
            let mut segments = observed_path.rsplit("::");
            if segments.next() != Some(global.as_str()) {
                return false;
            }
            let prefix: Vec<&str> = segments.collect();
            // Two globals of one name: the path names the module, or the type is in scope.
            namesakes == 1
                || if prefix.is_empty() {
                    at == file
                } else {
                    prefix.contains(&module(file.as_str()).as_str())
                }
        });
        let entry = format!("{file} {global}");
        let listed = NOT_DRAWN.iter().any(|(listed, _)| *listed == entry);
        if is_observed && listed {
            problems.push(format!(
                "app/{file}:{line} {global} is observed now: take \"{entry}\" off NOT_DRAWN"
            ));
        } else if !is_observed && !listed {
            problems.push(format!(
                "app/{file}:{line} global {global} isn't observed. If a view draws from it, have \
                 the view follow it (redraw::follow, or cx.observe_global::<{global}>) and change \
                 it only through cx.set_global or cx.update_global; if no view draws from it, \
                 list \"{entry}\" in NOT_DRAWN with the reason"
            ));
        }
    }
    for (entry, _) in NOT_DRAWN {
        if !globals
            .iter()
            .any(|(file, global, _)| *entry == format!("{file} {global}"))
        {
            problems.push(format!(
                "{entry}: listed in NOT_DRAWN, but there is no such global: take it off the list"
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// The type `code` (a trimmed line) makes a GPUI global: `impl Global for T` or
/// `impl gpui::Global for T`.
fn global_impl(code: &str) -> Option<String> {
    let rest = code.strip_prefix("impl ")?;
    let rest = rest.strip_prefix("gpui::").unwrap_or(rest);
    let rest = rest.strip_prefix("Global for ")?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Whether the attribute on `code` (a trimmed line) keeps the item after it to test builds.
fn is_test_attr(code: &str) -> bool {
    code.starts_with("#[test]")
        || (code.starts_with("#[cfg(") && code.contains("test") && !code.contains("not(test)"))
}

/// The lines of `source` that are code outside tests: no comment lines, no `#[test]` or
/// `#[cfg(test)]` items (test modules included). Each with its index and whether it is inside a
/// `thread_local!`. Leans on rustfmt's layout: an item's closing brace is at the item's own
/// indentation.
fn non_test_lines(source: &str) -> Vec<(usize, &str, bool)> {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut found = Vec::new();
    let mut test_item_next = false;
    // The test item being passed over: its indentation, and whether its body has opened.
    let mut skipping: Option<(usize, bool)> = None;
    // The indentation of the `thread_local!` the lines are in.
    let mut thread_local: Option<usize> = None;
    for (no, line) in source.lines().enumerate() {
        let code = line.trim();
        if let Some((at, opened)) = skipping {
            let opened = opened || (indent(line) == at && code.ends_with('{'));
            let done = if opened {
                indent(line) == at && code.starts_with('}')
            } else {
                code.ends_with(';')
            };
            skipping = (!done).then_some((at, opened));
            continue;
        }
        if code.is_empty() || code.starts_with("//") {
            continue;
        }
        if is_test_attr(code) {
            test_item_next = true;
            continue;
        }
        if code.starts_with("#[") {
            continue;
        }
        if test_item_next {
            test_item_next = false;
            // A one-line item (`mod tests;`, `fn f() {}`) ends here.
            if !(code.ends_with(';') || code.ends_with('}')) {
                skipping = Some((indent(line), code.ends_with('{')));
            }
            continue;
        }
        if thread_local.is_some_and(|at| indent(line) == at && code.starts_with('}')) {
            thread_local = None;
            continue;
        }
        if code.starts_with("thread_local!") {
            thread_local = Some(indent(line));
        }
        found.push((no, line, thread_local.is_some()));
    }
    found
}

/// The statics `source` declares outside tests that can change while the app runs: with
/// interior mutability, `static mut`, or in a `thread_local!`. Each with its line number.
fn mutable_statics(source: &str) -> Vec<(usize, String)> {
    const INTERIOR: &[&str] = &[
        "Atomic", "Mutex", "RwLock", "OnceLock", "LazyLock", "OnceCell", "Cell<", "Condvar",
    ];
    let lines: Vec<&str> = source.lines().collect();
    let mut found = Vec::new();
    for (no, line, in_thread_local) in non_test_lines(source) {
        let code = line.trim();
        let code = ["pub(crate) ", "pub(super) ", "pub "]
            .iter()
            .find_map(|vis| code.strip_prefix(*vis))
            .unwrap_or(code);
        let Some(rest) = code.strip_prefix("static ") else {
            continue;
        };
        let (rest, is_mut) = rest
            .strip_prefix("mut ")
            .map_or((rest, false), |rest| (rest, true));
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        // The type runs to the `=` (or the `;`), over a few lines when it is long.
        let mut declaration = String::new();
        for l in &lines[no..] {
            declaration.push(' ');
            declaration.push_str(l.trim());
            if l.contains('=') || l.contains(';') {
                break;
            }
        }
        let ty = declaration.split('=').next().unwrap();
        if is_mut || in_thread_local || INTERIOR.iter().any(|t| ty.contains(*t)) {
            found.push((no + 1, name));
        }
    }
    found
}

/// Why a test hook stays: what a test needs that the window doesn't show.
const DRAWN: &str =
    "where or how something is drawn (bounds, scroll, color); the a11y tree has none";
const MOTION: &str = "an animation or timer the user sees only as movement";
const INSIDE: &str = "work the user doesn't see directly: a background step, a cache or a flag";
const OUTSIDE: &str =
    "stands in for something outside the window: a drag from Windows, a background job, the API";
const SETS_UP: &str = "sets up the test's world (fake data, a host, a build), not a view's surface";
const REACHES: &str = "hands the test a view or input to drive through its own surface";
/// Reads or drives what the user sees: its tests should move to `tests/screen.rs`. This group may
/// only shrink (see [`MOVE_LATER_AT_MOST`]).
const MOVE_LATER: &str = "shown to the user; move its tests to tests/screen.rs";
const MOVE_LATER_AT_MOST: usize = 0;

/// Every `*_for_test` function outside test files, keyed `crate/path name`, with why the test
/// can't use the window instead.
const TEST_HOOKS: &[(&str, &str)] = &[
    (
        "app/platform/windows/machine_class.rs set_for_test",
        SETS_UP,
    ),
    ("app/explorer/elevate.rs run_elevated_for_test", INSIDE),
    ("app/archive_password.rs appears_for_test", MOTION),
    ("app/explorer/confirm.rs confirm_pressed_for_test", DRAWN),
    ("app/explorer/details.rs header_columns_for_test", DRAWN),
    ("app/explorer/details.rs row_width_for_test", DRAWN),
    (
        "app/explorer/dimensions.rs dimension_reads_for_test",
        INSIDE,
    ),
    ("app/explorer/dnd.rs decide_for_test", OUTSIDE),
    ("app/explorer/dnd.rs drop_for_test", OUTSIDE),
    ("app/explorer/dnd.rs drop_hover_for_test", INSIDE),
    ("app/explorer/dnd.rs on_row_mouse_down_for_test", OUTSIDE),
    ("app/explorer/filters.rs panel_geometry_for_test", DRAWN),
    ("app/explorer/marquee.rs grid_left_for_test", DRAWN),
    ("app/explorer/marquee.rs header_offset_for_test", DRAWN),
    ("app/explorer/marquee.rs list_bounds_for_test", DRAWN),
    ("app/explorer/marquee.rs list_scroll_for_test", DRAWN),
    ("app/explorer/marquee.rs list_scroll_max_for_test", DRAWN),
    ("app/explorer/marquee.rs marquee_started_for_test", INSIDE),
    ("app/explorer/marquee.rs set_list_scroll_for_test", DRAWN),
    ("app/explorer/menu.rs cues_shown_for_test", DRAWN),
    ("app/explorer/menu.rs icon_row_for_test", DRAWN),
    ("app/explorer/menu.rs opened_at_for_test", SETS_UP),
    ("app/explorer/menu.rs opens_left_for_test", DRAWN),
    ("app/explorer/menu.rs panel_for_test", DRAWN),
    ("app/explorer/menu.rs popup_for_test", REACHES),
    ("app/explorer/menu.rs row_drawn_for_test", DRAWN),
    ("app/explorer/menu.rs rows_for_test", DRAWN),
    ("app/explorer/menu.rs rows_scroll_for_test", DRAWN),
    ("app/explorer/menu.rs shell_submenu_for_test", INSIDE),
    ("app/explorer/menu.rs submenu_row_for_test", DRAWN),
    (
        "app/explorer/menu/archive.rs compress_done_for_test",
        OUTSIDE,
    ),
    ("app/explorer/path_bar.rs filter_input_for_test", REACHES),
    ("app/explorer/path_bar.rs path_bar_bounds_for_test", DRAWN),
    ("app/explorer/path_bar.rs path_field_for_test", DRAWN),
    ("app/explorer/path_bar.rs path_input_for_test", REACHES),
    ("app/explorer/path_bar.rs path_popup_for_test", REACHES),
    ("app/explorer/path_bar.rs path_popup_rows_for_test", DRAWN),
    ("app/explorer/path_bar.rs path_popup_scroll_for_test", DRAWN),
    ("app/explorer/photos.rs photo_cells_for_test", DRAWN),
    (
        "app/explorer/photos.rs photo_headers_known_for_test",
        INSIDE,
    ),
    ("app/explorer/photos.rs photo_moves_for_test", MOTION),
    ("app/explorer/preview.rs divider_drag_for_test", INSIDE),
    ("app/explorer/preview.rs preview_landed_for_test", OUTSIDE),
    ("app/explorer/preview/load.rs show_loading_for_test", INSIDE),
    (
        "app/explorer/preview/pdf_pane.rs pane_pdf_pages_for_test",
        DRAWN,
    ),
    ("app/explorer/preview/text.rs indexed_for_test", INSIDE),
    ("app/explorer/preview/text.rs line_for_test", DRAWN),
    (
        "app/explorer/preview/text.rs take_built_rows_for_test",
        INSIDE,
    ),
    (
        "app/explorer/preview/video.rs video_controls_shown_for_test",
        MOTION,
    ),
    ("app/explorer/preview/video.rs video_frame_for_test", INSIDE),
    (
        "app/explorer/preview/video.rs video_position_for_test",
        INSIDE,
    ),
    ("app/explorer/preview/video.rs video_shown_for_test", INSIDE),
    (
        "app/explorer/refresh_flash.rs refresh_flash_for_test",
        MOTION,
    ),
    ("app/explorer/scope.rs filter_menu_keys_for_test", INSIDE),
    ("app/explorer/scope.rs search_walk_for_test", OUTSIDE),
    ("app/explorer/top_bar.rs search_summary_for_test", DRAWN),
    ("app/explorer/tree.rs drop_dir_for_test", INSIDE),
    ("app/explorer/view.rs fit_for_test", DRAWN),
    ("app/explorer/view.rs preview_room_for_test", DRAWN),
    ("app/explorer/view.rs widths_for_test", DRAWN),
    (
        "app/explorer/view/context_bar.rs path_bar_share_for_test",
        DRAWN,
    ),
    ("app/explorer/view/context_bar.rs row_debug_for_test", DRAWN),
    ("app/home.rs card_drag_for_test", MOTION),
    ("app/net_dialog.rs remote_url_for_test", INSIDE),
    ("app/op_center.rs notified_for_test", OUTSIDE),
    ("app/properties.rs cancel_for_test", INSIDE),
    ("app/properties.rs columns_for_test", DRAWN),
    ("app/properties.rs height_for_test", DRAWN),
    ("app/properties.rs is_counting_for_test", INSIDE),
    ("app/properties.rs is_loaded_for_test", INSIDE),
    ("app/properties.rs is_stopped_for_test", INSIDE),
    ("app/properties.rs name_input_for_test", REACHES),
    ("app/update.rs set_for_test", SETS_UP),
    ("app/update_quiet.rs set_host_for_test", SETS_UP),
    ("app/whats_new.rs set_localized_changelog_for_test", SETS_UP),
    // A release's changelog with highlights, and their pictures, which the build only has for
    // a real release.
    ("app/whats_new.rs set_changelog_for_test", SETS_UP),
    ("app/whats_new.rs set_media_for_test", SETS_UP),
    ("app/workspace.rs shared_preview_for_test", INSIDE),
    (
        "app/workspace/dialogs.rs archive_password_for_test",
        REACHES,
    ),
    ("app/workspace/dialogs.rs net_dialog_for_test", REACHES),
    // Asks as an extraction does, without a real encrypted archive to extract.
    ("app/workspace/dialogs.rs ask_password_for_test", REACHES),
    ("app/workspace/home_page.rs home_card_drag_for_test", MOTION),
    ("app/workspace/nav.rs run_menu_row_for_test", INSIDE),
    ("app/workspace/recycle_page.rs recycle_for_test", REACHES),
    (
        "app/workspace/report_page.rs set_report_text_for_test",
        SETS_UP,
    ),
    ("app/workspace/requests.rs api_publish_for_test", OUTSIDE),
    ("app/workspace/requests.rs api_state_for_test", OUTSIDE),
    (
        "app/workspace/settings_panel.rs accent_input_for_test",
        REACHES,
    ),
    (
        "app/workspace/settings_panel.rs dropdown_cursor_for_test",
        DRAWN,
    ),
    (
        "app/workspace/settings_panel.rs dropdown_drawn_for_test",
        DRAWN,
    ),
    (
        "app/workspace/settings_panel.rs dropdown_placed_for_test",
        DRAWN,
    ),
    (
        "app/workspace/settings_panel.rs list_scroll_for_test",
        DRAWN,
    ),
    ("app/workspace/settings_panel.rs scroll_for_test", DRAWN),
    (
        "app/workspace/settings_panel.rs set_fonts_for_test",
        SETS_UP,
    ),
    (
        "app/workspace/settings_panel.rs settings_panel_for_test",
        REACHES,
    ),
    (
        "app/workspace/settings_panel/search.rs search_target_for_test",
        DRAWN,
    ),
    ("app/workspace/sidebar/menu.rs menu_row_for_test", INSIDE),
    ("app/workspace/sidebar/tiles.rs tile_lift_for_test", MOTION),
    ("app/workspace/tabdrag.rs tab_lifted_for_test", MOTION),
    ("app/workspace/tabdrag.rs tab_slide_from_for_test", MOTION),
    ("app/workspace/tabghost.rs tab_ghost_shown_for_test", DRAWN),
    ("app/workspace/tabs.rs tab_flash_for_test", MOTION),
    ("app/workspace/tabstrip.rs strip_edges_for_test", DRAWN),
    ("app/workspace/tabstrip.rs strip_max_offset_for_test", DRAWN),
    ("app/workspace/tabstrip.rs strip_offset_for_test", DRAWN),
    ("app/workspace/update_page.rs opened_urls_for_test", OUTSIDE),
    ("app/workspace/welcome.rs set_first_run_for_test", SETS_UP),
    (
        "app/workspace/whats_new_page.rs pretend_build_for_test",
        SETS_UP,
    ),
    (
        "app/workspace/whats_new_page.rs whats_new_for_test",
        REACHES,
    ),
    // Stands in for security software that refuses Arke's own copy of a file.
    ("platform/windows/fast_copy.rs refuse_for_test", SETS_UP),
    ("ui/motion.rs force_for_test", SETS_UP),
    ("ui/motion.rs set_playing_for_test", MOTION),
    ("ui/splitter.rs hover_color_for_test", DRAWN),
    ("ui/splitter.rs painted_for_test", DRAWN),
    ("ui/text_input.rs bounds_for_test", DRAWN),
];

/// Tests check what the user is shown and does, through the window (`tests/screen.rs`, real
/// input, real state), not through `*_for_test` hooks on a view. Every hook left outside test
/// files is listed in [`TEST_HOOKS`] with why; a new one fails here until it is listed, and so
/// does a listed one that is gone (take it off the list).
#[test]
fn test_hooks_are_listed() {
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (name, path) in workspace_sources() {
        if name.ends_with("/tests.rs") || name.contains("/tests/") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for (line, hook) in test_hooks(&source) {
            let entry = format!("{name} {hook}");
            if TEST_HOOKS.iter().any(|(listed, _)| *listed == entry) {
                seen.insert(entry);
            } else {
                problems.push(format!(
                    "{name}:{line} fn {hook} is a test hook. Check what the user sees instead: \
                     read the window with tests/screen.rs, press its controls, send keys, or read \
                     the real state the action changed. If a test can't see it there, list \
                     \"{entry}\" in TEST_HOOKS with the reason"
                ));
            }
        }
    }
    for (entry, _) in TEST_HOOKS {
        if !seen.contains(*entry) {
            problems.push(format!(
                "{entry}: listed in TEST_HOOKS, but there is no such function: take it off the list"
            ));
        }
    }
    let move_later = TEST_HOOKS
        .iter()
        .filter(|(_, why)| *why == MOVE_LATER)
        .count();
    if move_later > MOVE_LATER_AT_MOST {
        problems.push(format!(
            "{move_later} hooks are listed as MOVE_LATER, more than {MOVE_LATER_AT_MOST}: test \
             the new one through the window instead"
        ));
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// (line, name) of each `fn *_for_test` in `source`.
fn test_hooks(source: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (no, line) in source.lines().enumerate() {
        let mut rest = line;
        while let Some(at) = rest.find("fn ") {
            let before = rest[..at].chars().next_back();
            rest = &rest[at + 3..];
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if name.ends_with("_for_test") {
                found.push((no + 1, name));
            }
        }
    }
    found
}

/// Files that redraw every window, with how many times and why: a change that reaches everything
/// drawn, or state no view can follow. Everything else changes a store or a global through `cx`,
/// and the views that draw it follow it (`redraw::follow`).
const WINDOW_REFRESHES: &[(&str, usize, &str)] = &[
    (
        "follow_settings.rs",
        2,
        "the language, and Windows' names for file types: every text drawn can change",
    ),
    (
        "platform/linux/clipboard.rs",
        1,
        "another program's copy: GPUI tells no one, so a changed clipboard redraws the Paste rows \
         of every window (SNAPSHOT, listed in SHARED_STATE)",
    ),
    (
        "workspace/pindrop.rs",
        1,
        "the pin zone's folder check during a drag (PinDrop, listed in NOT_DRAWN)",
    ),
];

/// A view redraws when what it draws changes, not because every window was redrawn: outside test
/// code, `refresh_windows` is only where [`WINDOW_REFRESHES`] says, as often as it says.
#[test]
fn window_refreshes_are_listed() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut problems = Vec::new();
    for (name, path) in rust_sources(&dir) {
        if name == "tests.rs" || name.starts_with("tests/") || name.ends_with("/tests.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let found = non_test_lines(&source)
            .into_iter()
            .filter(|(_, code, _)| code.contains("refresh_windows"))
            .count();
        let listed = WINDOW_REFRESHES
            .iter()
            .find(|(file, _, _)| *file == name)
            .map_or(0, |(_, count, _)| *count);
        if found != listed {
            problems.push(format!(
                "app/{name}: refresh_windows {found} times, listed {listed}. Change the state \
                 through cx (a store's notify, set_global, update_global) and have the views that \
                 draw it follow it (redraw::follow); if every window really must redraw, list it \
                 in WINDOW_REFRESHES with the reason"
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
