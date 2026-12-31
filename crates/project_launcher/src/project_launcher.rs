//! Shows locally running web projects in a window of their own or in workspace
//! tabs, and traces what they show back to source code. Only macOS can embed web views for now.

#[cfg(target_os = "macos")]
mod address_bar;
#[cfg(target_os = "macos")]
mod api_docs;
#[cfg(target_os = "macos")]
mod config;
#[cfg(target_os = "macos")]
mod control;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod launcher;
#[cfg(target_os = "macos")]
mod location;
#[cfg(target_os = "macos")]
mod preview_item;
#[cfg(target_os = "macos")]
mod request_sources;

mod resources;
#[cfg(target_os = "macos")]
mod tool_window;
#[cfg(target_os = "macos")]
mod web_view;

use gpui::App;

#[cfg(target_os = "macos")]
gpui::actions!(
    project_launcher,
    [
        /// Shows the window of the project launcher, or hides it when it is in front.
        OpenLauncher,
        /// Hides the window of the project launcher. Its pages and services keep running.
        HideToolWindow,
        /// Makes the window of the project launcher cover the screen, or gives it back its size.
        ToggleToolWindowFullScreen,
        /// Reloads the page shown in the project preview.
        ReloadPreview,
        /// Picks an element in the project preview to look at it in the debug panel.
        PickElement,
        /// Shows or hides the debug panel of the project preview.
        ToggleDebugPanel,
        /// Closes what is open over the project preview, or stops picking.
        Dismiss,
    ]
);

/// Opens a preview by its position in the configuration, starting its services
/// first.
#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = project_launcher)]
pub struct OpenPreview(pub usize);

#[cfg(target_os = "macos")]
pub fn init(cx: &mut App) {
    control::init(cx);
    cx.observe_new(|workspace: &mut workspace::Workspace, _, _| {
        workspace.register_action(|workspace, _: &OpenLauncher, window, cx| {
            tool_window::ToolWindow::open(workspace, None, window, cx);
        });
        workspace.register_action(|workspace, OpenPreview(index), window, cx| {
            if !preview_item::ProjectPreview::activate(workspace, *index, window, cx) {
                tool_window::ToolWindow::open(workspace, Some(*index), window, cx);
            }
        });
    })
    .detach();
}

#[cfg(not(target_os = "macos"))]
pub fn init(_: &mut App) {}
