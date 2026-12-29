//! `centersearch-tray`: the search window and its tray icon.
//!
//! Opens at once and never waits for the service: the connection runs on
//! its own thread ([`ui_tray::link`]). Closing the window hides it; Quit in
//! the tray menu ends the program and asks the service to stop. A service
//! started by hand does, the installed service does not.
//! Started with `--leave-service-running`, it does not ask. A second start brings
//! the running window to the front and ends.
//!
//! On Linux the program is the tray process (`tray_process`), and the
//! window runs as `centersearch-tray --window`, a process that ends to hide.

// A release has no console window behind the search window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod help_page;
mod history_pane;
mod preview_text;
mod preview_view;
mod settings_page;
mod shell;
mod system_look;
#[cfg(not(windows))]
mod tray_process;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use std::ops::Range;

use core_protocol::message::{MAX_PATH, ResultRow, RowOpen, Sort};
use eframe::egui::{self, Align2, FontId, Key, Modifiers, Rect, Sense, Shape, Stroke, Vec2, pos2};
use shell::Action;
use ui_tray::actions::custom::{self, CustomAction};
use ui_tray::actions::store::{self, Actions};
use ui_tray::actions::{self, Program, share};
use ui_tray::appearance::{self, Accent, Theme};
use ui_tray::drag_out::{self, DragOut, Pull, Step};
use ui_tray::history_view;
use ui_tray::icons::{self, Icon};
use ui_tray::keys::{self, Move};
use ui_tray::link::{Event, Link};
use ui_tray::model::{self, Gathered, LockAlert, Model, TEXT_LOCKED};
use ui_tray::placement::{self, Place};
use ui_tray::preview_pane::{self, Pane};
use ui_tray::rows::Anchor;
use ui_tray::saved;
use ui_tray::saved_view;
use ui_tray::say;
use ui_tray::search_box::{self, Focus, Outcome, Press, SearchBox};
use ui_tray::secret_text::SecretText;
use ui_tray::selection::{Clicks, Follow, MAX_ACTION_ROWS, Selection, file_of, of_text, usable};
use ui_tray::shortcut::{Choice, PreviewChoice};
use ui_tray::user_file::{Loaded, Retry};
use ui_tray::window_file::{self, WindowFile};
use ui_tray::{columns, format, single, unfinished};

/// How long quitting waits for the service to agree to stop.
const STOP_WAIT: Duration = Duration::from_secs(3);
/// The window redraws at least this often, for the indexing line.
const REDRAW: Duration = Duration::from_millis(500);
/// `window.toml` is written once nothing has changed for this long.
const SAVE_AFTER: Duration = Duration::from_secs(1);

/// Shown in place of an action whose rows are gone.
const LIST_CHANGED: &str =
    "The list changed before the files were gathered, so nothing was done. Select them again.";

/// Given to a window opened next to a service that
/// was already running: quitting this window leaves that service running.
const LEAVE_SERVICE_RUNNING: &str = "--leave-service-running";
/// Linux: the tray process starts the window process with this.
const WINDOW_ARG: &str = "--window";
/// The window opens with Settings.
const SETTINGS_ARG: &str = "--settings";
/// The entry of the system's sign-in starts the program with this.
const AT_SIGN_IN_ARG: &str = "--at-sign-in";
/// Linux: the tray process gives this to the first window it starts.
const FIRST_ARG: &str = "--first";
/// Followed by a note for the Settings page: what the tray process could
/// not set up.
const NOTE_ARG: &str = "--note";

struct Args {
    leave_running: bool,
    /// Linux: this is the window process.
    #[cfg_attr(windows, allow(dead_code))]
    window: bool,
    settings: bool,
    at_sign_in: bool,
    /// CenterSearch starts now; a window opened later on Linux does not.
    first: bool,
    notes: Vec<String>,
}

fn args() -> Args {
    let mut a = Args {
        leave_running: false,
        window: false,
        settings: false,
        at_sign_in: false,
        first: cfg!(windows),
        notes: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            LEAVE_SERVICE_RUNNING => a.leave_running = true,
            WINDOW_ARG => a.window = true,
            SETTINGS_ARG => a.settings = true,
            AT_SIGN_IN_ARG => a.at_sign_in = true,
            FIRST_ARG => a.first = true,
            NOTE_ARG => a.notes.extend(it.next()),
            _ => {}
        }
    }
    a
}

/// A second copy wakes the first and ends. If there is no way to tell
/// whether one runs, the program still runs.
fn claim(wake: fn(Action)) -> Result<Option<single::Guard>, ()> {
    match single::claim(single::NAME, move || wake(Action::Search)) {
        Ok(single::Claim::Running) => Err(()),
        Ok(single::Claim::First(guard)) => Ok(Some(guard)),
        Err(_) => Ok(None),
    }
}

fn main() -> eframe::Result<()> {
    // Linux: started again by the window as the clipboard helper of Copy
    // and Cut, this process only serves the clipboard.
    if let Some(code) = ui_tray::actions::clipboard_helper() {
        std::process::exit(code);
    }
    let args = args();
    let window_toml = window_file::path().ok();
    let wants = |tick: fn(&Path) -> bool, without: bool| {
        args.at_sign_in && window_toml.as_deref().map_or(without, tick)
    };
    if args.at_sign_in && !wants(window_file::starts_at_sign_in, true) {
        return Ok(());
    }
    let in_tray = wants(window_file::starts_in_tray, false);
    let leave_running = args.leave_running;
    #[cfg(not(windows))]
    if !args.window {
        let Ok(_single) = claim(tray_process::act) else {
            return Ok(());
        };
        tray_process::run(leave_running, in_tray);
    }
    #[cfg(windows)]
    let Ok(single) = claim(shell::act) else {
        return Ok(());
    };
    #[cfg(windows)]
    ui_tray::installed::keep_service_running();
    // The Linux window process: the tray process holds the single copy.
    #[cfg(not(windows))]
    let single: Option<single::Guard> = None;

    let file_path = window_file::path().ok();
    let loaded = match &file_path {
        Some(p) => window_file::load(p),
        None => Loaded::nowhere(),
    };
    let file = loaded.value;
    let icon_size = 64;
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("CenterSearch")
        // Linux: the name of `centersearch.desktop`, which has the icon.
        .with_app_id("centersearch")
        .with_inner_size(file.size)
        .with_min_inner_size(window_file::MIN_SIZE)
        // Windows: the window takes no files, and a drag over it shows so.
        .with_drag_and_drop(false)
        .with_icon(egui::IconData {
            rgba: ui_tray::icon::pixels(icon_size),
            width: icon_size,
            height: icon_size,
        });
    let saved_usable = file.position.is_some() && on_screen(&file);
    let place = placement::choose(file.remember, saved_usable);
    if let (Place::Saved, Some(p)) = (place, file.position) {
        viewport = viewport.with_position(p);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let ended = eframe::run_native(
        "CenterSearch",
        options,
        Box::new(move |cc| {
            shell::attach(cc.egui_ctx.clone(), window_handle(cc));
            #[cfg(windows)]
            let drag = DragOut::new(drag_out::Starter);
            #[cfg(not(windows))]
            let drag = DragOut::new(drag_out::Starter::new(cc));
            let saved = file.pixel_position().filter(|_| place == Place::Saved);
            shell::open(saved, !file.remember);
            system_look::follow(cc.egui_ctx.clone());
            ui_tray::actions::probe();
            let mut notes = args.notes;
            #[cfg(windows)]
            let (tray, hotkey) = {
                let tray = shell::tray(shell::act)
                    .map_err(|e| {
                        notes.push(format!(
                            "The tray icon could not be shown: {e}. Start CenterSearch again."
                        ))
                    })
                    .ok();
                if shell::stays_hidden(in_tray, tray.is_some()) {
                    shell::start_hidden();
                }
                // A shortcut Windows refuses leaves none; Settings >
                // Shortcuts says so and offers another.
                let mut hotkey = shell::hotkey(shell::act);
                if let Some(h) = hotkey.as_mut() {
                    h.set(file.shortcut.0);
                }
                (tray, hotkey)
            };
            // Linux: the tray process has them, and tells this window what
            // to do through its socket.
            #[cfg(not(windows))]
            let (tray, hotkey) = {
                let listening = ui_tray::window_link::socket_path().and_then(|p| {
                    ui_tray::window_link::listen(&p, |c| {
                        use ui_tray::window_link::Command;
                        shell::act(match c {
                            Command::Toggle => Action::Toggle,
                            Command::Search => Action::Search,
                            Command::Settings => Action::Settings,
                            Command::Quit => Action::Quit,
                        });
                    })
                });
                if let Err(e) = listening {
                    notes.push(format!(
                        "The tray icon and Ctrl+Alt+S cannot reach this window: {e}. Start CenterSearch again."
                    ));
                }
                (None, None)
            };
            let ctx = cc.egui_ctx.clone();
            let preview = {
                let ctx = ctx.clone();
                let start = preview_pane::beside_this_program(move || ctx.request_repaint());
                Pane::new(start, ui_tray::sound::speakers(), file.preview_volume)
            };
            let link = Link::start(ui_tray::link::service_name(), move || {
                ctx.request_repaint();
            });
            let mut model = Model::new();
            model.set_sort(Sort {
                key: file.sort,
                descending: file.descending,
            });
            let searches_path = saved::path().ok();
            let searches = searches_path
                .as_deref()
                .map_or_else(Loaded::nowhere, saved::load);
            model.set_saved(searches.value);
            let actions_path = store::path().ok();
            let actions_file = actions_path
                .as_deref()
                .map_or_else(Loaded::nowhere, store::load);
            model.set_offline(file.show_offline);
            model.set_alert_hidden(file.alert_hidden);
            if args.settings {
                model.show_settings(true);
            }
            let mut updates = settings_page::Updates::new(&file);
            if args.first && updates.at_start {
                updates.check(&cc.egui_ctx);
            }
            Ok(Box::new(Window {
                updates,
                about_icon: None,
                space_closed: false,
                start_with_system: file.start_with_system,
                start_in_tray: file.start_in_tray,
                model,
                link,
                selection: Selection::default(),
                menu_facts: None,
                pending: None,
                drag,
                let_go: false,
                help: help_page::Help::default(),
                confirm_delete: None,
                actions: actions_file.value,
                actions_path,
                actions_problem: actions_file.problem,
                actions_writable: actions_file.writable,
                actions_write_problem: None,
                command_open: None,
                confirm_run: None,
                confirm_open: None,
                follow: Follow::default(),
                clicks: Clicks::default(),
                open_error: None,
                opened: mpsc::channel(),
                save_folder: file.save_folder.clone(),
                saved_to: mpsc::channel(),
                delete_asks: mpsc::channel(),
                leave_running,
                _single: single,
                _tray: tray,
                hotkey,
                shortcut: file.shortcut,
                preview,
                preview_texture: None,
                preview_on: file.preview,
                preview_width: file.preview_width,
                preview_shortcut: file.preview_shortcut,
                preview_text: preview_text::TextView::new(file.preview_source),
                peer_focus: None,
                shortcut_capture: None,
                shortcut_note: None,
                notes,
                quitting: false,
                focus: Some(Focus::All),
                selection_lost: false,
                searches: history_pane::Searches::new(&file),
                scroll_to: None,
                view: (0.0, 0.0),
                anchor: Anchor::default(),
                page: 1,
                widths: file.columns,
                file_path,
                writable: loaded.writable,
                file_problem: loaded.problem,
                file_write_problem: None,
                file_again: Retry::default(),
                // Linux cannot check a saved place: the tick box alone
                // decides.
                center_first_frame: cfg!(not(windows)) && !file.remember,
                remember: file.remember,
                theme: file.theme,
                accent: file.accent,
                network_path: String::new(),
                network_open: false,
                share_sign_in: settings_page::ShareSignInRow::default(),
                system_sign_in: None,
                pair_open: None,
                pair_code: String::new(),
                #[cfg(windows)]
                firewall: Default::default(),
                text_key: None,
                picking: None,
                plugins_page: settings_page::PluginsPage::default(),
                finder: ui_tray::settings_find::Finder::default(),
                settings_page: settings_page::GENERAL,
                open_page: None,
                alert_password: SecretText::default(),
                alert_focus: false,
                page_top: false,
                asked_at: String::new(),
                settings_shown: false,
                plugin_edits: std::collections::HashMap::new(),
                confirm_link: None,
                look: None,
                saved: file,
                changed: None,
                searches_path,
                searches_problem: searches.problem,
                searches_writable: searches.writable,
                searches_write_problem: None,
                searches_again: Retry::default(),
                confirm_clear: None,
                save_dialog: None,
                saved_open: None,
                confirm_remove: None,
            }))
        }),
    );
    // The window is gone; deleting and custom actions run to their end.
    #[cfg(not(windows))]
    if unfinished::any()
        && let Ok(socket) = ui_tray::window_link::socket_path()
    {
        ui_tray::window_link::finish(&socket, unfinished::wait);
    }
    unfinished::wait();
    ended
}

/// The window's handle, for showing and hiding it from outside (Windows):
/// the window of this thread titled "CenterSearch". Called on the thread
/// that made the window, before the tray icon and the hotkey make theirs.
#[cfg(windows)]
#[allow(unsafe_code)]
fn window_handle(_cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetWindowTextW};

    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> i32 {
        let mut title = [0u16; 64];
        // SAFETY: the buffer is as long as said; `found` points at the
        // `Option<isize>` below, which outlives the enumeration.
        unsafe {
            let n = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            if String::from_utf16_lossy(&title[..n.max(0) as usize]) == "CenterSearch" {
                *(found as *mut Option<isize>) = Some(hwnd as isize);
                return 0;
            }
        }
        1
    }

    let mut found: Option<isize> = None;
    // SAFETY: `each` matches the callback's signature; `found` lives
    // through the call.
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(each),
            &mut found as *mut Option<isize> as LPARAM,
        );
    }
    found
}

#[cfg(not(windows))]
fn window_handle(_cc: &eframe::CreationContext<'_>) -> Option<isize> {
    None
}

/// Whether the saved place puts the window's top edge on a screen.
#[cfg(windows)]
#[allow(unsafe_code)]
fn on_screen(file: &WindowFile) -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
    let Some([x, y]) = file.pixel_position() else {
        return false;
    };
    let width = (file.size[0] * file.scale).round() as i32;
    let strip = RECT {
        left: x,
        top: y,
        right: x.saturating_add(width),
        bottom: y.saturating_add((30.0 * file.scale).round() as i32),
    };
    // SAFETY: reads the rectangle only.
    !unsafe { MonitorFromRect(&strip, MONITOR_DEFAULTTONULL) }.is_null()
}

/// The screens cannot be asked on Linux, so a saved place is not used.
#[cfg(not(windows))]
fn on_screen(_file: &WindowFile) -> bool {
    false
}

fn copy_text(ctx: &egui::Context, text: String) {
    if !actions::copy_text(&text) {
        ctx.copy_text(text);
    }
}

/// What the right-click menu or a key asks for a row.
#[derive(Clone)]
enum RowAction {
    Open(PathBuf),
    ShowFolder(PathBuf),
    Copy(String),
    TooLong,
    /// A plugin row's link: shown to the user before it opens.
    Link(String),
    /// A plugin row's file: shown to the user before it opens.
    PluginFile(String),
}

/// An entry of the main list's right-click menu, for the selected rows.
#[derive(Clone)]
enum Act {
    Open,
    OpenFolder,
    OpenWith(Program),
    OtherProgram,
    Copy,
    Cut,
    CopyPaths,
    CopyNames,
    CommandLine,
    SaveTxt,
    SaveCsv,
    Delete,
    /// A custom action, as it was when chosen.
    Custom(CustomAction),
    Properties,
}

impl Act {
    /// Share paths' entries use every selected row; the others only the
    /// rows on connected drives that are not cut.
    fn every_row(&self) -> bool {
        matches!(
            self,
            Act::CopyPaths | Act::CopyNames | Act::CommandLine | Act::SaveTxt | Act::SaveCsv
        )
    }
}

/// What the right-click menu shows, worked out once for a selection when
/// all its rows have arrived.
#[derive(Clone)]
struct MenuFacts {
    ranges: Vec<Range<u32>>,
    generation: u64,
    selected: usize,
    /// The rows the file actions use.
    usable: usize,
    /// Open with: the programs that open every one of them.
    programs: Vec<Program>,
    /// Other program: the one file, when one file is used.
    single_file: Option<PathBuf>,
}

impl MenuFacts {
    fn new(ranges: Vec<Range<u32>>, generation: u64, rows: &[ResultRow]) -> MenuFacts {
        let used = usable(rows);
        // One item of each type.
        let mut keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut types: Vec<(PathBuf, bool)> = Vec::new();
        for r in &used {
            let path = Path::new(&r.folder).join(&r.name);
            if keys.insert(actions::type_key(&r.name, r.is_dir)) {
                types.push((path, r.is_dir));
            }
        }
        let programs = actions::programs_for(&types);
        let single_file = match used.as_slice() {
            [one] if !one.is_dir => Some(Path::new(&one.folder).join(&one.name)),
            _ => None,
        };
        MenuFacts {
            ranges,
            generation,
            selected: rows.len(),
            usable: used.len(),
            programs,
            single_file,
        }
    }
}

/// A menu entry chosen while some of its rows had not arrived: it runs
/// once they have, and is dropped when the search changes first.
struct Pending {
    act: Act,
    ranges: Vec<Range<u32>>,
    generation: u64,
    count: u64,
}

/// Delete's question: the items that go to the bin and those on a drive
/// with no bin, which are deleted permanently.
struct DeleteAsk {
    to_bin: Vec<PathBuf>,
    permanent: Vec<PathBuf>,
}

struct Window {
    model: Model,
    link: Link,
    /// The selected result rows.
    selection: Selection,
    /// The right-click menu's facts for the selection.
    menu_facts: Option<MenuFacts>,
    /// A menu entry waiting for its rows.
    pending: Option<Pending>,
    /// Rows being dragged out of the window.
    drag: DragOut<drag_out::Starter>,
    /// The system took the last drag over: the button's release, which it
    /// kept, is told to egui with the next input.
    let_go: bool,
    /// Delete asks first.
    confirm_delete: Option<DeleteAsk>,
    /// The custom actions (`actions.toml`).
    actions: Actions,
    actions_path: Option<PathBuf>,
    /// Why `actions.toml` could not be read; shown in Settings.
    actions_problem: Option<String>,
    /// `actions.toml` may be written.
    actions_writable: bool,
    /// Why `actions.toml` could not be written; shown in Settings.
    actions_write_problem: Option<String>,
    /// Settings > Right-click menu: the command open for editing.
    command_open: Option<settings_page::CommandEdit>,
    /// A custom action on more than 50 files, asked first.
    confirm_run: Option<(CustomAction, Vec<PathBuf>)>,
    /// Open or Open folder (`true`) on more than 50 items, waiting for
    /// the user's yes.
    confirm_open: Option<(bool, Vec<PathBuf>)>,
    /// Keeps the selection on its file when the rows are replaced.
    follow: Follow,
    /// The file clicked last.
    clicks: Clicks,
    /// Why the last file did not open.
    open_error: Option<String>,
    /// Files open on threads of their own; a failure comes back here.
    opened: (Sender<String>, Receiver<String>),
    /// Share paths > Save as: the folder the save dialog starts in, the
    /// last one a file was saved to.
    save_folder: Option<PathBuf>,
    /// The save dialog runs on a thread of its own; the folder chosen
    /// comes back here.
    saved_to: (Sender<PathBuf>, Receiver<PathBuf>),
    /// Delete's items are sorted by drive on a thread of their own; the
    /// question comes back here.
    delete_asks: (Sender<DeleteAsk>, Receiver<DeleteAsk>),
    /// Quitting does not ask the service to stop ([`LEAVE_SERVICE_RUNNING`]).
    leave_running: bool,
    _single: Option<single::Guard>,
    _tray: Option<shell::Tray>,
    /// What registers the shortcut that shows the window. `None` on Linux,
    /// where the tray process has it.
    hotkey: Option<shell::Hotkey>,
    /// Settings > General > Window: the shortcut chosen, saved with `window.toml`.
    shortcut: Choice,
    /// The preview pane: what it shows, the picture on screen by its
    /// number, whether it is on, its width and its shortcut.
    preview: Pane,
    preview_texture: Option<(u64, egui::TextureHandle)>,
    preview_on: bool,
    preview_width: f32,
    preview_shortcut: PreviewChoice,
    preview_text: preview_text::TextView,
    /// The paired computer's row clicked last, with the computer's name,
    /// until a row of the main list is chosen or the search changes.
    peer_focus: Option<(String, ResultRow)>,
    /// "Change…" was pressed: the next key pressed is this new shortcut.
    shortcut_capture: Option<settings_page::Keys>,
    /// What Settings > General > Window says about the last key pressed
    /// there, under the shortcut it was pressed for.
    shortcut_note: Option<(settings_page::Keys, String)>,
    /// What could not be set up: the tray icon. Shown in Settings.
    notes: Vec<String>,
    /// Quit was chosen: closing ends the program.
    quitting: bool,
    /// The search box takes the keyboard.
    focus: Option<Focus>,
    /// A refresh took the selected result out of the list, and no key was
    /// pressed since.
    selection_lost: bool,
    /// The search history, its pane and the search box.
    searches: history_pane::Searches,
    /// Help and the quick reference.
    help: help_page::Help,
    /// A row to bring into view.
    scroll_to: Option<u32>,
    /// The results' scroll offset and visible height, from the last frame.
    view: (f32, f32),
    /// The row at the top of the results, from the last frame.
    anchor: Anchor,
    /// Rows to a screen, from the last frame.
    page: u32,
    /// Column widths, shares of the row.
    widths: [f32; 4],
    file_path: Option<PathBuf>,
    /// `window.toml` may be written.
    writable: bool,
    /// Why `window.toml` could not be read or written; shown in Settings.
    file_problem: Option<String>,
    file_write_problem: Option<String>,
    file_again: Retry,
    /// What `window.toml` holds.
    saved: WindowFile,
    /// Values that differ from the file, and since when.
    changed: Option<(WindowFile, Instant)>,
    /// Linux: the first frame asks for the centered size and place, once
    /// the screen's size is known.
    center_first_frame: bool,
    /// Settings > General.
    start_with_system: bool,
    start_in_tray: bool,
    remember: bool,
    theme: Theme,
    accent: Accent,
    /// Settings > About.
    updates: settings_page::Updates,
    about_icon: Option<egui::TextureHandle>,
    /// The warning that the drive of the index is almost full was closed.
    space_closed: bool,
    /// Settings > Indexing: the path typed for "Add network folder".
    network_path: String,
    /// Its row is open.
    network_open: bool,
    /// The username and password typed for a share (Linux).
    share_sign_in: settings_page::ShareSignInRow,
    /// Windows' own sign-in dialog is open: its answer comes in here.
    system_sign_in: Option<std::sync::mpsc::Receiver<Result<bool, String>>>,
    /// Settings > Network: the machine "Pair…" was chosen for, and the
    /// code typed for it.
    pair_open: Option<String>,
    pair_code: String,
    /// Settings > Network: whether Windows' firewall lets them in.
    #[cfg(windows)]
    firewall: ui_tray::installed::Firewall,
    /// Settings > Network: the machine "Unlock text search…" was chosen for,
    /// with what is typed for it.
    text_key: Option<settings_page::TextKeyRow>,
    /// The file or folder dialog of Settings that is open.
    picking: Option<settings_page::Picking>,
    /// Settings > Plugins: what its rows keep between frames.
    plugins_page: settings_page::PluginsPage,
    /// Settings: the "Find a setting" text and its matches.
    finder: ui_tray::settings_find::Finder,
    /// Settings: the open page.
    settings_page: &'static str,
    /// The page of the current match, opened after this frame.
    open_page: Option<&'static str>,
    /// The password typed into the alert that text is locked.
    alert_password: SecretText,
    /// The alert had the keyboard in the last frame.
    alert_focus: bool,
    /// The page was chosen in the list: it starts at its top.
    page_top: bool,
    /// The setting the last request belongs to: a refusal shows under it.
    asked_at: String,
    /// The Settings page was drawn since it was opened.
    settings_shown: bool,
    /// Settings > Plugins: number and text settings while they are dragged
    /// or typed, by plugin and key.
    plugin_edits: std::collections::HashMap<(String, String), core_protocol::message::SettingValue>,
    /// A plugin row's or a Markdown file's link (`true`), or a plugin row's
    /// file, shown to the user before it
    /// opens.
    confirm_link: Option<(String, bool)>,
    /// What the look was last made from.
    look: Option<Look>,
    /// `searches.toml`.
    searches_path: Option<PathBuf>,
    /// Why `searches.toml` could not be read; shown in Settings.
    searches_problem: Option<String>,
    /// `searches.toml` may be written: not when it was there but could not
    /// be opened.
    searches_writable: bool,
    /// Why `searches.toml` could not be written; shown in Settings.
    searches_write_problem: Option<String>,
    searches_again: Retry,
    /// Settings > Search > Saved searches: a keyword others use is being
    /// removed: asks first, naming them.
    confirm_clear: Option<String>,
    /// "Save search" is open.
    save_dialog: Option<SaveDialog>,
    /// Settings > Search > Saved searches: the one open for editing.
    saved_open: Option<settings_page::SavedEdit>,
    /// Settings > Search: Remove asks first, naming the saved
    /// searches that use it. Held by its shortcut, so a change to the list
    /// meanwhile cannot make it another one.
    confirm_remove: Option<String>,
}

/// "Save search": the search, the keyword typed for it, and why saving was
/// refused.
#[derive(Clone)]
struct SaveDialog {
    text: String,
    keyword: String,
    refused: Option<String>,
}

impl SaveDialog {
    fn new(text: &str) -> Self {
        Self {
            text: text.trim().to_owned(),
            keyword: String::new(),
            refused: None,
        }
    }
}

/// What the window's look is made from: the choices and the system's
/// dark setting and accent color.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    theme: Theme,
    accent: Accent,
    system_dark: bool,
    system_accent: Option<egui::Color32>,
}

impl eframe::App for Window {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        if std::mem::take(&mut self.let_go) {
            let release = drag_out::release(input);
            input.events.insert(0, release);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        shell::focus_seen(ctx.input(|i| i.viewport().focused.unwrap_or(false)));
        if self.center_first_frame {
            self.center(&ctx);
        }
        shell::settle();
        self.apply_look(&ctx);
        for a in shell::take() {
            match a {
                Action::Search | Action::Toggle => {
                    self.help.open = false;
                    self.model.show_settings(false);
                    self.focus = Some(Focus::All);
                    self.searches.search_box.reset();
                }
                Action::Settings => {
                    self.help.open = false;
                    self.model.show_settings(true);
                }
                Action::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        // Closing hides the window; only Quit ends the program. On Linux
        // the window process ends, which is how it hides.
        if cfg!(windows) && ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.preview.play(false, Instant::now());
            shell::hide();
        }

        let selected = self.follow.selected(&self.selection, |i| self.model.row(i));
        // The rows stay as they are while they are being worked with.
        let busy = self.selection.count() > 1
            || self.pending.is_some()
            || self.drag.is_on()
            || egui::Popup::is_any_open(&ctx);
        self.model.hold(busy);
        for e in self.link.events() {
            match &e {
                Event::Reply(r) if self.preview.on_reply(r) => continue,
                Event::NotConnected(_) => self.preview.disconnected(),
                _ => {}
            }
            self.model.on_event(e);
        }
        let back = self.preview.waits_for();
        if back.is_some_and(|machine| match machine {
            Some(machine) => self.model.is_online(machine),
            None => self.model.connection == model::Connection::Connected,
        }) {
            self.preview.ask_again();
        }
        if let Some(why) = self.opened.1.try_iter().last() {
            self.open_error = Some(why);
        }
        if let Some(folder) = self.saved_to.1.try_iter().last() {
            self.save_folder = Some(folder);
        }
        // One question at a time: a later one waits for the answer.
        if !self.asking()
            && let Ok(ask) = self.delete_asks.1.try_recv()
        {
            self.confirm_delete = Some(ask);
        }
        self.model.tick(Instant::now());
        self.updates.take();
        // The selection stays only if the same file is still at its place,
        // else it would point at a different file.
        let model = &self.model;
        let lost = self.follow.check(
            &mut self.selection,
            selected,
            model.generation,
            |i| model.row(i),
            |i| u64::from(i) >= model.total && model.total_known(),
        );
        if lost {
            self.selection_lost = true;
            self.drop_pending();
        }
        self.run_pending(&ctx);
        self.run_drag(&ctx);

        self.watch_search();
        self.help_keys(&ctx);
        // An open menu has the keys.
        let menu = egui::Popup::is_any_open(&ctx);
        if self.box_has_keys() && !self.searches.pane.has_focus() && !menu {
            self.keys(&ctx);
        }
        if self.on_search() && self.pressed(&ctx, self.preview_shortcut.0) {
            self.toggle_preview();
        }
        if self.box_has_keys() && self.pressed(&ctx, self.searches.shortcut.0) {
            self.toggle_history();
        }

        self.picked(&ctx);
        self.sign_in_by_system(&ctx);
        egui::Panel::top("search").show_inside(ui, |ui| self.top(ui));
        self.history_pane(ui);
        self.preview_pane(ui);
        egui::CentralPanel::default().show_inside(ui, |ui| {
            if self.help.open {
                self.help_page(ui);
            } else if self.model.in_settings() {
                self.settings_page(ui);
            } else {
                if std::mem::take(&mut self.settings_shown) {
                    self.forget_typed();
                }
                self.results(ui);
            }
        });
        if self.model.ask_first_start() {
            self.first_start(&ctx);
        }
        self.confirm_link(&ctx);
        self.confirm_delete(&ctx);
        self.confirm_run(&ctx);
        self.confirm_open(&ctx);
        self.save_dialog(&ctx);
        self.confirm_history(&ctx);

        if let Some(widths) = self.model.take_columns() {
            self.widths = widths;
        }
        if self.model.take_saved_changed() || self.searches_again.due() {
            self.write_searches();
        }
        self.write_history(false);
        for r in self.model.take_outbox() {
            self.link.send(r);
        }
        self.keep_window_file(&ctx);
        ctx.request_repaint_after(REDRAW);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(f) = self.changed.take().map(|(f, _)| f) {
            self.save(f);
        }
        if self.searches_again.waits() {
            self.write_searches();
        }
        self.write_history(true);
        // Only Quit asks the service to stop. Not connected: there is no
        // service to ask, and nothing to wait for. A window opened next to a
        // service already running leaves it be.
        if self.quitting
            && !self.leave_running
            && self.model.connection == model::Connection::Connected
        {
            self.link.stop_service(STOP_WAIT);
        }
    }
}

impl Window {
    /// No dialog, question or password field has the keyboard, so the keys
    /// are the search box's and the results'. While "Save search" asks for
    /// the keyword, Enter and Escape are its own; the questions of Delete,
    /// Open and custom actions take Escape.
    fn box_has_keys(&self) -> bool {
        self.on_search()
            && !self.model.ask_first_start()
            && self.save_dialog.is_none()
            && !self.asking()
            && self.searches.question.is_none()
            && !self.alert_focus
    }

    /// A question about files or a link is on screen.
    fn asking(&self) -> bool {
        self.confirm_delete.is_some()
            || self.confirm_run.is_some()
            || self.confirm_open.is_some()
            || self.confirm_link.is_some()
    }

    /// Another search: what belonged to the results of the one before goes.
    fn fresh(&mut self) {
        self.selection.clear();
        self.selection_lost = false;
        self.peer_focus = None;
        self.follow.forget();
        self.open_error = None;
    }

    /// The keys of the search box and the results: stepping through the
    /// history, moving the selection, Enter to open, Escape to hide.
    /// Everything else is typed into the search box.
    fn keys(&mut self, ctx: &egui::Context) {
        let total = u32::try_from(self.model.total).unwrap_or(u32::MAX);
        let mut moves = vec![
            (Key::ArrowUp, Move::Up),
            (Key::ArrowDown, Move::Down),
            (Key::PageUp, Move::PageUp),
            (Key::PageDown, Move::PageDown),
        ];
        // Home and End move in the search box until a row is selected.
        if !self.selection.is_empty() {
            moves.extend([(Key::Home, Move::Home), (Key::End, Move::End)]);
        }
        // A button reached with Tab takes Enter itself.
        let on_button = ctx
            .memory(|m| m.focused())
            .is_some_and(|id| id != search_box::id());
        let (moved, held, enter, escape) = ctx.input_mut(|i| {
            let held = i.events.iter().any(|e| {
                let egui::Event::Key { key, repeat, .. } = e else {
                    return false;
                };
                *key == Key::ArrowUp && *repeat
            });
            let m = moves
                .iter()
                .find(|(k, _)| i.consume_key(Modifiers::NONE, *k))
                .map(|(_, m)| *m);
            (
                m,
                held,
                !on_button && i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        let press = match moved {
            Some(Move::Up) if held => Some(Press::HeldUp),
            Some(Move::Up) => Some(Press::Up),
            Some(Move::Down) => Some(Press::Down),
            _ if enter => Some(Press::Enter),
            _ if escape => Some(Press::Escape),
            _ => None,
        };
        if press == Some(Press::Escape) && self.help.quick {
            self.help.quick = false;
            return;
        }
        if let Some(press) = press {
            let s = &mut self.searches;
            // The keys were on a result that is gone: still the results'.
            let gone = std::mem::take(&mut self.selection_lost);
            let row = self.selection.focus().or(gone.then_some(u32::MAX));
            let outcome = s
                .search_box
                .press(press, &self.model.text, row, s.listed, &s.history);
            match outcome {
                Outcome::Results => {}
                Outcome::Nothing => return,
                Outcome::Leave => {
                    self.selection.clear();
                    self.follow.forget();
                    return;
                }
                Outcome::Put(text) | Outcome::Run(text) => {
                    self.put_search(&text);
                    return;
                }
                Outcome::Hide => {
                    self.alert_password.wipe();
                    self.preview.play(false, Instant::now());
                    shell::hide();
                    return;
                }
            }
        }
        if let Some(m) = moved
            && self.model.searching()
        {
            self.selection
                .set_focus(keys::moved(self.selection.focus(), m, total, self.page));
            self.follow.forget();
            self.peer_focus = None;
            self.scroll_to = self.selection.focus();
        }
        if enter
            && let Some(i) = self.selection.focus()
            && let Some(row) = self.model.row(i)
        {
            let action = if row.cut {
                RowAction::TooLong
            } else {
                RowAction::Open(Path::new(&row.folder).join(&row.name))
            };
            self.do_row(ctx, action);
        }
    }

    /// The top bar. Settings has no search box: only "Back to search" and
    /// the line saying what is being indexed.
    fn top(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        if !self.on_search() {
            self.alert_password.wipe();
            self.alert_focus = false;
            ui.horizontal(|ui| self.way_back(ui));
            ui.label(self.model.progress_line());
            ui.add_space(4.0);
            return;
        }
        let box_rect = ui.horizontal(|ui| self.search_row(ui)).inner;
        self.quick_reference(ui);
        self.lock_alert(ui);
        self.space_row(ui);
        self.update_row(ui);
        let mut under = ui.cursor().top();
        let explain = self.model.explain();
        if !explain.is_empty() {
            ui.weak(explain);
        }
        ui.label(self.model.progress_line());
        // A refused setting or a notice, also when Settings is not open.
        if say::until_closed(ui, say::error, self.model.message.as_deref()) {
            self.model.message = None;
        }
        if say::until_closed(ui, say::warning, self.model.notice.as_deref()) {
            self.model.notice = None;
        }
        if self.model.message.is_some() || self.model.notice.is_some() {
            under = ui.cursor().top();
        }
        ui.add_space(4.0);
        self.last_searches(ui, box_rect, under);
    }

    /// The drive of the index is almost full: told until it is closed, and
    /// again when it happens anew.
    fn space_row(&mut self, ui: &mut egui::Ui) {
        let low = self.model.status.as_ref().and_then(model::low_space);
        self.space_closed &= low.is_some();
        let shown = low.as_deref().filter(|_| !self.space_closed);
        if say::until_closed(ui, say::warning, shown) {
            self.space_closed = true;
        }
    }

    /// The buttons in place of the search box while Settings or Help is
    /// open.
    fn way_back(&mut self, ui: &mut egui::Ui) {
        if self.help.open {
            let back = if self.model.in_settings() {
                "Back to Settings"
            } else {
                "Back to search"
            };
            if ui.button(back).clicked() {
                self.close_help();
            }
            return;
        }
        if ui.button("Back to search").clicked() {
            self.model.show_settings(false);
            self.focus = Some(Focus::All);
        }
        if ui.button("Help").clicked() {
            self.open_help(Some(self.settings_page));
        }
    }

    /// The search box and the icons beside it; where the box
    /// is.
    fn search_row(&mut self, ui: &mut egui::Ui) -> Rect {
        let width = SearchBox::width(ui, 4);
        let text = self.model.text.clone();
        let lit = self.model.saved().at(&text).is_some();
        let s = &mut self.searches;
        let shown = s.search_box.show(
            ui,
            width,
            &text,
            &s.history,
            lit,
            self.help.quick,
            self.focus.take(),
        );
        if let Some(text) = shown.changed {
            self.fresh();
            self.model.search(&text);
        }
        if shown.help {
            self.help.quick = !self.help.quick;
            help_page::keep_typing(ui.ctx());
        }
        if shown.star {
            self.save_or_edit(&text);
        }
        if ui.memory(|m| m.focused().is_none()) && !self.model.ask_first_start() {
            // Typing always goes to the search box.
            ui.memory_mut(|m| m.request_focus(search_box::id()));
        }
        let named = |name: &str, keys: Option<_>| match keys {
            Some(keys) => format!("{name} ({keys})"),
            None => name.to_owned(),
        };
        let name = named("History", self.searches.shortcut.0);
        if icons::button(ui, Icon::History, &name, self.searches.on).clicked() {
            self.toggle_history();
        }
        self.saved_menu(ui);
        let name = named("Preview", self.preview_shortcut.0);
        if icons::button(ui, Icon::Preview, &name, self.preview_on).clicked() {
            self.toggle_preview();
        }
        if icons::button(ui, Icon::Settings, "Settings", false).clicked() {
            self.model.show_settings(true);
        }
        shown.rect
    }

    /// The saved searches, under their icon: a click puts one in the box.
    fn saved_menu(&mut self, ui: &mut egui::Ui) {
        let button = icons::button(ui, Icon::Saved, "Saved searches", false);
        let chosen = egui::Popup::menu(&button)
            .show(|ui| saved_view::list(ui, self.model.saved()))
            .and_then(|shown| shown.inner);
        if let Some(i) = chosen {
            self.fresh();
            self.searches.search_box.reset();
            self.searches.watch.put();
            self.model.choose_saved(i);
            self.focus = Some(Focus::End);
        }
    }

    /// The last searches from `top` down, under the empty search box, the
    /// alert and any message.
    fn last_searches(&mut self, ui: &egui::Ui, search_box: Rect, top: f32) {
        let s = &self.searches;
        let text = &self.model.text;
        let open = self.box_has_keys()
            && !s.on
            && !self.help.quick
            && s.search_box.list_open(text, &s.history);
        let mut listed = if open {
            history_view::fitting(ui, top).min(s.history.entries().len())
        } else {
            0
        };
        if listed > 0 {
            let at = pos2(search_box.left(), top);
            let saved = self.model.saved();
            let did = history_view::list(
                ui.ctx(),
                at,
                search_box.width(),
                &s.history,
                listed,
                s.search_box.picked(),
                &|t| saved.at(t).is_some(),
            );
            if let Some(did) = did {
                self.history_did(did);
                listed = listed.min(self.searches.history.entries().len());
            }
        }
        self.searches.listed = listed;
    }

    /// Under the search box while the text of files is locked: the password
    /// is typed here, or what has to be put right is named.
    fn lock_alert(&mut self, ui: &mut egui::Ui) {
        let Some(alert) = self.model.lock_alert() else {
            self.alert_password.wipe();
            self.alert_focus = false;
            return;
        };
        say::warning(ui, TEXT_LOCKED);
        let (mut unlock, mut settings, mut hide) = (false, false, false);
        let mut focus = false;
        let mut button = |ui: &mut egui::Ui, enabled: bool, text: &str| {
            let r = ui.add_enabled(enabled, egui::Button::new(text));
            focus |= r.has_focus();
            r.clicked()
        };
        match alert {
            LockAlert::Password { refused, waits } => {
                let mut typing = false;
                ui.horizontal(|ui| {
                    ui.label("Password");
                    let typed = self.alert_password.show(ui, 180.0);
                    let entered =
                        typed.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let ready = !waits && !self.alert_password.is_empty();
                    unlock = button(ui, ready, "Unlock") || (entered && ready);
                    hide = button(ui, true, "Not now");
                    if entered || unlock {
                        // For another try when it is refused.
                        typed.request_focus();
                    }
                    typing = typed.has_focus();
                });
                focus |= typing;
                if let Some(refused) = refused {
                    say::error(ui, refused);
                }
            }
            LockAlert::Problem(problem) => {
                self.alert_password.wipe();
                say::error(ui, problem);
                ui.horizontal(|ui| {
                    settings = button(ui, true, "Open Settings");
                    hide = button(ui, true, "Not now");
                });
            }
        }
        self.alert_focus = focus;
        if unlock {
            self.model.unlock_from_alert(self.alert_password.text());
        }
        if unlock || hide || settings {
            self.alert_password.wipe();
        }
        if hide {
            self.model.hide_lock_alert();
        }
        if settings {
            self.model.show_settings(true);
            self.open_page = Some(settings_page::PLUGINS);
        }
    }

    fn results(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = &self.model.query_error {
            say::error(ui, e);
            return;
        }
        if say::until_closed(ui, say::error, self.open_error.as_deref()) {
            self.open_error = None;
        }
        if !self.model.searching() {
            return;
        }
        if !self.model.plugin_parts().is_empty() {
            egui::Panel::bottom("plugin-rows")
                .resizable(true)
                .default_size(ui.available_height() / 3.0)
                .show_inside(ui, |ui| self.plugin_parts(ui));
        }
        if self.model.total == 0 {
            ui.weak(if self.model.total_known() {
                "No matches."
            } else {
                "Searching."
            });
            return;
        }
        ui.weak(format::plural(self.model.total, "match", "matches"));

        // One line of a row; a file found by its text has two, the matching
        // line under the name.
        let line_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        let space = ui.spacing().item_spacing.y;
        let step = line_height + space;
        let width = ui.available_width();
        let font = FontId::proportional(line_height - 6.0);
        let text_color = ui.visuals().text_color();
        let weak_color = ui.visuals().weak_text_color();

        self.headings(ui, width, line_height, &font, weak_color);
        ui.separator();
        let edges = columns::edges(&self.widths, width);
        let cell = |row: Rect, i: usize| {
            Rect::from_min_max(
                pos2(row.left() + edges[i], row.top()),
                pos2(row.left() + edges[i + 1], row.bottom()),
            )
        };

        let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        // A finger scrolls the rows; the mouse pulls them out.
        if ui.input(|i| i.pointer.any_down() && !i.any_touches()) {
            area = area.scroll_source(egui::scroll_area::ScrollSource {
                drag: false,
                ..Default::default()
            });
        }
        let places = self.model.places(step, line_height);
        let kept = self.anchor.moved(&places, self.view.0);
        let top = kept.unwrap_or(self.view.0);
        let wanted = self.scroll_to.take();
        let wanted = wanted.and_then(|row| places.scroll_to(row, top, self.view.1));
        if let Some(offset) = wanted.or(kept) {
            area = area.vertical_scroll_offset(offset);
        }
        if let Some(p) = &self.pending {
            ui.weak(format!("Gathering {} items…", format::count(p.count)));
        }
        let mut action = None;
        let mut chosen = None;
        let mut pressed = None;
        let output = area.show_viewport(ui, |ui, viewport| {
            let places = self.model.places(step, line_height);
            ui.set_height((places.top(u32::MAX) as f32 - space).max(0.0));
            let seen = places.seen(viewport.min.y, viewport.max.y);
            let heights: Vec<f32> = seen.clone().map(|i| places.height(i) - space).collect();
            let list = ui.max_rect();
            let y = |row| (f64::from(list.top()) + places.top(row)) as f32;
            let rect = Rect::from_x_y_ranges(list.x_range(), y(seen.start)..=y(seen.end));
            let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(rect));
            // A row keeps its id wherever the list is scrolled to.
            ui.skip_ahead_auto_ids(seen.start as usize);
            self.model.show_rows(seen.start, seen.end);
            // The time zone rules, read once for all rows of this frame.
            let zone = localtime::Zone::now();
            for (i, height) in seen.zip(heights) {
                let (rect, response) =
                    ui.allocate_exact_size(Vec2::new(width, height), Sense::CLICK);
                let selected = self.selection.contains(i);
                if selected {
                    ui.painter()
                        .rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
                } else if response.hovered() {
                    ui.painter()
                        .rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }
                let Some(row) = self.model.row(i) else {
                    continue;
                };
                let modified = row.modified.0;
                // A cut row shows "..." where it was cut: the folder
                // when it is at the limit, otherwise the name.
                let folder_cut = row.cut && row.folder.len() + 4 > MAX_PATH;
                let cells = [
                    if row.cut && !folder_cut {
                        format!("{}...", row.name)
                    } else {
                        row.name.clone()
                    },
                    if folder_cut {
                        format!("{}...", row.folder)
                    } else {
                        row.folder.clone()
                    },
                    if row.is_dir {
                        String::new()
                    } else {
                        format::size(row.size)
                    },
                    format::date(modified, zone.offset_at(modified)),
                ];
                // The cells are on the row's first line.
                let top = Rect::from_min_size(rect.min, Vec2::new(rect.width(), line_height));
                if let Some(found) = &row.line {
                    let under = top.translate(Vec2::new(0.0, line_height));
                    match_line(
                        ui,
                        under.shrink2(Vec2::new(16.0, 0.0)),
                        found,
                        &font,
                        [weak_color, text_color],
                    );
                }
                for (c, text) in cells.into_iter().enumerate() {
                    let cell = cell(top, c);
                    // A selected row is in full text color: its fill is
                    // made for that color.
                    let color = if c == 0 || selected {
                        text_color
                    } else {
                        weak_color
                    };
                    ui.painter_at(cell.shrink2(Vec2::new(4.0, 0.0))).text(
                        cell.left_center() + Vec2::new(4.0, 0.0),
                        Align2::LEFT_CENTER,
                        text,
                        font.clone(),
                        color,
                    );
                }
                // Also counted when the row's file is not the one clicked before.
                let again = response.clicked() && self.clicks.again(row);
                if response.clicked() {
                    let held = ui.input(|i| i.modifiers);
                    if held.shift {
                        self.selection.shift_click(i);
                    } else if held.command {
                        self.selection.ctrl_click(i);
                    } else {
                        self.selection.click(i);
                    }
                    self.follow.forget();
                    self.peer_focus = None;
                }
                if drag_out::pressed(ui, &response) {
                    pressed = Some(i);
                }
                if response.secondary_clicked() {
                    self.selection.right_click(i);
                    self.peer_focus = None;
                    self.follow.forget();
                }
                let path = Path::new(&row.folder).join(&row.name);
                if response.double_clicked() && again {
                    // On the path column: the folder the entry is in.
                    let on_path = response
                        .interact_pointer_pos()
                        .is_some_and(|p| cell(rect, 1).contains(p));
                    action = Some(if row.cut {
                        RowAction::TooLong
                    } else if on_path {
                        RowAction::ShowFolder(path.clone())
                    } else {
                        RowAction::Open(path.clone())
                    });
                }
                response.context_menu(|ui| {
                    if let Some(a) = self.row_menu(ui) {
                        chosen = Some(a);
                    }
                });
            }
        });
        self.view = (output.state.offset.y, output.inner_rect.height());
        let places = self.model.places(step, line_height);
        self.anchor = Anchor::new(&places, self.view.0);
        self.page = places.page(self.view.0, self.view.1);
        if let Some(row) = pressed {
            // Of several rows, those that moved cannot be told.
            let alone = !self.selection.contains(row) || self.selection.count() == 1;
            let file = self.model.row(row).filter(|_| alone).map(file_of);
            self.drag.press(row, self.model.generation, file);
        }
        if let Some(a) = action {
            self.do_row(ui.ctx(), a);
        }
        if let Some(a) = chosen {
            self.start_act(ui.ctx(), a);
        }
    }

    /// The main list's right-click menu for the selected rows; the entry
    /// chosen, if any.
    fn row_menu(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let selected = self.selection.count();
        if selected > MAX_ACTION_ROWS {
            ui.add_enabled(
                false,
                egui::Button::new(format!(
                    "Select at most {} items",
                    format::count(MAX_ACTION_ROWS)
                )),
            );
            return None;
        }
        let ranges = self.selection.ranges().to_vec();
        let generation = self.model.generation;
        if self
            .menu_facts
            .as_ref()
            .is_none_or(|f| f.ranges != ranges || f.generation != generation)
        {
            self.menu_facts = match self.model.gather(&ranges) {
                Gathered::All(rows) => Some(MenuFacts::new(ranges.clone(), generation, &rows)),
                Gathered::Waiting => None,
                Gathered::Gone => {
                    ui.weak(LIST_CHANGED);
                    return None;
                }
            };
        }
        let Some(facts) = self.menu_facts.clone() else {
            ui.weak(format!("Gathering {} items…", format::count(selected)));
            return None;
        };
        let any = facts.usable > 0;
        let label = |text: &str| match of_text(facts.usable, facts.selected) {
            Some(of) => format!("{text} ({of})"),
            None => text.to_owned(),
        };
        let mut chosen = None;
        let mut entry = |ui: &mut egui::Ui, on: bool, text: String, act: Act| {
            if ui.add_enabled(on, egui::Button::new(text)).clicked() {
                chosen = Some(act);
            }
        };
        entry(ui, any, label("Open"), Act::Open);
        entry(ui, any, label("Open folder"), Act::OpenFolder);
        ui.add_enabled_ui(any, |ui| {
            ui.menu_button(label("Open with"), |ui| {
                for p in &facts.programs {
                    entry(ui, true, p.name.clone(), Act::OpenWith(p.clone()));
                }
                if !facts.programs.is_empty() {
                    ui.separator();
                }
                entry(
                    ui,
                    facts.single_file.is_some(),
                    "Other program…".into(),
                    Act::OtherProgram,
                );
            });
        });
        ui.separator();
        let clipboard = any && actions::clipboard_available();
        entry(ui, clipboard, label("Copy"), Act::Copy);
        entry(ui, clipboard, label("Cut"), Act::Cut);
        ui.menu_button("Share paths", |ui| {
            entry(ui, true, "Copy paths".into(), Act::CopyPaths);
            entry(ui, true, "Copy names".into(), Act::CopyNames);
            entry(ui, true, "Copy for command line".into(), Act::CommandLine);
            entry(ui, true, "Save as TXT file…".into(), Act::SaveTxt);
            entry(ui, true, "Save as CSV file…".into(), Act::SaveCsv);
        });
        ui.separator();
        entry(ui, any, label("Delete"), Act::Delete);
        ui.separator();
        if !self.actions.list.is_empty() {
            for a in &self.actions.list {
                entry(ui, any, label(&a.name), Act::Custom(a.clone()));
            }
            ui.separator();
        }
        let properties = any && actions::properties_available();
        entry(ui, properties, label("Properties"), Act::Properties);
        chosen
    }

    /// A menu entry: runs at once when its rows are all in, else once they
    /// have arrived.
    fn start_act(&mut self, ctx: &egui::Context, act: Act) {
        self.pending = Some(Pending {
            act,
            ranges: self.selection.ranges().to_vec(),
            generation: self.model.generation,
            count: self.selection.count(),
        });
        self.run_pending(ctx);
    }

    /// A row is pulled: the selected rows' files are gathered. One that is
    /// not selected is dragged alone, with Ctrl together with the others.
    fn begin_drag(&mut self, row: u32, ctrl: bool) {
        if !self.selection.contains(row) {
            if ctrl {
                self.selection.ctrl_click(row);
            } else {
                self.selection.click(row);
            }
            self.follow.forget();
        }
        self.peer_focus = None;
        if self.selection.count() > MAX_ACTION_ROWS {
            self.drag.refuse();
            self.open_error = Some(format!(
                "Nothing was dragged: at most {} items can be dragged at once.",
                format::count(MAX_ACTION_ROWS)
            ));
            return;
        }
        let ranges = self.selection.ranges().to_vec();
        self.drag.begin(ranges, self.model.generation);
    }

    /// Hands a pull to the system once its files are in and the button is
    /// still held.
    fn run_drag(&mut self, ctx: &egui::Context) {
        if !self.drag.is_on() {
            return;
        }
        let model = &self.model;
        let pull = self
            .drag
            .pulled(ctx, model.generation, |file| model.row_of(file));
        match pull {
            Pull::No => {}
            Pull::Row(row) => self.begin_drag(row, ctx.input(|i| i.modifiers.command)),
            Pull::ListChanged => self.open_error = Some(LIST_CHANGED.into()),
        }
        let held = ctx.input(|i| i.pointer.primary_down());
        let wake = ctx.clone();
        let model = &mut self.model;
        let generation = model.generation;
        let step = self.drag.step(
            held,
            generation,
            |ranges| model.gather(ranges),
            move || wake.request_repaint(),
        );
        match step {
            Step::Nothing => {}
            Step::Started => {
                self.open_error = None;
                self.search_used();
                self.let_go = true;
                ctx.request_repaint();
            }
            Step::ListChanged => self.open_error = Some(LIST_CHANGED.into()),
            Step::Refused(why) => self.open_error = Some(why),
            Step::Failed(why) => {
                self.open_error = Some(why);
                self.let_go = true;
                ctx.request_repaint();
            }
        }
    }

    /// The waiting menu entry's rows are gone: it is not done, and that is
    /// said.
    fn drop_pending(&mut self) {
        if self.pending.take().is_some() {
            self.open_error = Some(LIST_CHANGED.into());
        }
    }

    /// Runs the waiting menu entry once its rows are in; drops it when the
    /// list changed meanwhile.
    fn run_pending(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.pending else {
            return;
        };
        if p.generation != self.model.generation {
            self.drop_pending();
            return;
        }
        let ranges = p.ranges.clone();
        match self.model.gather(&ranges) {
            Gathered::Waiting => {}
            Gathered::Gone => self.drop_pending(),
            Gathered::All(rows) => {
                if let Some(p) = self.pending.take() {
                    self.run_act(ctx, p.act, rows);
                }
            }
        }
    }

    fn run_act(&mut self, ctx: &egui::Context, act: Act, rows: Vec<ResultRow>) {
        let rows: Vec<ResultRow> = if act.every_row() {
            rows
        } else {
            usable(&rows).into_iter().cloned().collect()
        };
        if rows.is_empty() {
            return;
        }
        self.open_error = None;
        self.search_used();
        let paths: Vec<PathBuf> = rows
            .iter()
            .map(|r| Path::new(&r.folder).join(&r.name))
            .collect();
        if !act.every_row()
            && let Some(refusal) = actions::name_refusal(&paths)
        {
            self.open_error = Some(refusal);
            return;
        }
        match act {
            Act::Open => self.ask_open(ctx, false, paths),
            Act::OpenFolder => {
                let mut seen = std::collections::HashSet::new();
                let firsts: Vec<PathBuf> = rows
                    .iter()
                    .zip(paths)
                    .filter(|(r, _)| seen.insert(r.folder.clone()))
                    .map(|(_, p)| p)
                    .collect();
                self.ask_open(ctx, true, firsts);
            }
            Act::OpenWith(program) => {
                let what = format!("{} could not open the files", program.name);
                self.in_background(ctx, what, move || actions::open_with(&program, &paths));
            }
            Act::OtherProgram => {
                let what = "The program choice could not be shown".to_owned();
                self.in_background(ctx, what, move || actions::other_program(&paths[0]));
            }
            Act::Copy | Act::Cut => {
                let cut = matches!(act, Act::Cut);
                let what = "The files could not be put on the clipboard".to_owned();
                self.in_background(ctx, what, move || actions::copy_files(&paths, cut));
            }
            Act::CopyPaths => copy_text(ctx, share::paths(&rows)),
            Act::CopyNames => copy_text(ctx, share::names(&rows)),
            Act::CommandLine => copy_text(ctx, share::command_line(&rows)),
            Act::SaveTxt => self.save_rows(ctx, &rows, false),
            Act::SaveCsv => self.save_rows(ctx, &rows, true),
            Act::Delete => self.ask_delete(ctx, paths),
            Act::Custom(action) => {
                if action.runs_for_each() && paths.len() > custom::ASK_ABOVE {
                    self.confirm_run = Some((action, paths));
                } else {
                    self.run_custom(ctx, action, paths);
                }
            }
            Act::Properties => {
                if let Some(refusal) = actions::properties_refusal(&paths) {
                    self.open_error = Some(refusal);
                } else {
                    let what = "The Properties window could not be shown".to_owned();
                    self.in_background(ctx, what, move || actions::properties(&paths));
                }
            }
        }
    }

    /// Runs `work` on a thread of its own; a failure is shown as "what: why."
    fn in_background(
        &mut self,
        ctx: &egui::Context,
        what: String,
        work: impl FnOnce() -> std::io::Result<()> + Send + 'static,
    ) {
        let tell = self.opened.0.clone();
        let ctx = ctx.clone();
        let said = what.clone();
        let spawned = std::thread::Builder::new()
            .name("action".into())
            .spawn(move || {
                if let Err(e) = work() {
                    let _ = tell.send(format!("{said}: {e}."));
                    ctx.request_repaint();
                }
            });
        if let Err(e) = spawned {
            self.open_error = Some(format!("{what}: {e}."));
        }
    }

    /// Delete: which items go to the bin and which, on a drive with no
    /// bin, would be deleted permanently, sorted on a thread of its own;
    /// then the question.
    fn ask_delete(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        let back = self.delete_asks.0.clone();
        let tell = self.opened.0.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("delete-ask".into())
            .spawn(move || {
                let (to_bin, permanent) = actions::split_for_delete_here(paths);
                match actions::bin_refusal(&to_bin) {
                    Some(refusal) => drop(tell.send(refusal)),
                    None => drop(back.send(DeleteAsk { to_bin, permanent })),
                }
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.open_error = Some(format!("Deleting did not start: {e}."));
        }
    }

    /// Delete's question; Delete moves to the bin and deletes the rest
    /// permanently, on a thread of its own.
    fn confirm_delete(&mut self, ctx: &egui::Context) {
        let Some(ask) = &self.confirm_delete else {
            return;
        };
        let (question, named) = actions::delete_question(&ask.to_bin, &ask.permanent);
        let (mut delete, mut cancel) = (false, false);
        egui::Window::new("Delete")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(480.0);
                ui.label(question);
                for name in named {
                    ui.label(name);
                }
                ui.horizontal(|ui| {
                    delete = ui.button("Delete").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            cancel = true;
        }
        if cancel {
            self.confirm_delete = None;
        } else if delete && let Some(ask) = self.confirm_delete.take() {
            let what = "Deleting did not finish".to_owned();
            let work = unfinished::begin();
            self.in_background(ctx, what, move || {
                let _work = work;
                actions::to_bin(&ask.to_bin)?;
                actions::delete_permanently(&ask.permanent)
            });
        }
    }

    /// The search plugins' rows, each plugin's under its name. A double
    /// click opens a row's file, or shows its link before it opens.
    fn plugin_parts(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        let mut focus = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for part in self.model.plugin_parts() {
                    egui::CollapsingHeader::new(part.heading())
                        .id_salt(("plugin-part", part.machine, &part.name))
                        .default_open(true)
                        .show(ui, |ui| {
                            for row in &part.rows {
                                let in_focus = part.machine
                                    && self.peer_focus.as_ref().is_some_and(|(m, r)| {
                                        *m == part.name
                                            && (&r.folder, &r.name) == (&row.folder, &row.name)
                                    });
                                let response = ui.horizontal(|ui| {
                                    let mut name = egui::RichText::new(&row.name);
                                    if in_focus {
                                        name = name
                                            .background_color(ui.visuals().selection.bg_fill)
                                            .color(ui.visuals().text_color());
                                    }
                                    let r = ui.add(
                                        egui::Label::new(name).truncate().sense(Sense::click()),
                                    );
                                    ui.weak(&row.folder);
                                    r
                                });
                                let r = response.inner;
                                if part.machine && (r.clicked() || r.secondary_clicked()) {
                                    focus = Some((part.name.clone(), row.clone()));
                                }
                                // A file a machine found by its text:
                                // the matching line under its name.
                                if let Some(found) = &row.line {
                                    let height = ui.text_style_height(&egui::TextStyle::Body);
                                    let (rect, _) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), height),
                                        Sense::hover(),
                                    );
                                    match_line(
                                        ui,
                                        rect.shrink2(Vec2::new(16.0, 0.0)),
                                        found,
                                        &FontId::proportional(height - 2.0),
                                        [ui.visuals().weak_text_color(), ui.visuals().text_color()],
                                    );
                                }
                                let open = match &row.open {
                                    RowOpen::Path(p) => Some(RowAction::PluginFile(p.clone())),
                                    RowOpen::Link(l) => Some(RowAction::Link(l.clone())),
                                    RowOpen::Own | RowOpen::Nothing => None,
                                };
                                let again = r.clicked() && self.clicks.again(row);
                                if r.double_clicked() && again {
                                    action = open.clone();
                                }
                                r.context_menu(|ui| {
                                    // A paired machine's row opens nothing
                                    // here: its name and path are copied.
                                    if part.machine {
                                        if ui.button("Copy name").clicked() {
                                            action = Some(RowAction::Copy(row.name.clone()));
                                        }
                                        if ui.button("Copy full path").clicked() {
                                            action = Some(RowAction::Copy(model::full_path(row)));
                                        }
                                        return;
                                    }
                                    ui.add_enabled_ui(open.is_some(), |ui| {
                                        if ui.button("Open").clicked() {
                                            action = open.clone();
                                        }
                                    });
                                    if ui.button("Copy").clicked() {
                                        action = Some(RowAction::Copy(row.name.clone()));
                                    }
                                });
                            }
                        });
                }
            });
        if focus.is_some() {
            self.selection.clear();
            self.follow.forget();
            self.peer_focus = focus;
        }
        if let Some(a) = action {
            self.do_row(ui.ctx(), a);
        }
    }

    /// Saving a search asks for the keyword, which may stay empty.
    fn save_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.save_dialog.clone() else {
            return;
        };
        let mut close = false;
        let mut save = false;
        egui::Window::new("Save search")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.monospace(&dialog.text);
                ui.label("Keyword (optional):");
                ui.horizontal(|ui| {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut dialog.keyword)
                            .hint_text("for example music")
                            .desired_width(200.0),
                    );
                    edit.request_focus();
                    ui.label(":");
                });
                if let Some(r) = &dialog.refused {
                    say::error(ui, r);
                }
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        // Enter and Escape belong to the dialog while it is open: the
        // window's own keys are not read then.
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            save = true;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        self.save_dialog = if close {
            self.focus = Some(Focus::End);
            None
        } else if save {
            let keyword = dialog.keyword.trim();
            let keyword = (!keyword.is_empty()).then_some(keyword);
            match self.save_search(&dialog.text, keyword) {
                Ok(()) => {
                    self.focus = Some(Focus::End);
                    None
                }
                Err(e) => {
                    dialog.refused = Some(e);
                    Some(dialog)
                }
            }
        } else {
            Some(dialog)
        };
    }

    /// Writes `actions.toml` after a change in Settings > Right-click menu.
    fn write_actions(&mut self) {
        if !self.actions_writable {
            return;
        }
        self.actions_write_problem = match &self.actions_path {
            Some(p) => store::save(p, &self.actions)
                .err()
                .map(|e| format!("Your commands could not be saved: {e}. Check the free space on the drive with your settings, then change them again.")),
            None => Some(
                "Your commands could not be saved: the folder for your settings was not found. Sign out and in again, then start CenterSearch."
                    .into(),
            ),
        };
    }

    /// Open (`folders` false) and Open folder: more than 50 items ask
    /// first; the rest open at once.
    fn ask_open(&mut self, ctx: &egui::Context, folders: bool, paths: Vec<PathBuf>) {
        if paths.len() > custom::ASK_ABOVE {
            self.confirm_open = Some((folders, paths));
        } else {
            self.open_all(ctx, folders, paths);
        }
    }

    /// Open's question for more than 50 items.
    fn confirm_open(&mut self, ctx: &egui::Context) {
        let Some((folders, paths)) = &self.confirm_open else {
            return;
        };
        let (title, word) = if *folders {
            ("Open folder", ("folder", "folders"))
        } else {
            ("Open", ("item", "items"))
        };
        let question = format!(
            "Open {}?",
            format::plural(paths.len() as u64, word.0, word.1)
        );
        if let Some(yes) = settings_page::ask(ctx, title, &question, "Open") {
            if yes && let Some((folders, paths)) = self.confirm_open.take() {
                self.open_all(ctx, folders, paths);
            }
            self.confirm_open = None;
        }
    }

    /// Opens the items (or shows their folders) one after another, on a
    /// thread of its own; each failure is told.
    fn open_all(&mut self, ctx: &egui::Context, folders: bool, paths: Vec<PathBuf>) {
        self.open_error = None;
        let tell = self.opened.0.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("open".into())
            .spawn(move || {
                for path in paths {
                    let (done, outcome) = mpsc::channel();
                    let shown = path.clone();
                    let back = move |o: std::io::Result<()>| {
                        let _ = done.send(o);
                    };
                    if folders {
                        ui_tray::open::show_in_folder(path, back);
                    } else {
                        ui_tray::open::start(path, back);
                    }
                    if let Ok(Err(e)) = outcome.recv() {
                        let said = if folders {
                            format!("The folder of {} could not be shown: {e}.", shown.display())
                        } else {
                            format!("{} could not be opened: {e}.", shown.display())
                        };
                        let _ = tell.send(said);
                        ctx.request_repaint();
                    }
                }
            });
        if let Err(e) = spawned {
            self.open_error = Some(format!("Opening did not start: {e}."));
        }
    }

    /// A command that runs for each of more than 50 files asks first.
    fn confirm_run(&mut self, ctx: &egui::Context) {
        let Some((action, paths)) = &self.confirm_run else {
            return;
        };
        let question = format!(
            "Run {} for {}?",
            action.name,
            format::plural(paths.len() as u64, "file", "files")
        );
        if let Some(yes) = settings_page::ask(ctx, &action.name, &question, "Run") {
            if yes && let Some((action, paths)) = self.confirm_run.take() {
                self.run_custom(ctx, action, paths);
            }
            self.confirm_run = None;
        }
    }

    /// A custom action, on a thread of its own.
    fn run_custom(&mut self, ctx: &egui::Context, action: CustomAction, paths: Vec<PathBuf>) {
        let what = format!("\"{}\" failed", action.name);
        let work = unfinished::begin();
        self.in_background(ctx, what, move || {
            let _work = work;
            custom::run(&action, &paths)
        });
    }

    /// Writes `searches.toml`; a failure is shown in Settings, and the write
    /// is made again later. A file that was there but could not be opened
    /// is never written over.
    fn write_searches(&mut self) {
        if !self.searches_writable {
            return;
        }
        self.searches_write_problem = self.store_searches(self.model.saved()).err();
        self.searches_again
            .wrote(self.searches_write_problem.is_none());
    }

    /// The saved searches to `searches.toml`; the error as the user reads
    /// it.
    fn store_searches(&self, searches: &saved::Saved) -> Result<(), String> {
        if !self.searches_writable {
            let why = self.searches_problem.clone();
            return Err(why.unwrap_or_else(|| "The saved searches cannot be saved.".into()));
        }
        match &self.searches_path {
            Some(p) => saved::save(p, searches)
                .map_err(|e| format!("The saved searches could not be saved: {e}. Check the free space on the drive with your settings, then try again.")),
            None => Err("The saved searches could not be saved: the folder for your settings was not found. Sign out and in again, then start CenterSearch.".into()),
        }
    }

    /// "Save search": the search is saved once it is on the disk.
    fn save_search(&mut self, text: &str, keyword: Option<&str>) -> Result<(), String> {
        let mut next = self.model.saved().clone();
        next.add(text, keyword)?;
        self.store_searches(&next)?;
        self.model.save_search(text, keyword)
    }

    /// A link or a plugin row's file: what it opens, opened only on "Open".
    fn confirm_link(&mut self, ctx: &egui::Context) {
        let Some((link, is_link)) = self.confirm_link.clone() else {
            return;
        };
        let (mut open, mut close) = (false, false);
        let (title, says) = if is_link {
            let mail = link
                .get(..7)
                .is_some_and(|start| start.eq_ignore_ascii_case("mailto:"));
            let says = if mail {
                "This opens in your mail program:"
            } else {
                "This opens in your web browser:"
            };
            ("Open link", says)
        } else {
            (
                "Open file",
                "This opens with the program your system has for it:",
            )
        };
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(says);
                ui.monospace(&link);
                ui.horizontal(|ui| {
                    open = ui.button("Open").clicked();
                    close = ui.button("Cancel").clicked();
                });
            });
        // Enter on a button is that button's.
        let on_button = ctx
            .memory(|m| m.focused())
            .is_some_and(|id| id != search_box::id());
        ctx.input_mut(|i| {
            close |= i.consume_key(Modifiers::NONE, Key::Escape);
            open |= !on_button && !close && i.consume_key(Modifiers::NONE, Key::Enter);
        });
        if open && !close {
            if is_link {
                self.open(ctx, PathBuf::from(link));
            } else {
                self.do_row(ctx, RowAction::Open(PathBuf::from(link)));
            }
        }
        if open || close {
            self.confirm_link = None;
        }
    }

    /// The column headings: a click sorts by that column, again reverses
    /// it; the edges between them can be dragged.
    fn headings(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        font: &FontId,
        color: egui::Color32,
    ) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let edges = columns::edges(&self.widths, width);
        let sort = self.model.sort();
        let id = ui.id().with("headings");
        for (i, heading) in columns::HEADINGS.into_iter().enumerate() {
            let cell = Rect::from_min_max(
                pos2(rect.left() + edges[i], rect.top()),
                pos2(rect.left() + edges[i + 1], rect.bottom()),
            );
            let response = ui.interact(cell, id.with(i), Sense::click());
            let painter = ui.painter_at(cell);
            let text = painter.text(
                cell.left_center() + Vec2::new(4.0, 0.0),
                Align2::LEFT_CENTER,
                heading,
                font.clone(),
                if response.hovered() {
                    ui.visuals().text_color()
                } else {
                    color
                },
            );
            if sort.key == columns::KEYS[i] {
                // A small triangle: up for A to Z, down for Z to A.
                let c = pos2(text.right() + 9.0, cell.center().y);
                let (tip, base) = if sort.descending {
                    (3.0, -3.0)
                } else {
                    (-3.0, 3.0)
                };
                painter.add(Shape::convex_polygon(
                    vec![
                        pos2(c.x, c.y + tip),
                        pos2(c.x - 4.0, c.y + base),
                        pos2(c.x + 4.0, c.y + base),
                    ],
                    color,
                    Stroke::NONE,
                ));
            }
            if response.clicked() {
                self.model
                    .set_sort(columns::next_sort(sort, columns::KEYS[i]));
            }
        }
        // The handles sit over the edges, after the headings, so they win.
        for edge in 0..3 {
            let x = rect.left() + edges[edge + 1];
            let handle = Rect::from_center_size(pos2(x, rect.center().y), Vec2::new(8.0, height));
            let response = ui.interact(handle, id.with(("edge", edge)), Sense::drag());
            // Linux: setting this cursor stops the window drawing (KDE
            // Plasma on Wayland), so the arrow stays.
            if cfg!(windows) && (response.hovered() || response.dragged()) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if response.dragged() && width > 0.0 {
                self.widths = columns::resize(self.widths, edge, response.drag_delta().x / width);
            }
            // Kept for the saved search in the box, when it keeps columns.
            if response.drag_stopped() {
                self.model.remember_columns(self.widths);
            }
            ui.painter().vline(
                x,
                rect.y_range(),
                ui.visuals().widgets.noninteractive.bg_stroke,
            );
        }
    }

    /// Opens a file or a link with the system's program for it.
    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.open_error = None;
        let tell = self.opened.0.clone();
        let ctx = ctx.clone();
        ui_tray::open::start(path.clone(), move |outcome| {
            if let Err(e) = outcome {
                let _ = tell.send(format!("{} could not be opened: {e}.", path.display()));
                ctx.request_repaint();
            }
        });
    }

    fn do_row(&mut self, ctx: &egui::Context, action: RowAction) {
        if !matches!(action, RowAction::TooLong) {
            self.search_used();
        }
        match action {
            RowAction::Open(path) | RowAction::ShowFolder(path)
                if actions::name_refusal(std::slice::from_ref(&path)).is_some() =>
            {
                self.open_error = actions::name_refusal(&[path]);
            }
            RowAction::Open(path) => self.open(ctx, path),
            RowAction::ShowFolder(path) => {
                self.open_error = None;
                let tell = self.opened.0.clone();
                let ctx = ctx.clone();
                ui_tray::open::show_in_folder(path.clone(), move |outcome| {
                    if let Err(e) = outcome {
                        let _ = tell.send(format!(
                            "The folder of {} could not be shown: {e}.",
                            path.display()
                        ));
                        ctx.request_repaint();
                    }
                });
            }
            RowAction::Copy(text) => copy_text(ctx, text),
            RowAction::Link(link) => self.confirm_link = Some((link, true)),
            RowAction::PluginFile(path) => self.confirm_link = Some((path, false)),
            RowAction::TooLong => {
                self.open_error = Some(
                    "The name or path of this result is too long to open it here: the limit is 1 KB for a name and 32 KB for a path. Open it in your file manager."
                        .into(),
                );
            }
        }
    }

    /// Share paths > Save as TXT file (`csv` false) or CSV file: the file's
    /// contents are made here, the save dialog runs on a thread of its own
    /// and writes the file; a failure comes back as an open error.
    fn save_rows(&mut self, ctx: &egui::Context, rows: &[ResultRow], csv: bool) {
        self.open_error = None;
        let (bytes, ending, kind) = if csv {
            let zone = localtime::Zone::now();
            (share::csv(rows, |t| zone.offset_at(t)), "csv", "CSV file")
        } else {
            (share::paths(rows).into_bytes(), "txt", "Text file")
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save as")
            .set_file_name(share::file_name(&self.model.text, ending))
            .add_filter(kind, &[ending]);
        if let Some(folder) = &self.save_folder {
            dialog = dialog.set_directory(folder);
        }
        let tell = self.opened.0.clone();
        let folder_to = self.saved_to.0.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("save-as".into())
            .spawn(move || {
                let Some(path) = dialog.save_file() else {
                    return;
                };
                match std::fs::write(&path, &bytes) {
                    Ok(()) => {
                        if let Some(folder) = path.parent() {
                            let _ = folder_to.send(folder.to_path_buf());
                        }
                    }
                    Err(e) => {
                        let _ = tell.send(format!("{} could not be saved: {e}.", path.display()));
                    }
                }
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.open_error = Some(format!("The save dialog could not be opened: {e}."));
        }
    }

    /// Makes the look from the Appearance choices, when they or the
    /// system's look changed.
    fn apply_look(&mut self, ctx: &egui::Context) {
        let look = Look {
            theme: self.theme,
            accent: self.accent,
            system_dark: system_look::dark(ctx),
            system_accent: system_look::accent(),
        };
        if self.look == Some(look) {
            return;
        }
        self.look = Some(look);
        let v = appearance::visuals(
            look.theme,
            look.accent,
            look.system_dark,
            look.system_accent,
        );
        let theme = if v.dark_mode {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        ctx.set_visuals_of(theme, v);
        ctx.set_theme(theme);
    }

    /// Linux: asks for 60% of the screen, centered; the desktop decides.
    fn center(&mut self, ctx: &egui::Context) {
        let Some(screen) = ctx.input(|i| i.viewport().monitor_size) else {
            return;
        };
        self.center_first_frame = false;
        let c = placement::centered(placement::Area {
            x: 0,
            y: 0,
            width: screen.x.round() as i32,
            height: screen.y.round() as i32,
        });
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(
            c.width as f32,
            c.height as f32,
        )));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(
            c.x as f32, c.y as f32,
        )));
    }

    /// The window's values now. Size and place are taken only while the
    /// window is shown normally (not minimized, maximized or full screen)
    /// and they are remembered.
    fn window_values(&self, ctx: &egui::Context) -> WindowFile {
        let sort = self.model.sort();
        let mut f = WindowFile {
            columns: self.widths,
            sort: sort.key,
            descending: sort.descending,
            remember: self.remember,
            theme: self.theme,
            accent: self.accent,
            show_offline: self.model.offline(),
            save_folder: self.save_folder.clone(),
            shortcut: self.shortcut,
            alert_hidden: self.model.alert_hidden(),
            preview: self.preview_on,
            preview_width: self.preview_width,
            preview_shortcut: self.preview_shortcut,
            preview_source: self.preview_text.source,
            preview_volume: self.preview.volume(),
            history: self.searches.on,
            history_width: self.searches.width,
            history_shortcut: self.searches.shortcut,
            start_with_system: self.start_with_system,
            start_in_tray: self.start_in_tray,
            check_updates: self.updates.at_start,
            newest_version: self.updates.newest.clone(),
            hidden_version: self.updates.hidden.clone(),
            ..self.saved.clone()
        };
        ctx.input(|i| {
            let v = i.viewport();
            let normal = v.minimized != Some(true)
                && v.maximized != Some(true)
                && v.fullscreen != Some(true);
            if normal {
                // The inside size; Wayland gives no `inner_rect`, as it
                // tells a window no place.
                let size = i.viewport_rect().size();
                f.set_place(
                    [size.x.round(), size.y.round()],
                    v.outer_rect.map(|o| [o.min.x.round(), o.min.y.round()]),
                    v.native_pixels_per_point.unwrap_or(i.pixels_per_point),
                );
            }
        });
        f
    }

    /// Writes `window.toml` once the values have stayed the same for
    /// [`SAVE_AFTER`]. A file that could not be opened is never written.
    fn keep_window_file(&mut self, ctx: &egui::Context) {
        if !self.writable {
            return;
        }
        let values = self.window_values(ctx);
        if values == self.saved || !values.usable() {
            self.changed = None;
            return;
        }
        // The last write failed: not at every change.
        if self.file_again.waits() && !self.file_again.due() {
            self.changed = Some((values, Instant::now()));
            return;
        }
        match &self.changed {
            Some((f, since)) if *f == values => {
                if since.elapsed() >= SAVE_AFTER {
                    self.changed = None;
                    self.save(values);
                }
            }
            _ => self.changed = Some((values, Instant::now())),
        }
    }

    fn save(&mut self, values: WindowFile) {
        if !self.writable || !values.usable() {
            return;
        }
        let Some(p) = &self.file_path else {
            return;
        };
        self.file_write_problem = window_file::save(p, &values).err().map(|e| {
            format!("The window's settings could not be saved: {e}. It is tried again by itself.")
        });
        let done = self.file_write_problem.is_none();
        self.file_again.wrote(done);
        if done {
            self.saved = values;
        }
    }

    fn first_start(&mut self, ctx: &egui::Context) {
        egui::Modal::new(egui::Id::new("first-start")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.label("Index all hard drives and SSDs now?");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Yes").clicked() {
                    self.model.answer_first_start(true);
                }
                if ui.button("No").clicked() {
                    self.model.answer_first_start(false);
                }
            });
            ui.add_space(8.0);
            say::explanation(ui, "Can be changed at any time in Settings > Indexing.");
        });
    }
}

/// A file's matching line in `rect`: the line in the first color, what
/// matched in the second and bold. The fonts have one weight, so bold is
/// the matched part drawn once more, a little to the right.
fn match_line(
    ui: &egui::Ui,
    rect: Rect,
    found: &core_protocol::message::MatchLine,
    font: &FontId,
    [plain, matched]: [egui::Color32; 2],
) {
    let job = |others: egui::Color32| {
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_rows = 1;
        job.wrap.max_width = rect.width();
        let mut part = |text: Option<&str>, color| {
            if let Some(text) = text.filter(|t| !t.is_empty()) {
                let format = egui::TextFormat::simple(font.clone(), color);
                job.append(text, 0.0, format);
            }
        };
        let mut at = 0;
        for &(start, end) in &found.bold {
            let (start, end) = (start as usize, end as usize);
            part(found.text.get(at..start), others);
            part(found.text.get(start..end), matched);
            at = end;
        }
        part(found.text.get(at..), others);
        job
    };
    let painter = ui.painter_at(rect);
    let at = |galley: &std::sync::Arc<egui::Galley>, dx: f32| {
        pos2(rect.left() + dx, rect.center().y - galley.size().y / 2.0)
    };
    let all = ui.fonts_mut(|f| f.layout_job(job(plain)));
    painter.galley(at(&all, 0.0), all.clone(), plain);
    let bold = ui.fonts_mut(|f| f.layout_job(job(egui::Color32::TRANSPARENT)));
    painter.galley(at(&bold, 0.6), bold, matched);
}
