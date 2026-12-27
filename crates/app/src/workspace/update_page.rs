// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings > About > Updates: the current state with the next action first ([`Status`]), then
//! channel and auto-check. Also the "update available" badge on the sidebar Settings entry, and
//! the notice in the corner. Logic lives in `update.rs`.

use std::borrow::Cow;

use gpui::{
    AnimationExt as _, AnyElement, App, ClickEvent, Context, SharedString, Window, div, prelude::*,
    svg,
};
use rust_i18n::t;

use super::Workspace;
use super::settings_panel::{
    SettingsEvent, SettingsPanel, Ui, card_min_h, choice_with, expander_spoken, read_row, readable,
    row_control, row_icon, set, text_column,
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::build_info::{self, Channel};
use crate::keynav::KeyStop as _;
use crate::settings::Settings;
use crate::theme;
use crate::update::{self, Stopped, UpdateState};

/// The key in [`SettingsPanel`]'s open parts for how to have updates install by themselves.
pub(super) const HOW_AUTOMATIC: &str = "update-admin-how";

/// Summary text on the right side of the closed card: the update status. The version itself is
/// shown once, in the About header.
fn summary(state: &UpdateState, admin: bool) -> String {
    match state {
        // A restart doesn't put it in (#2165).
        UpdateState::Ready(r, _) if admin => {
            t!("update.available", version = r.version).into_owned()
        }
        UpdateState::Idle => t!("update.never_checked").into_owned(),
        UpdateState::Checking => t!("update.checking").into_owned(),
        UpdateState::UpToDate => t!("update.up_to_date").into_owned(),
        UpdateState::Available(r) => t!("update.available", version = r.version).into_owned(),
        UpdateState::Downloading(..) => t!("update.downloading_short").into_owned(),
        UpdateState::Ready(..) => t!("update.ready_short").into_owned(),
        UpdateState::Canceled(..) => t!("update.canceled_short").into_owned(),
        UpdateState::Failed(_) => t!("update.failed_short").into_owned(),
    }
}

pub(super) fn update_card(
    s: &Settings,
    open: bool,
    how_open: bool,
    shell: &dyn crate::shell::Shell,
    ui: &Ui,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let state = UpdateState::get(cx);
    let admin = needs_admin(&state, cx);
    let spoken = summary(&state, admin);
    // Open, the card says it itself.
    let summary = div()
        .text_size(theme::fs_12())
        .text_color(if UpdateState::has_news(cx) {
            theme::signal()
        } else {
            theme::text_muted()
        })
        .when(!open, |d| d.child(summary(&state, admin)))
        .into_any_element();
    expander_spoken(
        "update",
        Icon::Update,
        t!("update.title"),
        (t!("update.desc_short"), Some(spoken)),
        summary,
        open,
        body(
            s,
            &state,
            Facts {
                quiet: crate::update_quiet::hidden(cx),
                source: crate::update_quiet::host(cx).has_source(),
                admin,
                by_hand: (admin
                    || (update::installed_by_setup()
                        && !crate::update_quiet::host(cx).installs_silently()))
                .then_some(how_open),
            },
            shell,
            ui,
            cx.weak_entity(),
        ),
        cx,
    )
}

/// What the update card shows besides the state.
struct Facts {
    /// The background download's: found and downloading, no buttons.
    quiet: bool,
    /// This build has a releases repository to update from.
    source: bool,
    /// The downloaded installer needs administrator approval ([`update::needs_admin`]).
    admin: bool,
    /// `Some` when every update of this copy does, whether one is there now or not: whether how
    /// to have them install by themselves is shown ([`HOW_AUTOMATIC`]).
    by_hand: Option<bool>,
}

/// Whether the update shown in `state` needs administrator approval (#2165).
fn needs_admin(state: &UpdateState, cx: &App) -> bool {
    match state {
        UpdateState::Ready(_, file) | UpdateState::Canceled(_, file, _) => {
            update::needs_admin(file, cx)
        }
        _ => false,
    }
}

/// The label of the button that puts a downloaded update in: "Restart now", or "Update" when
/// Windows asks for approval first (#2165).
pub(super) fn restart_label(admin: bool) -> Cow<'static, str> {
    if admin {
        t!("update.now")
    } else {
        t!("update.restart")
    }
}

/// What a downloaded update waits for: a restart, or for the user to press [`restart_label`] and
/// tell Windows yes (#2165).
fn ready_text(version: &str, admin: bool) -> String {
    if admin {
        t!("update.admin_ready").into_owned()
    } else {
        t!("update.ready", version = version).into_owned()
    }
}

/// Why an update isn't installed.
fn stopped_text(stopped: Stopped) -> Cow<'static, str> {
    match stopped {
        Stopped::Declined => t!("update.declined"),
        Stopped::Midway => t!("update.setup_stopped"),
    }
}

/// The id of the card's button that puts a downloaded update in: the same for "Restart now" (or
/// "Update") and for the "Try again" that takes its place when it didn't go in, so the keyboard
/// stays on it instead of going nowhere.
const fn put_in_id(admin: bool) -> &'static str {
    if admin {
        "update-as-admin"
    } else {
        "update-restart"
    }
}

/// Under "Update automatically" of a copy whose folder needs approval to change (#2165): that
/// installing waits for the user, and a link that shows how to have it not wait.
fn asks_desc(how_open: bool, panel: gpui::WeakEntity<SettingsPanel>) -> AnyElement {
    let how = crate::components::Link::new(HOW_AUTOMATIC, t!("update.admin_how").into_owned())
        .key_stop()
        .on_click(move |_, _, cx| {
            let _ = panel.update(cx, |panel, cx| panel.toggle_card(HOW_AUTOMATIC, cx));
        });
    div()
        .flex()
        .flex_wrap()
        .gap_x(theme::s_8())
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(div().min_w_0().child(t!("update.admin_auto").into_owned()))
        .child(how)
        .when(how_open, |d| {
            let text = t!("update.admin_reinstall").into_owned();
            d.child(
                div()
                    .id("update-admin-reinstall")
                    .debug_selector(|| "update-admin-reinstall".to_owned())
                    .a11y_live(gpui::Role::Status, text.clone())
                    .w_full()
                    .text_color(theme::text_muted())
                    .child(text),
            )
        })
        .into_any_element()
}

/// What the card says first: how it stands with updates, and what to do about it.
struct Status {
    icon: Icon,
    color: gpui::Rgba,
    /// Something waits for the user: in the accent's tint.
    news: bool,
    title: String,
    /// What there is to say about it, under it.
    lines: Vec<String>,
    actions: Vec<AnyElement>,
}

impl Status {
    /// Nothing to do: `title` alone, on a neutral ground.
    fn plain(icon: Icon, color: gpui::Rgba, title: impl Into<String>) -> Self {
        Self {
            icon,
            color,
            news: false,
            title: title.into(),
            lines: Vec::new(),
            actions: Vec::new(),
        }
    }

    /// Something for the user to do.
    fn news(icon: Icon, title: impl Into<String>) -> Self {
        Self {
            news: true,
            ..Self::plain(icon, theme::signal(), title)
        }
    }

    fn line(mut self, line: impl Into<String>) -> Self {
        self.lines.push(line.into());
        self
    }

    fn action(mut self, action: AnyElement) -> Self {
        self.actions.push(action);
        self
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "One arm per update state, kept in order so they are easy to compare"
)]
fn body(
    s: &Settings,
    state: &UpdateState,
    facts: Facts,
    shell: &dyn crate::shell::Shell,
    ui: &Ui,
    panel: gpui::WeakEntity<SettingsPanel>,
) -> AnyElement {
    let Facts {
        quiet,
        source,
        admin,
        by_hand,
    } = facts;
    // Scoop or winget owns the exe: channels and checks don't apply, point at its command instead.
    if let Some(manager) = update::package_manager() {
        // Installed from a release's package with no repository to update it from: say how to
        // add one, or the command above finds nothing new.
        let repository = update::repository_missing().then(|| {
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap(theme::s_8())
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(readable(
                            t!("update.repository", manager = manager.name()).into_owned(),
                        )),
                )
                .child(button(
                    "update-repository",
                    t!("update.repository_how"),
                    false,
                    |_, _, cx| open_url(update::REPOSITORY_URL, cx),
                ))
        });
        // The package manager upgraded Arke while this one kept running: restart into it, as for
        // an update downloaded in the background (`update::landed_while_resident`, #1920).
        let landed = match state {
            UpdateState::Ready(release, exe) => {
                let exe = exe.clone();
                let ready = Status::news(
                    Icon::Bolt,
                    t!("update.ready", version = release.version).into_owned(),
                );
                Some(status_block(ready.action(button(
                    "update-restart",
                    t!("update.restart"),
                    true,
                    move |_, _, cx| {
                        update::restart(&exe, cx);
                    },
                ))))
            }
            _ => None,
        };
        return div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .children(landed)
            .child(status_block(Status::plain(
                Icon::Info,
                theme::text_muted(),
                t!(
                    "update.managed",
                    manager = manager.name(),
                    command = manager.update_command()
                ),
            )))
            .children(repository)
            .into_any_element();
    }
    let current = s.update_channel();
    let channel = choice_with(
        "update-channel",
        &[
            (Channel::Stable, Channel::Stable.label()),
            (Channel::Rc, Channel::Rc.label()),
            (Channel::Nightly, Channel::Nightly.label()),
        ],
        current,
        move |value, cx| {
            set(cx, move |st| st.update_channel_choice = Some(value));
            if value != current {
                update::channel_changed(value, cx);
            }
        },
        None,
        ui,
    );
    // Turning it on looks for an update right away, not at the next hourly round.
    let auto = crate::components::Switch::new("update-auto", s.update_auto)
        .key_stop()
        .on_toggle(|_, _, cx| {
            set(cx, |st| st.update_auto = !st.update_auto);
            update::auto_changed(cx);
        })
        .into_any_element();
    // Above the settings that say how it goes on by itself.
    let settings = [
        row(
            t!("update.channel"),
            Some(t!("update.channel_desc")),
            channel,
        ),
        if let Some(how_open) = by_hand {
            row_with(
                t!("update.auto"),
                Some((t!("update.admin_auto"), asks_desc(how_open, panel.clone()))),
                auto,
            )
        } else {
            row(t!("update.auto"), Some(t!("update.auto_desc")), auto)
        },
    ];
    let out = |status: Status| {
        div()
            .flex()
            .flex_col()
            .gap(theme::s_16())
            .child(status_block(status))
            .children(settings)
    };
    if !source {
        let none = Status::plain(Icon::Info, theme::text_muted(), t!("update.no_source"));
        return out(none).into_any_element();
    }
    let channel = s.update_channel();
    let check = |primary| {
        button(
            "update-check",
            t!("update.check"),
            primary,
            move |_, _, cx| update::start_check(channel, cx),
        )
    };
    let put_in = |label, exe: std::path::PathBuf| {
        button(put_in_id(admin), label, true, move |_, _, cx| {
            update::restart(&exe, cx);
        })
    };
    let notes = |release: update::Release| {
        button(
            "update-notes",
            t!("update.notes"),
            false,
            move |_, _, cx| {
                let notes = release.clone();
                let _ = panel.update(cx, |_, cx| {
                    cx.emit(SettingsEvent::WhatsNew(
                        super::whats_new_page::Mode::Available(notes),
                    ));
                });
            },
        )
    };
    let last_checked = || {
        s.update_checked
            .map(|checked| last_checked_line(checked, shell))
    };
    let status = match state.clone() {
        UpdateState::Idle => {
            Status::plain(Icon::Info, theme::text_muted(), t!("update.never_checked"))
                .action(check(true))
        }
        UpdateState::UpToDate => {
            let mut status = Status::plain(Icon::Check, theme::synced(), t!("update.up_to_date"));
            // A test version ahead of the stable release has nothing to update to, and no
            // downgrade is offered: say when it moves over by itself.
            status.lines.extend(
                update::ahead_of_stable(channel, build_info::VERSION)
                    .map(|version| t!("update.ahead_of_stable", version = version).into_owned()),
            );
            status.lines.extend(last_checked());
            status.action(check(false))
        }
        UpdateState::Failed(e) => {
            Status::plain(Icon::Warning, theme::danger(), t!("update.failed"))
                .line(e)
                .action(check(true))
        }
        UpdateState::Checking => {
            let mut status =
                Status::plain(Icon::Refresh, theme::text_muted(), t!("update.checking"));
            // The line it had and will have again, so nothing under it moves.
            status.lines.extend(last_checked());
            status
        }
        UpdateState::Available(release) => Status::news(
            Icon::Bolt,
            t!("update.available", version = release.version),
        )
        .action(notes(release.clone()))
        .action(button(
            "update-install",
            t!("update.install"),
            true,
            move |_, _, cx| {
                update::start_download(release.clone(), cx);
            },
        )),
        // With automatic updates on a found version goes straight to downloading: the same line
        // that said "Checking", then the ready line (never "available" with buttons first).
        UpdateState::Downloading(release, got, total) => Status::plain(
            Icon::Refresh,
            theme::text_muted(),
            if quiet {
                found_downloading_text(&release.version, got, total)
            } else {
                downloading_text(&release.version, got, total)
            },
        ),
        UpdateState::Ready(release, exe) => Status::news(
            Icon::Bolt,
            t!("update.available", version = release.version),
        )
        .line(ready_text(&release.version, admin))
        .action(notes(release))
        .action(put_in(restart_label(admin), exe)),
        UpdateState::Canceled(release, exe, stopped) => Status::news(
            Icon::Warning,
            t!("update.canceled", version = release.version),
        )
        .line(t!(
            "update.stays",
            why = stopped_text(stopped),
            version = build_info::VERSION
        ))
        .action(put_in(t!("update.retry"), exe)),
    };
    out(status).children(route_used()).into_any_element()
}

/// The download route field (`update_route.rs`), with why it can't be used when it can't.
pub(super) fn route_row(
    text: &str,
    (input, focused): (&gpui::Entity<crate::text_input::TextInput>, bool),
) -> AnyElement {
    // Grows with the row, so the placeholder shows whole; half of a narrow one.
    let field = crate::components::field_frame(focused)
        .w_full()
        .child(input.clone());
    let (desc, color) = match crate::update_route::Route::parse(text) {
        Ok(_) => (t!("update.route_desc").into_owned(), theme::text_subtle()),
        Err(err) => (err.to_string(), theme::danger()),
    };
    let title = SharedString::from(t!("update.route").into_owned());
    let desc = SharedString::from(desc);
    let row = div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16());
    read_row(row, &title, Some(desc.clone()), |row| {
        let desc = div()
            .text_size(theme::fs_12())
            .text_color(color)
            .child(desc)
            .into_any_element();
        row.child(row_icon(Icon::Globe, theme::text_muted()))
            .child(text_column(title.clone(), Some(desc)).text_size(theme::fs_14()))
            .child(row_control(field).flex_1().max_w(theme::scaled_px(420.)))
    })
    .into_any_element()
}

/// Which way the last update request went, while a route is set: through it, or to GitHub
/// directly because it failed. Never a silent switch.
fn route_used() -> Option<AnyElement> {
    let (text, color) = match crate::update_route::last()? {
        crate::update_route::Used::Route(host) => (
            t!("update.route_used", host = host).into_owned(),
            theme::text_subtle(),
        ),
        // The update itself went fine: a note to look at the route, not an error.
        crate::update_route::Used::FellBack(host, error) => (
            t!("update.route_fell_back", host = host, error = error).into_owned(),
            theme::text_muted(),
        ),
    };
    Some(
        div()
            .text_size(theme::fs_12())
            .text_color(color)
            .child(readable(text))
            .into_any_element(),
    )
}

/// "Downloading 0.4.0: 12.3 / 35.2 MB".
pub(super) fn downloading_text(version: &str, got: u64, total: u64) -> String {
    let mb = |b: u64| b as f64 / 1_048_576.0;
    t!(
        "update.downloading",
        version = version,
        got = format!("{:.1}", mb(got)),
        total = format!("{:.1}", mb(total))
    )
    .into_owned()
}

/// "Found 0.11.2, downloading in the background 43%" (no percent while the size is unknown).
pub(super) fn found_downloading_text(version: &str, got: u64, total: u64) -> String {
    if total == 0 {
        return t!("update.found_downloading_start", version = version).into_owned();
    }
    let percent = (got.saturating_mul(100) / total).min(100);
    t!(
        "update.found_downloading",
        version = version,
        percent = percent
    )
    .into_owned()
}

/// "Last checked: 5 minutes ago" under the status; a week or more ago, the date.
fn last_checked_line(checked: u64, shell: &dyn crate::shell::Shell) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    last_checked_text(checked, now, |at| shell.format_time_short(at))
}

/// `checked` and `now` are Unix seconds. Reuses the Home page's relative times; a date is
/// written by `date`, which is the shell's short date, the one the file list's Modified column
/// uses (the UI language's own form).
pub(super) fn last_checked_text(
    checked: u64,
    now: u64,
    date: impl FnOnce(std::time::SystemTime) -> String,
) -> String {
    use crate::home::Ago;
    use std::time::{Duration, UNIX_EPOCH};
    let at = |secs: u64| UNIX_EPOCH + Duration::from_secs(secs);
    let when = match crate::home::ago(at(now), at(checked)) {
        Ago::JustNow => t!("home.just_now").into_owned(),
        Ago::Minutes(n) => tn!("home.minutes_ago", n).into_owned(),
        Ago::Hours(n) => tn!("home.hours_ago", n).into_owned(),
        Ago::Yesterday => t!("home.yesterday").into_owned(),
        Ago::Days(n) => tn!("home.days_ago", n).into_owned(),
        Ago::Date => date(at(checked)),
    };
    t!("update.last_checked", when = when).into_owned()
}

/// Opens a URL in the default browser on a background thread. Tests record it instead
/// ([`opened_urls_for_test`]).
pub(crate) fn open_url(url: &str, cx: &mut App) {
    if url.is_empty() {
        return;
    }
    #[cfg(test)]
    cx.default_global::<OpenedUrls>().0.push(url.to_owned());
    #[cfg(all(not(test), windows))]
    {
        let _ = cx;
        let url = url.to_string();
        crate::explorer::spawn_thread("open-url", move || {
            let _ = std::process::Command::new("rundll32.exe")
                .args(["url.dll,FileProtocolHandler", &url])
                .spawn();
        });
    }
    // Elsewhere the platform's own way: on Linux the desktop portal's OpenURI, else xdg-open.
    #[cfg(all(not(test), not(windows)))]
    cx.open_url(url);
}

/// The URLs [`open_url`] was asked to open, in order (tests open no browser).
#[cfg(test)]
#[derive(Default)]
struct OpenedUrls(Vec<String>);

#[cfg(test)]
impl gpui::Global for OpenedUrls {}

#[cfg(test)]
pub(crate) fn opened_urls_for_test(cx: &App) -> Vec<String> {
    cx.try_global::<OpenedUrls>()
        .map_or_default(|o| o.0.clone())
}

fn row(
    title: Cow<'static, str>,
    desc: Option<Cow<'static, str>>,
    control: AnyElement,
) -> AnyElement {
    let desc = desc.map(|d| {
        let el = div()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(d.to_string())
            .into_any_element();
        (d, el)
    });
    row_with(title, desc, control)
}

/// [`row`] with its description as it is read and as it is drawn.
fn row_with(
    title: Cow<'static, str>,
    desc: Option<(Cow<'static, str>, AnyElement)>,
    control: AnyElement,
) -> AnyElement {
    let title = SharedString::from(title.into_owned());
    let (spoken, desc) = desc
        .map(|(spoken, el)| (SharedString::from(spoken.into_owned()), el))
        .unzip();
    let row = div().flex().items_center().gap(theme::s_12());
    read_row(row, &title, spoken, |row| {
        row.child(text_column(title.clone(), desc).text_size(theme::fs_14()))
            .child(row_control(control))
    })
    .into_any_element()
}

fn status_block(status: Status) -> AnyElement {
    let Status {
        icon,
        color,
        news,
        title,
        lines,
        actions,
    } = status;
    // A status a screen reader reads when it changes ("Checking", then "Arke is up to date"), and
    // a Tab stop, so it can be read again (#322). Only one shows at a time.
    let spoken = std::iter::once(title.as_str())
        .chain(lines.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    // A sentence on its own reads as text, not as a heading.
    let strong = !lines.is_empty() || !actions.is_empty();
    div()
        .id("update-status")
        .debug_selector(|| "update-status".to_owned())
        .a11y_live(gpui::Role::Status, spoken)
        .key_stop()
        .min_h(theme::scaled_px(64.))
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme::s_12())
        .rounded(theme::r_8())
        .bg(if news {
            theme::signal_tint()
        } else {
            theme::wash()
        })
        .child(
            svg()
                .path(icon.path())
                .flex_none()
                .size(theme::icon())
                .text_color(color),
        )
        .child(
            div()
                .flex_1()
                // Narrower than this the buttons go under it.
                .min_w(theme::width_for_text(180.))
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(
                    div()
                        .text_size(theme::fs_14())
                        .when(strong, |d| d.font_weight(theme::FW_STRONG))
                        .child(SharedString::from(title)),
                )
                .children(lines.into_iter().map(|line| {
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(SharedString::from(line))
                })),
        )
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme::s_8())
                    .children(actions),
            )
        })
        .into_any_element()
}

pub(super) fn button(
    id: &'static str,
    label: Cow<'static, str>,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    use crate::components::{Button, ButtonVariant};
    let label = SharedString::from(label.into_owned());
    Button::new(id, label.clone())
        .variant(if primary {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Standard
        })
        .into_div()
        .debug_selector(move || id.to_owned())
        .a11y_lazy(gpui::Role::Button, || label.to_string())
        .key_stop()
        .on_click(on_click)
        .into_any_element()
}

/// "Restart to update" over the sidebar's bottom row, for an update downloaded in the background:
/// the one place that says so, and restarts on click. (Any other news is a dot on Settings.)
pub(super) fn restart_badge(cx: &App) -> Option<AnyElement> {
    if !UpdateState::has_news(cx) || !crate::update_quiet::ready_quietly(cx) {
        return None;
    }
    let badge = div()
        .px(theme::s_8())
        .h(theme::s_20())
        .flex()
        .items_center()
        .rounded(theme::R_FULL)
        .bg(theme::signal_wash())
        .text_size(theme::fs_12())
        .text_color(theme::text());
    let label = if crate::update_quiet::restart_waiting(cx) {
        t!("update.restart_after_ops")
    } else if needs_admin(&UpdateState::get(cx), cx) {
        // Its click runs the installer as administrator (`update_quiet::restart_now`, #2165).
        t!("update.now")
    } else {
        t!("update.ready_short")
    };
    Some(
        badge
            .id("update-badge-restart")
            .debug_selector(|| "update-badge-restart".to_owned())
            .a11y_lazy(gpui::Role::Button, {
                let label = label.to_string();
                move || label
            })
            .cursor_pointer()
            .hover(|s| s.bg(theme::signal()).text_color(theme::on_signal()))
            .child(label.into_owned())
            .on_click(|_, _, cx| {
                cx.stop_propagation();
                crate::update_quiet::restart_now(cx);
            })
            .into_any_element(),
    )
}

impl Workspace {
    /// [`update_notice`], unless the update card is on screen, which says the same.
    pub(super) fn render_update_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.update_card_shown(cx) {
            return None;
        }
        update_notice(cx)
    }
}

/// Corner card for a new version found by the check (automatic or by hand), with What's new
/// and Download; then the download's progress and Restart. Closing it hides it until a newer
/// version comes (`update_dismissed`); the sidebar badge and Settings › About stay.
fn update_notice(cx: &mut Context<Workspace>) -> Option<AnyElement> {
    // A background download says nothing while it runs, and once ready only the sidebar badge.
    if update::package_manager().is_some()
        || crate::update_quiet::hidden(cx)
        || crate::update_quiet::ready_quietly(cx)
    {
        return None;
    }
    let state = UpdateState::get(cx);
    let release = match &state {
        UpdateState::Available(r)
        | UpdateState::Downloading(r, ..)
        | UpdateState::Ready(r, _)
        | UpdateState::Canceled(r, ..) => r.clone(),
        _ => return None,
    };
    let dismissed = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .update_dismissed
        .clone();
    if dismissed.as_deref() == Some(release.version.as_str()) {
        return None;
    }
    let admin = needs_admin(&state, cx);
    let body = match &state {
        UpdateState::Downloading(r, got, total) => downloading_text(&r.version, *got, *total),
        UpdateState::Ready(r, _) => ready_text(&r.version, admin),
        UpdateState::Canceled(.., stopped) => stopped_text(*stopped).into_owned(),
        _ => t!("update.notice_body").into_owned(),
    };
    let (icon, title) = if matches!(state, UpdateState::Canceled(..)) {
        let title = t!("update.canceled", version = release.version);
        (Icon::Warning, title.into_owned())
    } else {
        let title = t!("update.available", version = release.version);
        (Icon::Bolt, title.into_owned())
    };
    let workspace = cx.weak_entity();
    let actions = match state {
        UpdateState::Available(release) => {
            let notes = release.clone();
            vec![
                button(
                    "update-notice-notes",
                    t!("update.notes"),
                    false,
                    move |_, window, cx| {
                        let notes = notes.clone();
                        let _ = workspace.update(cx, |ws, cx| {
                            ws.open_whats_new(
                                super::whats_new_page::Mode::Available(notes),
                                window,
                                cx,
                            );
                        });
                    },
                ),
                button(
                    "update-notice-install",
                    t!("update.install"),
                    true,
                    move |_, _, cx| update::start_download(release.clone(), cx),
                ),
            ]
        }
        UpdateState::Ready(_, exe) => vec![button(
            "update-notice-restart",
            restart_label(admin),
            true,
            move |_, _, cx| update::restart(&exe, cx),
        )],
        UpdateState::Canceled(_, exe, _) => vec![button(
            "update-notice-retry",
            t!("update.retry"),
            true,
            move |_, _, cx| update::restart(&exe, cx),
        )],
        _ => Vec::new(),
    };
    Some(notice_card(&release.version, (icon, title), body, actions))
}

/// The notice's card: icon, title and text, a close button, and the actions underneath.
fn notice_card(
    version: &str,
    (icon, title): (Icon, String),
    body: String,
    actions: Vec<AnyElement>,
) -> AnyElement {
    let dismiss = version.to_string();
    let close = crate::components::IconButton::new(
        "update-notice-close",
        Icon::Close,
        t!("palette.hint_close"),
    )
    .size(crate::components::IconButtonSize::Medium)
    .quiet()
    .into_div()
    .on_click(move |_, _, cx| {
        let version = dismiss.clone();
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.update_dismissed = Some(version), cx);
        });
    });
    crate::motion::corner_card(
        div()
            .id("update-notice")
            .debug_selector(|| "update-notice".to_owned())
            .a11y(gpui::Role::Dialog, title.clone())
            .occlude()
            .w_full()
            .p(theme::s_16())
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .text_size(theme::fs_13())
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(theme::s_12())
                    .child(
                        svg()
                            .path(icon.path())
                            .flex_none()
                            .mt(theme::s_2())
                            .size(theme::icon())
                            .text_color(theme::signal()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(theme::s_4())
                            .child(
                                div()
                                    .text_size(theme::fs_14())
                                    .font_weight(theme::FW_STRONG)
                                    .child(title),
                            )
                            .child(div().text_color(theme::text_muted()).child(body)),
                    )
                    .child(close),
            )
            .when(!actions.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(theme::s_8())
                        .children(actions),
                )
            })
            .with_animation("update-notice-appear", crate::motion::enter(), |el, t| {
                crate::motion::slide_in(el, t, 0., crate::motion::SLIDE)
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A found version reads as one line that fills in as it downloads; without a size there is
    /// no percent to show.
    #[test]
    fn the_background_download_line_shows_a_percent() {
        let line = |got, total| found_downloading_text("0.11.2", got, total);
        assert_eq!(
            line(43, 100),
            t!("update.found_downloading", version = "0.11.2", percent = 43)
        );
        assert_eq!(
            line(0, 100),
            t!("update.found_downloading", version = "0.11.2", percent = 0)
        );
        assert_eq!(
            line(120, 100),
            t!(
                "update.found_downloading",
                version = "0.11.2",
                percent = 100
            ),
            "never over 100"
        );
        assert_eq!(
            line(5, 0),
            t!("update.found_downloading_start", version = "0.11.2")
        );
        assert!(line(43, 100).contains("0.11.2") && line(43, 100).contains("43"));
    }

    #[test]
    fn last_checked_reads_relative_then_a_date() {
        let now = 1_796_000_000;
        let said = |ago: u64| last_checked_text(now - ago, now, |_| "12/3".to_owned());
        let line = |when: String| t!("update.last_checked", when = when).into_owned();
        assert_eq!(said(10), line(t!("home.just_now").into_owned()));
        assert_eq!(said(5 * 60), line(tn!("home.minutes_ago", 5).into_owned()));
        assert_eq!(said(3 * 3600), line(tn!("home.hours_ago", 3).into_owned()));
        assert_eq!(said(3 * 86_400), line(tn!("home.days_ago", 3).into_owned()));
        assert_eq!(said(8 * 86_400), line("12/3".to_owned()));
    }
}
