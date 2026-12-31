//! The window seen from outside: the tray icon and its menu, the hotkey,
//! and showing or hiding the window.
//!
//! Windows: one process. The tray, the hotkey and a second start reach the
//! window between its frames; a hidden window draws no frames, so it is
//! shown here first and the next frame does the rest.
//!
//! Linux: a Wayland window cannot be hidden, so the window is a process of
//! its own ([`ui_tray::window_link`]); hiding it ends that process. The
//! tray icon and the hotkey live in the tray process (`tray_process`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui;
use ui_tray::shortcut::Shortcut;

/// What the tray, the hotkey or a second start asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// In front: hidden. Otherwise shown with the search box.
    Toggle,
    /// Shown with the search box, its text selected.
    Search,
    /// Shown with Settings.
    Settings,
    /// The program ends.
    Quit,
}

struct Remote {
    ctx: egui::Context,
    #[cfg(windows)]
    hwnd: isize,
}

static REMOTE: OnceLock<Remote> = OnceLock::new();
/// What the next frame has to do: [`Action::Search`], [`Action::Settings`]
/// or [`Action::Quit`].
static PENDING: Mutex<Vec<Action>> = Mutex::new(Vec::new());

/// Called once the window exists. `window` is its handle (Windows).
pub fn attach(ctx: egui::Context, window: Option<isize>) {
    #[cfg(not(windows))]
    let _ = window;
    let _ = REMOTE.set(Remote {
        ctx,
        #[cfg(windows)]
        hwnd: window.unwrap_or(0),
    });
}

/// The window's handle (Windows), for a system dialog over it; 0 without.
pub fn window() -> isize {
    #[cfg(windows)]
    return REMOTE.get().map_or(0, |r| r.hwnd);
    #[cfg(not(windows))]
    0
}

/// Windows: each show of a hidden window puts it centered on the work area
/// first (Settings > General, not remembered). Set by [`open`] at start
/// and by the Appearance tick box.
static CENTER: AtomicBool = AtomicBool::new(false);
/// Windows: the window was placed at start while hidden; once shown, its
/// invisible borders are known and it is placed again ([`settle`]).
static SETTLE: AtomicBool = AtomicBool::new(false);

/// Whether each show centers the window (Windows).
pub fn center_on_show(on: bool) {
    CENTER.store(on, Ordering::Relaxed);
}

/// Windows: where the window's top left corner was saved, in pixels, until
/// [`settle`].
static SAVED: Mutex<Option<[i32; 2]>> = Mutex::new(None);

/// At program start, before the window is first shown: puts it at `saved`,
/// or centers it without; later shows center it when `center_later`. The
/// window shows itself after its first frame. In pixels, as on screens of
/// different scaling the window's own units mean other places.
pub fn open(saved: Option<[i32; 2]>, center_later: bool) {
    if let Ok(mut s) = SAVED.lock() {
        *s = saved;
    }
    if let Some(r) = REMOTE.get() {
        put(r);
        SETTLE.store(true, Ordering::Relaxed);
    }
    center_on_show(center_later);
}

fn put(r: &Remote) {
    match SAVED.lock().ok().and_then(|s| *s) {
        Some(corner) => imp::move_to(r, corner),
        None => imp::center(r),
    }
}

/// Whether the window stays hidden at the start: at sign-in with "Start in
/// the tray" (`in_tray`), and only with an icon to open it from.
pub fn stays_hidden(in_tray: bool, icon: bool) -> bool {
    in_tray && icon
}

/// Windows: the window library shows the window by itself after its first
/// frame, unseen ([`start_hidden`]); then it is hidden ([`settle`]).
static START_HIDDEN: AtomicBool = AtomicBool::new(false);

/// At program start, before the window is first shown: it stays out of sight.
#[cfg(windows)]
pub fn start_hidden() {
    if let Some(r) = REMOTE.get() {
        imp::cloak(r, true);
        START_HIDDEN.store(true, Ordering::SeqCst);
    }
}

/// Called each frame: places the window again once it is first shown. On a
/// screen of another scaling it has its right size only then. One that
/// starts hidden is hidden then.
pub fn settle() {
    if !SETTLE.load(Ordering::Relaxed) && !START_HIDDEN.load(Ordering::SeqCst) {
        return;
    }
    let Some(r) = REMOTE.get().filter(|r| imp::state(r).0) else {
        return;
    };
    if SETTLE.swap(false, Ordering::Relaxed) {
        put(r);
    }
    if START_HIDDEN.swap(false, Ordering::SeqCst) {
        imp::hide(r);
        #[cfg(windows)]
        imp::cloak(r, false);
    }
}

/// The window's activation as the frames saw it: active in the last frame,
/// and when it last lost activation.
struct Focus {
    active: bool,
    lost: Option<Instant>,
}

static FOCUS: Mutex<Focus> = Mutex::new(Focus {
    active: false,
    lost: None,
});

/// How long after losing activation a Toggle still hides the window.
const RECENT: Duration = Duration::from_millis(500);

/// Called each frame with whether the window is active.
pub fn focus_seen(active: bool) {
    if let Ok(mut f) = FOCUS.lock() {
        if f.active && !active {
            f.lost = Some(Instant::now());
        }
        f.active = active;
    }
}

/// Whether Toggle hides the window. `shown`: visible and not minimized.
/// `in_front`: the active window. `lost_ago`: since it last lost
/// activation. Clicking the tray icon activates the taskbar first, so a
/// window that lost activation a moment ago still counts as in front; the
/// same holds for the shortcut pressed within that moment.
fn toggle_hides(shown: bool, in_front: bool, lost_ago: Option<Duration>) -> bool {
    shown && (in_front || lost_ago.is_some_and(|d| d < RECENT))
}

/// The taskbar and the tray's overflow area (Windows window classes).
#[cfg(any(windows, test))]
const SHELL_CLASSES: [&str; 4] = [
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
];

#[cfg(any(windows, test))]
fn shell_class(class: &str) -> bool {
    SHELL_CLASSES.contains(&class)
}

/// A top-level window as the Z order lists it (Windows).
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct Seen {
    handle: isize,
    visible: bool,
    minimized: bool,
    /// Hidden by the system, such as a window on another virtual desktop.
    cloaked: bool,
    tool: bool,
    topmost: bool,
    shell: bool,
}

/// The topmost window a user sees as a program window, from windows in Z
/// order, top first.
#[cfg(any(windows, test))]
fn first_app_window(windows: impl IntoIterator<Item = Seen>) -> Option<isize> {
    windows
        .into_iter()
        .find(|w| w.visible && !w.minimized && !w.cloaked && !w.tool && !w.topmost && !w.shell)
        .map(|w| w.handle)
}

/// Whether the window `ours` is in front: the active window, or, while the
/// taskbar or its overflow area is active (opening the overflow area
/// activates it before its icon is clicked), the first program window.
#[cfg(any(windows, test))]
fn in_front(
    ours: isize,
    foreground: isize,
    foreground_is_shell: bool,
    first: Option<isize>,
) -> bool {
    foreground == ours || (foreground_is_shell && first == Some(ours))
}

fn toggle_hides_now(r: &Remote) -> bool {
    let (shown, in_front) = imp::state(r);
    let (active, lost_ago) = FOCUS
        .lock()
        .map(|f| (f.active, f.lost.map(|t| t.elapsed())))
        .unwrap_or((false, None));
    toggle_hides(shown, in_front || active, lost_ago)
}

/// Does `action` to the window of this process, from any thread.
pub fn act(action: Action) {
    // Still starting hidden: nobody has seen the window yet, so it is shown.
    let starting = START_HIDDEN.swap(false, Ordering::SeqCst);
    #[cfg(windows)]
    if starting && let Some(r) = REMOTE.get() {
        imp::cloak(r, false);
    }
    let next = match action {
        Action::Toggle if !starting && REMOTE.get().is_some_and(toggle_hides_now) => {
            hide();
            return;
        }
        Action::Toggle => Action::Search,
        a => a,
    };
    if let Ok(mut p) = PENDING.lock() {
        p.push(next);
    }
    if let Some(r) = REMOTE.get() {
        imp::show(r);
        r.ctx.request_repaint();
    }
}

/// What the frame has to do now.
pub fn take() -> Vec<Action> {
    PENDING
        .lock()
        .map(|mut p| std::mem::take(&mut *p))
        .unwrap_or_default()
}

/// Hides the window: on Windows it is hidden, on Linux the window process
/// ends. The tray icon stays.
pub fn hide() {
    if let Some(r) = REMOTE.get() {
        imp::hide(r);
    }
}

/// Whether the window is hidden or minimized. On Linux a hidden window has
/// ended.
pub fn hidden() -> bool {
    REMOTE.get().is_some_and(imp::hidden)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::sync::atomic::Ordering;

    use ui_tray::placement::{self, Area};
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CLOAK, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
        DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GW_HWNDNEXT, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetTopWindow, GetWindow,
        GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, SPI_GETWORKAREA,
        SW_HIDE, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
        SetForegroundWindow, SetWindowPos, ShowWindow, SystemParametersInfoW, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST,
    };

    use super::Remote;

    fn hwnd(r: &Remote) -> windows_sys::Win32::Foundation::HWND {
        r.hwnd as _
    }

    pub(super) fn show(r: &Remote) {
        if r.hwnd == 0 {
            return;
        }
        let h = hwnd(r);
        // SAFETY: the window lives as long as the program; these calls take
        // only its handle.
        let hidden = unsafe { IsWindowVisible(h) == 0 || IsIconic(h) != 0 };
        // A window in view stays where it is; a hidden one is centered when
        // not remembered, or when its place is on no screen any more.
        let center = hidden
            && (super::CENTER.load(Ordering::Relaxed)
                // SAFETY: as above.
                || unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONULL) }.is_null());
        if center {
            // A maximized window is made normal first, or it would keep
            // its maximized state at the centered size.
            // SAFETY: as above.
            if unsafe { IsZoomed(h) } != 0 {
                unsafe { ShowWindow(h, SW_RESTORE) };
            }
            place(h);
        }
        // SAFETY: as above.
        unsafe {
            ShowWindow(
                h,
                if IsIconic(h) != 0 {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            SetForegroundWindow(h);
        }
        // Once shown, the window's invisible borders are known.
        if center {
            place(h);
        }
    }

    pub(super) fn center(r: &Remote) {
        if r.hwnd != 0 {
            place(hwnd(r));
        }
    }

    /// Puts the window's top left corner there; its size stays, or follows
    /// the screen's scaling.
    pub(super) fn move_to(r: &Remote, [x, y]: [i32; 2]) {
        if r.hwnd == 0 {
            return;
        }
        // SAFETY: takes the handle and numbers only.
        unsafe {
            SetWindowPos(
                hwnd(r),
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Puts the window centered on the primary screen's work area
    /// ([`placement::centered`]); the visible frame, without the invisible
    /// resize borders, is what is centered.
    fn place(h: HWND) {
        let mut work = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: writes the work area into `work`, a RECT as the call asks.
        if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut _, 0) }
            == 0
        {
            return;
        }
        let c = placement::centered(Area {
            x: work.left,
            y: work.top,
            width: work.right - work.left,
            height: work.bottom - work.top,
        });
        let [l, t, r, b] = borders(h);
        // SAFETY: takes the handle and numbers only.
        unsafe {
            SetWindowPos(
                h,
                std::ptr::null_mut(),
                c.x - l,
                c.y - t,
                c.width + l + r,
                c.height + t + b,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// The invisible borders around the window's visible frame: left, top,
    /// right, bottom. Zeros while the system does not tell (a window not
    /// shown yet).
    fn borders(h: HWND) -> [i32; 4] {
        let zero = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let (mut outer, mut frame) = (zero, zero);
        // SAFETY: each call writes one RECT into the local given, of the
        // size given.
        let known = unsafe {
            GetWindowRect(h, &mut outer) != 0
                && DwmGetWindowAttribute(
                    h,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    &mut frame as *mut RECT as *mut _,
                    std::mem::size_of::<RECT>() as u32,
                ) == 0
        };
        if !known {
            return [0; 4];
        }
        [
            frame.left - outer.left,
            frame.top - outer.top,
            outer.right - frame.right,
            outer.bottom - frame.bottom,
        ]
        .map(|v| v.clamp(0, 64))
    }

    pub(super) fn hide(r: &Remote) {
        if r.hwnd == 0 {
            return;
        }
        // SAFETY: as in `show`.
        unsafe {
            ShowWindow(hwnd(r), SW_HIDE);
        }
    }

    /// Out of sight, on the screen and the taskbar, though shown.
    pub(super) fn cloak(r: &Remote, on: bool) {
        if r.hwnd == 0 {
            return;
        }
        let on = i32::from(on);
        // SAFETY: reads one BOOL from the local given, of the size given.
        unsafe {
            DwmSetWindowAttribute(
                hwnd(r),
                DWMWA_CLOAK as u32,
                &on as *const i32 as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    pub(super) fn hidden(r: &Remote) -> bool {
        r.hwnd != 0 && !state(r).0
    }

    /// Shown (visible, not minimized), and in front ([`super::in_front`]).
    pub(super) fn state(r: &Remote) -> (bool, bool) {
        if r.hwnd == 0 {
            return (false, false);
        }
        let h = hwnd(r);
        // SAFETY: as in `show`.
        let (shown, foreground) = unsafe {
            (
                IsWindowVisible(h) != 0 && IsIconic(h) == 0,
                GetForegroundWindow(),
            )
        };
        let foreground_is_shell = !foreground.is_null() && super::shell_class(&class(foreground));
        let first = if foreground_is_shell {
            super::first_app_window(z_order())
        } else {
            None
        };
        (
            shown,
            super::in_front(r.hwnd, foreground as isize, foreground_is_shell, first),
        )
    }

    fn class(h: HWND) -> String {
        let mut name = [0u16; 64];
        // SAFETY: the buffer is as long as said.
        let n = unsafe { GetClassNameW(h, name.as_mut_ptr(), name.len() as i32) };
        String::from_utf16_lossy(&name[..n.max(0) as usize])
    }

    /// The top-level windows, top first.
    fn z_order() -> impl Iterator<Item = super::Seen> {
        // SAFETY: walks window handles; a window that ends meanwhile gives
        // a null handle or zeros, which end the walk or are skipped.
        let mut next = unsafe { GetTopWindow(std::ptr::null_mut()) };
        std::iter::from_fn(move || {
            if next.is_null() {
                return None;
            }
            let h = next;
            // SAFETY: takes only a handle; a handle that ended gives null.
            next = unsafe { GetWindow(h, GW_HWNDNEXT) };
            Some(seen(h))
        })
        // A window list changing while it is walked cannot loop for long.
        .take(10_000)
    }

    fn seen(h: HWND) -> super::Seen {
        // SAFETY: takes only a handle.
        let visible = unsafe { IsWindowVisible(h) } != 0;
        let hidden = super::Seen {
            handle: h as isize,
            visible: false,
            minimized: false,
            cloaked: false,
            tool: false,
            topmost: false,
            shell: false,
        };
        // Most top-level windows are hidden: nothing more to read.
        if !visible {
            return hidden;
        }
        let mut cloaked: u32 = 0;
        // SAFETY: reads attributes of the window into the local above.
        let (minimized, ex, got_cloaked) = unsafe {
            (
                IsIconic(h) != 0,
                GetWindowLongPtrW(h, GWL_EXSTYLE) as u32,
                DwmGetWindowAttribute(
                    h,
                    DWMWA_CLOAKED as u32,
                    &mut cloaked as *mut u32 as *mut _,
                    std::mem::size_of::<u32>() as u32,
                ),
            )
        };
        super::Seen {
            visible: true,
            minimized,
            cloaked: got_cloaked == 0 && cloaked != 0,
            tool: ex & WS_EX_TOOLWINDOW != 0,
            topmost: ex & WS_EX_TOPMOST != 0,
            shell: super::shell_class(&class(h)),
            ..hidden
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use eframe::egui::ViewportCommand;

    use super::Remote;

    /// The desktop places the window; the window asks on its first frame.
    pub(super) fn center(_r: &Remote) {}

    pub(super) fn move_to(_r: &Remote, _corner: [i32; 2]) {}

    /// The window process is shown for as long as it runs.
    pub(super) fn show(r: &Remote) {
        r.ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        r.ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    pub(super) fn hidden(_r: &Remote) -> bool {
        false
    }

    /// Ends the window process; the window saves `window.toml` on the way.
    pub(super) fn hide(r: &Remote) {
        r.ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// The window process is shown for as long as it runs.
    pub(super) fn state(r: &Remote) -> (bool, bool) {
        (true, r.ctx.input(|i| i.viewport().focused.unwrap_or(false)))
    }
}

/// The size at which the tray shows its icon.
#[cfg(windows)]
#[allow(unsafe_code)]
fn tray_icon_size() -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    // SAFETY: the call takes a number and gives one back.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    u32::try_from(size).unwrap_or(0).clamp(16, 64)
}

/// The size at which the tray gets its icon; the desktop scales it.
#[cfg(not(windows))]
fn tray_icon_size() -> u32 {
    32
}

/// The tray icon with its menu: Search, Settings, Quit. A left click
/// toggles the window. Each choice calls `on`. Kept for as long as the
/// program runs.
pub struct Tray {
    _icon: tray_icon::TrayIcon,
}

pub fn tray(on: fn(Action)) -> Result<Tray, String> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let search = MenuItem::new("Search", true, None);
    let settings = MenuItem::new("Settings", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[&search, &settings, &quit])
        .map_err(|e| e.to_string())?;
    let ids = [
        (search.id().clone(), Action::Search),
        (settings.id().clone(), Action::Settings),
        (quit.id().clone(), Action::Quit),
    ];
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if let Some((_, a)) = ids.iter().find(|(id, _)| *id == e.id) {
            on(*a);
        }
    })));
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = e
        {
            on(Action::Toggle);
        }
    }));
    let size = tray_icon_size();
    let icon =
        Icon::from_rgba(ui_tray::icon::pixels(size), size, size).map_err(|e| e.to_string())?;
    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_icon(icon)
        .with_tooltip("CenterSearch")
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(Tray { _icon: icon })
}

/// The shortcut that shows or hides the window from any program, kept for
/// as long as the program runs.
pub struct Hotkey {
    #[cfg(windows)]
    manager: global_hotkey::GlobalHotKeyManager,
    /// The shortcut Windows has registered for this program.
    #[cfg(windows)]
    current: Option<(Shortcut, global_hotkey::hotkey::HotKey)>,
}

/// The number Windows reports the registered shortcut's presses under;
/// 0 while none is registered.
#[cfg(windows)]
static HOTKEY_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Makes ready for a shortcut ([`Hotkey::set`]); each press of it calls
/// `on` with [`Action::Toggle`]. `None` when Windows gives no way to
/// register one.
#[cfg(windows)]
pub fn hotkey(on: fn(Action)) -> Option<Hotkey> {
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

    let manager = GlobalHotKeyManager::new().ok()?;
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        let id = HOTKEY_ID.load(Ordering::Relaxed);
        if id != 0 && e.id() == id && e.state() == HotKeyState::Pressed {
            on(Action::Toggle);
        }
    }));
    Some(Hotkey {
        manager,
        current: None,
    })
}

/// Puts `new` in the place of `current`, which is given up only once `new`
/// is registered; `told` hears of the new one in between. `false` when it is
/// refused: `current` stays.
#[cfg(windows)]
fn replace<T: Copy>(
    current: &mut Option<T>,
    new: Option<T>,
    register: impl FnOnce(T) -> bool,
    told: impl FnOnce(Option<T>),
    unregister: impl FnOnce(T),
) -> bool {
    if new.is_some_and(|new| !register(new)) {
        return false;
    }
    told(new);
    if let Some(old) = std::mem::replace(current, new) {
        unregister(old);
    }
    true
}

#[cfg(windows)]
impl Hotkey {
    /// The shortcut that works now.
    pub fn current(&self) -> Option<Shortcut> {
        self.current.map(|(shortcut, _)| shortcut)
    }

    /// Makes `shortcut` the one that works; `None` leaves none. `false`
    /// when Windows refuses it, as it does while another program has it:
    /// the shortcut that worked before still does.
    pub fn set(&mut self, shortcut: Option<Shortcut>) -> bool {
        use global_hotkey::hotkey::{HotKey, Modifiers};

        if self.current() == shortcut {
            return true;
        }
        let new = match shortcut {
            Some(s) => {
                let Some(code) = code_here(s.key) else {
                    return false;
                };
                let mut held = Modifiers::empty();
                held.set(Modifiers::CONTROL, s.ctrl);
                held.set(Modifiers::ALT, s.alt);
                held.set(Modifiers::SHIFT, s.shift);
                Some((s, HotKey::new(Some(held), code)))
            }
            None => None,
        };
        let manager = &self.manager;
        replace(
            &mut self.current,
            new,
            |(_, key)| manager.register(key).is_ok(),
            |new| HOTKEY_ID.store(new.map_or(0, |(_, key)| key.id()), Ordering::Relaxed),
            |(_, old)| {
                let _ = manager.unregister(old);
            },
        )
    }
}

/// The key that types this character on the keyboard in use; `None` when
/// Windows' name for that key is not known.
#[cfg(windows)]
fn code_here(key: &str) -> Option<global_hotkey::hotkey::Code> {
    use global_hotkey::hotkey::Code;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse as win;

    let code = match ui_tray::keyboard::key_here(key) {
        Some(win::VK_OEM_1) => Code::Semicolon,
        Some(win::VK_OEM_2) => Code::Slash,
        Some(win::VK_OEM_3) => Code::Backquote,
        Some(win::VK_OEM_4) => Code::BracketLeft,
        Some(win::VK_OEM_5) => Code::Backslash,
        Some(win::VK_OEM_6) => Code::BracketRight,
        Some(win::VK_OEM_7) => Code::Quote,
        Some(win::VK_OEM_PLUS) => Code::Equal,
        Some(win::VK_OEM_COMMA) => Code::Comma,
        Some(win::VK_OEM_MINUS) => Code::Minus,
        Some(win::VK_OEM_PERIOD) => Code::Period,
        _ if key.len() == 1 && !key.as_bytes()[0].is_ascii_alphanumeric() => return None,
        _ => return key_code(key),
    };
    Some(code)
}

/// Windows' key for one of [`ui_tray::shortcut::KEYS`].
#[cfg(windows)]
fn key_code(key: &str) -> Option<global_hotkey::hotkey::Code> {
    use global_hotkey::hotkey::Code;

    const CODES: [Code; 72] = [
        Code::KeyA,
        Code::KeyB,
        Code::KeyC,
        Code::KeyD,
        Code::KeyE,
        Code::KeyF,
        Code::KeyG,
        Code::KeyH,
        Code::KeyI,
        Code::KeyJ,
        Code::KeyK,
        Code::KeyL,
        Code::KeyM,
        Code::KeyN,
        Code::KeyO,
        Code::KeyP,
        Code::KeyQ,
        Code::KeyR,
        Code::KeyS,
        Code::KeyT,
        Code::KeyU,
        Code::KeyV,
        Code::KeyW,
        Code::KeyX,
        Code::KeyY,
        Code::KeyZ,
        Code::Digit0,
        Code::Digit1,
        Code::Digit2,
        Code::Digit3,
        Code::Digit4,
        Code::Digit5,
        Code::Digit6,
        Code::Digit7,
        Code::Digit8,
        Code::Digit9,
        Code::F1,
        Code::F2,
        Code::F3,
        Code::F4,
        Code::F5,
        Code::F6,
        Code::F7,
        Code::F8,
        Code::F9,
        Code::F10,
        Code::F11,
        Code::F12,
        Code::Space,
        Code::Enter,
        Code::Tab,
        Code::ArrowUp,
        Code::ArrowDown,
        Code::ArrowLeft,
        Code::ArrowRight,
        Code::Home,
        Code::End,
        Code::PageUp,
        Code::PageDown,
        Code::Insert,
        Code::Delete,
        Code::Minus,
        Code::Equal,
        Code::BracketLeft,
        Code::BracketRight,
        Code::Semicolon,
        Code::Quote,
        Code::Comma,
        Code::Period,
        Code::Slash,
        Code::Backslash,
        Code::Backquote,
    ];
    let at = ui_tray::shortcut::KEYS.iter().position(|k| *k == key)?;
    Some(CODES[at])
}

/// Linux: the desktop holds the shortcut, so none is known or set here.
#[cfg(not(windows))]
impl Hotkey {
    pub fn current(&self) -> Option<Shortcut> {
        None
    }

    pub fn set(&mut self, _shortcut: Option<Shortcut>) -> bool {
        false
    }
}

/// Linux: why the hotkey does not work, once the desktop has answered,
/// some time after the start.
#[cfg(not(windows))]
static HOTKEY_NOTE: Mutex<Option<String>> = Mutex::new(None);

#[cfg(not(windows))]
pub fn hotkey_note() -> Option<String> {
    HOTKEY_NOTE.lock().ok().and_then(|n| n.clone())
}

/// Asks the desktop for Ctrl+Alt+S through the GlobalShortcuts portal, on
/// a thread of its own: the desktop may first ask the user. Each press
/// calls `on` with [`Action::Toggle`]. A refusal is kept for
/// [`hotkey_note`].
#[cfg(not(windows))]
pub fn hotkey(on: fn(Action)) -> Result<Hotkey, String> {
    std::thread::Builder::new()
        .name("hotkey".into())
        .spawn(move || {
            let outcome = ashpd::zbus::block_on(portal(on));
            if let (Err(why), Ok(mut note)) = (outcome, HOTKEY_NOTE.lock()) {
                *note = Some(why);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Hotkey {})
}

/// The shortcut's name for the portal.
#[cfg(not(windows))]
const SHORTCUT: &str = "toggle";

/// The shortcut session's name. KDE files the shortcut under it, so it is
/// the same at every start: the key stays with the program.
#[cfg(any(not(windows), test))]
const SESSION: &str = "centersearch";

/// The portal's object path for one of this connection's objects:
/// `sender` (`:1.127`) without its colon, dots made underscores.
#[cfg(any(not(windows), test))]
fn portal_path(kind: &str, sender: &str, token: &str) -> String {
    let sender = sender.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/{kind}/{sender}/{token}")
}

/// Where the portal puts the shortcut session.
#[cfg(any(not(windows), test))]
fn session_path(sender: &str) -> String {
    portal_path("session", sender, SESSION)
}

/// Where the portal answers the call made with `token`.
#[cfg(any(not(windows), test))]
fn request_path(sender: &str, token: &str) -> String {
    portal_path("request", sender, token)
}

/// Whether the portal's list of shortcuts (`a(sa{sv})`) holds [`SHORTCUT`].
#[cfg(not(windows))]
fn lists_shortcut(list: &ashpd::zbus::Variant) -> bool {
    use ashpd::zbus::Variant;

    let Variant::Array(entries) = list else {
        return false;
    };
    entries.inner().iter().any(|entry| {
        matches!(entry, Variant::Structure(s)
            if matches!(s.fields().first(), Some(Variant::Str(id)) if id.as_str() == SHORTCUT))
    })
}

/// Talks to the GlobalShortcuts portal itself, with the fixed session name
/// [`SESSION`]: ashpd names each session at random, and KDE files a
/// shortcut under its session's name.
#[cfg(not(windows))]
async fn portal(on: fn(Action)) -> Result<(), String> {
    use std::collections::HashMap;

    use ashpd::zbus::{
        self, Connection, MatchRule, MessageStream, ObjectPath, OwnedObjectPath, Variant,
    };
    use futures_util::StreamExt;

    let failed = |e: zbus::Error| {
        format!(
            "Ctrl+Alt+S could not be set up: {e}. Set a shortcut in your desktop's keyboard settings."
        )
    };
    let refused = |what: &str| {
        format!(
            "Ctrl+Alt+S could not be set up: the desktop refused {what}. Set a shortcut in your desktop's keyboard settings."
        )
    };
    let ended = "Ctrl+Alt+S could not be set up: the desktop ended the connection. Set a shortcut in your desktop's keyboard settings.";
    let elsewhere = "Ctrl+Alt+S could not be set up: the desktop gave an unexpected answer. Set a shortcut in your desktop's keyboard settings.";
    let connection = Connection::session().await.map_err(failed)?;
    let sender = connection
        .unique_name()
        .map(|n| n.to_string())
        .ok_or("Ctrl+Alt+S could not be set up: the desktop gave no answer. Set a shortcut in your desktop's keyboard settings.")?;
    let portal = zbus::Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.GlobalShortcuts",
    )
    .await
    .map_err(failed)?;

    // Each call is answered by the portal's Response signal on its request
    // path, listened to before the call so the answer cannot be missed.
    let listen = async |token: &str| -> Result<MessageStream, String> {
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.portal.Desktop")
            .interface("org.freedesktop.portal.Request")
            .member("Response")
            .path(request_path(&sender, token))
            .build()
            .map_err(failed)?;
        MessageStream::for_match_rule(rule, &connection, None)
            .await
            .map_err(failed)
    };
    // The call's reply names the request path; the answer is listened for
    // on the path made from the token, so the two must be the same.
    let asked = |reply: zbus::Message, token: &str| -> Result<(), String> {
        let path: OwnedObjectPath = reply.body().deserialize().map_err(failed)?;
        if path.as_str() == request_path(&sender, token) {
            Ok(())
        } else {
            Err(elsewhere.into())
        }
    };
    type Results = HashMap<String, zbus::OwnedVariant>;
    let granted = async |mut answer: MessageStream, what: &str| -> Result<Results, String> {
        let reply = answer.next().await.ok_or(ended)?.map_err(failed)?;
        let (code, results): (u32, Results) = reply.body().deserialize().map_err(failed)?;
        if code == 0 {
            Ok(results)
        } else {
            Err(refused(what))
        }
    };

    let session_path = session_path(&sender);
    let answer = listen("centersearch_create").await?;
    let options = HashMap::from([
        ("handle_token", Variant::from("centersearch_create")),
        ("session_handle_token", Variant::from(SESSION)),
    ]);
    let reply = portal
        .call_method("CreateSession", &(options,))
        .await
        .map_err(failed)?;
    asked(reply, "centersearch_create")?;
    let results = granted(answer, "the shortcut session").await?;
    let made = results
        .get("session_handle")
        .and_then(|v| String::try_from(v.clone()).ok());
    if made.as_deref() != Some(session_path.as_str()) {
        return Err(elsewhere.into());
    }

    let session = ObjectPath::try_from(session_path.as_str()).map_err(failed)?;
    // KDE opens System Settings at each BindShortcuts, in front of the
    // window: the shortcut is bound only when the desktop does not list it.
    // A list the desktop does not give counts as not listing it.
    let answer = listen("centersearch_list").await?;
    let options = HashMap::from([("handle_token", Variant::from("centersearch_list"))]);
    let asked_list = portal
        .call_method("ListShortcuts", &(&session, options))
        .await
        .map_err(failed)
        .and_then(|reply| asked(reply, "centersearch_list"));
    let listed = match asked_list {
        Ok(()) => granted(answer, "the shortcut list").await.ok(),
        Err(_) => None,
    };
    let held = listed
        .as_ref()
        .and_then(|l| l.get("shortcuts"))
        .is_some_and(|l| lists_shortcut(l));
    if !held {
        let shortcut = HashMap::from([
            (
                "description",
                Variant::from("Show or hide the CenterSearch window"),
            ),
            ("preferred_trigger", Variant::from("CTRL+ALT+s")),
        ]);
        let answer = listen("centersearch_bind").await?;
        let options = HashMap::from([("handle_token", Variant::from("centersearch_bind"))]);
        let reply = portal
            .call_method(
                "BindShortcuts",
                &(&session, vec![(SHORTCUT, shortcut)], "", options),
            )
            .await
            .map_err(failed)?;
        asked(reply, "centersearch_bind")?;
        granted(answer, "Ctrl+Alt+S").await?;
    }

    let mut activated = portal.receive_signal("Activated").await.map_err(failed)?;
    while let Some(message) = activated.next().await {
        let body = message.body();
        let pressed: Result<(ObjectPath, &str, u64, HashMap<String, zbus::OwnedVariant>), _> =
            body.deserialize();
        if let Ok((path, id, _, _)) = pressed
            && path.as_str() == session_path
            && id == SHORTCUT
        {
            on(Action::Toggle);
        }
    }
    Err(
        "Ctrl+Alt+S stopped working: the desktop ended the connection. Start CenterSearch again."
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[cfg(windows)]
    #[test]
    fn the_old_shortcut_is_given_up_only_once_the_new_one_is_registered() {
        let set = |mut current: Option<u8>, new: Option<u8>, takes: bool| {
            let steps = std::cell::RefCell::new(Vec::new());
            let step = |what: String| steps.borrow_mut().push(what);
            let register = |n: u8| {
                step(format!("register {n}"));
                takes
            };
            let told = |new: Option<u8>| step(format!("told {new:?}"));
            let unregister = |old: u8| step(format!("unregister {old}"));
            let done = replace(&mut current, new, register, told, unregister);
            (done, current, steps.into_inner().join(", "))
        };
        let steps = "register 2, told Some(2), unregister 1".to_owned();
        assert_eq!(set(Some(1), Some(2), true), (true, Some(2), steps));
        let refused = "register 2".to_owned();
        assert_eq!(set(Some(1), Some(2), false), (false, Some(1), refused));
        let first = "register 2, told Some(2)".to_owned();
        assert_eq!(set(None, Some(2), true), (true, Some(2), first));
        let cleared = "told None, unregister 1".to_owned();
        assert_eq!(set(Some(1), None, true), (true, None, cleared));
    }

    #[test]
    fn shortcut_session_keeps_its_name() {
        // KDE files the shortcut under the session's name; the name is the
        // same at every start, so Ctrl+Alt+S stays with one entry.
        assert_eq!(SESSION, "centersearch");
        assert_eq!(
            session_path(":1.127"),
            "/org/freedesktop/portal/desktop/session/1_127/centersearch"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn listed_shortcut_is_found() {
        use std::collections::HashMap;

        use ashpd::zbus::Variant;

        let entry = |id: &str| (id.to_string(), HashMap::<String, Variant>::new());
        let listed = Variant::from(vec![entry("other"), entry(SHORTCUT)]);
        assert!(lists_shortcut(&listed));
        assert!(!lists_shortcut(&Variant::from(vec![entry("other")])));
        assert!(!lists_shortcut(&Variant::from(SHORTCUT)));
    }

    #[cfg(windows)]
    #[test]
    fn each_key_on_offer_has_its_own_windows_key() {
        use global_hotkey::hotkey::Code;

        for (key, code) in [
            ("A", Code::KeyA),
            ("S", Code::KeyS),
            ("Z", Code::KeyZ),
            ("0", Code::Digit0),
            ("9", Code::Digit9),
            ("F1", Code::F1),
            ("F12", Code::F12),
            ("Space", Code::Space),
            ("Enter", Code::Enter),
            ("Tab", Code::Tab),
            ("Up", Code::ArrowUp),
            ("Down", Code::ArrowDown),
            ("Left", Code::ArrowLeft),
            ("Right", Code::ArrowRight),
            ("Home", Code::Home),
            ("End", Code::End),
            ("Page Up", Code::PageUp),
            ("Page Down", Code::PageDown),
            ("Insert", Code::Insert),
            ("Delete", Code::Delete),
            ("-", Code::Minus),
            ("=", Code::Equal),
            ("[", Code::BracketLeft),
            ("]", Code::BracketRight),
            (";", Code::Semicolon),
            ("'", Code::Quote),
            (",", Code::Comma),
            (".", Code::Period),
            ("/", Code::Slash),
            ("\\", Code::Backslash),
            ("`", Code::Backquote),
        ] {
            assert_eq!(key_code(key), Some(code), "{key}");
        }
        assert_eq!(key_code("Escape"), None);
        let all: std::collections::HashSet<_> = ui_tray::shortcut::KEYS
            .iter()
            .map(|k| key_code(k).unwrap())
            .collect();
        assert_eq!(all.len(), ui_tray::shortcut::KEYS.len());
    }

    #[test]
    fn request_path_follows_the_portal_rule() {
        assert_eq!(
            request_path(":1.127", "centersearch_bind"),
            "/org/freedesktop/portal/desktop/request/1_127/centersearch_bind"
        );
    }

    #[test]
    fn the_window_stays_hidden_only_with_an_icon_to_open_it_from() {
        assert!(stays_hidden(true, true));
        assert!(!stays_hidden(true, false), "no icon");
        assert!(!stays_hidden(false, true), "opened from the menu");
    }

    #[test]
    fn toggle_hides_a_window_in_front() {
        assert!(toggle_hides(true, true, None));
    }

    #[test]
    fn toggle_hides_a_window_that_just_lost_activation() {
        // Clicking the tray icon activates the taskbar first.
        assert!(toggle_hides(true, false, Some(Duration::from_millis(100))));
    }

    #[test]
    fn toggle_shows_a_window_left_long_ago() {
        assert!(!toggle_hides(true, false, Some(Duration::from_secs(2))));
        assert!(!toggle_hides(true, false, None));
    }

    fn app(h: isize) -> Seen {
        Seen {
            handle: h,
            visible: true,
            minimized: false,
            cloaked: false,
            tool: false,
            topmost: false,
            shell: false,
        }
    }

    #[test]
    fn the_taskbar_and_its_overflow_area_are_shell_windows() {
        for class in [
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "NotifyIconOverflowWindow",
            "TopLevelWindowForOverflowXamlIsland",
        ] {
            assert!(shell_class(class), "{class}");
        }
        assert!(!shell_class("MozillaWindowClass"));
        assert!(!shell_class(""));
    }

    #[test]
    fn the_first_app_window_skips_what_is_not_an_app_window() {
        let windows = [
            Seen {
                shell: true,
                topmost: true,
                ..app(1)
            },
            Seen {
                visible: false,
                ..app(2)
            },
            Seen {
                cloaked: true,
                ..app(3)
            },
            Seen {
                tool: true,
                ..app(4)
            },
            Seen {
                topmost: true,
                ..app(5)
            },
            Seen {
                minimized: true,
                ..app(6)
            },
            app(7),
            app(8),
        ];
        assert_eq!(first_app_window(windows), Some(7));
        assert_eq!(
            first_app_window([Seen {
                shell: true,
                ..app(1)
            }]),
            None
        );
    }

    #[test]
    fn in_front_when_active() {
        assert!(in_front(10, 10, false, None));
    }

    #[test]
    fn in_front_when_the_taskbar_is_active_and_the_window_is_first() {
        // Opening the overflow area activates it before the icon is clicked.
        assert!(in_front(10, 99, true, Some(10)));
    }

    #[test]
    fn not_in_front_when_the_taskbar_is_active_and_another_window_is_first() {
        assert!(!in_front(10, 99, true, Some(20)));
        assert!(!in_front(10, 99, true, None));
    }

    #[test]
    fn not_in_front_when_another_program_is_active() {
        assert!(!in_front(10, 20, false, Some(10)));
    }

    #[test]
    fn toggle_shows_a_hidden_or_minimized_window() {
        assert!(!toggle_hides(false, true, None));
        assert!(!toggle_hides(
            false,
            false,
            Some(Duration::from_millis(100))
        ));
    }
}
