//! The system's dark or light setting and accent color, for the Theme and
//! Accent choice System (Settings > General).
//!
//! Windows: the colorization color, read when asked. Linux: the Settings
//! portal, read on a thread of its own and followed while the window runs;
//! the window never waits for it.

use eframe::egui::{self, Color32};

/// Whether the system's setting is dark: the desktop's word where it gave
/// one, else what the window system tells egui; light when neither tells.
pub fn dark(ctx: &egui::Context) -> bool {
    imp::dark()
        .or_else(|| ctx.system_theme().map(|t| t == egui::Theme::Dark))
        .unwrap_or(false)
}

/// The system's accent color, if it gives one.
pub fn accent() -> Option<Color32> {
    imp::accent()
}

/// Starts following the system's look; `ctx` redraws when it changes.
pub fn follow(ctx: egui::Context) {
    imp::follow(ctx);
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use eframe::egui::{self, Color32};
    use windows_sys::Win32::Graphics::Dwm::DwmGetColorizationColor;

    pub(super) fn dark() -> Option<bool> {
        None
    }

    pub(super) fn accent() -> Option<Color32> {
        let (mut argb, mut opaque) = (0u32, 0i32);
        // SAFETY: writes two numbers into the locals given.
        let read = unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) } == 0;
        read.then(|| ui_tray::appearance::from_argb(argb))
    }

    /// The color is read each frame; nothing to follow.
    pub(super) fn follow(_ctx: egui::Context) {}
}

#[cfg(not(windows))]
mod imp {
    use std::sync::Mutex;

    use ashpd::desktop::settings::{ColorScheme, Settings};
    use eframe::egui::{self, Color32};
    use futures_util::StreamExt;

    /// What the portal said: dark, and the accent color.
    static SEEN: Mutex<(Option<bool>, Option<Color32>)> = Mutex::new((None, None));

    pub(super) fn dark() -> Option<bool> {
        SEEN.lock().ok().and_then(|s| s.0)
    }

    pub(super) fn accent() -> Option<Color32> {
        SEEN.lock().ok().and_then(|s| s.1)
    }

    pub(super) fn follow(ctx: egui::Context) {
        // Without the portal the window keeps egui's word and Blue.
        let _ = std::thread::Builder::new()
            .name("system look".into())
            .spawn(move || {
                let _ = ashpd::zbus::block_on(watch(ctx));
            });
    }

    fn scheme_dark(s: ColorScheme) -> Option<bool> {
        match s {
            ColorScheme::PreferDark => Some(true),
            ColorScheme::PreferLight => Some(false),
            ColorScheme::NoPreference => None,
        }
    }

    fn color(c: ashpd::desktop::Color) -> Option<Color32> {
        ui_tray::appearance::from_portal(c.red(), c.green(), c.blue())
    }

    fn store(ctx: &egui::Context, update: impl FnOnce(&mut (Option<bool>, Option<Color32>))) {
        if let Ok(mut s) = SEEN.lock() {
            update(&mut s);
        }
        ctx.request_repaint();
    }

    enum Change {
        Dark(Option<bool>),
        Accent(Option<Color32>),
    }

    async fn watch(ctx: egui::Context) -> ashpd::Result<()> {
        let settings = Settings::new().await?;
        let dark = settings.color_scheme().await.ok().and_then(scheme_dark);
        let accent = settings.accent_color().await.ok().and_then(color);
        store(&ctx, |s| *s = (dark, accent));
        let schemes = settings
            .receive_color_scheme_changed()
            .await?
            .map(|s| Change::Dark(scheme_dark(s)));
        let accents = settings
            .receive_accent_color_changed()
            .await?
            .map(|c| Change::Accent(color(c)));
        let mut changes = futures_util::stream::select(schemes, accents);
        while let Some(c) = changes.next().await {
            store(&ctx, |s| match c {
                Change::Dark(d) => s.0 = d,
                Change::Accent(a) => s.1 = a,
            });
        }
        Ok(())
    }
}
