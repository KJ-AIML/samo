//! Settings (ADR-003 M5). For now it holds **Updates**: this Samo's version, the latest one in the signed catalog,
//! and **Install and restart**.
//!
//! This is one of the two files allowed to make a `UserAction` (R12, the `network` gate): only in what a click
//! runs. Shown at launch (`SAMO_START_PAGE=settings`), it uses the store's cache and never goes online.

use crate::agents::{self, AgentFolder};
use crate::appearance::{Appearance, Mode, Style};
use crate::components::*;
use crate::shell::{Head, Page};
use crate::store_view::{Here, SAMO_VERSION, Segment, update_count};
use crate::theme::*;
use crate::{Frame, NavSection, SamoWorkspaceApp};
use gpui::{
    ClipboardItem, Context, Div, FontWeight, IntoElement, ParentElement, SharedString, Stateful,
    Styled, div, prelude::*, px,
};
use samo_domain::store::{SamoRelease, newer, this_platform};
use samo_extensions::net::UserAction;
use samo_extensions::update::can_update;
use samo_extensions::worker::{SamoUpdate, StoreJob, StoreView};

/// What Settings → Agents shows.
pub struct AgentsUi {
    on: bool,
    /// What was last copied, so its button says so.
    copied: Option<Copied>,
    note: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Copied {
    Command,
    Json,
}

impl AgentsUi {
    pub fn load() -> Self {
        Self {
            on: AgentFolder::here().is_some_and(|folder| folder.is_on()),
            copied: None,
            note: None,
        }
    }
}

/// On Windows, brings the program agents start up to this Samo, off the UI thread. Nothing to do on the Mac, or
/// while access is off.
pub fn refresh_agent_copy() {
    if !cfg!(windows) {
        return;
    }
    std::thread::spawn(|| {
        if let (Some(folder), Ok(samo)) = (AgentFolder::here(), std::env::current_exe())
            && folder.is_on()
        {
            // One that can't be replaced now is tried again at the next launch.
            let _ = agents::refresh_copy(&folder, &samo, SAMO_VERSION);
        }
    });
}

/// Where Samo's releases are, for when it can't update itself.
pub const RELEASES_URL: &str = "https://github.com/KJ-AIML/samo/releases";

/// What Updates' main button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateAction {
    /// Nothing to install.
    None,
    Install {
        version: String,
    },
    /// A newer Samo exists, but this one can't replace itself; the words say why.
    Disabled(String),
    /// Working; the words say on what.
    Busy(String),
}

/// What Updates says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateWords {
    pub headline: String,
    /// This Samo's version, and when the store was last checked (or that it couldn't be).
    pub status: String,
    pub action: UpdateAction,
    pub error: Option<String>,
}

/// "14:02", or "Nov 2, 14:02" if not today.
fn clock(ms: i64) -> String {
    let Some(t) = chrono::DateTime::from_timestamp_millis(ms) else {
        return String::new();
    };
    let local = t.with_timezone(&chrono::Local);
    if local.date_naive() == chrono::Local::now().date_naive() {
        local.format("%H:%M").to_string()
    } else {
        local.format("%b %-d, %H:%M").to_string()
    }
}

pub fn update_words(
    current: &str,
    latest: Option<&SamoRelease>,
    fetched_at_ms: Option<i64>,
    offline: Option<&str>,
    can: Result<(), String>,
    job: &SamoUpdate,
) -> UpdateWords {
    let waiting = latest.filter(|l| newer(&l.version, current));
    let headline = match (waiting, fetched_at_ms) {
        (Some(l), _) => format!("Samo {} is available", l.version),
        (None, Some(_)) => "You have the latest Samo".to_string(),
        (None, None) => "Samo hasn't checked for updates yet".to_string(),
    };
    let status = match (fetched_at_ms, offline) {
        (Some(at), Some(_)) => format!("Samo {current} · offline, as of {}", clock(at)),
        (None, Some(_)) => format!("Samo {current} · couldn't reach the store"),
        (Some(at), None) => format!("Samo {current} · checked {}", clock(at)),
        (None, None) => format!("Samo {current}"),
    };
    let mut error = None;
    let action = match (job, waiting) {
        (SamoUpdate::Preparing, Some(l)) => {
            UpdateAction::Busy(format!("Downloading Samo {}…", l.version))
        }
        (SamoUpdate::Ready(_), _) => UpdateAction::Busy("Restarting…".to_string()),
        (_, None) => UpdateAction::None,
        (other, Some(l)) => {
            if let SamoUpdate::Failed(why) = other {
                error = Some(format!("{why}."));
            }
            match can {
                Ok(()) => UpdateAction::Install {
                    version: l.version.clone(),
                },
                Err(why) => UpdateAction::Disabled(why),
            }
        }
    };
    UpdateWords {
        headline,
        status,
        action,
        error,
    }
}

/// Samo on Windows updates with its installer, which comes later (#10). The page says so, with no button that would
/// do nothing, and nothing is checked or fetched (ADR-006 R28). Appearance works everywhere, so it is still here.
fn updates_come_later(appearance: Div, agents: Div) -> Page {
    Page {
        head: Head {
            icon: "gear",
            title: "Settings".to_string(),
            sub: format!("Samo {SAMO_VERSION}."),
            crumbs: false,
            actions: Vec::new(),
        },
        body: div()
            .flex()
            .flex_col()
            .gap(px(S6))
            .child(appearance)
            .child(agents)
            .child(group("Updates").child(setting_row(
                div()
                    .font(body(FontWeight::NORMAL))
                    .text_size(px(T_BODY))
                    .text_color(p().text_2)
                    .child(
                        "Samo on Windows updates with its installer, which comes in a later version. Until \
                         then, nothing is checked or fetched.",
                    ),
                div(),
            ))),
        fill: false,
    }
}

/// A group of settings: its name, then its rows split by hairlines. Settings is a list, so no cards.
fn group(title: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .child(div().pb(px(S2)).child(h2(title.to_string())))
}

/// One setting: what it is on the left, its control on the right. A narrow window drops the control under it.
fn setting_row(left: impl IntoElement, right: impl IntoElement) -> Div {
    div()
        .py(px(S3 + 2.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(S3))
        .border_t_1()
        .border_color(p().hairline)
        .child(div().flex_1().min_w(px(220.0)).child(left))
        .child(div().flex_shrink_0().child(right))
}

/// A setting's name with a quiet line under it saying what it does.
fn labelled(title: &str, hint: &str) -> Div {
    let pal = p();
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .font(body(FontWeight::MEDIUM))
                .text_size(px(T_BODY))
                .text_color(pal.text)
                .child(title.to_string()),
        )
        .child(
            div()
                .font(body(FontWeight::NORMAL))
                .text_size(px(T_META))
                .text_color(pal.text_2)
                .child(hint.to_string()),
        )
}

/// A style to pick: a small Samo drawn in that style (in the light or dark you are using now), its name, and one
/// line. The one in use has a Cobalt ring and a check, so it never rests on colour alone.
fn style_tile(id: SharedString, style: Style, on: bool) -> Stateful<Div> {
    let pal = p();
    let sample = palette_for(style, is_dark());
    // Everything in the preview has a fixed size, so nothing in it has to grow (DESIGN.md rule 8).
    let readout = div()
        .h(px(14.0))
        .px(px(4.0))
        .flex()
        .items_center()
        .rounded(px(3.0))
        .bg(sample.glass)
        .child(div().w(px(34.0)).h(px(3.0)).bg(sample.phosphor));
    let card = div()
        .h(px(20.0))
        .px(px(5.0))
        .flex()
        .items_center()
        .rounded(px(4.0))
        .bg(sample.card)
        .border_1()
        .border_color(sample.hairline)
        .child(div().w(px(26.0)).h(px(3.0)).bg(sample.accent));
    let preview = div()
        .h(px(64.0))
        .p(px(6.0))
        .flex()
        .flex_row()
        .gap(px(6.0))
        .rounded(px(R_CONTROL))
        .bg(sample.frame)
        .child(
            div()
                .w(px(20.0))
                .h(px(52.0))
                .rounded(px(R_CHIP - 2.0))
                .bg(sample.shell),
        )
        .child(
            div()
                .flex_1()
                .h(px(52.0))
                .p(px(5.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .rounded(px(R_CHIP))
                .bg(sample.stage)
                .border_1()
                .border_color(sample.hairline)
                .child(readout)
                .child(card),
        );
    div()
        .id(id)
        .flex_1()
        .min_w(px(200.0))
        .max_w(px(320.0))
        .p(px(S3))
        .flex()
        .flex_col()
        .gap(px(S2))
        .rounded(px(R_CARD))
        .bg(pal.card)
        .border_2()
        .border_color(if on { pal.accent } else { pal.hairline_strong })
        .when(!on, |el| {
            el.cursor_pointer().hover(|s| s.border_color(pal.text_2))
        })
        .child(preview)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(S2))
                .child(
                    div()
                        .font(body(FontWeight::SEMIBOLD))
                        .text_size(px(T_BODY))
                        .text_color(pal.text)
                        .child(style.label()),
                )
                .when(on, |el| el.child(icon("check", 14.0, pal.accent_text))),
        )
        .child(
            div()
                .font(body(FontWeight::NORMAL))
                .text_size(px(T_META))
                .text_color(pal.text_2)
                .child(style.about()),
        )
}

/// What Settings says about where Samo is, on Windows: installed for this user, or run from `folder` (where its
/// zip was unpacked), and why to install it.
#[cfg(any(windows, test))]
fn install_words(installed: bool, folder: &str) -> String {
    if installed {
        format!("Installed for this user in {folder}.")
    } else {
        format!(
            "Samo runs from {folder}. Install it for this user to update it from here, start it at sign-in and \
             find it in the Start menu. No administrator rights are needed."
        )
    }
}

/// The catalog's Samo release, if it has a build for `platform`: on Windows one with only the Mac's zip is no update
/// for this PC, and is never offered (ADR-006 R28).
fn release_here<'a>(release: Option<&'a SamoRelease>, platform: &str) -> Option<&'a SamoRelease> {
    release.filter(|r| r.package_on(platform).is_some())
}

/// What opening Settings asks of the store: the catalog, for Samo's own update, where Samo updates itself; nothing
/// elsewhere, where the page says nothing is fetched (ADR-006 R28).
fn refresh_on_open(updates_here: bool) -> Option<StoreJob> {
    updates_here.then_some(StoreJob::Refresh { force: false })
}

#[cfg(windows)]
impl SamoWorkspaceApp {
    /// On Windows: where Samo runs, **Install for this user** until it is installed, then **Start at sign-in**.
    fn install_card(&mut self, cx: &mut Context<Self>) -> Div {
        let pal = p();
        let installed = crate::install::is_installed();
        let folder = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.display().to_string()))
            .unwrap_or_default();
        let words = div()
            .font(body(FontWeight::NORMAL))
            .text_size(px(T_BODY))
            .text_color(pal.text_2)
            .child(install_words(installed, &folder));
        let action = if installed {
            let on = crate::install::starts_at_sign_in();
            button(
                "settings-sign-in",
                if on {
                    "Start at sign-in: on"
                } else {
                    "Start at sign-in: off"
                },
                None,
                Variant::Default,
                false,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.install_note = crate::install::set_start_at_sign_in(!on)
                    .err()
                    .map(|e| format!("Windows didn't take that: {e}"));
                cx.notify();
            }))
        } else {
            button(
                "settings-install",
                "Install for this user",
                Some("download"),
                Variant::Primary,
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                match crate::install::install()
                    .and_then(|(exe, _)| crate::install::start_installed(&exe))
                {
                    // The installed Samo waits for this one to quit, then takes over.
                    Ok(()) => crate::quit(cx),
                    Err(e) => {
                        this.install_note = Some(format!("Samo couldn't be installed: {e}"));
                        cx.notify();
                    }
                }
            }))
        };
        let mut content = div().flex().flex_col().child(setting_row(words, action));
        if let Some(note) = &self.install_note {
            content = content.child(error_line(note));
        }
        content
    }
}

impl SamoWorkspaceApp {
    fn settings_submit(&self, job: StoreJob, action: UserAction) {
        if let Some(store) = self.hub.store.get() {
            store.submit(job, action);
        }
    }

    /// The sidebar's or rail's Settings, clicked: the store's catalog is fetched if the cached one is over 10
    /// minutes old, where Samo updates itself. Only click handlers call this.
    pub(crate) fn settings_opened_by_click(&mut self, cx: &mut Context<Self>) {
        self.set_nav(NavSection::Settings, cx);
        if let Some(job) = refresh_on_open(samo_extensions::SAMO_UPDATES_ON_THIS_OS) {
            self.settings_submit(job, UserAction::clicked());
        }
    }

    /// Keeps a new choice for next launch and draws every Samo window with it now (the window, the menu bar's
    /// panel and any pop-up). A write that fails is said here; the choice still holds until Samo quits.
    fn choose_appearance(&mut self, next: Appearance, cx: &mut Context<Self>) {
        set_appearance(next);
        self.appearance_note = crate::appearance::save(next)
            .err()
            .map(|e| format!("Samo couldn't keep that for next time: {e}."));
        cx.refresh_windows();
        cx.notify();
    }

    /// Mode, then style. Works the same on every OS.
    fn appearance_section(&self, cx: &mut Context<Self>) -> Div {
        let pal = p();
        let chosen = appearance();
        let mode = segments(Mode::ALL.into_iter().map(|m| {
            segment(
                SharedString::from(format!("mode-{}", m.key())),
                m.label(),
                m == chosen.mode,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.choose_appearance(
                    Appearance {
                        mode: m,
                        ..appearance()
                    },
                    cx,
                )
            }))
        }));
        let tiles =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(S3))
                .children(Style::ALL.into_iter().map(|s| {
                    style_tile(
                        SharedString::from(format!("style-{}", s.key())),
                        s,
                        s == chosen.style,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choose_appearance(
                            Appearance {
                                style: s,
                                ..appearance()
                            },
                            cx,
                        )
                    }))
                }));
        let block = group("Appearance")
            .child(setting_row(
                labelled("Mode", "Follow the system, or stay light or dark."),
                mode,
            ))
            .child(
                div()
                    .py(px(S3 + 2.0))
                    .flex()
                    .flex_col()
                    .gap(px(S3))
                    .border_t_1()
                    .border_color(pal.hairline)
                    .child(labelled(
                        "Style",
                        "Both are mixed from the same nine colours; only the greys differ.",
                    ))
                    .child(tiles),
            );
        match &self.appearance_note {
            Some(note) => block.child(error_line(note)),
            None => block,
        }
    }

    /// Lets agents read Samo, or stops it. On, they get what Samo has measured since it opened; off, what was kept
    /// for them is deleted.
    fn let_agents_read(&mut self, on: bool, cx: &mut Context<Self>) {
        let done = match AgentFolder::here() {
            Some(folder) if on => folder.turn_on(),
            Some(folder) => folder.turn_off(),
            None => Err(std::io::Error::other("its own folder wasn't found")),
        };
        self.agents_ui = AgentsUi {
            note: done
                .err()
                .map(|e| format!("Samo couldn't change that: {e}.")),
            ..AgentsUi::load()
        };
        if self.agents_ui.on {
            refresh_agent_copy();
            let hub = self.hub.clone();
            std::thread::spawn(move || {
                let scans = hub.shared.lock().map(|g| g.cache.clone());
                if let (Ok(scans), Some(folder)) = (scans, AgentFolder::here()) {
                    for view in scans {
                        let _ = folder.keep(&view.snap);
                    }
                }
            });
        }
        cx.notify();
    }

    /// Whether agents may read Samo, and how to connect one.
    fn agents_section(&self, cx: &mut Context<Self>) -> Div {
        let ui = &self.agents_ui;
        let on = ui.on;
        let block = group("Agents").child(setting_row(
            labelled(
                "Let agents read Samo",
                "They can ask what to clear and how this computer is doing. They see names of files, projects and \
                 apps, and can't delete anything.",
            ),
            face_switch("agents-read", on)
                .on_click(cx.listener(move |this, _, _, cx| this.let_agents_read(!on, cx))),
        ));
        let block = match (AgentFolder::here(), std::env::current_exe()) {
            (Some(_), Ok(samo)) if on && agents::wont_stay(&samo) => block.child(setting_row(
                labelled(
                    "Connect an agent",
                    "Move Samo to Applications and open it from there first, so agents can find it.",
                ),
                div(),
            )),
            (Some(folder), Ok(samo)) if on => {
                let program = agents::program(&folder, &samo);
                let copy = |what: Copied, label: &str, text: String| {
                    let (label, icon) = if ui.copied == Some(what) {
                        ("Copied", Some("check"))
                    } else {
                        (label, None)
                    };
                    let id = match what {
                        Copied::Command => "agents-copy-command",
                        Copied::Json => "agents-copy-json",
                    };
                    button(id, label.to_string(), icon, Variant::Default, true).on_click(
                        cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            this.agents_ui.copied = Some(what);
                            cx.notify();
                        }),
                    )
                };
                block.child(setting_row(
                    labelled(
                        "Connect an agent",
                        "Run the command once in a terminal for Claude Code. Other agents take the JSON in their \
                         MCP settings.",
                    ),
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(S2))
                        .child(copy(
                            Copied::Command,
                            "Copy command",
                            agents::claude_command(&program),
                        ))
                        .child(copy(
                            Copied::Json,
                            "Copy JSON",
                            agents::json_config(&program),
                        )),
                ))
            }
            _ => block,
        };
        match &ui.note {
            Some(note) => block.child(error_line(note)),
            None => block,
        }
    }

    pub(crate) fn render_settings(&mut self, frame: &Frame, cx: &mut Context<Self>) -> Page {
        let appearance = self.appearance_section(cx);
        let agents = self.agents_section(cx);
        if !samo_extensions::SAMO_UPDATES_ON_THIS_OS {
            return updates_come_later(appearance, agents);
        }
        let view: &StoreView = &frame.store;
        let exe = std::env::current_exe().ok();
        let can = match exe.as_deref().map(can_update) {
            Some(Ok(_)) => Ok(()),
            Some(Err(why)) => Err(why.to_string()),
            None => Err("Samo can't tell where it is running from".to_string()),
        };
        let release = release_here(
            view.catalog.as_ref().and_then(|c| c.samo.as_ref()),
            this_platform(),
        );
        let words = update_words(
            SAMO_VERSION,
            release,
            view.fetched_at_ms,
            view.offline.as_deref(),
            can,
            &view.samo,
        );
        let whats_new = release
            .cloned()
            .filter(|l| newer(&l.version, SAMO_VERSION))
            .map(|l| l.whats_new)
            .filter(|w| !w.trim().is_empty());
        let updates = update_count(view.catalog.as_deref(), &frame.ext, Here::now());

        let body = div()
            .flex()
            .flex_col()
            .gap(px(S6))
            .child(appearance)
            .child(agents);
        #[cfg(windows)]
        let body = body.child(group("This PC").child(self.install_card(cx)));
        let body = body
            .child(self.updates_block(&words, whats_new, view.refreshing, exe, cx))
            .when(updates > 0, |el| {
                let label = if updates == 1 {
                    "1 extension has an update".to_string()
                } else {
                    format!("{updates} extensions have updates")
                };
                el.child(
                    div().flex().flex_row().child(
                        button(
                            "settings-ext-updates",
                            label,
                            Some("chevron-right"),
                            Variant::Link,
                            true,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store_ui.segment = Segment::Updates;
                            this.store_opened_by_click(cx);
                        })),
                    ),
                )
            });

        Page {
            head: Head {
                icon: "gear",
                title: "Settings".to_string(),
                sub: format!("Samo {SAMO_VERSION}."),
                crumbs: false,
                actions: Vec::new(),
            },
            body,
            fill: false,
        }
    }

    /// Updates as settings rows: where Samo stands and what you can do about it, with Check now beside it.
    fn updates_block(
        &self,
        words: &UpdateWords,
        whats_new: Option<String>,
        checking: bool,
        exe: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) -> Div {
        let pal = p();
        let action: Option<gpui::AnyElement> = match &words.action {
            UpdateAction::None => None,
            UpdateAction::Busy(label) => Some(busy_button(label).into_any_element()),
            UpdateAction::Install { version } => {
                let label = format!("Install {version} and restart");
                button(
                    "settings-install",
                    label,
                    Some("download"),
                    Variant::Primary,
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(current_exe) = exe.clone() {
                        this.settings_submit(
                            StoreJob::UpdateSamo { current_exe },
                            UserAction::clicked(),
                        );
                    }
                    cx.notify();
                }))
                .into_any_element()
                .into()
            }
            UpdateAction::Disabled(_) => button(
                "settings-releases",
                "Release page",
                Some("reveal"),
                Variant::Default,
                false,
            )
            .on_click(|_, _, cx| cx.open_url(RELEASES_URL))
            .into_any_element()
            .into(),
        };
        let check = button(
            "settings-check",
            "Check now",
            Some("refresh"),
            Variant::Default,
            false,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.settings_submit(StoreJob::Refresh { force: true }, UserAction::clicked());
            cx.notify();
        }));
        let state = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .font(body(FontWeight::MEDIUM))
                    .text_size(px(T_BODY))
                    .text_color(pal.text)
                    .child(words.headline.clone()),
            )
            .child(
                div()
                    .font(mono(FontWeight::NORMAL))
                    .text_size(px(T_META))
                    .text_color(pal.text_2)
                    .child(if checking {
                        "Checking the store…".to_string()
                    } else {
                        words.status.clone()
                    }),
            );
        let controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(S2))
            .child(check)
            .children(action);
        let note = |text: String| {
            div()
                .pb(px(S3))
                .font(body(FontWeight::NORMAL))
                .text_size(px(T_META))
                .text_color(pal.text_2)
                .child(text)
        };
        group("Updates")
            .child(setting_row(state, controls))
            .children(match &words.action {
                UpdateAction::Disabled(why) => Some(note(format!(
                    "{why}. Download it from the release page instead."
                ))),
                _ => None,
            })
            .children(words.error.clone().map(|e| error_line(&e)))
            .children(whats_new.map(|w| {
                div()
                    .py(px(S3))
                    .flex()
                    .flex_col()
                    .gap(px(S2))
                    .border_t_1()
                    .border_color(pal.hairline)
                    .child(mono_label("What's new", pal.text_2))
                    .children(
                        crate::store_view::description_blocks(&w)
                            .into_iter()
                            .map(crate::extensions_page::block),
                    )
            }))
            .child(note(
                "Samo checks for updates only when you open this page or the store.".to_string(),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use samo_domain::store::FileRef;

    #[test]
    fn a_release_without_a_build_here_isnt_offered() {
        use samo_domain::store::{MAC, WINDOWS};
        let mac_only = release("0.9.0");
        assert!(release_here(Some(&mac_only), MAC).is_some());
        // On Windows a release with only the Mac's zip is no update at all (ADR-006 R28).
        assert!(release_here(Some(&mac_only), WINDOWS).is_none());
        let mut both = release("0.9.0");
        both.platforms
            .insert(WINDOWS.into(), mac_only.package.clone());
        assert!(release_here(Some(&both), WINDOWS).is_some());
        assert!(release_here(None, MAC).is_none());
    }

    #[test]
    fn install_words_say_where_samo_runs_and_why_to_install() {
        let words = install_words(false, r"C:\Users\Jo\Downloads\Samo");
        assert!(words.contains(r"C:\Users\Jo\Downloads\Samo"), "{words}");
        assert!(
            words.contains("update") && words.contains("Start menu"),
            "{words}"
        );
        assert_eq!(
            install_words(true, r"C:\Users\Jo\AppData\Local\Programs\Samo"),
            r"Installed for this user in C:\Users\Jo\AppData\Local\Programs\Samo."
        );
    }

    #[test]
    fn opening_settings_fetches_only_where_updates_run() {
        // Where Samo doesn't update itself yet (Windows, until its zip), Settings says nothing is checked or
        // fetched, so opening it fetches nothing (ADR-006 R28).
        assert!(matches!(
            refresh_on_open(true),
            Some(StoreJob::Refresh { force: false })
        ));
        assert!(refresh_on_open(false).is_none());
    }

    fn release(version: &str) -> SamoRelease {
        SamoRelease {
            version: version.into(),
            whats_new: "- Faster".into(),
            min_macos: "11.0".into(),
            platforms: Default::default(),
            package: FileRef {
                file: format!("Samo-{version}-macos-arm64.zip"),
                size: Some(1),
                sha256: "0".repeat(64),
                width: None,
                height: None,
            },
        }
    }

    #[test]
    fn update_state_words() {
        let now = chrono::Utc::now().timestamp_millis();
        let idle = SamoUpdate::Idle;

        // Never checked: no headline about versions, no button.
        let w = update_words("0.2.0", None, None, None, Ok(()), &idle);
        assert_eq!(w.headline, "Samo hasn't checked for updates yet");
        assert_eq!(
            (w.status.as_str(), &w.action),
            ("Samo 0.2.0", &UpdateAction::None)
        );

        // Current.
        let w = update_words(
            "0.2.0",
            Some(&release("0.2.0")),
            Some(now),
            None,
            Ok(()),
            &idle,
        );
        assert_eq!(w.headline, "You have the latest Samo");
        assert!(
            w.status.starts_with("Samo 0.2.0 · checked "),
            "{}",
            w.status
        );
        assert_eq!(w.action, UpdateAction::None);

        // A newer one: Install and restart, unless this Samo can't replace itself.
        let w = update_words(
            "0.2.0",
            Some(&release("0.3.0")),
            Some(now),
            None,
            Ok(()),
            &idle,
        );
        assert_eq!(w.headline, "Samo 0.3.0 is available");
        assert_eq!(
            w.action,
            UpdateAction::Install {
                version: "0.3.0".into()
            }
        );
        let w = update_words(
            "0.2.0",
            Some(&release("0.3.0")),
            Some(now),
            None,
            Err("not Samo.app".into()),
            &idle,
        );
        assert_eq!(w.action, UpdateAction::Disabled("not Samo.app".into()));

        // Working, then failed (said, with the button back).
        let w = update_words(
            "0.2.0",
            Some(&release("0.3.0")),
            Some(now),
            None,
            Ok(()),
            &SamoUpdate::Preparing,
        );
        assert_eq!(
            w.action,
            UpdateAction::Busy("Downloading Samo 0.3.0…".into())
        );
        let failed =
            SamoUpdate::Failed("Couldn't get Samo 0.3.0: the store stopped answering".into());
        let w = update_words(
            "0.2.0",
            Some(&release("0.3.0")),
            Some(now),
            None,
            Ok(()),
            &failed,
        );
        assert!(
            w.error
                .as_deref()
                .is_some_and(|e| e.ends_with("answering."))
        );
        assert!(matches!(w.action, UpdateAction::Install { .. }));

        // Offline: what Samo knew, and when.
        let w = update_words(
            "0.2.0",
            Some(&release("0.2.0")),
            Some(now),
            Some("offline"),
            Ok(()),
            &idle,
        );
        assert!(w.status.contains("offline, as of"), "{}", w.status);
        let w = update_words("0.2.0", None, None, Some("offline"), Ok(()), &idle);
        assert!(
            w.status.contains("couldn't reach the store"),
            "{}",
            w.status
        );
    }
}
