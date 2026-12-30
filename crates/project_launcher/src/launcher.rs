use crate::{
    config::{LauncherConfig, LauncherProject, PreviewGroup},
    host,
    resources::Resources,
    web_view::{Origin, WebView, WebViewEvent},
};
use anyhow::{Context as _, Result};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Render, SharedString, Subscription, Task,
    Window, prelude::*,
};
use i18n::t;
use serde_json::{Value, json};
use std::sync::Arc;
use ui::prelude::*;
use util::ResultExt as _;

pub enum LauncherEvent {
    /// The services of the group answer.
    OpenPreview {
        config: Arc<LauncherConfig>,
        group: PreviewGroup,
    },
}

enum Request {
    /// Starts the group at this position.
    Open(usize),
    /// Returns to the group of this project if its services still run.
    Resume(String),
}

/// The list of projects, which starts and stops their services.
pub struct ProjectLauncher {
    focus_handle: FocusHandle,
    config: Option<Arc<LauncherConfig>>,
    web_view: Option<WebView>,
    error: Option<SharedString>,
    /// The group whose services are being started before it opens.
    starting: Option<usize>,
    /// What to open once the configuration is loaded.
    requested: Option<Request>,
    is_hidden: bool,
    is_loaded: bool,
    _load: Task<()>,
    _start: Task<()>,
    _events: Task<()>,
    _focus_subscription: Subscription,
}

impl ProjectLauncher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let focus_subscription = cx.on_focus(&focus_handle, window, Self::focus_list);
        let mut launcher = Self {
            focus_handle,
            config: None,
            web_view: None,
            error: None,
            starting: None,
            requested: None,
            is_hidden: false,
            is_loaded: false,
            _load: Task::ready(()),
            _start: Task::ready(()),
            _events: Task::ready(()),
            _focus_subscription: focus_subscription,
        };
        launcher.load(window, cx);
        launcher
    }

    pub fn config(&self) -> Option<&Arc<LauncherConfig>> {
        self.config.as_ref()
    }

    pub fn starting(&self) -> Option<usize> {
        self.starting
    }

    pub fn error(&self) -> Option<SharedString> {
        self.error.clone()
    }

    pub fn is_ready(&self) -> bool {
        self.web_view.is_some()
    }

    /// Starts the services of a group and then asks for its preview.
    pub fn open_group(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.request(Request::Open(index), window, cx);
    }

    pub fn resume(&mut self, project_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.request(Request::Resume(project_id), window, cx);
    }

    fn request(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        self.requested = Some(request);
        if self.config.is_some() {
            self.start_requested(window, cx);
        } else if self.error.is_some() {
            self.load(window, cx);
        }
    }

    fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(web_view) = &self.web_view {
            window.focus(&web_view.native_view().focus_handle(cx), cx);
        }
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.web_view = None;
        self.is_loaded = false;
        self.error = None;
        self._load = cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_spawn(async {
                    let config = LauncherConfig::load(&LauncherConfig::path())?;
                    let resources = Resources::prepare(&config).await?;
                    anyhow::Ok((config, resources))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let shown = loaded.and_then(|(config, resources)| {
                    this.config = Some(Arc::new(config));
                    this.show_list(&resources, window, cx)
                });
                this.error = shown.err().map(|error| format!("{error:#}").into());
                this.start_requested(window, cx);
                cx.notify();
            })
            .ok();
        });
    }

    fn show_list(
        &mut self,
        resources: &Resources,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let (web_view, events) = WebView::new(Origin::files(), window, cx)?;
        web_view.set_document_start_script(&resources.launcher_script());
        web_view.open_file(&resources.directory, "popup.html");
        let native_view = web_view.native_view();
        native_view.set_background(gpui::white(), cx);
        native_view.reserve_action::<crate::OpenLauncher>();
        native_view.reserve_action::<crate::OpenPreview>();
        native_view.reserve_action::<crate::HideToolWindow>();
        native_view.reserve_action::<crate::ToggleToolWindowFullScreen>();
        native_view.reserve_action::<zed_actions::Quit>();
        native_view.reserve_action::<workspace::ToggleFileFinder>();
        native_view.reserve_action::<zed_actions::OpenSettings>();
        native_view.reserve_action::<zed_actions::command_palette::Toggle>();
        self.web_view = Some(web_view);
        self._events = Self::listen(events, window, cx);
        if self.focus_handle.is_focused(window) {
            self.focus_list(window, cx);
        }
        Ok(())
    }

    fn listen(
        mut events: mpsc::UnboundedReceiver<WebViewEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let updated = this.update_in(cx, |this, window, cx| match event {
                    WebViewEvent::Message(message) => this.handle_message(&message, cx),
                    WebViewEvent::Loaded => {
                        this.is_loaded = true;
                        this.set_list_visible(!this.is_hidden, cx);
                    }
                    WebViewEvent::LoadFailed(message) | WebViewEvent::DownloadFailed(message) => {
                        this.error = Some(message.into());
                        cx.notify();
                    }
                    WebViewEvent::ProcessTerminated => this.load(window, cx),
                    WebViewEvent::OpenUrl(url) => cx.open_url(&url),
                    WebViewEvent::Downloaded(_) => {}
                });
                if updated.is_err() {
                    break;
                }
            }
        })
    }

    fn run_script(&self, expression: &str, cx: &mut Context<Self>) {
        if let Some(web_view) = &self.web_view {
            cx.background_spawn(web_view.evaluate(expression))
                .detach_and_log_err(cx);
        }
    }

    /// The list reads the state of the services whenever it becomes visible.
    pub fn set_list_visible(&mut self, is_visible: bool, cx: &mut Context<Self>) {
        self.is_hidden = !is_visible;
        if self.is_loaded {
            self.run_script(&format!("launcherSetVisible({is_visible})"), cx);
        }
    }

    fn handle_message(&mut self, message: &str, cx: &mut Context<Self>) {
        let mut message: Value = match serde_json::from_str(message) {
            Ok(message) => message,
            Err(error) => {
                log::error!("project launcher message: {error:#}");
                return;
            }
        };
        if message["kind"] != "host-request" {
            return;
        }
        let id = message["id"].take();
        let result = self
            .handle_request(message["body"].take(), cx)
            .unwrap_or_else(|error| Task::ready(Err(error)));
        cx.spawn(async move |this, cx| {
            let reply = match result.await {
                Ok(value) => json!({ "value": value }),
                Err(error) => json!({ "error": format!("{error:#}") }),
            };
            this.update(cx, |this, cx| {
                this.run_script(&format!("launcherHostReply({id},{reply})"), cx);
            })
            .ok();
        })
        .detach();
    }

    fn handle_request(
        &mut self,
        request: Value,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Value>>> {
        let config = self.config.clone().context("the launcher is not ready")?;
        match request["action"].as_str().unwrap_or_default() {
            "list" | "start" | "wait" | "stop" | "terminal" | "app" | "scan" | "clean" | "log" => {
                Ok(cx.background_spawn(async move { host::request(&config, &request).await }))
            }
            // "Open" in the list shows the preview here instead of a browser.
            "openURL" | "openInBrowser" => {
                let url = request["url"].as_str().context("there is no address")?;
                let url = url::Url::parse(url)?;
                let group = config
                    .preview_groups()
                    .into_iter()
                    .find(|group| group.contains_page(&url))
                    .context("this project has no preview in the configuration")?;
                cx.emit(LauncherEvent::OpenPreview { config, group });
                Ok(Task::ready(Ok(json!({ "ok": true }))))
            }
            action => anyhow::bail!("unsupported action: {action}"),
        }
    }

    /// Lists the processes that services left behind, to choose from.
    pub fn clean_up(&self, cx: &mut Context<Self>) {
        if let Some(web_view) = &self.web_view {
            let reply = web_view.evaluate("void window.launcherOpenShortcut?.('clean')");
            cx.background_spawn(async move { reply.await.map(drop) })
                .detach_and_log_err(cx);
        }
    }

    fn start_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.config.clone().filter(|_| self.starting.is_none()) else {
            return;
        };
        match self.requested.take() {
            Some(Request::Open(index)) => {
                if let Some(group) = config.preview_groups().into_iter().nth(index) {
                    self.start_group(index, config, group, window, cx);
                }
            }
            Some(Request::Resume(project_id)) => self.resume_group(&project_id, config, cx),
            None => {}
        }
    }

    fn resume_group(
        &mut self,
        project_id: &str,
        config: Arc<LauncherConfig>,
        cx: &mut Context<Self>,
    ) {
        let group = config.preview_groups().into_iter().find(|group| {
            group
                .projects
                .iter()
                .any(|project| project.id == project_id)
        });
        let Some(group) = group else {
            return;
        };
        self._start = cx.spawn(async move |this, cx| {
            let are_running = cx
                .background_spawn({
                    let config = config.clone();
                    let group = group.clone();
                    async move { are_services_running(&config, &group).await }
                })
                .await
                .log_err()
                .unwrap_or(false);
            if are_running {
                this.update(cx, |_, cx| {
                    cx.emit(LauncherEvent::OpenPreview { config, group });
                })
                .ok();
            }
        });
    }

    fn start_group(
        &mut self,
        index: usize,
        config: Arc<LauncherConfig>,
        group: PreviewGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.starting = Some(index);
        self.error = None;
        cx.notify();
        self._start = cx.spawn_in(window, async move |this, cx| {
            let started = cx
                .background_spawn({
                    let config = config.clone();
                    let group = group.clone();
                    async move { start_services(&config, &group).await }
                })
                .await;
            this.update(cx, |this, cx| {
                this.starting = None;
                match started {
                    Ok(()) => cx.emit(LauncherEvent::OpenPreview { config, group }),
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                this.run_script("refresh()", cx);
                cx.notify();
            })
            .ok();
        });
    }
}

/// Starts the services that are not running and waits until all of them
/// answer.
async fn start_services(config: &LauncherConfig, group: &PreviewGroup) -> Result<()> {
    let listed = host::request(config, &json!({ "action": "list" })).await?;
    for project in &group.projects {
        let state = service_state(&listed, project)?;
        anyhow::ensure!(
            !is_set(state, "occupied"),
            "{}: {}",
            project.name,
            t("Another program uses this port")
        );
        if is_set(state, "external") {
            continue;
        }
        if !is_set(state, "running") {
            host::request(config, &json!({ "action": "start", "id": project.id })).await?;
        }
        host::request(config, &json!({ "action": "wait", "id": project.id })).await?;
    }
    Ok(())
}

async fn are_services_running(config: &LauncherConfig, group: &PreviewGroup) -> Result<bool> {
    let listed = host::request(config, &json!({ "action": "list" })).await?;
    for project in &group.projects {
        let state = service_state(&listed, project)?;
        if !is_set(state, "external") && !is_set(state, "running") {
            return Ok(false);
        }
    }
    Ok(true)
}

fn service_state<'a>(listed: &'a Value, project: &LauncherProject) -> Result<&'a Value> {
    listed["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|state| state["id"] == project.id.as_str())
        .with_context(|| format!("the launcher has no project {}", project.id))
}

fn is_set(state: &Value, name: &str) -> bool {
    state[name].as_bool() == Some(true)
}

impl Render for ProjectLauncher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("ProjectLauncher")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .children(
                self.web_view
                    .as_ref()
                    .map(|web_view| web_view.native_view().clone()),
            )
    }
}

impl Focusable for ProjectLauncher {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<LauncherEvent> for ProjectLauncher {}
