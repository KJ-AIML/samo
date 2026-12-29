// On Windows a windowed program: started from Explorer, the Start menu or at sign-in, no console window opens beside
// Samo, and none can take it down when closed (ADR-006).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod agents;
mod app_icons;
mod appearance;
mod art;
mod assets;
mod charts;
mod components;
mod disk_view;
#[cfg(windows)]
mod exe_icon;
mod ext_view;
mod extensions_page;
mod finish_update;
mod hub;
mod install;
mod instance;
mod keys;
mod layout;
mod live;
mod locations;
mod menubar;
mod overview;
mod performance;
mod places;
mod popup;
mod processes;
mod projects;
mod settings_page;
mod shell;
mod storage;
mod store_view;
mod text_input;
mod theme;
mod words;

use disk_view::DiskView;
use futures::StreamExt;
use gpui::{
    App, Application, Bounds, Context, FocusHandle, FontWeight, Global, IntoElement, KeyBinding,
    KeyDownEvent, Menu, MenuItem, ParentElement, Render, SharedString, Styled, TitlebarOptions,
    UniformListScrollHandle, Window, WindowBounds, WindowHandle, WindowOptions, actions, div,
    point, prelude::*, px, size,
};
use hub::Hub;
use layout::Layout;
use samo_blueprint::ScanConfig;
// ADR-006: the platform crate of the OS this is built for, with the same functions on each.
#[cfg(target_os = "macos")]
pub(crate) use samo_macos as platform;
#[cfg(windows)]
pub(crate) use samo_windows as platform;

use platform::{
    default_user_trash_dir, move_to_trash, restore_from_trash, scan_directory,
    terminate_verified_process,
};
use samo_primitives::{FileNodeIdentity, ProcessIdentity, ScanSnapshot, TelemetrySnapshot};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use theme::*;

actions!(samo, [Quit, ShowWindow]);

/// What lives for the whole app, not one window: the background work, the menu bar item, and handles on the
/// main window and the quick panel (either may be closed while Samo keeps running in the menu bar).
struct AppState {
    hub: Hub,
    main: Option<WindowHandle<SamoWorkspaceApp>>,
    panel: Option<WindowHandle<menubar::QuickPanel>>,
    panel_closed_at: Option<Instant>,
    menubar: Option<menubar::MenuBar>,
    /// The pop-up showing under the menu bar item, if any, and a count that tells its hide timer whether a newer
    /// pop-up replaced it.
    popup: Option<WindowHandle<popup::PopupView>>,
    popup_gen: u64,
    /// A new Samo has been started to finish an update; this one is quitting.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    // Used only on the Mac until #9 and #10 (ADR-006).
    updating: bool,
    /// Whether Samo is hidden while an extension captures the screen (ADR-004).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    // Used only on the Mac until #9 and #10 (ADR-006).
    capture_hide: CaptureHide,
}

/// Samo out of the way while an extension captures the screen, so its windows aren't in the shot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // Used only on the Mac until #9 and #10 (ADR-006).
enum CaptureHide {
    Idle,
    /// Hidden since then; `by_us` is false if Samo was already hidden (then it isn't unhidden either).
    Hidden {
        since: Instant,
        by_us: bool,
    },
    /// The capture ran past the limit, so Samo came back; it stays until the capture ends.
    GaveUp,
}

/// How long Samo stays hidden for one capture at most.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // Used only on the Mac until #9 and #10 (ADR-006).
const CAPTURE_HIDE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // Used only on the Mac until #9 and #10 (ADR-006).
enum HideStep {
    Hide,
    Show,
    Nothing,
}

/// The next state, and what to do, given whether any extension is capturing.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // Used only on the Mac until #9 and #10 (ADR-006).
fn capture_step(state: CaptureHide, capturing: bool, now: Instant) -> (CaptureHide, HideStep) {
    match (state, capturing) {
        (CaptureHide::Idle, true) => (
            CaptureHide::Hidden {
                since: now,
                by_us: true,
            },
            HideStep::Hide,
        ),
        (CaptureHide::Hidden { since, .. }, true)
            if now.duration_since(since) > CAPTURE_HIDE_LIMIT =>
        {
            (CaptureHide::GaveUp, HideStep::Show)
        }
        (CaptureHide::Hidden { .. }, false) => (CaptureHide::Idle, HideStep::Show),
        (CaptureHide::GaveUp, false) => (CaptureHide::Idle, HideStep::Nothing),
        (other, _) => (other, HideStep::Nothing),
    }
}

/// Hides Samo (main window and quick panel) while an extension captures, and shows it again after, without
/// taking focus. A timer brings it back if a capture never ends.
#[cfg(target_os = "macos")]
fn follow_captures(cx: &mut App) {
    let state = cx.global::<AppState>();
    let capturing = state
        .hub
        .ext
        .get()
        .is_some_and(|h| h.snapshot().extensions.iter().any(|e| e.capturing));
    let (next, step) = capture_step(state.capture_hide, capturing, Instant::now());
    let mut next = next;
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    match step {
        HideStep::Hide => {
            menubar::close_panel(cx);
            if app.isHidden() {
                next = CaptureHide::Hidden {
                    since: Instant::now(),
                    by_us: false,
                };
            } else {
                app.hide(None);
            }
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(CAPTURE_HIDE_LIMIT + std::time::Duration::from_secs(1))
                    .await;
                let _ = cx.update(follow_captures);
            })
            .detach();
        }
        HideStep::Show => {
            if matches!(state.capture_hide, CaptureHide::Hidden { by_us: true, .. }) {
                app.unhideWithoutActivation();
            }
        }
        HideStep::Nothing => {}
    }
    cx.global_mut::<AppState>().capture_hide = next;
}

impl Global for AppState {}

/// One render's worth of shared state.
fn snapshot(hub: &Hub, layout: Layout) -> Option<Frame> {
    let g = hub.shared.lock().ok()?;
    Some(Frame {
        scan_root: g.scan_root.clone(),
        is_scanning: g.is_scanning,
        scan_error: g.scan_error.clone(),
        notice: g.notice.clone(),
        has_undo: g.last_trash.is_some(),
        disk: g.disk.clone(),
        telemetry: g.telemetry.clone(),
        telemetry_ready: g.telemetry_ready,
        telemetry_view: g.telemetry_view,
        busiest: g.busiest.clone(),
        thermal: g.thermal,
        ext: hub
            .ext
            .get()
            .map(samo_extensions::Host::snapshot)
            .unwrap_or_default(),
        store: hub
            .store
            .get()
            .map(samo_extensions::worker::StoreWorker::view)
            .unwrap_or_default(),
        layout,
    })
}

/// Starts installed extensions' helpers (ADR-002). Without a home folder there is nowhere to keep them.
fn start_extensions(hub: &Hub) {
    let Some(root) = samo_extensions::ExtRoot::resolve() else {
        return;
    };
    let waker = hub.clone();
    let host = samo_extensions::Host::start(
        root,
        samo_extensions::HostConfig::new(env!("CARGO_PKG_VERSION")),
        Arc::new(move || waker.wake_ui()),
    );
    // On Windows the store comes with #10: nothing is fetched until then (ADR-006 R28).
    if samo_extensions::STORE_ON_THIS_OS
        && let Some(store) = samo_extensions::store::Store::from_env()
    {
        let waker = hub.clone();
        let _ = hub
            .store
            .set(start_store(store, &host, Arc::new(move || waker.wake_ui())));
    }
    let _ = hub.ext.set(host);
}

/// The store at launch: it shows its cache, and goes online only when a click asks (R12).
fn start_store(
    store: samo_extensions::store::Store,
    host: &samo_extensions::Host,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> samo_extensions::worker::StoreWorker {
    samo_extensions::worker::StoreWorker::start(store, host.clone(), wake)
}

/// Shows what extensions asked to pop up, unless you're already looking at that extension's page.
fn show_extension_popups(cx: &mut App) {
    let Some(host) = cx.global::<AppState>().hub.ext.get().cloned() else {
        return;
    };
    let Some(latest) = host.take_popups().pop() else {
        return;
    };
    let looking = cx.global::<AppState>().main.and_then(|handle| {
        handle
            .update(cx, |view, window, _| (view.nav, window.is_window_active()))
            .ok()
    });
    if !popup::should_show(latest.slot, looking) {
        return;
    }
    let source = host
        .snapshot()
        .get(latest.slot)
        .map(|e| e.name.clone())
        .unwrap_or_default();
    popup::show(
        popup::Popup {
            source,
            kind: match latest.kind {
                samo_extensions::PopupKind::NeedsYou => popup::PopupKind::NeedsYou,
                samo_extensions::PopupKind::Finished => popup::PopupKind::Finished,
                samo_extensions::PopupKind::Info => popup::PopupKind::Info,
            },
            title: latest.title,
            body: latest.body,
            target: Some(NavSection::Extension(latest.slot)),
        },
        cx,
    );
}

/// On Windows no extension runs yet (#9), so none captures and there is nothing to hide for.
#[cfg(not(target_os = "macos"))]
fn follow_captures(_cx: &mut App) {}

/// Once the worker has a new Samo downloaded and checked, starts its `--finish-update` and quits (R14).
fn finish_samo_update(cx: &mut App) {
    let state = cx.global::<AppState>();
    if state.updating {
        return;
    }
    let Some(store) = state.hub.store.get().cloned() else {
        return;
    };
    let samo_extensions::worker::SamoUpdate::Ready(prepared) = store.view().samo else {
        return;
    };
    let bundle = env::current_exe()
        .map_err(|e| e.to_string())
        .and_then(|exe| samo_extensions::update::can_update(&exe).map_err(|e| e.to_string()));
    // On Windows the old Samo's folder goes to the Recycle Bin: whether it will take it is checked now, while this
    // Samo still runs to say so, not after it quits (R14).
    #[cfg(windows)]
    let bundle = bundle.and_then(|b| {
        samo_windows::can_recycle(&b.path)
            .map(|()| b)
            .map_err(|why| format!("Samo can't replace itself: {why}"))
    });
    let started = bundle.and_then(|b| finish_update::launch(&prepared, &b.path));
    match started {
        Ok(()) => {
            cx.global_mut::<AppState>().updating = true;
            quit(cx);
        }
        Err(why) => store.samo_failed(format!(
            "Couldn't restart into Samo {}: {why}",
            prepared.version
        )),
    }
}

/// Quits Samo, stopping extensions' helpers first (each gets 2 s to finish).
fn quit(cx: &mut App) {
    if let Some(host) = cx.global::<AppState>().hub.ext.get() {
        host.shutdown_all();
    }
    // The tray item goes when it is dropped; on Windows it would otherwise linger until hovered.
    #[cfg(windows)]
    {
        cx.global_mut::<AppState>().menubar = None;
    }
    cx.quit();
}

/// Brings the main window forward (opening it again if it was closed), optionally on a page.
///
/// Samo is made the active app first, and the window is opened on the next turn of the run loop, after the
/// click that asked for it (in the quick panel or a pop-up) has finished. Creating a window while Samo isn't
/// active makes Cocoa send the previous key window a spurious "became key" message. gpui 0.2.2 answers it by
/// resigning that window while holding its lock, the resign calls back into the same handler, and Samo hung (10 to
/// 50 seconds measured: the spinning cursor) until macOS gave up.
fn open_main(cx: &mut App, nav: Option<NavSection>) {
    cx.activate(true);
    cx.spawn(async move |cx| {
        let _ = cx.update(|cx| open_main_now(cx, nav));
    })
    .detach();
}

/// The Mac's titlebar is see-through, with the traffic lights inside Samo's sidebar. Windows also uses a see-through
/// titlebar, drawn by `shell::render_win_titlebar` in `pal.frame` with native `WindowControlArea` drag and caption
/// buttons so it blends with Samo's frame instead of showing an OS bar (ADR-006 §3).
fn main_titlebar() -> TitlebarOptions {
    if cfg!(windows) {
        TitlebarOptions {
            title: Some(SharedString::from("Samo")),
            appears_transparent: true,
            traffic_light_position: None,
        }
    } else {
        TitlebarOptions {
            title: Some(SharedString::from("Samo")),
            appears_transparent: true,
            traffic_light_position: Some(point(px(20.0), px(20.0))),
        }
    }
}

/// GPUI quits a Windows app when its last window closes. Samo keeps running in the tray, as it does in the Mac's
/// menu bar, so on Windows it keeps one window that is never shown (ADR-006 §3).
#[cfg(windows)]
fn keep_running_in_tray(cx: &mut App) {
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.0), px(0.0)),
                size: size(px(1.0), px(1.0)),
            })),
            titlebar: None,
            focus: false,
            show: false,
            kind: gpui::WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        },
        |_, cx| cx.new(|_| Keeper),
    );
}

/// The window that is never shown.
#[cfg(windows)]
struct Keeper;

#[cfg(windows)]
impl Render for Keeper {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}

fn open_main_now(cx: &mut App, nav: Option<NavSection>) {
    if let Some(handle) = cx.global::<AppState>().main {
        let reused = handle
            .update(cx, |view, window, cx| {
                if let Some(section) = nav {
                    view.nav = section;
                }
                window.activate_window();
                cx.notify();
            })
            .is_ok();
        if reused {
            cx.activate(true);
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(1360.0), px(880.0)), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(640.0), px(520.0))),
            titlebar: Some(main_titlebar()),
            ..Default::default()
        },
        |window, cx| {
            let view = cx.new(|cx| SamoWorkspaceApp::new(window, cx));
            if let Some(section) = nav {
                view.update(cx, |v, _| v.nav = section);
            }
            let focus = view.read(cx).focus.clone();
            window.focus(&focus);
            view
        },
    );
    if let Ok(handle) = opened {
        cx.global_mut::<AppState>().main = Some(handle);
        cx.activate(true);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavSection {
    Overview,
    Projects,
    Storage,
    Processes,
    Performance,
    /// What is installed, each with a switch.
    Extensions,
    /// One extension's own page.
    Extension(samo_extensions::ExtSlot),
    /// Samo's settings: Updates.
    Settings,
}

impl NavSection {
    const ALL: [Self; 5] = [
        Self::Overview,
        Self::Projects,
        Self::Storage,
        Self::Processes,
        Self::Performance,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Projects => "Projects",
            Self::Storage => "Storage",
            Self::Processes => "Processes",
            Self::Performance => "Performance",
            Self::Extensions => "Extensions",
            Self::Extension(_) => "Extension",
            Self::Settings => "Settings",
        }
    }

    /// Unique per page, for element ids (two extensions' pages share a title).
    fn key(self) -> String {
        match self {
            Self::Extension(slot) => format!("Extension-{}", slot.0),
            other => other.title().to_string(),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Overview => "gauge",
            Self::Projects => "package",
            Self::Storage => "bubbles",
            Self::Processes => "pulse",
            Self::Performance => "chip",
            Self::Extensions | Self::Extension(_) => "plug",
            Self::Settings => "gear",
        }
    }

    /// `SAMO_START_PAGE`'s words: a fixed page's title, in any case.
    fn from_name(name: &str) -> Option<Self> {
        let wanted = name.trim().to_ascii_lowercase();
        NavSection::ALL
            .into_iter()
            .chain([NavSection::Extensions, NavSection::Settings])
            .find(|s| s.title().to_ascii_lowercase() == wanted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessSort {
    Memory,
    Cpu,
    Disk,
    Pid,
}

impl ProcessSort {
    fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Cpu => "cpu",
            Self::Disk => "disk",
            Self::Pid => "pid",
        }
    }
}

#[derive(Debug, Clone)]
struct PendingTrashConfirm {
    label: String,
    target_path: String,
    bytes: u64,
    identity: FileNodeIdentity,
    /// On Windows, what it would take for the drive's Recycle Bin to hold this item (ADR-006 R27); `None` when it
    /// already fits, or on a platform without a size-limited bin.
    offer: Option<TrashOffer>,
    /// Why Samo can't move it at all, said in the dialog before the click rather than after it.
    refusal: Option<String>,
}

/// The figures the Trash dialog shows when the item is bigger than the Recycle Bin's limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrashOffer {
    /// What the bin already holds on this drive; `None` when Windows wouldn't list it.
    used_bytes: Option<u64>,
    /// The limit Windows shows now, in MB; `None` when this drive has no explicit setting yet.
    current_mb: Option<u32>,
    /// The limit Samo would set, in MB.
    needed_mb: u32,
    turned_off: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Progress,
    Success,
    Error,
}

/// What the notice line offers besides its text.
#[derive(Debug, Clone)]
enum NoticeAction {
    /// Put the last trashed item back.
    UndoTrash,
    /// End a process that didn't close when asked (Windows; R4 still checks it first).
    #[cfg_attr(not(windows), allow(dead_code))]
    ForceQuit(ProcessIdentity, String),
}

impl NoticeAction {
    fn label(&self) -> &'static str {
        match self {
            Self::UndoTrash => "Undo",
            Self::ForceQuit(..) => crate::words::FORCE_QUIT,
        }
    }
}

#[derive(Debug, Clone)]
struct Notice {
    text: String,
    kind: NoticeKind,
    action: Option<NoticeAction>,
}

impl Notice {
    fn new(kind: NoticeKind, text: impl Into<String>) -> Option<Self> {
        Some(Self {
            text: text.into(),
            kind,
            action: None,
        })
    }

    fn with_action(self, action: NoticeAction) -> Self {
        Self {
            action: Some(action),
            ..self
        }
    }
}

/// Everything one render pass needs, copied out of the shared lock.
struct Frame {
    scan_root: String,
    is_scanning: bool,
    scan_error: Option<String>,
    notice: Option<Notice>,
    has_undo: bool,
    /// The last finished scan (it may be of another folder while a new one runs).
    disk: Option<Arc<DiskView>>,
    telemetry: Arc<TelemetrySnapshot>,
    telemetry_ready: bool,
    /// The sort and filter the process list in `telemetry` was taken with.
    telemetry_view: (ProcessSort, bool),
    /// The process using the most CPU right now, across all processes.
    busiest: Option<(String, f32)>,
    thermal: Option<hub::Thermal>,
    /// Installed extensions and what their helpers last said.
    ext: Arc<samo_extensions::ExtSnapshot>,
    /// The store: its catalog (fetched or cached), images, and jobs.
    store: samo_extensions::worker::StoreView,
    layout: Layout,
}

impl Frame {
    /// The scan of the folder currently selected; `None` while a different folder loads.
    fn view(&self) -> Option<&DiskView> {
        self.disk
            .as_deref()
            .filter(|d| d.snap.root_path == self.scan_root)
    }

    fn current_disk(&self) -> Option<&ScanSnapshot> {
        self.view().map(|v| v.snap.as_ref())
    }

    /// Volume figures come with any scan, whichever folder it was of.
    fn volume(&self) -> Option<&ScanSnapshot> {
        self.disk
            .as_deref()
            .map(|v| v.snap.as_ref())
            .filter(|d| d.volume_total_bytes > 0)
    }

    fn reclaimable_bytes(&self) -> Option<u64> {
        self.view().map(|v| v.reclaimable)
    }
}

struct SamoWorkspaceApp {
    hub: Hub,
    nav: NavSection,
    proc_sort: ProcessSort,
    include_self: bool,
    pending_confirm: Option<PendingTrashConfirm>,
    trash_dir: PathBuf,
    focus: FocusHandle,
    /// The circle last pointed at (it stays shown, so its actions can be reached).
    hovered_ball: Option<String>,
    /// The location menu in a disk page's header is open.
    location_menu: bool,
    location_menu_closed_at: Option<Instant>,
    /// Where Samo can measure: the standard folders, plus any you added.
    locations: Vec<locations::Location>,
    /// While the pointer is over the process table its rows hold still, so a row can't move under a click.
    table_hovered: bool,
    held_procs: Option<Arc<TelemetrySnapshot>>,
    /// What the virtualised process list draws from, set each render.
    proc_rows: Arc<TelemetrySnapshot>,
    proc_cols: processes::Columns,
    proc_scroll: UniformListScrollHandle,
    /// The Processes page's search, which apps are open, and what its list draws from.
    proc_ui: processes::ProcUi,
    /// How much history Overview's live charts show, and where the pointer is over each.
    live_span: live::Span,
    live_hover: [live::ChartHover; 3],
    /// The store's list and detail page.
    store_ui: extensions_page::StoreUi,
    /// What saving your Appearance choice last said, if it failed (Settings).
    appearance_note: Option<String>,
    /// Whether agents may read Samo, and what Settings last said about it.
    agents_ui: settings_page::AgentsUi,
    /// What installing Samo for this user or Start at sign-in last said, on Windows (Settings).
    #[cfg(windows)]
    install_note: Option<String>,
}

fn resolve_default_root() -> String {
    if let Ok(custom) = env::var("SAMO_DEFAULT_SCAN_ROOT") {
        return places::scan_root(&custom);
    }
    let home = places::home_dir();
    if !home.is_empty() {
        let dev = PathBuf::from(&home).join("Developer");
        if dev.is_dir() {
            return places::scan_root(&dev.to_string_lossy());
        }
        return places::scan_root(&home);
    }
    if cfg!(windows) { "C:/" } else { "/" }.to_string()
}

/// `SAMO_START_PAGE=projects|storage|processes|performance|extensions` opens on that page; an installed
/// extension's id (`SAMO_START_PAGE=hello`) opens on its page.
fn resolve_start_page(hub: &Hub) -> NavSection {
    let wanted = env::var("SAMO_START_PAGE").unwrap_or_default();
    NavSection::from_name(&wanted)
        .or_else(|| {
            let ext = hub.ext.get()?.snapshot();
            let found = ext.extensions.iter().find(|e| e.id == wanted)?;
            Some(NavSection::Extension(found.slot))
        })
        .unwrap_or(NavSection::Overview)
}

/// How many recent scans are kept for instant back-and-forth.
const CACHE_LIMIT: usize = 8;

/// Keeps `view` as the newest recent scan (replacing an older one of the same folder).
fn remember(cache: &mut Vec<Arc<DiskView>>, view: Arc<DiskView>) {
    cache.retain(|v| v.snap.root_path != view.snap.root_path);
    cache.insert(0, view);
    cache.truncate(CACHE_LIMIT);
}

/// Forgets recent scans that contain `path` or lie inside it: they no longer describe the disk.
fn forget_around(cache: &mut Vec<Arc<DiskView>>, path: &str) {
    cache.retain(|v| !is_within(path, &v.snap.root_path) && !is_within(&v.snap.root_path, path));
}

fn is_within(path: &str, parent: &str) -> bool {
    path == parent || path.starts_with(&format!("{}/", parent.trim_end_matches('/')))
}

/// Drops rows that now live in the Trash so they can't be acted on again while the
/// follow-up rescan runs. Totals are left for the rescan to correct.
fn prune_trashed(snapshot: &ScanSnapshot, trashed: &str) -> ScanSnapshot {
    let mut next = snapshot.clone();
    next.largest_folders
        .retain(|f| !is_within(&f.path, trashed));
    next.largest_files.retain(|f| !is_within(&f.path, trashed));
    next.balls.retain(|b| !is_within(&b.path, trashed));
    next.projects.retain(|p| !is_within(&p.root_path, trashed));
    for project in &mut next.projects {
        let removed: u64 = project
            .artifacts
            .iter()
            .filter(|a| is_within(&a.path, trashed))
            .map(|a| a.bytes)
            .sum();
        if removed > 0 {
            project.artifacts.retain(|a| !is_within(&a.path, trashed));
            project.artifact_bytes = project.artifact_bytes.saturating_sub(removed);
            project.total_bytes = project.total_bytes.saturating_sub(removed);
        }
    }
    next
}

impl SamoWorkspaceApp {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hub = cx.global::<AppState>().hub.clone();

        // Light or dark follows the system, unless SAMO_THEME pins one.
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();

        let placeholder = hub.shared.lock().map(|g| g.telemetry.clone()).ok();

        let nav = resolve_start_page(&hub);
        if let (NavSection::Extension(slot), Some(host)) = (nav, hub.ext.get()) {
            host.visible(slot, true);
        }
        Self {
            hub,
            nav,
            proc_sort: ProcessSort::Memory,
            include_self: false,
            pending_confirm: None,
            trash_dir: default_user_trash_dir()
                .unwrap_or_else(|_| PathBuf::from("/tmp/.samo-trash")),
            focus: cx.focus_handle(),
            hovered_ball: None,
            location_menu: false,
            location_menu_closed_at: None,
            locations: locations::load(),
            table_hovered: false,
            held_procs: None,
            proc_rows: placeholder.unwrap_or_else(|| Arc::new(hub::placeholder_telemetry())),
            proc_cols: processes::Columns::all(),
            proc_scroll: UniformListScrollHandle::new(),
            proc_ui: processes::ProcUi::new(cx),
            live_span: live::Span::TwoMin,
            live_hover: Default::default(),
            store_ui: extensions_page::StoreUi::new(cx),
            appearance_note: None,
            agents_ui: settings_page::AgentsUi::load(),
            #[cfg(windows)]
            install_note: None,
        }
    }

    fn frame(&self, layout: Layout) -> Option<Frame> {
        snapshot(&self.hub, layout)
    }

    /// Measures `root_path` on its own thread. Unless `fresh`, a recent scan of the same folder is shown at once
    /// instead (it says when it was measured; Rescan measures again).
    fn spawn_scan(hub: &Hub, root_path: String, fresh: bool) {
        // In the shape the scanner reports, so the finished scan matches this root (ADR-006 R26).
        let root_path = places::scan_root(&root_path);
        // On Windows a network share is said, not scanned: nothing on it could be cleaned.
        if let Err(why) = places::measurable_on(&root_path, cfg!(windows)) {
            if let Ok(mut guard) = hub.shared.lock() {
                guard.notice = Notice::new(NoticeKind::Error, why);
            }
            hub.wake_ui();
            return;
        }
        let generation = match hub.shared.lock() {
            Ok(mut guard) => {
                let cached = (!fresh)
                    .then(|| {
                        guard
                            .cache
                            .iter()
                            .find(|v| v.snap.root_path == root_path)
                            .cloned()
                    })
                    .flatten();
                if let Some(view) = cached {
                    guard.scan_generation += 1;
                    guard.scan_root = root_path;
                    guard.is_scanning = false;
                    guard.scan_error = None;
                    if guard
                        .notice
                        .as_ref()
                        .is_some_and(|n| n.kind == NoticeKind::Progress)
                    {
                        guard.notice = None;
                    }
                    guard.disk = Some(view);
                    drop(guard);
                    hub.wake_ui();
                    return;
                }
                guard.scan_generation += 1;
                guard.scan_root = root_path.clone();
                guard.is_scanning = true;
                guard.scan_error = None;
                guard.notice = Notice::new(
                    NoticeKind::Progress,
                    format!("Measuring {}…", display_path(&root_path)),
                );
                guard.scan_generation
            }
            Err(_) => return,
        };
        // Let the sampler start stepping the UI for the probe's sweep.
        hub.poke();

        let hub = hub.clone();
        std::thread::spawn(move || {
            let res = scan_directory(
                "scn_gpui".to_string(),
                Path::new(&root_path),
                ScanConfig::default(),
            );
            // For agents, if you let them read Samo; they do without it if it can't be written.
            if let (Ok(snap), Some(folder)) = (&res, agents::AgentFolder::here()) {
                let _ = folder.keep(snap);
            }
            // The derived view is built here, off the UI thread.
            let view = res.map(|snap| Arc::new(DiskView::build(Arc::new(snap))));
            if let Ok(mut guard) = hub.shared.lock() {
                if guard.scan_generation != generation {
                    return;
                }
                guard.is_scanning = false;
                match view {
                    Ok(view) => {
                        // The page itself now shows the result; keep any outcome (a trash, an error) in view.
                        if guard
                            .notice
                            .as_ref()
                            .is_some_and(|n| n.kind == NoticeKind::Progress)
                        {
                            guard.notice = None;
                        }
                        remember(&mut guard.cache, view.clone());
                        guard.disk = Some(view);
                    }
                    Err(err) => {
                        guard.scan_error = Some(err.message.clone());
                        guard.notice = Notice::new(NoticeKind::Error, err.message);
                    }
                }
            }
            hub.wake_ui();
        });
    }

    fn trigger_scan(&mut self, path: String, cx: &mut Context<Self>) {
        let already_running = self
            .hub
            .shared
            .lock()
            .map(|g| g.is_scanning && g.scan_root == places::scan_root(&path))
            .unwrap_or(false);
        if already_running {
            return;
        }
        self.pending_confirm = None;
        self.location_menu = false;
        self.hovered_ball = None;
        Self::spawn_scan(&self.hub, path, false);
        cx.notify();
    }

    /// Measure the current folder again, ignoring any recent result.
    fn rescan(&mut self, cx: &mut Context<Self>) {
        let (root, running) = self
            .hub
            .shared
            .lock()
            .map(|g| (g.scan_root.clone(), g.is_scanning))
            .unwrap_or_else(|_| (resolve_default_root(), false));
        if running {
            return;
        }
        self.pending_confirm = None;
        Self::spawn_scan(&self.hub, root, true);
        cx.notify();
    }

    /// A click on a place in the sidebar or rail. Opening the store by a click may go online (R12).
    fn nav_clicked(&mut self, section: NavSection, cx: &mut Context<Self>) {
        match section {
            NavSection::Extensions => self.store_opened_by_click(cx),
            NavSection::Settings => self.settings_opened_by_click(cx),
            other => self.set_nav(other, cx),
        }
    }

    fn set_nav(&mut self, section: NavSection, cx: &mut Context<Self>) {
        // Tell extensions whether their page is on screen, so they can skip pop-ups you'd see anyway.
        if let Some(host) = self.hub.ext.get() {
            if let NavSection::Extension(old) = self.nav
                && self.nav != section
            {
                host.visible(old, false);
            }
            if let NavSection::Extension(new) = section {
                host.visible(new, true);
            }
        }
        self.nav = section;
        cx.notify();
    }

    fn request_trash_confirmation(
        &mut self,
        label: String,
        target_path: String,
        bytes: u64,
        identity: FileNodeIdentity,
        cx: &mut Context<Self>,
    ) {
        // ADR-006 R27: on Windows the Recycle Bin has a per-drive limit, and anything over it is deleted for good.
        // Ask before the click, so the dialog can offer to make room instead of failing afterwards.
        #[cfg(windows)]
        let (offer, refusal) =
            match samo_windows::recycle_plan(Path::new(&target_path), identity, bytes) {
                samo_windows::RecyclePlan::Fits => (None, None),
                samo_windows::RecyclePlan::Raise(raise) => (
                    Some(TrashOffer {
                        used_bytes: raise.used_bytes,
                        current_mb: raise.current_mb,
                        needed_mb: raise.needed_mb,
                        turned_off: raise.turned_off,
                    }),
                    None,
                ),
                samo_windows::RecyclePlan::Refused(why) => (None, Some(why)),
            };
        #[cfg(not(windows))]
        let (offer, refusal) = (None, None);

        self.pending_confirm = Some(PendingTrashConfirm {
            label,
            target_path,
            bytes,
            identity,
            offer,
            refusal,
        });
        cx.notify();
    }

    fn execute_confirmed_trash(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.pending_confirm.take() else {
            return;
        };
        // The dialog's "make room" path: raise (and if needed turn on) this drive's Recycle Bin first, so the move
        // below keeps Undo and Windows never deletes the item for good (ADR-006 R27).
        #[cfg(windows)]
        if let Some(offer) = confirm.offer
            && let Err(err) =
                samo_windows::make_room(Path::new(&confirm.target_path), offer.needed_mb)
        {
            if let Ok(mut guard) = self.hub.shared.lock() {
                guard.notice = Notice::new(NoticeKind::Error, err.message);
            }
            cx.notify();
            return;
        }
        let current_root = self
            .hub
            .shared
            .lock()
            .ok()
            .map(|g| g.scan_root.clone())
            .unwrap_or_else(resolve_default_root);

        match move_to_trash(
            Path::new(&confirm.target_path),
            confirm.identity,
            &self.trash_dir,
        ) {
            Ok(outcome) => {
                if let Ok(mut guard) = self.hub.shared.lock() {
                    forget_around(&mut guard.cache, &confirm.target_path);
                }
                Self::spawn_scan(&self.hub, current_root, true);
                if let Ok(mut guard) = self.hub.shared.lock() {
                    guard.notice = Notice::new(
                        NoticeKind::Success,
                        format!(
                            "Moved “{}” ({}) to the {}.",
                            confirm.label,
                            format_bytes(outcome.reclaimed_bytes),
                            words::TRASH
                        ),
                    )
                    .map(|notice| notice.with_action(NoticeAction::UndoTrash));
                    guard.disk = guard.disk.as_deref().map(|view| {
                        Arc::new(DiskView::build(Arc::new(prune_trashed(
                            &view.snap,
                            &confirm.target_path,
                        ))))
                    });
                    guard.last_trash = Some(outcome);
                }
                if self.hovered_ball.as_deref() == Some(confirm.target_path.as_str()) {
                    self.hovered_ball = None;
                }
            }
            Err(err) => {
                if let Ok(mut guard) = self.hub.shared.lock() {
                    guard.notice = Notice::new(NoticeKind::Error, err.message);
                }
            }
        }
        cx.notify();
    }

    fn undo_last_trash(&mut self, cx: &mut Context<Self>) {
        let outcome_opt = self
            .hub
            .shared
            .lock()
            .ok()
            .and_then(|mut g| g.last_trash.take());
        let Some(outcome) = outcome_opt else {
            return;
        };
        let current_root = self
            .hub
            .shared
            .lock()
            .ok()
            .map(|g| g.scan_root.clone())
            .unwrap_or_else(resolve_default_root);

        match restore_from_trash(
            Path::new(&outcome.trashed_path),
            Path::new(&outcome.original_path),
        ) {
            Ok(()) => {
                if let Ok(mut guard) = self.hub.shared.lock() {
                    forget_around(&mut guard.cache, &outcome.original_path);
                }
                Self::spawn_scan(&self.hub, current_root, true);
                if let Ok(mut guard) = self.hub.shared.lock() {
                    guard.notice = Notice::new(
                        NoticeKind::Success,
                        format!(
                            "Put {} back from the {}.",
                            display_path(&outcome.original_path),
                            words::TRASH
                        ),
                    );
                }
            }
            Err(err) => {
                if let Ok(mut guard) = self.hub.shared.lock() {
                    guard.notice = Notice::new(NoticeKind::Error, err.message);
                }
            }
        }
        cx.notify();
    }

    /// Shows the folder in Finder (the Mac) or Explorer (Windows), selected.
    fn reveal_in_finder(&mut self, path: String, cx: &mut Context<Self>) {
        places::reveal(&path);
        cx.notify();
    }

    fn quit_process(
        &mut self,
        identity: ProcessIdentity,
        name: String,
        signal: &'static str,
        cx: &mut Context<Self>,
    ) {
        let force = signal == "SIGKILL";
        let notice = match terminate_verified_process(identity, signal) {
            Ok(()) => {
                // Windows has no signals: Quit asked the app to close (ADR-006 §3). `taskkill` without `/F` says
                // it succeeded even when the app ignores the request, so check that it really ended before
                // calling it done; if it didn't, offer Force quit (which still re-checks R4's identity).
                let text = if cfg!(windows) {
                    if force {
                        format!("Force quit {name} (PID {})", identity.pid)
                    } else {
                        format!("Asked {name} to close (PID {})", identity.pid)
                    }
                } else {
                    format!("Sent {signal} to {name} (PID {})", identity.pid)
                };
                #[cfg(windows)]
                {
                    let asked = text.clone();
                    let name = name.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(2))
                            .await;
                        let alive = cx
                            .background_executor()
                            .spawn(async move { samo_windows::is_process_running(identity) })
                            .await;
                        if !alive {
                            return;
                        }
                        let _ = this.update(cx, |this, cx| {
                            if let Ok(mut guard) = this.hub.shared.lock() {
                                let still = guard
                                    .notice
                                    .as_ref()
                                    .is_some_and(|notice| notice.text == asked);
                                if still {
                                    guard.notice = if force {
                                        Notice::new(
                                            NoticeKind::Error,
                                            format!(
                                                "Windows couldn't end {name} (PID {}). It may need more permission.",
                                                identity.pid
                                            ),
                                        )
                                    } else {
                                        Notice::new(
                                            NoticeKind::Error,
                                            format!(
                                                "{name} (PID {}) didn't close. It may be waiting for you, or ignoring the request.",
                                                identity.pid
                                            ),
                                        )
                                        .map(|notice| {
                                            notice.with_action(NoticeAction::ForceQuit(
                                                identity,
                                                name.clone(),
                                            ))
                                        })
                                    };
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
                Notice::new(NoticeKind::Success, text)
            }
            Err(err) => Notice::new(NoticeKind::Error, err.message),
        };
        if let Ok(mut guard) = self.hub.shared.lock() {
            guard.notice = notice;
        }
        self.refresh_processes(cx);
    }

    /// Runs the button the notice line shows, if any: Undo a trash, or Force quit a process that didn't close.
    fn run_notice_action(&mut self, cx: &mut Context<Self>) {
        let action = self.hub.shared.lock().ok().and_then(|mut guard| {
            guard
                .notice
                .as_mut()
                .and_then(|notice| notice.action.take())
        });
        match action {
            Some(NoticeAction::UndoTrash) => self.undo_last_trash(cx),
            Some(NoticeAction::ForceQuit(identity, name)) => {
                self.quit_process(identity, name, "SIGKILL", cx)
            }
            None => {}
        }
        cx.notify();
    }

    /// Ask the sampler for a list in the current sort; the table lets go of any held rows.
    fn refresh_processes(&mut self, cx: &mut Context<Self>) {
        self.held_procs = None;
        self.hub.set_process_view(self.include_self, self.proc_sort);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.key == "escape" && (self.pending_confirm.is_some() || self.location_menu) {
            self.pending_confirm = None;
            self.location_menu = false;
            cx.notify();
            return;
        }
        if !keystroke.modifiers.secondary() {
            return;
        }
        match keystroke.key.as_str() {
            "r" => self.rescan(cx),
            "w" => window.remove_window(),
            key => {
                let picked = key
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| NavSection::ALL.get(i).copied());
                if let Some(section) = picked {
                    self.set_nav(section, cx);
                }
            }
        }
    }
}

impl Render for SamoWorkspaceApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::follow(window.appearance());
        let pal = theme::p();
        let layout = Layout::for_window(f32::from(window.viewport_size().width));

        let Some(frame) = self.frame(layout) else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(pal.frame)
                .text_color(pal.signal_text)
                .child("Samo lost track of its own state. Quit and open it again to recover.");
        };

        self.sweep_store_images(window, cx);
        let page = match self.nav {
            NavSection::Overview => self.render_overview(&frame, cx),
            NavSection::Projects => self.render_projects(&frame, cx),
            NavSection::Storage => self.render_storage(&frame, cx),
            NavSection::Processes => self.render_processes(&frame, cx),
            NavSection::Performance => self.render_performance(&frame),
            NavSection::Extensions => self.render_extensions(&frame, cx),
            NavSection::Extension(slot) => self.render_extension(slot, &frame, cx),
            NavSection::Settings => self.render_settings(&frame, cx),
        };

        let root = div()
            .size_full()
            .relative()
            .flex()
            .bg(pal.frame)
            .text_color(pal.text)
            .font(theme::body(FontWeight::NORMAL))
            .text_size(px(T_BODY))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down));

        #[cfg(windows)]
        let root = root
            .flex_col()
            .child(self.render_win_titlebar(window))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(&frame, cx))
                    .child(self.render_stage(page, &frame, cx)),
            );

        #[cfg(not(windows))]
        let root = root
            .flex_row()
            .child(self.render_sidebar(&frame, cx))
            .child(self.render_stage(page, &frame, cx));

        root.children(
            self.pending_confirm
                .clone()
                .map(|conf| self.render_confirm_dialog(conf, cx)),
        )
    }
}

fn main() {
    // Started from its shortcut or Explorer, Samo's working folder is its own, which Windows then won't let an update
    // move; Samo reads nothing relative to it, so it stands in the temporary folder instead (ADR-006, R14).
    #[cfg(windows)]
    let _ = env::set_current_dir(finish_update::neutral_dir());
    // The new Samo, finishing an update the old one prepared: no window, just the swap.
    if let Some(code) = finish_update::from_args(&env::args().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    // Started by an agent: answer it, with no window (ADR-007).
    if let Some(code) = agents::serve_if_asked(&env::args().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    // Just installed for this user: wait for the Samo that installed this one to quit, so this one is the Samo.
    #[cfg(windows)]
    install::wait_after(&env::args().collect::<Vec<_>>());
    // One Samo at a time on Windows: a second launch asks the first to show its window, and stops here.
    #[cfg(windows)]
    let instance = match instance::dir().map(|dir| instance::Instance::claim(&dir)) {
        Some(Ok(instance::Claim::AlreadyRunning)) => return,
        Some(Ok(instance::Claim::Claimed(instance))) => Some(instance),
        // Can't tell (no app-data folder, or the lock can't be made): run, as the Mac always does.
        _ => None,
    };
    let app = Application::new().with_assets(assets::Assets);
    // Closing the window leaves Samo in the menu bar; the Dock icon brings the window back.
    app.on_reopen(|cx| open_main(cx, None));
    app.run(|cx: &mut App| {
        theme::init_fonts(cx);
        // What you chose in Settings → Appearance, before the first window draws.
        theme::set_appearance(appearance::load());
        text_input::bind_keys(cx);
        cx.on_action(|_: &Quit, cx| quit(cx));
        cx.on_action(|_: &ShowWindow, cx| open_main(cx, None));
        cx.bind_keys([
            KeyBinding::new("secondary-q", Quit, None),
            KeyBinding::new("secondary-0", ShowWindow, None),
        ]);
        cx.set_menus(vec![Menu {
            name: "Samo".into(),
            items: vec![
                MenuItem::action("Show Samo", ShowWindow),
                MenuItem::separator(),
                MenuItem::action("Quit Samo", Quit),
            ],
        }]);

        // The background work belongs to the app, so it keeps going while only the menu bar item shows.
        let (wake_tx, mut wake_rx) = futures::channel::mpsc::unbounded::<()>();
        let hub = Hub::new(resolve_default_root(), wake_tx);
        hub.start_sampler();
        let root = hub
            .shared
            .lock()
            .map(|g| g.scan_root.clone())
            .unwrap_or_else(|_| resolve_default_root());
        SamoWorkspaceApp::spawn_scan(&hub, root, true);
        start_extensions(&hub);
        settings_page::refresh_agent_copy();
        cx.set_global(AppState {
            hub,
            main: None,
            panel: None,
            panel_closed_at: None,
            menubar: None,
            popup: None,
            popup_gen: 0,
            updating: false,
            capture_hide: CaptureHide::Idle,
        });
        let menubar = menubar::MenuBar::install(cx);
        cx.global_mut::<AppState>().menubar = menubar;
        #[cfg(windows)]
        keep_running_in_tray(cx);

        // Draw when there is news, and only then: a burst of wakes becomes one frame.
        cx.spawn(async move |cx| {
            while wake_rx.next().await.is_some() {
                while wake_rx.try_recv().is_ok() {}
                let drawn = cx.update(|cx| {
                    // Another launch asked for the window (Windows; the Dock does this on the Mac).
                    #[cfg(windows)]
                    if instance.as_ref().is_some_and(|i| i.take_show_request()) {
                        open_main(cx, None);
                    }
                    cx.refresh_windows();
                    menubar::refresh(cx);
                    show_extension_popups(cx);
                    follow_captures(cx);
                    finish_samo_update(cx);
                });
                if drawn.is_err() {
                    break;
                }
            }
        })
        .detach();

        open_main(cx, None);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samo_hides_for_a_capture_and_comes_back() {
        let t0 = Instant::now();
        let later = |s: u64| t0 + std::time::Duration::from_secs(s);
        // A capture starts: hide. It ends: show.
        let (hidden, step) = capture_step(CaptureHide::Idle, true, t0);
        assert_eq!(step, HideStep::Hide);
        assert_eq!(
            capture_step(hidden, true, later(1)),
            (hidden, HideStep::Nothing)
        );
        assert_eq!(
            capture_step(hidden, false, later(2)),
            (CaptureHide::Idle, HideStep::Show)
        );
        // A capture that never ends: Samo comes back after the limit, and stays until it does end.
        let (gave_up, step) = capture_step(hidden, true, later(61));
        assert_eq!((gave_up, step), (CaptureHide::GaveUp, HideStep::Show));
        assert_eq!(
            capture_step(gave_up, true, later(90)),
            (CaptureHide::GaveUp, HideStep::Nothing)
        );
        assert_eq!(
            capture_step(gave_up, false, later(91)),
            (CaptureHide::Idle, HideStep::Nothing)
        );
        // No capture: nothing happens.
        assert_eq!(
            capture_step(CaptureHide::Idle, false, t0),
            (CaptureHide::Idle, HideStep::Nothing)
        );
    }

    /// R12, RF2: Samo starting, even on the store's page, shows the cache and makes no request.
    #[test]
    fn start_page_does_not_fetch() -> Result<(), String> {
        use samo_testkit::store::{FakeStore, catalog, listing, png};
        let shop = FakeStore::new()?;
        let home = tempfile::tempdir().map_err(|e| e.to_string())?;
        let icon = shop.put("hello-icon.png", &png(64, 64))?;
        let pkg = shop.put("hello-0.1.0-macos-arm64.tar.gz", b"pkg")?;
        let mut l = listing("hello", "0.1.0", pkg);
        l.icon = Some(icon);
        shop.publish(&catalog("2026-11-02T10:00:00Z", vec![l]))?;
        let store = || {
            samo_extensions::store::Store::new(
                &shop.catalog_url(),
                shop.public_key(),
                &home.path().join("Caches/Store"),
                &home.path().join("store-state.toml"),
            )
        };
        let host = samo_extensions::Host::start(
            samo_extensions::ExtRoot::at(home.path().join("Extensions")),
            samo_extensions::HostConfig::new("0.2.0"),
            Arc::new(|| {}),
        );
        let wait = |worker: &samo_extensions::worker::StoreWorker, what: &str| {
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let v = worker.view();
                if v.catalog.is_some() && !v.images.is_empty() && !v.refreshing {
                    return Ok(());
                }
                if Instant::now() > deadline {
                    return Err(format!("timed out waiting for {what}"));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };

        // A first launch, then a click: the catalog and its icon are fetched and cached.
        let first = start_store(store(), &host, Arc::new(|| {}));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(shop.server.hits().is_empty(), "nothing before a click");
        first.submit(
            samo_extensions::worker::StoreJob::Refresh { force: false },
            samo_extensions::net::UserAction::clicked(),
        );
        wait(&first, "the click's fetch")?;
        let fetched = shop.server.hits().len();

        // Samo launches again (SAMO_START_PAGE=extensions): the store shows its cache, and asks nothing.
        let again = start_store(store(), &host, Arc::new(|| {}));
        wait(&again, "the cache")?;
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(
            shop.server.hits().len(),
            fetched,
            "{:?}",
            shop.server.hits()
        );
        host.shutdown_all();
        Ok(())
    }

    fn view_of(root: &str) -> Arc<DiskView> {
        Arc::new(DiskView::build(Arc::new(ScanSnapshot {
            scan_id: String::new(),
            root_path: root.to_string(),
            volume_name: String::new(),
            status: samo_primitives::ScanProgressStatus::Completed,
            started_at_ms: 0,
            completed_at_ms: Some(0),
            volume_total_bytes: 0,
            volume_used_bytes: 0,
            volume_free_bytes: 0,
            scanned_bytes: 0,
            scanned_files: 0,
            unreadable_paths: 0,
            categories: Vec::new(),
            largest_folders: Vec::new(),
            largest_files: Vec::new(),
            projects: Vec::new(),
            balls: Vec::new(),
        })))
    }

    fn roots(cache: &[Arc<DiskView>]) -> Vec<&str> {
        cache.iter().map(|v| v.snap.root_path.as_str()).collect()
    }

    #[test]
    fn recent_scans_are_newest_first_without_duplicates_and_bounded() {
        let mut cache = Vec::new();
        remember(&mut cache, view_of("/a"));
        remember(&mut cache, view_of("/b"));
        remember(&mut cache, view_of("/a"));
        assert_eq!(roots(&cache), vec!["/a", "/b"]);
        for i in 0..20 {
            remember(&mut cache, view_of(&format!("/x{i}")));
        }
        assert_eq!(cache.len(), CACHE_LIMIT);
        assert_eq!(roots(&cache)[0], "/x19");
    }

    #[test]
    fn a_trash_forgets_scans_that_contain_it_or_lie_inside_it() {
        let mut cache = Vec::new();
        for root in ["/u", "/u/dev", "/u/dev/app", "/u/dev/app/target", "/u/docs"] {
            remember(&mut cache, view_of(root));
        }
        forget_around(&mut cache, "/u/dev/app");
        let mut left = roots(&cache);
        left.sort();
        assert_eq!(left, vec!["/u/docs"]);
    }

    #[test]
    fn is_within_matches_self_and_children_only() {
        assert!(is_within("/a/b", "/a/b"));
        assert!(is_within("/a/b/c", "/a/b"));
        assert!(!is_within("/a/bc", "/a/b"));
        assert!(!is_within("/a", "/a/b"));
    }

    #[test]
    fn start_page_accepts_extensions() {
        assert_eq!(
            NavSection::from_name("extensions"),
            Some(NavSection::Extensions)
        );
        assert_eq!(
            NavSection::from_name("Performance"),
            Some(NavSection::Performance)
        );
        assert_eq!(NavSection::from_name("extension"), None);
        assert_eq!(NavSection::from_name(""), None);
    }

    #[test]
    fn extension_pages_have_their_own_keys() {
        let a = NavSection::Extension(samo_extensions::ExtSlot(0));
        let b = NavSection::Extension(samo_extensions::ExtSlot(1));
        assert_ne!(a.key(), b.key());
        assert_eq!(NavSection::Overview.key(), "Overview");
    }
}
