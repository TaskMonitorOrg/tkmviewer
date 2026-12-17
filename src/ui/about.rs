// SPDX-License-Identifier: GPL-3.0-or-later

//! The About window: application name, version, purpose, license and links.
//!
//! It opens from the macOS application menu ("About TkmViewer", see
//! `menu`, macOS only) and from the settings window on every platform.

use egui::{RichText, Ui};

use super::widgets::color;
use crate::proto::SCHEMA_VERSION;

/// Project home, where the source, issues and releases are.
const PROJECT_URL: &str = "https://github.com/TaskMonitorOrg/tkmviewer";
/// TaskMonitor, the on-device collector this viewer talks to.
const TASKMONITOR_URL: &str = "https://github.com/TaskMonitorOrg";
/// Full text of the license.
const LICENSE_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";

/// Draws the About window's contents.
///
/// # Arguments
/// * `ui` - Inside the modal.
/// * `icon` - The application icon texture, drawn at the top.
pub fn show(ui: &mut Ui, icon: &egui::TextureHandle) {
    ui.vertical_centered(|ui| {
        ui.add(egui::Image::new(icon).fit_to_exact_size(egui::vec2(96.0, 96.0)));
        ui.add_space(6.0);
        ui.label(RichText::new("TkmViewer").size(22.0).strong());
        ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(color::dim()));
        ui.add_space(8.0);
        ui.label(env!("CARGO_PKG_DESCRIPTION"));
        ui.add_space(8.0);
    });
    egui::Grid::new("about_grid").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
        let dim = |t: &str| RichText::new(t.to_owned()).color(color::dim());
        ui.label(dim("Protocol"));
        ui.label(format!("LibTaskMonitor {SCHEMA_VERSION}"));
        ui.end_row();
        ui.label(dim("Database"));
        ui.label("TkmReader schema (SQLite)");
        ui.end_row();
        ui.label(dim("Platform"));
        ui.label(format!("{} {}", std::env::consts::OS, std::env::consts::ARCH));
        ui.end_row();
        ui.label(dim("Application id"));
        ui.label(RichText::new(super::platform::APP_ID).monospace());
        ui.end_row();
        ui.label(dim("Project"));
        ui.hyperlink_to("github.com/TaskMonitorOrg/tkmviewer", PROJECT_URL);
        ui.end_row();
        ui.label(dim("TaskMonitor"));
        ui.hyperlink_to("github.com/TaskMonitorOrg", TASKMONITOR_URL);
        ui.end_row();
    });
    ui.add_space(10.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("Free software under the GNU General Public License, version 3 or later.").small());
        ui.horizontal(|ui| {
            ui.label(RichText::new("It comes with no warranty;").small().color(color::dim()));
            ui.hyperlink_to(RichText::new("see the license").small(), LICENSE_URL);
            ui.label(RichText::new("for details.").small().color(color::dim()));
        });
    });
}

/// macOS application menu: the "About" item that winit adds opens the
/// standard About panel, which has nothing to show for this app. `install`
/// points it at the app's own About window instead.
#[cfg(target_os = "macos")]
pub mod menu {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::NSString;

    /// Set by the menu item, taken by [`take_request`].
    static REQUESTED: AtomicBool = AtomicBool::new(false);
    /// Repainted when the menu item is chosen, so the window opens at once.
    static CTX: OnceLock<egui::Context> = OnceLock::new();

    define_class!(
        /// Target of the About menu item.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "TkmViewerAboutTarget"]
        struct AboutTarget;

        impl AboutTarget {
            /// Action of the About menu item.
            #[unsafe(method(showAbout:))]
            fn show_about(&self, _sender: Option<&AnyObject>) {
                REQUESTED.store(true, Ordering::Relaxed);
                if let Some(ctx) = CTX.get() {
                    ctx.request_repaint();
                }
            }
        }
    );

    impl AboutTarget {
        /// A new target.
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            unsafe { msg_send![Self::alloc(mtm), init] }
        }
    }

    /// Points the About item of the application menu at the app's About
    /// window and names it "About TkmViewer".
    ///
    /// # Arguments
    /// * `ctx` - Repainted when the item is chosen.
    ///
    /// # Returns
    /// True once done; false while the menu is not there yet (call again on
    /// a later frame) or when not on the main thread.
    pub fn install(ctx: &egui::Context) -> bool {
        let Some(mtm) = MainThreadMarker::new() else { return false };
        let app = NSApplication::sharedApplication(mtm);
        let Some(main) = app.mainMenu() else { return false };
        let Some(app_menu) = main.itemAtIndex(0).and_then(|i| i.submenu()) else { return false };
        let about = (0..app_menu.numberOfItems())
            .filter_map(|k| app_menu.itemAtIndex(k))
            .find(|i| i.action() == Some(sel!(orderFrontStandardAboutPanel:)));
        let Some(item) = about else { return false };
        let _ = CTX.set(ctx.clone());
        // Menu items hold their target weakly; the target lives as long as
        // the app.
        let target = Box::leak(Box::new(AboutTarget::new(mtm)));
        unsafe { item.setTarget(Some(&***target)) };
        unsafe { item.setAction(Some(sel!(showAbout:))) };
        item.setTitle(&NSString::from_str("About TkmViewer"));
        true
    }

    /// True once after the About menu item was chosen.
    pub fn take_request() -> bool {
        REQUESTED.swap(false, Ordering::Relaxed)
    }
}
