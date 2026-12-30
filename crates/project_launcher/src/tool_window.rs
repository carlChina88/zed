use crate::{
    HideToolWindow, OpenLauncher, OpenPreview, ToggleToolWindowFullScreen,
    config::{LauncherConfig, PreviewGroup},
    launcher::{LauncherEvent, ProjectLauncher},
    preview_item::{PanelLayout, PreviewEvent, ProjectPreview},
};
use anyhow::{Context as _, Result};
use db::kvp::KeyValueStore;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, DisplayId, Entity, FocusHandle, Focusable, Global,
    MouseButton, PlatformDisplay, Render, Subscription, Task, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowHandle, WindowOptions, point, prelude::*, size,
};
use i18n::t;
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{
    NSApplication, NSApplicationPresentationOptions, NSScreen, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSNumber, NSPoint, NSRect, NSSize, NSString};
use raw_window_handle::RawWindowHandle;
use serde::{Deserialize, Serialize};
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

const HEADER_HEIGHT: f32 = 36.;
const TRAFFIC_LIGHT_PADDING: f32 = 78.;
const MIN_WIDTH: f32 = 640.;
const MIN_HEIGHT: f32 = 400.;
/// The part of the screen that a window takes before it was ever resized.
const DEFAULT_SHARE: f64 = 0.85;
const SAVE_DELAY: Duration = Duration::from_millis(400);

/// How the window was left on one display.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
struct Placement {
    covers_screen: bool,
    /// Left, top, width and height, from the top left of the display.
    bounds: Option<[f32; 4]>,
    panel: PanelLayout,
    /// The first project of the preview that was shown last.
    last_preview: Option<String>,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            covers_screen: true,
            bounds: None,
            panel: PanelLayout::default(),
            last_preview: None,
        }
    }
}

/// The Zed window that the tool window was last called from.
#[derive(Clone)]
struct ProjectWindow {
    workspace: WeakEntity<Workspace>,
    window: AnyWindowHandle,
    display: Option<String>,
}

#[derive(Default)]
struct ToolWindowState {
    window: Option<WindowHandle<ToolWindow>>,
    is_opening: bool,
}

impl Global for ToolWindowState {}

struct OpenedPreview {
    preview: Entity<ProjectPreview>,
    _subscriptions: [Subscription; 2],
}

/// Shows the launcher and the previews above Zed. It is hidden rather than
/// closed, so that the pages stay as they are.
pub struct ToolWindow {
    project_window: ProjectWindow,
    launcher: Entity<ProjectLauncher>,
    previews: Vec<OpenedPreview>,
    /// The preview that is shown, or none for the launcher.
    active: Option<Entity<ProjectPreview>>,
    native_window: Option<NativeWindow>,
    is_shown: bool,
    /// The display that `placement` belongs to.
    display: Option<String>,
    placement: Placement,
    is_moving: bool,
    focus_handle: FocusHandle,
    save: Task<()>,
    _subscriptions: [Subscription; 4],
}

impl ToolWindow {
    pub fn open(
        workspace: &mut Workspace,
        preview: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let project_window = ProjectWindow {
            workspace: workspace.weak_handle(),
            window: window.window_handle(),
            display: window
                .display(cx)
                .and_then(|display| display_key(&*display)),
        };
        let state = cx.default_global::<ToolWindowState>();
        if state.is_opening {
            return;
        }
        if let Some(existing) = state.window {
            let shown = existing.update(cx, |this, window, cx| {
                this.set_project_window(project_window.clone(), cx);
                this.show(window, cx);
                if let Some(index) = preview {
                    this.select(index, window, cx);
                }
            });
            if shown.is_ok() {
                return;
            }
        }

        cx.global_mut::<ToolWindowState>().is_opening = true;
        let display = target_display(&project_window, cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(t("Project Launcher").into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(11.))),
            }),
            window_bounds: Some(WindowBounds::centered(
                display.as_ref().map(|display| display.id()),
                size(px(1200.), px(800.)),
                cx,
            )),
            display_id: display.map(|display| display.id()),
            // It is placed first, so that it does not appear twice.
            focus: false,
            show: false,
            app_owns_titlebar_drag: true,
            window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
            window_background: cx.theme().window_background_appearance(),
            ..Default::default()
        };
        let opened = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Self::new(project_window, window, cx))
        });
        cx.spawn(async move |_, cx| {
            let opened = opened.await;
            cx.update(|cx| {
                let state = cx.global_mut::<ToolWindowState>();
                state.is_opening = false;
                state.window = opened.as_ref().ok().copied();
            });
            opened?.update(cx, |this, window, cx| {
                this.show(window, cx);
                if let Some(index) = preview {
                    this.select(index, window, cx);
                } else if let Some(project_id) = this.placement.last_preview.clone() {
                    this.launcher.update(cx, |launcher, cx| {
                        launcher.resume(project_id, window, cx);
                    });
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn new(project_window: ProjectWindow, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let launcher = cx.new(|cx| ProjectLauncher::new(window, cx));
        let subscriptions = [
            cx.observe(&launcher, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &launcher,
                window,
                |this, _, event, window, cx| match event {
                    LauncherEvent::OpenPreview { config, group } => {
                        this.open_preview(config.clone(), group.clone(), window, cx);
                    }
                },
            ),
            cx.observe_window_bounds(window, |this, window, cx| this.schedule_save(window, cx)),
            cx.on_window_closed(|cx, closed| {
                Self::close_with_project_window(closed, cx);
            }),
        ];
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.hide(window, cx)).is_err()
        });
        Self {
            project_window,
            launcher,
            previews: Vec::new(),
            active: None,
            native_window: NativeWindow::of(window).log_err(),
            is_shown: false,
            display: None,
            placement: Placement::default(),
            is_moving: false,
            focus_handle: cx.focus_handle(),
            save: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    /// Without the project there is nowhere to open source code, and a hidden
    /// window would keep Zed running.
    fn close_with_project_window(closed: gpui::WindowId, cx: &mut App) {
        let Some(tool_window) = cx.default_global::<ToolWindowState>().window else {
            return;
        };
        cx.spawn(async move |cx| {
            let native_window = tool_window.update(cx, |this, _, _| {
                (this.project_window.window.window_id() == closed)
                    .then(|| this.native_window.clone())
            });
            // The window may be the one that closed.
            let Some(native_window) = native_window.ok().flatten() else {
                return;
            };
            if let Some(native_window) = native_window {
                native_window.hide();
            }
            cx.update(|cx| cx.global_mut::<ToolWindowState>().window = None);
            tool_window
                .update(cx, |_, window, _| window.remove_window())
                .log_err();
        })
        .detach();
    }

    fn set_project_window(&mut self, project_window: ProjectWindow, cx: &mut Context<Self>) {
        for opened in &self.previews {
            opened.preview.update(cx, |preview, _| {
                preview.set_workspace(project_window.workspace.clone(), project_window.window);
            });
        }
        self.project_window = project_window;
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_shown {
            window.activate_window();
            return;
        }
        let Some(display) = target_display(&self.project_window, cx) else {
            window.activate_window();
            return;
        };
        self.is_shown = true;
        self.use_display(display_key(&*display), cx);
        self.set_active_visible(true, window, cx);
        self.place(display.id(), window, cx);
    }

    /// Goes back to Zed. Nothing stops, and the pages stay loaded for a while.
    fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_shown {
            return;
        }
        self.save_placement(window, cx);
        self.is_shown = false;
        self.set_active_visible(false, window, cx);
        let native_window = self.native_window.clone();
        let project_window = self.project_window.window;
        cx.spawn(async move |_, cx| {
            if let Some(native_window) = native_window {
                native_window.hide();
            }
            project_window
                .update(cx, |_, window, _| window.activate_window())
                .log_err();
        })
        .detach();
    }

    /// Moving a window calls back into the app, so it can't happen while the
    /// app is being updated.
    fn place(&self, display: DisplayId, window: &mut Window, cx: &mut Context<Self>) {
        let native_window = self.native_window.clone();
        let covers_screen = self.placement.covers_screen;
        let bounds = self.placement.bounds;
        cx.spawn_in(window, async move |this, cx| {
            if let Some(native_window) = native_window {
                native_window.show(display, covers_screen, bounds);
            }
            this.update_in(cx, |this, window, cx| {
                this.focus_active(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_placement(window, cx);
        self.placement.covers_screen = !self.placement.covers_screen;
        if let Some(display) = window.display(cx) {
            self.place(display.id(), window, cx);
        }
        self.schedule_save(window, cx);
        cx.notify();
    }

    fn use_display(&mut self, display: Option<String>, cx: &mut Context<Self>) {
        if self.display == display {
            return;
        }
        self.placement = display
            .as_ref()
            .and_then(|display| read_placement(display, cx).log_err().flatten())
            .unwrap_or_default();
        self.display = display;
        self.apply_panel_layout(cx);
    }

    fn apply_panel_layout(&self, cx: &mut Context<Self>) {
        for opened in &self.previews {
            opened.preview.update(cx, |preview, cx| {
                preview.set_layout(self.placement.panel, cx);
            });
        }
    }

    fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update_in(cx, |this, window, cx| this.save_placement(window, cx))
                .ok();
        });
    }

    fn save_placement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_shown {
            return;
        }
        let Some(display) = window.display(cx) else {
            return;
        };
        let Some(key) = display_key(&*display) else {
            return;
        };
        if self.display.as_ref() != Some(&key) {
            // It was dragged here, so it keeps its size but takes the panels
            // of this display.
            let covers_screen = self.placement.covers_screen;
            self.use_display(Some(key.clone()), cx);
            self.placement.covers_screen = covers_screen;
        }
        let bounds = window.bounds();
        if !self.placement.covers_screen {
            self.placement.bounds = Some([
                bounds.origin.x.as_f32(),
                bounds.origin.y.as_f32(),
                bounds.size.width.as_f32(),
                bounds.size.height.as_f32(),
            ]);
        } else if bounds.size != display.bounds().size {
            // The display has another resolution now.
            self.place(display.id(), window, cx);
        }
        let Some(placement) = serde_json::to_string(&self.placement).log_err() else {
            return;
        };
        let store = KeyValueStore::global(cx);
        let project_display = self.project_window.display.clone();
        cx.background_spawn(async move {
            store.write_kvp(placement_key(&key), placement).await?;
            if let Some(project_display) = project_display {
                store.write_kvp(target_key(&project_display), key).await?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn set_active_visible(
        &mut self,
        is_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.active {
            Some(preview) => preview.update(cx, |preview, cx| {
                preview.set_hidden(!is_visible, window, cx);
            }),
            None => self.launcher.update(cx, |launcher, cx| {
                launcher.set_list_visible(is_visible, cx);
            }),
        }
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus_handle = match &self.active {
            Some(preview) => preview.focus_handle(cx),
            None => self.launcher.focus_handle(cx),
        };
        if !focus_handle.contains_focused(window, cx) {
            window.focus(&focus_handle, cx);
        }
    }

    fn activate(
        &mut self,
        preview: Option<Entity<ProjectPreview>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active != preview {
            self.set_active_visible(false, window, cx);
            self.active = preview;
            self.set_active_visible(self.is_shown, window, cx);
        }
        self.placement.last_preview = self.active.as_ref().and_then(|preview| {
            let (_, group) = preview.read(cx).group();
            group.projects.first().map(|project| project.id.clone())
        });
        self.schedule_save(window, cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    fn opened_preview(&self, group: &PreviewGroup, cx: &App) -> Option<Entity<ProjectPreview>> {
        self.previews
            .iter()
            .map(|opened| &opened.preview)
            .find(|preview| preview.read(cx).shows(group))
            .cloned()
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let opened = self
            .launcher
            .read(cx)
            .config()
            .and_then(|config| config.preview_groups().into_iter().nth(index))
            .and_then(|group| self.opened_preview(&group, cx));
        if let Some(preview) = opened {
            preview.update(cx, |preview, cx| preview.retry_broken_pages(cx));
            self.activate(Some(preview), window, cx);
        } else {
            self.activate(None, window, cx);
            self.launcher.update(cx, |launcher, cx| {
                launcher.open_group(index, window, cx);
            });
        }
    }

    fn open_preview(
        &mut self,
        config: Arc<LauncherConfig>,
        group: PreviewGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(preview) = self.opened_preview(&group, cx) {
            preview.update(cx, |preview, cx| preview.retry_broken_pages(cx));
            self.activate(Some(preview), window, cx);
            return;
        }
        let ProjectWindow {
            workspace,
            window: project_window,
            ..
        } = self.project_window.clone();
        project_window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    ProjectPreview::close_tab(workspace, &group, window, cx);
                })
            })
            .flatten()
            .log_err();
        let preview = cx.new(|cx| {
            ProjectPreview::new(
                workspace,
                project_window,
                config,
                group,
                self.placement.panel,
                window,
                cx,
            )
        });
        let subscriptions = [
            cx.observe(&preview, |_, _, cx| cx.notify()),
            cx.subscribe_in(&preview, window, Self::handle_preview_event),
        ];
        self.previews.push(OpenedPreview {
            preview: preview.clone(),
            _subscriptions: subscriptions,
        });
        self.activate(Some(preview), window, cx);
        if !self.is_shown {
            self.set_active_visible(false, window, cx);
        }
    }

    fn handle_preview_event(
        &mut self,
        preview: &Entity<ProjectPreview>,
        event: &PreviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PreviewEvent::LayoutChanged => {
                self.placement.panel = preview.read(cx).layout();
                self.apply_panel_layout(cx);
                self.schedule_save(window, cx);
            }
            PreviewEvent::SourceOpened => self.show_project_window(window, cx),
            PreviewEvent::MoveToTab => {
                self.move_to_tab(preview, window, cx).log_err();
            }
        }
    }

    /// Brings Zed forward, and gets out of its way if it would stay hidden.
    fn show_project_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let display = window.display(cx).map(|display| display.id());
        let bounds = window.bounds();
        let covers_screen = self.placement.covers_screen;
        let is_covered = self
            .project_window
            .window
            .update(cx, |_, window, cx| {
                window.display(cx).map(|display| display.id()) == display
                    && (covers_screen || covers(bounds, window.bounds()))
            })
            .log_err()
            .unwrap_or(false);
        if is_covered {
            self.hide(window, cx);
        } else {
            self.project_window
                .window
                .update(cx, |_, window, _| window.activate_window())
                .log_err();
        }
    }

    /// A web view can't change windows, so the pages load again at the same
    /// route.
    fn move_to_tab(
        &mut self,
        preview: &Entity<ProjectPreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let (config, group) = preview.read(cx).group();
        let ProjectWindow {
            workspace,
            window: project_window,
            ..
        } = self.project_window.clone();
        project_window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    ProjectPreview::open(workspace, config, group, window, cx);
                })
            })
            .flatten()
            .context("the project window is closed")?;
        self.activate(None, window, cx);
        self.previews.retain(|opened| opened.preview != *preview);
        self.show_project_window(window, cx);
        Ok(())
    }

    fn quit(&mut self, _: &zed_actions::Quit, window: &mut Window, cx: &mut Context<Self>) {
        // Zed may ask about unsaved files, which this window would cover.
        self.hide(window, cx);
        self.project_window
            .window
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(zed_actions::Quit), cx);
            })
            .log_err();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let covers_screen = self.placement.covers_screen;
        let launcher = self.launcher.read(cx);
        let starting = launcher.starting();
        let is_launcher_ready = launcher.is_ready();
        let error = match &self.active {
            Some(preview) => preview.read(cx).error(),
            None => launcher.error(),
        };
        let groups = launcher
            .config()
            .map(|config| config.preview_groups())
            .unwrap_or_default();
        let groups = groups
            .into_iter()
            .enumerate()
            .filter(|(_, group)| group.projects.iter().any(|project| project.url.is_some()))
            .map(|(index, group)| {
                let is_active = self
                    .active
                    .as_ref()
                    .is_some_and(|preview| preview.read(cx).shows(&group));
                let label = if starting == Some(index) {
                    format!("{} · {}", group.title, t("Starting…"))
                } else {
                    group.title
                };
                Button::new(("open-preview", index), label)
                    .toggle_state(is_active)
                    .disabled(starting.is_some())
                    .tooltip(move |_, cx| {
                        Tooltip::for_action(t("Open Preview"), &OpenPreview(index), cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(index, window, cx);
                    }))
            })
            .collect::<Vec<_>>();
        let tools = self
            .active
            .clone()
            .map(|preview| preview.update(cx, |preview, cx| preview.render_tools(cx)));

        h_flex()
            .id("tool-window-header")
            .w_full()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .pr_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().title_bar_background)
            .map(|this| {
                if covers_screen {
                    this.pl_2()
                } else {
                    this.pl(px(TRAFFIC_LIGHT_PADDING))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, _| this.is_moving = true),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, _| this.is_moving = false),
                        )
                        .on_mouse_down_out(cx.listener(|this, _, _, _| this.is_moving = false))
                        .on_mouse_move(cx.listener(|this, _, window, _| {
                            if std::mem::take(&mut this.is_moving) {
                                window.start_window_move();
                            }
                        }))
                }
            })
            .child(
                Button::new("show-launcher", t("Launcher"))
                    .toggle_state(self.active.is_none())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.activate(None, window, cx);
                    })),
            )
            .children(groups)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .children(error.map(|error| Label::new(error).color(Color::Error).truncate())),
            )
            .when(self.active.is_none(), |this| {
                this.child(
                    Button::new("clean-up", t("Clean Up Processes…"))
                        .disabled(!is_launcher_ready)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.launcher
                                .update(cx, |launcher, cx| launcher.clean_up(cx));
                        })),
                )
            })
            .children(tools)
            .child(
                IconButton::new(
                    "toggle-full-screen",
                    if covers_screen {
                        IconName::Minimize
                    } else {
                        IconName::Maximize
                    },
                )
                .tooltip(|_, cx| {
                    Tooltip::for_action(t("Toggle Full Screen"), &ToggleToolWindowFullScreen, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle_full_screen(window, cx))),
            )
            .child(
                IconButton::new("hide-tool-window", IconName::Close)
                    .tooltip(|_, cx| {
                        Tooltip::for_action(t("Hide and Return to Zed"), &HideToolWindow, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.hide(window, cx))),
            )
    }
}

impl Render for ToolWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = theme_settings::setup_ui_font(window, cx);
        v_flex()
            .key_context("ProjectToolWindow")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &OpenLauncher, window, cx| this.hide(window, cx)))
            .on_action(cx.listener(|this, _: &HideToolWindow, window, cx| this.hide(window, cx)))
            .on_action(
                cx.listener(|this, _: &ToggleToolWindowFullScreen, window, cx| {
                    this.toggle_full_screen(window, cx);
                }),
            )
            .on_action(cx.listener(|this, OpenPreview(index), window, cx| {
                this.select(*index, window, cx);
            }))
            .on_action(cx.listener(Self::quit))
            .size_full()
            .font(ui_font)
            .text_color(cx.theme().colors().text)
            .bg(cx.theme().colors().editor_background)
            .child(self.render_header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .map(|this| match &self.active {
                        Some(preview) => this.child(preview.clone()),
                        None => this.child(self.launcher.clone()),
                    }),
            )
    }
}

/// The display where the window was last used together with the one that Zed
/// is on, if it is still connected.
fn target_display(project_window: &ProjectWindow, cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
    let project_display = project_window.display.as_ref();
    let remembered = project_display.and_then(|display| {
        KeyValueStore::global(cx)
            .read_kvp(&target_key(display))
            .log_err()?
    });
    let find = |key: &String| {
        cx.displays()
            .into_iter()
            .find(|display| display_key(&**display).as_ref() == Some(key))
    };
    remembered
        .as_ref()
        .and_then(find)
        .or_else(|| project_display.and_then(find))
        .or_else(|| cx.primary_display())
}

fn display_key(display: &dyn PlatformDisplay) -> Option<String> {
    Some(display.uuid().log_err()?.to_string())
}

fn placement_key(display: &str) -> String {
    format!("project_launcher.window.{display}")
}

fn target_key(project_display: &str) -> String {
    format!("project_launcher.window_display.{project_display}")
}

fn read_placement(display: &str, cx: &App) -> Result<Option<Placement>> {
    KeyValueStore::global(cx)
        .read_kvp(&placement_key(display))?
        .map(|placement| serde_json::from_str(&placement).context("the saved window is invalid"))
        .transpose()
}

/// Whether so much of `below` lies under `above` that it can't be read.
fn covers(above: Bounds<Pixels>, below: Bounds<Pixels>) -> bool {
    let area = |bounds: Bounds<Pixels>| {
        bounds.size.width.as_f32().max(0.) * bounds.size.height.as_f32().max(0.)
    };
    area(above.intersect(&below)) > area(below) / 3.
}

/// GPUI can hide neither a window nor its frame. Zed may be in a full-screen
/// space, where only a window without a space of its own can join it.
#[derive(Clone)]
struct NativeWindow {
    window: Retained<NSWindow>,
    view: Retained<NSView>,
    style_mask: NSWindowStyleMask,
    /// What the app showed of the menu bar and the Dock before they were
    /// covered.
    presentation: Rc<Cell<Option<NSApplicationPresentationOptions>>>,
}

impl NativeWindow {
    fn of(window: &Window) -> Result<Self> {
        let handle = raw_window_handle::HasWindowHandle::window_handle(window)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            anyhow::bail!("the window does not belong to AppKit");
        };
        // SAFETY: GPUI's handle points to the live view of this window, and
        // windows are only used on the main thread.
        let view = unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }
            .context("the window has no view")?;
        let window = view.window().context("the view is in no window")?;
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        Ok(Self {
            style_mask: window.styleMask(),
            window,
            view,
            presentation: Rc::default(),
        })
    }

    fn show(&self, display: DisplayId, covers_screen: bool, bounds: Option<[f32; 4]>) {
        let Some(main_thread) = MainThreadMarker::new() else {
            return;
        };
        let screen = NSScreen::screens(main_thread)
            .iter()
            .find(|screen| screen_number(screen) == Some(u64::from(display)))
            .or_else(|| self.window.screen());
        let Some(screen) = screen else {
            return;
        };
        let (style_mask, frame) = if covers_screen {
            self.cover_menu_bar(main_thread);
            (NSWindowStyleMask::Borderless, screen.frame())
        } else {
            self.uncover_menu_bar(main_thread);
            (
                self.style_mask,
                window_frame(bounds, screen.frame(), screen.visibleFrame()),
            )
        };
        if self.window.styleMask() != style_mask {
            self.window.setStyleMask(style_mask);
        }
        self.window.setFrame_display(frame, true);
        self.window.makeKeyAndOrderFront(None);
        // Changing the style takes the keyboard away from the view.
        self.window.makeFirstResponder(Some(&self.view));
    }

    fn hide(&self) {
        self.window.orderOut(None);
        if let Some(main_thread) = MainThreadMarker::new() {
            self.uncover_menu_bar(main_thread);
        }
    }

    fn cover_menu_bar(&self, main_thread: MainThreadMarker) {
        let app = NSApplication::sharedApplication(main_thread);
        let current = app.presentationOptions();
        // A full-screen space hides them already and does not allow changes.
        if self.presentation.get().is_none()
            && !current.contains(NSApplicationPresentationOptions::FullScreen)
        {
            self.presentation.set(Some(current));
            app.setPresentationOptions(
                NSApplicationPresentationOptions::AutoHideDock
                    | NSApplicationPresentationOptions::AutoHideMenuBar,
            );
        }
    }

    fn uncover_menu_bar(&self, main_thread: MainThreadMarker) {
        if let Some(previous) = self.presentation.take() {
            let app = NSApplication::sharedApplication(main_thread);
            if !app
                .presentationOptions()
                .contains(NSApplicationPresentationOptions::FullScreen)
            {
                app.setPresentationOptions(previous);
            }
        }
    }
}

fn screen_number(screen: &NSScreen) -> Option<u64> {
    screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))?
        .downcast::<NSNumber>()
        .ok()
        .map(|number| u64::from(number.unsignedIntValue()))
}

/// The frame of a window from its place on the display, moved and shrunk to
/// stay inside the visible part.
fn window_frame(bounds: Option<[f32; 4]>, screen: NSRect, visible: NSRect) -> NSRect {
    let [left, top, width, height] = match bounds {
        Some(bounds) => bounds.map(f64::from),
        None => {
            let width = visible.size.width * DEFAULT_SHARE;
            let height = visible.size.height * DEFAULT_SHARE;
            let left = visible.origin.x - screen.origin.x + (visible.size.width - width) / 2.;
            let bottom = visible.origin.y - screen.origin.y + (visible.size.height - height) / 2.;
            [left, screen.size.height - bottom - height, width, height]
        }
    };
    let width = width.min(visible.size.width);
    let height = height.min(visible.size.height);
    let right_most = visible.origin.x + visible.size.width - width;
    let top_most = visible.origin.y + visible.size.height - height;
    NSRect::new(
        NSPoint::new(
            (screen.origin.x + left).clamp(visible.origin.x, right_most),
            (screen.origin.y + screen.size.height - top - height).clamp(visible.origin.y, top_most),
        ),
        NSSize::new(width, height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    #[test]
    fn windows_return_to_their_place() {
        let screen = rect(-200., 1050., 1920., 1080.);
        let visible = rect(-200., 1120., 1920., 985.);
        assert_eq!(
            window_frame(Some([100., 50., 1000., 700.]), screen, visible),
            rect(-100., 1380., 1000., 700.)
        );
        // It was larger than this display and partly outside it.
        assert_eq!(
            window_frame(Some([1500., 900., 2500., 700.]), screen, visible),
            rect(-200., 1120., 1920., 700.)
        );
    }

    #[test]
    fn only_a_large_overlap_covers_zed() {
        let bounds =
            |x: f32, width: f32| Bounds::new(point(px(x), px(0.)), size(px(width), px(900.)));
        assert!(covers(bounds(0., 1600.), bounds(100., 1200.)));
        assert!(!covers(bounds(900., 900.), bounds(0., 900.)));
        assert!(!covers(bounds(800., 900.), bounds(0., 1000.)));
    }

    #[test]
    fn unknown_displays_are_covered() -> Result<()> {
        assert!(serde_json::from_str::<Placement>("{}")?.covers_screen);
        let placement = Placement {
            covers_screen: false,
            bounds: Some([1., 2., 3., 4.]),
            ..Default::default()
        };
        let saved = serde_json::to_string(&placement)?;
        assert_eq!(serde_json::from_str::<Placement>(&saved)?, placement);
        Ok(())
    }
}
