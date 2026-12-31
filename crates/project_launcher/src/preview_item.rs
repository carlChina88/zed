use crate::{
    Dismiss, PickElement, ReloadPreview, ToggleDebugPanel,
    address_bar::{
        ADDRESS_BAR_HEIGHT, AddressBar, AddressBarEvent, AddressBarState, display_route,
    },
    api_docs::ApiDocs,
    config::{LauncherConfig, LauncherProject, PreviewGroup, PreviewKind},
    control::Activity,
    host,
    location::{self, LocationRequest},
    request_sources::RequestSources,
    resources::Resources,
    tool_window::ToolWindow,
    web_view::{Origin, WebView, WebViewEvent},
};
use anyhow::{Context as _, Result};
use base64::Engine as _;
use db::kvp::KeyValueStore;
use editor::Editor;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AnyWindowHandle, App, AsyncWindowContext, ClickEvent, ClipboardEntry, ClipboardItem, Context,
    DragMoveEvent, Empty, Entity, EntityId, EventEmitter, FocusHandle, Focusable, Render,
    SharedString, Size, Subscription, Task, WeakEntity, Window, canvas, prelude::*, relative, rgb,
};
use i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use ui::{Tooltip, prelude::*};
use url::Url;
use util::ResultExt as _;
use workspace::{OpenOptions, OpenVisible, Workspace, dock::DockPosition, item::Item};

#[derive(Clone)]
struct HiddenSidePanels {
    docks: Vec<DockPosition>,
    sidebar: bool,
}

const DEFAULT_PHONE_WIDTH: f32 = 393.;
const DEFAULT_PHONE_HEIGHT: f32 = 852.;
const DEFAULT_PANEL_HEIGHT: f32 = 320.;
const MIN_PANEL_HEIGHT: f32 = 180.;
/// A height chosen in a large window must leave room for the page in a small one.
const MAX_PANEL_SHARE: f32 = 0.75;
const MIN_PAGE_HEIGHT: f32 = 150.;
const INITIAL_PAGE_SIZE: (f32, f32) = (1280., 800.);
const MIN_SIDE_PANEL_WIDTH: f32 = 360.;
const PAGE_NAME_HEIGHT: f32 = 28.;
const PHONE_GAP: f32 = 16.;
/// The space above and below an address bar, and below the phone.
const PHONE_MARGIN: f32 = 8.;
const MIN_PHONE_SCALE: f32 = 0.3;
const MAX_CLIPBOARD_FILES: usize = 20;
const MAX_CLIPBOARD_FILE_BYTES: u64 = 20_000_000;

/// A hidden preview keeps its pages this long, so that going back and forth
/// between it and the code doesn't reload them.
const RELEASE_DELAY: Duration = Duration::from_secs(300);
const NOTICE_DURATION: Duration = Duration::from_secs(5);

/// What the user chose about the debug panels.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct PanelLayout {
    bottom_height: f32,
    shows_bottom: bool,
    shows_side: bool,
    /// The room that phones must leave for the panel beside them. It takes
    /// whatever else they leave too.
    side_width: Option<f32>,
}

impl Default for PanelLayout {
    fn default() -> Self {
        Self {
            bottom_height: DEFAULT_PANEL_HEIGHT,
            shows_bottom: true,
            shows_side: true,
            side_width: None,
        }
    }
}

pub enum PreviewEvent {
    LayoutChanged,
    SourceOpened,
    MoveToTab,
}

/// A preview is either a tab of a workspace or a page of the tool window.
pub struct ProjectPreview {
    workspace: WeakEntity<Workspace>,
    /// Where source code opens.
    workspace_window: AnyWindowHandle,
    is_tab: bool,
    config: Arc<LauncherConfig>,
    api_docs: Arc<ApiDocs>,
    request_sources: Arc<RequestSources>,
    resources: Option<Resources>,
    title: SharedString,
    pages: Vec<PreviewPage>,
    /// The page that takes keyboard input when the tab is activated.
    active_page: usize,
    active_panel: usize,
    layout: PanelLayout,
    /// The room for the pages and the panel beside them.
    page_area: Option<Size<Pixels>>,
    detail: Option<RequestDetail>,
    /// The request that others are compared with, shared by all pages.
    baseline: Value,
    focus_handle: FocusHandle,
    /// What the button for the side panels closed, to open the same again.
    hidden_side_panels: Option<HiddenSidePanels>,
    window: AnyWindowHandle,
    is_picking: bool,
    is_hidden: bool,
    error: Option<SharedString>,
    release: Task<()>,
    _start: Task<()>,
    _focus_subscription: Subscription,
}

/// The kinds of phones that the panel can simulate.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum PhoneModel {
    #[default]
    Island,
    Notch,
    Button,
    Hole,
    /// Only the page, without a phone around it.
    Plain,
}

/// The edge around the screen of a phone, in the pixels of its page.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PhoneEdge {
    width: f32,
    corner_radius: f32,
}

impl PhoneModel {
    fn edge(self) -> PhoneEdge {
        let (width, corner_radius) = match self {
            Self::Island => (5., 60.),
            Self::Notch => (5., 48.),
            Self::Button => (5., 28.),
            Self::Hole => (5., 32.),
            Self::Plain => (0., 0.),
        };
        PhoneEdge {
            width,
            corner_radius,
        }
    }
}

#[derive(Deserialize)]
struct PanelStatus {
    errors: usize,
    model: PhoneModel,
}

struct PreviewPage {
    project: LauncherProject,
    /// Phones have one each, so that all addresses show at the same time.
    address_bar: Option<Entity<AddressBar>>,
    web_view: Option<WebView>,
    panel: Option<WebView>,
    /// The size of the simulated phone, once the panel has chosen one.
    size: Option<(f32, f32)>,
    model: PhoneModel,
    error_count: usize,
    zoom: f32,
    corner_radius: f32,
    address: Option<Url>,
    is_broken: bool,
    throttle: String,
    status: Option<SharedString>,
    _status_timeout: Task<()>,
    _events: Option<[Task<()>; 2]>,
    _address_bar_subscription: Option<Subscription>,
    _focus_subscription: Option<Subscription>,
}

/// What a request sent and received, which the panel shows in a page of its
/// own because it needs more room than the panel has.
struct RequestDetail {
    page: usize,
    web_view: WebView,
    snapshot: Value,
    is_loaded: bool,
    _events: Task<()>,
}

/// What a program can operate of a project.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ControlTarget {
    #[default]
    Page,
    Panel,
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Page(usize),
    Panel(usize),
    Detail,
}

impl PreviewPage {
    fn show_error(&mut self, error: &anyhow::Error) {
        self.status = Some(format!("{error:#}").into());
    }

    fn is_phone(&self) -> bool {
        self.project.preview == PreviewKind::Mobile
    }

    fn phone_size(&self) -> (f32, f32) {
        self.size
            .unwrap_or((DEFAULT_PHONE_WIDTH, DEFAULT_PHONE_HEIGHT))
    }

    /// The size of the screen with the edge around it.
    fn outer_size(&self) -> (f32, f32) {
        let (width, height) = self.phone_size();
        let edge = self.model.edge().width * 2.;
        (width + edge, height + edge)
    }

    /// The page keeps the layout of the whole phone and is drawn smaller. Its
    /// corners must not reach beyond the rounder ones of the edge.
    fn set_zoom(&mut self, zoom: f32) {
        let Some(web_view) = &self.web_view else {
            return;
        };
        if self.zoom != zoom {
            self.zoom = zoom;
            web_view.set_page_zoom(zoom.into());
        }
        let edge = self.model.edge();
        let radius = (edge.corner_radius - edge.width) * zoom;
        if self.corner_radius != radius {
            self.corner_radius = radius;
            web_view.round_corners(radius.into());
        }
    }
}

#[derive(Deserialize)]
struct PageEvent {
    kind: String,
    #[serde(default)]
    id: Value,
    #[serde(default)]
    channel: String,
    #[serde(default)]
    body: Value,
}

struct DraggedDivider;

struct DraggedSideDivider;

struct SourceLocation {
    file: String,
    line: Option<u32>,
    column: Option<u32>,
}

impl SourceLocation {
    /// The host counts lines and columns from 1.
    fn position(&self) -> Option<(u32, u32)> {
        let row = self.line?.checked_sub(1)?;
        Some((row, self.column.unwrap_or(1).saturating_sub(1)))
    }
}

impl ProjectPreview {
    pub fn shows(&self, group: &PreviewGroup) -> bool {
        self.pages
            .iter()
            .map(|page| &page.project.id)
            .eq(group.projects.iter().map(|project| &project.id))
    }

    /// Returns to a preview that is already open.
    pub fn activate(
        workspace: &mut Workspace,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool {
        let existing = workspace.items_of_type::<Self>(cx).find(|preview| {
            let preview = preview.read(cx);
            preview
                .config
                .preview_groups()
                .get(index)
                .is_some_and(|group| preview.shows(group))
        });
        existing.is_some_and(|existing| {
            existing.update(cx, |preview, cx| preview.retry_broken_pages(cx));
            workspace.activate_item(&existing, true, true, window, cx)
        })
    }

    pub fn open(
        workspace: &mut Workspace,
        config: Arc<LauncherConfig>,
        group: PreviewGroup,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let existing = workspace
            .items_of_type::<Self>(cx)
            .find(|preview| preview.read(cx).shows(&group));
        if let Some(existing) = existing {
            existing.update(cx, |preview, cx| preview.retry_broken_pages(cx));
            workspace.activate_item(&existing, true, true, window, cx);
            return;
        }
        let workspace_handle = cx.weak_entity();
        let workspace_window = window.window_handle();
        let preview = cx.new(|cx| {
            let mut preview = Self::new(
                workspace_handle,
                workspace_window,
                config,
                group,
                PanelLayout::default(),
                window,
                cx,
            );
            preview.is_tab = true;
            preview
        });
        workspace.add_item_to_active_pane(Box::new(preview), None, true, window, cx);
    }

    pub fn close_tab(
        workspace: &mut Workspace,
        group: &PreviewGroup,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let existing = workspace
            .items_of_type::<Self>(cx)
            .find(|preview| preview.read(cx).shows(group));
        if let Some(existing) = existing
            && let Some(pane) = workspace.pane_for_item_id(existing.entity_id())
        {
            pane.update(cx, |pane, cx| {
                pane.remove_item(existing.entity_id(), false, true, window, cx);
            });
        }
    }

    pub fn new(
        workspace: WeakEntity<Workspace>,
        workspace_window: AnyWindowHandle,
        config: Arc<LauncherConfig>,
        group: PreviewGroup,
        layout: PanelLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let focus_subscription = cx.on_focus(&focus_handle, window, Self::focus_active_page);
        let mut preview = Self {
            workspace,
            workspace_window,
            is_tab: false,
            config,
            api_docs: Arc::default(),
            request_sources: Arc::default(),
            resources: None,
            title: group.title.into(),
            pages: group
                .projects
                .into_iter()
                .map(|project| PreviewPage {
                    project,
                    address_bar: None,
                    web_view: None,
                    panel: None,
                    size: None,
                    model: PhoneModel::default(),
                    error_count: 0,
                    zoom: 1.,
                    corner_radius: 0.,
                    address: None,
                    is_broken: false,
                    throttle: "none".to_string(),
                    status: None,
                    _status_timeout: Task::ready(()),
                    _events: None,
                    _address_bar_subscription: None,
                    _focus_subscription: None,
                })
                .collect(),
            active_page: 0,
            active_panel: 0,
            layout,
            page_area: None,
            detail: None,
            baseline: Value::Null,
            focus_handle,
            hidden_side_panels: None,
            window: window.window_handle(),
            is_picking: false,
            is_hidden: false,
            error: None,
            release: Task::ready(()),
            _start: Task::ready(()),
            _focus_subscription: focus_subscription,
        };
        preview.start(window, cx);
        crate::control::register(cx.weak_entity(), cx);
        preview
    }

    pub fn contains(&self, project: &str) -> bool {
        self.pages.iter().any(|page| page.project.id == project)
    }

    pub fn describe_pages(&self) -> Vec<Value> {
        self.pages
            .iter()
            .map(|page| {
                json!({
                    "project": page.project.id,
                    "name": page.project.name,
                    "address": page.address,
                    "is_phone": page.is_phone(),
                    "is_ready": page.web_view.is_some() && page.panel.is_some(),
                    "is_visible": !self.is_hidden,
                    "is_broken": page.is_broken,
                    "error_count": page.error_count,
                    "error": self.error,
                })
            })
            .collect()
    }

    pub fn control_view(&self, project: &str, target: ControlTarget) -> Result<&WebView> {
        let index = self
            .pages
            .iter()
            .position(|page| page.project.id == project)
            .context("the project is not open")?;
        self.web_view(match target {
            ControlTarget::Page => Source::Page(index),
            ControlTarget::Panel => Source::Panel(index),
        })
        .context("the page is not loaded, open the project again")
    }

    pub fn set_workspace(&mut self, workspace: WeakEntity<Workspace>, window: AnyWindowHandle) {
        self.workspace = workspace;
        self.workspace_window = window;
    }

    /// The projects shown here, to show them again somewhere else.
    pub fn group(&self) -> (Arc<LauncherConfig>, PreviewGroup) {
        let group = PreviewGroup {
            title: self.title.to_string(),
            projects: self.pages.iter().map(|page| page.project.clone()).collect(),
        };
        (self.config.clone(), group)
    }

    pub fn error(&self) -> Option<SharedString> {
        self.error.clone()
    }

    pub fn layout(&self) -> PanelLayout {
        self.layout
    }

    pub fn set_layout(&mut self, layout: PanelLayout, cx: &mut Context<Self>) {
        if self.layout != layout {
            self.layout = layout;
            cx.notify();
        }
    }

    fn has_phones(&self) -> bool {
        self.pages.iter().any(PreviewPage::is_phone)
    }

    fn shows_panel(&self) -> bool {
        if self.has_phones() {
            self.layout.shows_side
        } else {
            self.layout.shows_bottom
        }
    }

    fn focus_active_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let web_view = self
            .pages
            .get(self.active_page)
            .and_then(|page| page.web_view.as_ref());
        if let Some(web_view) = web_view {
            window.focus(&web_view.native_view().focus_handle(cx), cx);
        }
    }

    /// Creates the web views. Each panel then chooses the address and the
    /// device of its page.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_web_views();
        self.window = window.window_handle();
        self.create_address_bars(window, cx);
        let config = self.config.clone();
        self._start = cx.spawn_in(window, async move |this, cx| {
            let resources = cx
                .background_spawn(async move { Resources::prepare(&config).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                match resources {
                    Ok(resources) => {
                        this.error = None;
                        for index in 0..this.pages.len() {
                            if let Err(error) = this.create_page(index, &resources, window, cx)
                                && let Some(page) = this.pages.get_mut(index)
                            {
                                page.show_error(&error);
                            }
                        }
                        this.resources = Some(resources);
                        if this.focus_handle.is_focused(window) {
                            this.focus_active_page(window, cx);
                        }
                    }
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn create_address_bars(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for index in 0..self.pages.len() {
            let other_name = self
                .other_phone(index)
                .and_then(|other| self.pages.get(other))
                .map(|page| page.project.name.clone().into());
            let Some(page) = self.pages.get_mut(index).filter(|page| page.is_phone()) else {
                continue;
            };
            let name = page.project.name.clone().into();
            let address_bar = cx.new(|cx| AddressBar::new(name, other_name, window, cx));
            page._address_bar_subscription =
                Some(
                    cx.subscribe_in(&address_bar, window, move |this, _, event, window, cx| {
                        this.handle_address_bar_event(index, event, window, cx);
                    }),
                );
            page.address_bar = Some(address_bar);
        }
    }

    /// The next phone, for groups that show more than one.
    fn other_phone(&self, index: usize) -> Option<usize> {
        let count = self.pages.len();
        (1..count)
            .map(|offset| (index + offset) % count)
            .find(|other| self.pages.get(*other).is_some_and(PreviewPage::is_phone))
    }

    fn handle_address_bar_event(
        &mut self,
        index: usize,
        event: &AddressBarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let script = match event {
            AddressBarEvent::Back => "document.getElementById('routeBack').click()",
            AddressBarEvent::Forward => "document.getElementById('routeForward').click()",
            AddressBarEvent::Home => "document.getElementById('routeHome').click()",
            AddressBarEvent::ForgetVisitedPages => "saveRecentPages([]);renderRecentPages()",
            AddressBarEvent::Reload => {
                if self.web_view(Source::Panel(index)).is_none() {
                    return self.start(window, cx);
                }
                "rebuildAtCurrentRoute(false)"
            }
            AddressBarEvent::Open(address) => {
                self.open_address(index, address, cx);
                return self.focus_page(index, window, cx);
            }
            AddressBarEvent::OpenInOther => return self.open_in_other(index, cx),
            AddressBarEvent::ShowErrors => {
                self.active_panel = index;
                if !self.layout.shows_side {
                    self.layout.shows_side = true;
                    cx.emit(PreviewEvent::LayoutChanged);
                }
                cx.notify();
                "launcherShowLatestError()"
            }
            AddressBarEvent::ListVisitedPages => return self.list_visited_pages(index, cx),
            AddressBarEvent::Leave => return self.focus_page(index, window, cx),
        };
        self.run_script(Source::Panel(index), script, cx);
    }

    fn focus_page(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active_page = index;
        self.focus_active_page(window, cx);
    }

    /// The panel turns what was typed into an address of its project.
    fn open_address(&mut self, index: usize, address: &str, cx: &mut Context<Self>) {
        let Some(panel) = self.web_view(Source::Panel(index)) else {
            return;
        };
        let reply = panel.evaluate(&format!("launcherOpenAddress({})", Value::from(address)));
        cx.spawn(async move |this, cx| {
            let error = match reply.await {
                Ok(Value::String(error)) => error,
                Ok(_) => return,
                Err(error) => format!("{error:#}"),
            };
            this.update(cx, |this, cx| this.show_status(index, error, cx))
                .ok();
        })
        .detach();
    }

    fn open_in_other(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(other) = self.other_phone(index) else {
            return;
        };
        let Some(route) = self
            .pages
            .get(index)
            .and_then(|page| page.address.as_ref())
            .map(address_route)
        else {
            return;
        };
        let Some(web_view) = self.web_view(Source::Page(other)) else {
            return;
        };
        let reply = web_view.evaluate(&has_page_script(&route));
        cx.spawn(async move |this, cx| {
            // A page that cannot answer has not loaded, so there is no list of
            // its pages to check.
            let has_page = !matches!(reply.await, Ok(Value::Bool(false)));
            this.update(cx, |this, cx| {
                if has_page {
                    this.open_address(other, &route, cx);
                } else {
                    this.show_status(other, t("This project does not have that page"), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn list_visited_pages(&self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = self.pages.get(index) else {
            return;
        };
        let Some((panel, address_bar)) = page.panel.as_ref().zip(page.address_bar.clone()) else {
            return;
        };
        let reply = panel.evaluate("getRecentPages().map(({route,name})=>({route,name:name||''}))");
        cx.spawn(async move |_, cx| {
            let visited = serde_json::from_value(reply.await?)?;
            address_bar.update(cx, |address_bar, cx| address_bar.set_visited(visited, cx));
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Shows a message for a while in place of the address.
    fn show_status(
        &mut self,
        index: usize,
        status: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.pages.get_mut(index) else {
            return;
        };
        page.status = Some(status.into());
        page._status_timeout = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_DURATION).await;
            this.update(cx, |this, cx| {
                if let Some(page) = this.pages.get_mut(index).filter(|page| !page.is_broken) {
                    page.status = None;
                    cx.notify();
                }
            })
            .ok();
        });
        cx.notify();
    }

    fn update_address_bars(&self, cx: &mut Context<Self>) {
        for page in &self.pages {
            let Some(address_bar) = &page.address_bar else {
                continue;
            };
            let state = AddressBarState {
                address: page
                    .address
                    .as_ref()
                    .map(|address| display_route(&address_route(address)).to_string().into())
                    .unwrap_or_default(),
                url: page
                    .address
                    .as_ref()
                    .map(|address| address.to_string().into())
                    .unwrap_or_default(),
                notice: page.status.clone(),
                error_count: page.error_count,
                width: page.outer_size().0 * page.zoom,
            };
            address_bar.update(cx, |address_bar, cx| address_bar.set_state(state, cx));
        }
    }

    fn close_web_views(&mut self) {
        self.is_picking = false;
        self.detail = None;
        for page in &mut self.pages {
            page.web_view = None;
            page.panel = None;
            page._events = None;
            page._focus_subscription = None;
        }
    }

    fn create_page(
        &mut self,
        index: usize,
        resources: &Resources,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let page = self.pages.get_mut(index).context("the page is gone")?;
        let home = page
            .project
            .url
            .as_ref()
            .context("this project has no address to preview")?;
        let address = page
            .address
            .clone()
            .or_else(|| {
                let route = KeyValueStore::global(cx)
                    .read_kvp(&route_key(&page.project.id))
                    .log_err()??;
                page_address(home, &route)
            })
            .unwrap_or_else(|| home.clone());

        let (web_view, page_events) = WebView::new(Origin::of(home), window, cx)?;
        let (width, height) = if page.is_phone() {
            page.phone_size()
        } else {
            INITIAL_PAGE_SIZE
        };
        web_view.set_initial_size(width, height);
        match page.project.preview {
            PreviewKind::Desktop => web_view.native_view().set_background(gpui::white(), cx),
            PreviewKind::Mobile => {
                web_view
                    .native_view()
                    .set_background(cx.theme().colors().editor_background, cx);
            }
        }
        reserve_actions(&web_view);
        let focus_handle = web_view.native_view().focus_handle(cx);
        page._focus_subscription = Some(cx.on_focus(&focus_handle, window, move |this, _, _| {
            this.active_page = index;
        }));

        let (panel, panel_events) = WebView::new(Origin::files(), window, cx)?;
        // The window has one color behind all of its web views, and it shows in
        // the corners of the phones.
        let background = if page.is_phone() {
            cx.theme().colors().editor_background
        } else {
            gpui::white()
        };
        panel.native_view().set_background(background, cx);
        reserve_actions(&panel);
        panel.set_document_start_script(&resources.panel_script(&json!({
            "url": address.as_str(),
            "title": page.project.name,
            "desktop": !page.is_phone(),
            "cef": true,
        })));
        panel.open_file(
            &resources.directory,
            if page.is_phone() {
                "phone.html"
            } else {
                "pc.html"
            },
        );

        page.web_view = Some(web_view);
        page.panel = Some(panel);
        page.zoom = 1.;
        page.corner_radius = 0.;
        page.error_count = 0;
        page.status = None;
        page._events = Some([
            Self::listen(Source::Page(index), page_events, window, cx),
            Self::listen(Source::Panel(index), panel_events, window, cx),
        ]);
        Ok(())
    }

    fn listen(
        source: Source,
        mut events: mpsc::UnboundedReceiver<WebViewEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let updated = this.update_in(cx, |this, window, cx| {
                    this.handle_web_view_event(source, event, window, cx)
                });
                if updated.is_err() {
                    break;
                }
            }
        })
    }

    fn web_view(&self, source: Source) -> Option<&WebView> {
        match source {
            Source::Page(index) => self.pages.get(index)?.web_view.as_ref(),
            Source::Panel(index) => self.pages.get(index)?.panel.as_ref(),
            Source::Detail => Some(&self.detail.as_ref()?.web_view),
        }
    }

    /// The panel that a web view belongs to.
    fn panel_index(&self, source: Source) -> Option<usize> {
        match source {
            Source::Page(index) | Source::Panel(index) => Some(index),
            Source::Detail => Some(self.detail.as_ref()?.page),
        }
    }

    fn run_script(&self, source: Source, expression: &str, cx: &mut Context<Self>) {
        if let Some(web_view) = self.web_view(source) {
            // The page may still be loading, when there is nothing to tell it.
            let reply = web_view.evaluate(expression);
            cx.background_spawn(async move {
                if let Err(error) = reply.await {
                    log::debug!("project preview script: {error:#}");
                }
            })
            .detach();
        }
    }

    fn show_notice(&self, source: Source, text: String, cx: &mut Context<Self>) {
        if let Some(index) = self.panel_index(source) {
            let text = Value::from(text);
            self.run_script(Source::Panel(index), &format!("notice({text})"), cx);
        }
    }

    fn handle_web_view_event(
        &mut self,
        source: Source,
        event: WebViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WebViewEvent::Message(message) => match serde_json::from_str::<PageEvent>(&message) {
                Ok(event) if event.kind == "host-request" => {
                    let result =
                        self.handle_request(source, &event.channel, event.body, window, cx);
                    self.reply(source, event.id, result, window, cx);
                }
                Ok(event) => {
                    if let Source::Page(index) = source {
                        self.handle_page_event(index, event, &message, window, cx);
                    }
                }
                Err(error) => log::error!("project preview message: {error:#}"),
            },
            WebViewEvent::Loaded => {
                if let (Source::Detail, Some(detail)) = (source, &mut self.detail) {
                    detail.is_loaded = true;
                    self.update_detail(cx);
                }
            }
            WebViewEvent::LoadFailed(message) => self.break_page(source, message, cx),
            WebViewEvent::ProcessTerminated => self.break_page(
                source,
                t("The page stopped working. Reload it to continue."),
                cx,
            ),
            WebViewEvent::OpenUrl(url) => cx.open_url(&url),
            WebViewEvent::Downloaded(name) => {
                self.show_notice(source, format!("{} {name}", t("Saved to Downloads:")), cx)
            }
            WebViewEvent::DownloadFailed(error) => {
                self.show_notice(source, format!("{} {error}", t("Download failed:")), cx)
            }
        }
    }

    fn break_page(
        &mut self,
        source: Source,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = self
            .panel_index(source)
            .and_then(|index| self.pages.get_mut(index))
        {
            page.is_broken = true;
            page.status = Some(message.into());
        }
        cx.notify();
    }

    fn handle_page_event(
        &mut self,
        index: usize,
        event: PageEvent,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.kind.as_str() {
            "reset" => {
                if let Some(page) = self.pages.get_mut(index) {
                    page.status = None;
                    page.is_broken = false;
                }
                cx.notify();
            }
            "dom-picked" => {
                self.active_panel = index;
                self.set_picking(false, cx);
                if !self.shows_panel() {
                    self.toggle_panel(&ToggleDebugPanel, window, cx);
                }
                // The element needs the room that an open response takes.
                if let Some(detail) = &self.detail {
                    self.run_script(
                        Source::Panel(detail.page),
                        "window.launcherCloseDetail?.()",
                        cx,
                    );
                }
            }
            "location" => return self.locate(index, event.id, message, cx),
            _ => {}
        }
        // The message is JSON that was just parsed, so it is a safe argument.
        self.run_script(
            Source::Panel(index),
            &format!("window.launcherCEFDebug?.({message})"),
            cx,
        );
    }

    fn locate(&self, index: usize, id: Value, message: &str, cx: &mut Context<Self>) {
        let request = match serde_json::from_str::<LocationRequest>(message) {
            Ok(request) => request,
            Err(error) => return log::error!("project preview location: {error:#}"),
        };
        cx.spawn(async move |this, cx| {
            let position = location::locate(request, cx).await?;
            this.update(cx, |this, cx| {
                this.run_script(
                    Source::Page(index),
                    &format!("window.launcherCEFLocationResult?.({id},{position})"),
                    cx,
                );
            })
        })
        .detach_and_log_err(cx);
    }

    fn reply(
        &mut self,
        source: Source,
        id: Value,
        result: Task<Result<Value>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let reply = match result.await {
                Ok(value) => json!({ "value": value }),
                Err(error) => json!({ "error": format!("{error:#}") }),
            };
            this.update(cx, |this, cx| {
                this.run_script(source, &format!("launcherHostReply({id},{reply})"), cx);
            })
            .ok();
        })
        .detach();
    }

    fn handle_request(
        &mut self,
        source: Source,
        channel: &str,
        request: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value>> {
        if channel == "clipboardFiles" {
            return clipboard_files(cx);
        }
        let result = match source {
            Source::Page(_) => Err(anyhow::anyhow!("pages cannot use the launcher")),
            Source::Panel(index) => self.handle_panel_request(index, request, window, cx),
            Source::Detail => self.handle_detail_request(&request, cx),
        };
        result.unwrap_or_else(|error| Task::ready(Err(error)))
    }

    fn handle_detail_request(
        &mut self,
        request: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Value>>> {
        let page = self.detail.as_ref().context("the request is closed")?.page;
        match action(request) {
            "copy-diagnostic-text" => copy_text(request, cx)?,
            "detail-event" => self.run_script(
                Source::Panel(page),
                &format!("window.launcherDetailEvent?.({request})"),
                cx,
            ),
            action => anyhow::bail!("unsupported action: {action}"),
        }
        Ok(done())
    }

    fn handle_panel_request(
        &mut self,
        index: usize,
        mut request: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Value>>> {
        let page = self.pages.get_mut(index).context("the page is gone")?;
        match action(&request) {
            "copy-diagnostic-text" => copy_text(&request, cx)?,
            "request-baseline" => {
                if request["snapshot"].is_object() {
                    self.baseline = request["snapshot"].take();
                } else {
                    return Ok(Task::ready(Ok(json!({ "snapshot": self.baseline }))));
                }
            }
            "cef-layout" => {
                let size = request["width"].as_f64().zip(request["height"].as_f64());
                if let Some((width, height)) = size
                    && page.is_phone()
                    && width > 0.
                    && height > 0.
                {
                    let size = Some((width as f32, height as f32));
                    if page.size != size {
                        page.size = size;
                        cx.notify();
                    }
                }
            }
            "panel-status" => {
                let status = serde_json::from_value::<PanelStatus>(request)?;
                page.error_count = status.errors;
                page.model = status.model;
                cx.notify();
            }
            "cef-navigate" => {
                self.navigate(index, &request)?;
                cx.notify();
            }
            "cef-throttle" => {
                page.throttle = request["profile"].as_str().unwrap_or("none").to_string();
                let profile = Value::from(page.throttle.clone());
                self.run_script(
                    Source::Page(index),
                    &format!("window.launcherSetThrottle?.({profile})"),
                    cx,
                );
            }
            "cef-command" => return self.page_command(index, request["command"].take(), cx),
            "inspect-dom" => {
                let mut command = request["extra"].take();
                if !command.is_object() {
                    command = json!({});
                }
                command["action"] = request["command"].take();
                return self.page_command(index, command, cx);
            }
            "sync-debug-height" => {}
            "sync-refresh" => self.rebuild_pages(cx),
            "sync-route" => {
                let route = request["route"].as_str().unwrap_or_default().to_string();
                let home = page.project.url.as_ref().context("no address")?;
                page.address = Some(page_address(home, &route).context("the route is invalid")?);
                cx.notify();
                let key = route_key(&page.project.id);
                let store = KeyValueStore::global(cx);
                cx.background_spawn(async move { store.write_kvp(key, route).await })
                    .detach_and_log_err(cx);
            }
            "detail-update" => {
                if request["open"].as_bool() == Some(true) {
                    self.show_detail(index, request, window, cx)?;
                } else if self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.page == index)
                {
                    self.detail = None;
                    cx.notify();
                }
            }
            "swagger-fields" => {
                let Some(base) = self.config.api_docs_url.clone() else {
                    return Ok(Task::ready(Ok(json!({}))));
                };
                let text = |name: &str| request[name].as_str().unwrap_or_default().to_string();
                let (path, method) = (text("path"), text("method"));
                let status = request["status"].to_string();
                let api_docs = self.api_docs.clone();
                let client = cx.http_client();
                return Ok(cx.background_spawn(async move {
                    api_docs
                        .describe(&client, &base, &path, &method, &status)
                        .await
                }));
            }
            "api-name" => {
                let base = self.config.api_docs_url.clone();
                let text = |name: &str| request[name].as_str().unwrap_or_default().to_string();
                let (path, method, route) = (text("path"), text("method"), text("page"));
                let directory = page.project.directory.clone();
                let api_docs = self.api_docs.clone();
                let request_sources = self.request_sources.clone();
                let client = cx.http_client();
                return Ok(cx.background_spawn(async move {
                    // Either of the two is worth showing without the other.
                    let mut answer = request_sources
                        .describe(&directory, &path, &method, &route)
                        .await
                        .log_err()
                        .unwrap_or_else(|| json!({}));
                    if let Some(base) = base
                        && let Some((name, labels)) = api_docs
                            .outline(&client, &base, &path, &method)
                            .await
                            .log_err()
                            .flatten()
                    {
                        if answer["name"].is_null() {
                            answer["name"] = json!(name);
                        }
                        answer["labels"] = json!(labels);
                    }
                    Ok(answer)
                }));
            }
            "open-source" => {
                let file = request["file"]
                    .as_str()
                    .context("the source has no file")?
                    .to_string();
                let position = |name: &str| {
                    request[name]
                        .as_u64()
                        .and_then(|position| u32::try_from(position).ok())
                };
                let source = SourceLocation {
                    file,
                    line: position("line"),
                    column: position("column"),
                };
                let directory = page.project.directory.clone();
                let workspace = self.workspace.clone();
                let workspace_window = self.workspace_window;
                let preview_id = cx.entity_id();
                return Ok(cx.spawn_in(window, async move |this, cx| {
                    let (source, path) = cx
                        .background_spawn(async move {
                            let path = host::resolve_project_file(&directory, &source.file)?;
                            anyhow::Ok((source, path))
                        })
                        .await?;
                    Self::open_source(&workspace, workspace_window, preview_id, source, path, cx)
                        .await?;
                    this.update(cx, |_, cx| cx.emit(PreviewEvent::SourceOpened))?;
                    Ok(json!({ "ok": true }))
                }));
            }
            "resolve-source" | "api-source" | "log-source" => {
                request["id"] = page.project.id.clone().into();
                return Ok(self.host_request(request, cx));
            }
            "list"
            | "start"
            | "wait"
            | "stop"
            | "log"
            | "page-titles"
            | "weixin-qrcode"
            | "weixin-preview-start" => return Ok(self.host_request(request, cx)),
            action => anyhow::bail!("unsupported action: {action}"),
        }
        Ok(done())
    }

    fn host_request(&self, request: Value, cx: &mut Context<Self>) -> Task<Result<Value>> {
        let config = self.config.clone();
        cx.background_spawn(async move { host::request(&config, &request).await })
    }

    fn page_command(
        &mut self,
        index: usize,
        command: Value,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<Value>>> {
        // The panel has its own button for picking.
        if command["action"] == "dom-pick" {
            self.is_picking = command["on"].as_bool().unwrap_or(false);
            cx.notify();
        }
        let web_view = self
            .web_view(Source::Page(index))
            .context("the page is not open")?;
        let reply = web_view.evaluate(&page_command(command));
        Ok(cx.background_spawn(async move { Ok(json!({ "result": reply.await? })) }))
    }

    fn navigate(&mut self, index: usize, request: &Value) -> Result<()> {
        let resources = self.resources.as_ref();
        let page = self.pages.get_mut(index).context("the page is gone")?;
        let home = page.project.url.as_ref().context("no address")?;
        let address = Url::parse(request["url"].as_str().unwrap_or_default())?;
        anyhow::ensure!(
            address.origin() == home.origin(),
            "only pages of {} can be opened here",
            page.project.name
        );
        let script = resources.context("the panel is not ready")?.page_script(
            &address.origin().ascii_serialization(),
            &request["config"],
            &page.throttle,
        )?;
        let web_view = page.web_view.as_ref().context("the page is not open")?;
        web_view.set_document_start_script(&script);
        if request["reload"].as_bool() == Some(true) && !page.is_broken {
            web_view.reopen(&address)?;
        } else {
            web_view.open(&address)?;
        }
        page.is_broken = false;
        page.status = None;
        page.address = Some(address);
        Ok(())
    }

    fn show_detail(
        &mut self,
        index: usize,
        snapshot: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let previous = self.detail.as_ref().map(|detail| detail.page);
        if let Some(previous) = previous.filter(|previous| *previous != index) {
            self.run_script(
                Source::Panel(previous),
                "window.launcherCloseDetail?.()",
                cx,
            );
        }
        if let Some(detail) = &mut self.detail {
            detail.page = index;
            detail.snapshot = snapshot;
            self.update_detail(cx);
            return Ok(());
        }
        let resources = self.resources.as_ref().context("the panel is not ready")?;
        let (web_view, events) = WebView::new(Origin::files(), window, cx)?;
        let background = if self.has_phones() {
            cx.theme().colors().editor_background
        } else {
            gpui::white()
        };
        web_view.native_view().set_background(background, cx);
        reserve_actions(&web_view);
        web_view.set_document_start_script(&resources.detail_script());
        web_view.open_file(&resources.directory, "detail.html");
        self.detail = Some(RequestDetail {
            page: index,
            web_view,
            snapshot,
            is_loaded: false,
            _events: Self::listen(Source::Detail, events, window, cx),
        });
        cx.notify();
        Ok(())
    }

    fn update_detail(&self, cx: &mut Context<Self>) {
        if let Some(detail) = self.detail.as_ref().filter(|detail| detail.is_loaded) {
            self.run_script(
                Source::Detail,
                &format!("window.updateDetail({})", detail.snapshot),
                cx,
            );
        }
    }

    /// Adding a tab reads the items beside it, so this must not run while the
    /// preview is being updated.
    async fn open_source(
        workspace: &WeakEntity<Workspace>,
        workspace_window: AnyWindowHandle,
        preview_id: EntityId,
        source: SourceLocation,
        path: PathBuf,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let cx = &mut workspace_window
            .update(cx, |_, window, cx| window.to_async(cx))
            .context("the project window is closed")?;
        let opened = workspace.update_in(cx, |workspace, window, cx| {
            let pane = workspace
                .pane_for_item_id(preview_id)
                .unwrap_or_else(|| workspace.active_pane().clone());
            workspace.open_paths(
                vec![path],
                OpenOptions {
                    visible: Some(OpenVisible::None),
                    ..Default::default()
                },
                Some(pane.downgrade()),
                window,
                cx,
            )
        })?;
        let item = opened
            .await
            .into_iter()
            .next()
            .flatten()
            .context("the source file could not be opened")??;
        if let Some((editor, (row, column))) = item.downcast::<Editor>().zip(source.position()) {
            editor.update_in(cx, |editor, window, cx| {
                // The column counts characters, and the file may have changed
                // since the page was built.
                if let Some(buffer) = editor.buffer().read(cx).as_singleton() {
                    let point = buffer
                        .read(cx)
                        .snapshot()
                        .point_from_external_input(row, column);
                    editor.go_to_singleton_buffer_point(point, window, cx);
                }
            })?;
        }
        Ok(())
    }

    fn rebuild_pages(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.pages.len() {
            self.run_script(Source::Panel(index), "rebuildAtCurrentRoute(false)", cx);
        }
    }

    pub fn retry_broken_pages(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.pages.len() {
            if self.pages.get(index).is_some_and(|page| page.is_broken) {
                self.run_script(Source::Panel(index), "rebuildAtCurrentRoute(true)", cx);
            }
        }
    }

    fn reload(&mut self, _: &ReloadPreview, window: &mut Window, cx: &mut Context<Self>) {
        if self.error.is_some() || self.pages.iter().any(|page| page.panel.is_none()) {
            self.start(window, cx);
        } else {
            self.rebuild_pages(cx);
        }
    }

    fn pick_element(&mut self, _: &PickElement, _: &mut Window, cx: &mut Context<Self>) {
        self.set_picking(!self.is_picking, cx);
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        let (panel, script) = match &self.detail {
            Some(detail) => (detail.page, "window.launcherCloseDetail?.()"),
            None if self.is_picking => return self.set_picking(false, cx),
            None => (self.active_panel, "window.launcherCloseMore?.()"),
        };
        self.run_script(Source::Panel(panel), script, cx);
    }

    fn toggle_panel(&mut self, _: &ToggleDebugPanel, _: &mut Window, cx: &mut Context<Self>) {
        let shown = if self.has_phones() {
            &mut self.layout.shows_side
        } else {
            &mut self.layout.shows_bottom
        };
        *shown = !*shown;
        cx.emit(PreviewEvent::LayoutChanged);
        cx.notify();
    }

    fn set_picking(&mut self, is_picking: bool, cx: &mut Context<Self>) {
        self.is_picking = is_picking;
        for index in 0..self.pages.len() {
            self.run_script(
                Source::Panel(index),
                &format!("launcherPick({is_picking})"),
                cx,
            );
        }
        cx.notify();
    }

    /// Animations and polling stop while nobody can see them, and after a
    /// while the pages give their memory back.
    pub fn set_hidden(&mut self, is_hidden: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_hidden == is_hidden {
            return;
        }
        self.is_hidden = is_hidden;
        let is_visible = !is_hidden;
        for index in 0..self.pages.len() {
            self.run_script(
                Source::Panel(index),
                &format!("window.launcherSetVisible?.({is_visible})"),
                cx,
            );
            self.run_script(
                Source::Page(index),
                &format!("window.launcherCEFOverlayVisible?.({is_visible})"),
                cx,
            );
        }
        if is_hidden {
            self.release = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RELEASE_DELAY).await;
                this.update(cx, |this, _| this.close_web_views()).ok();
            });
        } else {
            self.release = Task::ready(());
            if self.error.is_none() && self.pages.iter().all(|page| page.panel.is_none()) {
                self.start(window, cx);
            }
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().toolbar_background)
            .child(self.render_tools(cx))
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).color(Color::Error).truncate()),
            )
    }

    /// Says that an AI operates the pages, and lets the user stop it.
    fn render_activity(cx: &App) -> Option<impl IntoElement + use<>> {
        let is_stopped = match crate::control::activity(cx) {
            Activity::Idle => return None,
            Activity::Operating => false,
            Activity::Stopped => true,
        };
        let (text, action) = if is_stopped {
            (t("AI Stopped"), t("Let AI Operate"))
        } else {
            (t("AI Is Operating"), t("Stop"))
        };
        Some(
            h_flex()
                .gap_1()
                .child(Label::new(text).color(Color::Warning))
                .child(
                    Button::new("stop-control", action)
                        .style(ButtonStyle::Filled)
                        .on_click(move |_, _, cx| crate::control::set_stopped(!is_stopped, cx)),
                ),
        )
    }

    pub fn render_tools(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .flex_none()
            .gap_1()
            .children(Self::render_activity(cx))
            .child(
                IconButton::new("reload-preview", IconName::RotateCw)
                    .tooltip(|_, cx| Tooltip::for_action(t("Reload Page"), &ReloadPreview, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reload(&ReloadPreview, window, cx);
                    })),
            )
            .child(
                IconButton::new("pick-element", IconName::Crosshair)
                    .toggle_state(self.is_picking)
                    .tooltip(|_, cx| Tooltip::for_action(t("Pick an Element"), &PickElement, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pick_element(&PickElement, window, cx);
                    })),
            )
            .child(
                IconButton::new("toggle-debug-panel", IconName::Debug)
                    .toggle_state(self.shows_panel())
                    .tooltip(|_, cx| {
                        Tooltip::for_action(t("Toggle Debug Panel"), &ToggleDebugPanel, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_panel(&ToggleDebugPanel, window, cx);
                    })),
            )
            .when(self.is_tab, |this| {
                this.child(
                    IconButton::new("toggle-side-panels", IconName::ThreadsSidebarLeftOpen)
                        .tooltip(Tooltip::text(t("Hide or Show All Side Panels")))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_side_panels(window, cx)),
                        ),
                )
            })
            .child(if self.is_tab {
                IconButton::new("open-in-window", IconName::Maximize)
                    .tooltip(Tooltip::text(t("Open in Tool Window")))
                    .on_click(cx.listener(|this, _, window, cx| this.open_in_window(window, cx)))
            } else {
                IconButton::new("move-to-tab", IconName::Tab)
                    .tooltip(Tooltip::text(t("Move to Zed Tab")))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::MoveToTab)))
            })
    }

    /// Zed's own command for all docks leaves out the sidebar with the threads.
    fn toggle_side_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let docks = workspace.read(cx).all_docks().map(Clone::clone);
        let multi_workspace = workspace
            .read(cx)
            .multi_workspace()
            .and_then(|multi_workspace| multi_workspace.upgrade());
        let open = HiddenSidePanels {
            docks: docks
                .iter()
                .map(|dock| dock.read(cx))
                .filter(|dock| dock.is_open())
                .map(|dock| dock.position())
                .collect(),
            sidebar: multi_workspace
                .as_ref()
                .is_some_and(|multi_workspace| multi_workspace.read(cx).sidebar_open()),
        };
        let hide = !open.docks.is_empty() || open.sidebar;
        let affected = if hide {
            self.hidden_side_panels = Some(open.clone());
            open
        } else {
            self.hidden_side_panels.take().unwrap_or(HiddenSidePanels {
                docks: vec![DockPosition::Left],
                sidebar: false,
            })
        };
        window.defer(cx, move |window, cx| {
            for dock in docks {
                dock.update(cx, |dock, cx| {
                    if affected.docks.contains(&dock.position()) {
                        dock.set_open(!hide, window, cx);
                    }
                });
            }
            if let Some(multi_workspace) = multi_workspace.filter(|_| affected.sidebar) {
                multi_workspace.update(cx, |multi_workspace, cx| {
                    if hide {
                        multi_workspace.close_sidebar(window, cx);
                    } else {
                        multi_workspace.open_sidebar(cx);
                    }
                });
            }
        });
    }

    fn open_in_window(&self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self
            .config
            .preview_groups()
            .iter()
            .position(|group| self.shows(group));
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    ToolWindow::open(workspace, index, window, cx);
                })
                .log_err();
        });
    }

    /// Shrinks the phones until all of them fit beside their panel.
    fn scale_phones(&mut self) {
        let Some(area) = self.page_area.filter(|_| self.has_phones()) else {
            return;
        };
        let phones = self
            .pages
            .iter()
            .map(PreviewPage::outer_size)
            .collect::<Vec<_>>();
        let panel_width = if self.shows_panel() {
            self.side_width().unwrap_or(MIN_SIDE_PANEL_WIDTH)
        } else {
            0.
        };
        let scale = phone_scale(
            area.width.as_f32() - panel_width,
            area.height.as_f32() - ADDRESS_BAR_HEIGHT - PHONE_MARGIN * 3.,
            &phones,
        );
        for page in &mut self.pages {
            let (width, _) = page.phone_size();
            page.set_zoom(phone_zoom(width, scale));
        }
    }

    fn side_width(&self) -> Option<f32> {
        let width = self.layout.side_width?;
        let phones_width: f32 = self
            .pages
            .iter()
            .map(|page| page.outer_size().0 * MIN_PHONE_SCALE + PHONE_GAP)
            .sum();
        let maximum = self.page_area?.width.as_f32() - phones_width - PHONE_GAP;
        Some(width.min(maximum).max(MIN_SIDE_PANEL_WIDTH))
    }

    fn measure_page_area(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let measured = self.page_area;
        canvas(
            move |bounds, window, cx| {
                if measured != Some(bounds.size) {
                    window.defer(cx, move |_, cx| {
                        this.update(cx, |this, cx| {
                            this.page_area = Some(bounds.size);
                            cx.notify();
                        })
                        .ok();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    fn render_page(&self, page: &PreviewPage, cx: &App) -> AnyElement {
        if page.is_phone() {
            return Self::render_phone(page).into_any_element();
        }
        let shows_name = self.pages.len() > 1;
        v_flex()
            .h_full()
            .min_w_0()
            .flex_1()
            .when(shows_name || page.status.is_some(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .h(px(PAGE_NAME_HEIGHT))
                        .flex_none()
                        .px_2()
                        .gap_2()
                        .bg(cx.theme().colors().editor_background)
                        .when(shows_name, |this| {
                            this.child(Label::new(page.project.name.clone()).single_line())
                        })
                        .when_some(page.status.clone(), |this, status| {
                            this.child(Label::new(status).color(Color::Muted).truncate())
                        }),
                )
            })
            .children(page.web_view.as_ref().map(|web_view| {
                div()
                    .min_h_0()
                    .w_full()
                    .flex_1()
                    .child(web_view.native_view().clone())
            }))
            .into_any_element()
    }

    /// The address bar is as wide as the phone below it.
    fn render_phone(page: &PreviewPage) -> impl IntoElement + use<> {
        let (width, height) = page.phone_size();
        let (width, height) = ((width * page.zoom).round(), (height * page.zoom).ceil());
        let model_edge = page.model.edge();
        let edge = (model_edge.width * page.zoom).round();
        let radius = px(model_edge.corner_radius * page.zoom);
        let screen = page.web_view.as_ref().map(|web_view| {
            div()
                .absolute()
                .left(px(edge))
                .top(px(edge))
                .w(px(width))
                .h(px(height))
                .child(web_view.native_view().clone())
        });
        v_flex()
            .h_full()
            .flex_none()
            .w(px(width + edge * 2.))
            .pt(px(PHONE_MARGIN))
            .gap(px(PHONE_MARGIN))
            .children(page.address_bar.clone())
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(height + edge * 2.))
                    .rounded(radius)
                    .children(screen)
                    .when(page.model != PhoneModel::Plain, |this| {
                        this.children(Self::render_side_buttons(page))
                            .child(
                                // Painted over the page, so that its inner
                                // corners round the screen.
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(radius)
                                    .border(px(edge))
                                    .border_color(rgb(0xd8d8dc)),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(radius)
                                    .border_1()
                                    .border_color(rgb(0xb4b4ba)),
                            )
                    }),
            )
    }

    /// Volume on the left and power on the right.
    fn render_side_buttons(page: &PreviewPage) -> Vec<impl IntoElement + use<>> {
        let button = |is_left: bool, top: f32, height: f32| {
            div()
                .absolute()
                .top(px(top * page.zoom))
                .h(px(height * page.zoom))
                .w(px(4.))
                .map(|this| {
                    if is_left {
                        this.left(px(-2.))
                    } else {
                        this.right(px(-2.))
                    }
                })
                .rounded_xs()
                .bg(rgb(0xb4b4ba))
        };
        vec![
            button(true, 170., 56.),
            button(true, 238., 56.),
            button(false, 200., 90.),
        ]
    }

    fn render_detail(&self) -> Option<impl IntoElement + use<>> {
        let detail = self.detail.as_ref()?;
        Some(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(detail.web_view.native_view().clone()),
        )
    }

    fn render_panel(&self, index: usize) -> impl IntoElement + use<> {
        div().flex_1().min_h_0().w_full().children(
            self.web_view(Source::Panel(index))
                .map(|panel| panel.native_view().clone()),
        )
    }

    /// Phones leave room beside them, so their panels are there, one tab for
    /// each phone.
    fn render_side_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let tabs = self
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| {
                Button::new(("debug-panel", index), page.project.name.clone())
                    .toggle_state(index == self.active_panel)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_panel = index;
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        let divider = div()
            .id("side-panel-divider")
            .h_full()
            .w(px(6.))
            .flex_none()
            .bg(colors.border)
            .cursor_col_resize()
            .on_drag(DraggedSideDivider, |_, _, _, cx| cx.new(|_| Empty))
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.layout.side_width = None;
                    cx.emit(PreviewEvent::LayoutChanged);
                    cx.notify();
                }
            }));
        let panel = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .when(tabs.len() > 1, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .border_b_1()
                        .border_color(colors.border)
                        .bg(colors.tab_bar_background)
                        .children(tabs),
                )
            })
            .children(self.render_detail())
            .child(self.render_panel(self.active_panel));
        h_flex()
            .h_full()
            .flex_1()
            .min_w(px(self.side_width().unwrap_or(MIN_SIDE_PANEL_WIDTH)))
            .child(divider)
            .child(panel)
    }

    fn resize_side_panel(
        &mut self,
        event: &DragMoveEvent<DraggedSideDivider>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.layout.side_width = Some((event.bounds.right() - event.event.position.x).as_f32());
        // What is remembered is the width that fits, not how far the mouse went.
        self.layout.side_width = self.side_width();
        cx.emit(PreviewEvent::LayoutChanged);
        cx.notify();
    }

    fn render_bottom_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        v_flex()
            .w_full()
            .flex_none()
            .h(px(self.layout.bottom_height))
            .max_h(relative(MAX_PANEL_SHARE))
            .child(
                div()
                    .id("debug-panel-divider")
                    .w_full()
                    .h(px(6.))
                    .flex_none()
                    .bg(cx.theme().colors().border)
                    .cursor_row_resize()
                    .on_drag(DraggedDivider, |_, _, _, cx| cx.new(|_| Empty)),
            )
            .child(self.render_panel(self.active_panel))
    }

    fn resize_panel(
        &mut self,
        event: &DragMoveEvent<DraggedDivider>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let maximum = (event.bounds.size.height - px(MIN_PAGE_HEIGHT)).max(px(MIN_PANEL_HEIGHT));
        self.layout.bottom_height = (event.bounds.bottom() - event.event.position.y)
            .clamp(px(MIN_PANEL_HEIGHT), maximum)
            .as_f32();
        cx.emit(PreviewEvent::LayoutChanged);
        cx.notify();
    }
}

/// The scale at which phones side by side fit, never above their real size.
fn phone_scale(width: f32, height: f32, phones: &[(f32, f32)]) -> f32 {
    let phones_width: f32 = phones.iter().map(|(width, _)| width).sum();
    let phones_height = phones.iter().map(|(_, height)| *height).fold(1., f32::max);
    let gaps = PHONE_GAP * (phones.len() as f32 + 1.);
    let width_scale = (width - gaps) / phones_width.max(1.);
    // Layouts settle in steps rather than at every pixel of a resize.
    let scale = (width_scale.min(height / phones_height) * 100.).floor() / 100.;
    scale.clamp(MIN_PHONE_SCALE, 1.)
}

/// Pages see a whole number of pixels, rounded down, so the zoom must not leave
/// a phone one pixel narrower than it is.
fn phone_zoom(width: f32, scale: f32) -> f32 {
    if scale < 1. {
        (width * scale).floor() / (width + 0.3)
    } else {
        1.
    }
}

fn reserve_actions(web_view: &WebView) {
    let native_view = web_view.native_view();
    native_view.reserve_action::<crate::HideToolWindow>();
    native_view.reserve_action::<crate::ToggleToolWindowFullScreen>();
    native_view.reserve_action::<zed_actions::Quit>();
    native_view.reserve_action::<crate::OpenLauncher>();
    native_view.reserve_action::<crate::OpenPreview>();
    native_view.reserve_action::<PickElement>();
    native_view.reserve_action::<ReloadPreview>();
    native_view.reserve_action::<ToggleDebugPanel>();
    native_view.reserve_action::<workspace::CloseActiveItem>();
    native_view.reserve_action::<workspace::ToggleFileFinder>();
    native_view.reserve_action::<zed_actions::OpenSettings>();
    native_view.reserve_action::<zed_actions::command_palette::Toggle>();
}

fn action(request: &Value) -> &str {
    request["action"].as_str().unwrap_or_default()
}

fn done() -> Task<Result<Value>> {
    Task::ready(Ok(json!({ "ok": true })))
}

fn copy_text(request: &Value, cx: &mut App) -> Result<()> {
    let text = request["text"]
        .as_str()
        .context("there is no text to copy")?;
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
    Ok(())
}

fn route_key(project_id: &str) -> String {
    format!("project_launcher.route.{project_id}")
}

/// The part of an address after the host.
fn address_route(address: &Url) -> String {
    let mut route = address.path().to_string();
    if let Some(query) = address.query() {
        route = format!("{route}?{query}");
    }
    if let Some(fragment) = address.fragment() {
        route = format!("{route}#{fragment}");
    }
    route
}

/// Whether the page's router knows a route. Pages without such a list are
/// taken to have it.
fn has_page_script(route: &str) -> String {
    let path = match route.split_once("#/") {
        Some((_, path)) => format!("/{path}"),
        None => route.to_string(),
    };
    let path = Value::from(path.split(['?', '#']).next().unwrap_or_default());
    format!(
        "!Array.isArray(window.__uniRoutes)||\
         __uniRoutes.some(({{path,alias}})=>path==={path}||alias==={path})"
    )
}

fn page_address(home: &Url, route: &str) -> Option<Url> {
    if !route.starts_with('/') {
        return None;
    }
    home.join(route)
        .ok()
        .filter(|address| address.origin() == home.origin())
}

/// WebKit only gives pages the icon of a copied file, so pages that accept
/// pasted files get their content from here.
fn clipboard_files(cx: &mut App) -> Task<Result<Value>> {
    let entries = cx
        .read_from_clipboard()
        .map(|item| item.into_entries().collect::<Vec<_>>())
        .unwrap_or_default();
    cx.background_spawn(async move {
        let engine = base64::engine::general_purpose::STANDARD;
        let mut files = Vec::new();
        for entry in entries {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => {
                    for path in paths.paths().iter().take(MAX_CLIPBOARD_FILES) {
                        let metadata = std::fs::metadata(path)?;
                        if !metadata.is_file() || metadata.len() > MAX_CLIPBOARD_FILE_BYTES {
                            continue;
                        }
                        files.push(json!({
                            "name": path.file_name().map(|name| name.to_string_lossy()),
                            "type": media_type(path),
                            "data": engine.encode(std::fs::read(path)?),
                        }));
                    }
                }
                ClipboardEntry::Image(image) => files.push(json!({
                    "name": "clipboard.png",
                    "type": image.format.mime_type(),
                    "data": engine.encode(&image.bytes),
                })),
                ClipboardEntry::String(_) => {}
            }
        }
        Ok(json!({ "files": files }))
    })
}

fn media_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "pdf" => "application/pdf",
        "csv" => "text/csv",
        "txt" => "text/plain",
        "json" => "application/json",
        "zip" => "application/zip",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => "application/octet-stream",
    }
}

fn page_command(command: Value) -> String {
    format!("window.launcherCEFCommand({command})")
}

impl Render for ProjectPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_hidden && self.is_tab {
            cx.defer_in(window, |this, window, cx| {
                this.set_hidden(false, window, cx)
            });
        }
        self.scale_phones();
        self.update_address_bars(cx);
        let has_phones = self.has_phones();
        let shows_panel = self.shows_panel();
        let shows_detail_over_page = self.detail.is_some() && !has_phones && shows_panel;
        let pages = if shows_detail_over_page {
            Vec::new()
        } else {
            self.pages
                .iter()
                .map(|page| self.render_page(page, cx))
                .collect::<Vec<_>>()
        };
        v_flex()
            .key_context("ProjectPreview")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::reload))
            .on_action(cx.listener(Self::pick_element))
            .on_action(cx.listener(Self::toggle_panel))
            .on_action(cx.listener(Self::dismiss))
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .when(self.is_tab, |this| this.child(self.render_toolbar(cx)))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .on_drag_move(cx.listener(Self::resize_panel))
                    .on_drag_move(cx.listener(Self::resize_side_panel))
                    .child(
                        h_flex()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .gap(px(PHONE_GAP))
                            .when(has_phones, |this| {
                                this.pl(px(PHONE_GAP)).child(self.measure_page_area(cx))
                            })
                            .justify_center()
                            .children(pages)
                            .when(shows_detail_over_page, |this| {
                                this.children(
                                    self.render_detail()
                                        .map(|detail| v_flex().flex_1().h_full().child(detail)),
                                )
                            })
                            .when(has_phones && shows_panel, |this| {
                                this.child(self.render_side_panel(cx))
                            }),
                    )
                    .when(!has_phones && shows_panel, |this| {
                        this.child(self.render_bottom_panel(cx))
                    }),
            )
    }
}

impl Focusable for ProjectPreview {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PreviewEvent> for ProjectPreview {}

impl Item for ProjectPreview {
    type Event = PreviewEvent;

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title.clone()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Public))
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_workspace(workspace.weak_handle(), window.window_handle());
        // A native view only shows in the window it was created in.
        if self.window != window.window_handle() {
            self.start(window, cx);
        }
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_hidden(true, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_positions_count_from_zero() {
        let position = |line, column| {
            SourceLocation {
                file: "src/page.vue".into(),
                line,
                column,
            }
            .position()
        };
        assert_eq!(position(Some(12), Some(5)), Some((11, 4)));
        assert_eq!(position(Some(12), None), Some((11, 0)));
        assert_eq!(position(None, Some(5)), None);
    }

    #[test]
    fn phones_shrink_only_when_they_do_not_fit() {
        let phones = [(393., 852.), (393., 852.)];
        assert_eq!(phone_scale(1320., 960., &phones), 1.);
        assert_eq!(phone_scale(1320., 639., &phones), 0.75);
        assert_eq!(phone_scale(441., 960., &phones), 0.5);
        assert_eq!(phone_scale(10., 10., &phones), MIN_PHONE_SCALE);

        for step in 30..100 {
            let zoom = phone_zoom(393., step as f32 / 100.);
            let view_width = (393. * zoom).round();
            assert_eq!((view_width / zoom).floor(), 393.);
        }
        assert_eq!(phone_zoom(393., 1.), 1.);
    }

    #[test]
    fn routes_stay_on_the_project() -> Result<()> {
        let home = Url::parse("http://127.0.0.1:5173/")?;
        assert_eq!(
            page_address(&home, "/#/list?page=2").map(String::from),
            Some("http://127.0.0.1:5173/#/list?page=2".to_string())
        );
        let address = Url::parse("http://127.0.0.1:5173/?from=home#/pages/list?page=2")?;
        assert_eq!(address_route(&address), "/?from=home#/pages/list?page=2");
        assert!(has_page_script("/#/pages/list?page=2").contains(r#"path==="/pages/list"||"#));
        assert!(has_page_script("/about?page=2").contains(r#"path==="/about"||"#));
        assert_eq!(page_address(&home, "//example.com/"), None);
        assert_eq!(page_address(&home, "https://example.com/"), None);
        Ok(())
    }
}
