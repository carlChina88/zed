use crate::Dismiss;
use editor::{Editor, EditorEvent, actions::SelectAll};
use gpui::{
    ClipboardItem, Context, Entity, EventEmitter, Focusable, MouseButton, Render, ScrollHandle,
    SharedString, Subscription, Window, deferred, prelude::*,
};
use i18n::t;
use serde::Deserialize;
use ui::{ButtonLike, Indicator, Tooltip, prelude::*};
use zed_actions::editor::{MoveDown, MoveUp};

pub const ADDRESS_BAR_HEIGHT: f32 = 46.;
/// Room for the path of an address and its parameters below.
const ADDRESS_HEIGHT: f32 = 38.;
/// Two lines of small text fill the field without cutting letters off.
const ADDRESS_LINE_HEIGHT: f32 = 1.25;
/// A longer path is written smaller, on two lines.
const SHORT_PATH_LENGTH: usize = 22;
const BUTTON_HEIGHT: f32 = 34.;
const BUTTON_ICON_SIZE: f32 = 22.;
const MAX_EDITOR_LINES: usize = 8;
/// Below this width, the address needs the room of the less used buttons.
const COMPACT_WIDTH: f32 = 300.;
const MAX_LIST_HEIGHT: f32 = 320.;
const MAX_SHOWN_ERRORS: usize = 99;

pub enum AddressBarEvent {
    Back,
    Forward,
    Reload,
    Home,
    Open(String),
    OpenInOther,
    ShowErrors,
    ListVisitedPages,
    ForgetVisitedPages,
    Leave,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AddressBarState {
    pub address: SharedString,
    /// The address with its host.
    pub url: SharedString,
    /// Shown in place of the address.
    pub notice: Option<SharedString>,
    pub error_count: usize,
    pub width: f32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct VisitedPage {
    route: String,
    #[serde(default)]
    name: String,
}

/// The address of one phone, above that phone.
pub struct AddressBar {
    project_name: SharedString,
    other_project_name: Option<SharedString>,
    state: AddressBarState,
    editor: Entity<Editor>,
    is_editing: bool,
    /// The list shows every page until the user types something.
    filter: Option<String>,
    visited: Vec<VisitedPage>,
    selected: Option<usize>,
    list_scroll: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<AddressBarEvent> for AddressBar {}

impl AddressBar {
    pub fn new(
        project_name: SharedString,
        other_project_name: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, MAX_EDITOR_LINES, window, cx);
            editor.set_placeholder_text(t("Enter a page address"), window, cx);
            editor
        });
        let subscriptions = [
            cx.on_blur(&editor.focus_handle(cx), window, |this, _, cx| {
                this.stop_editing(cx)
            }),
            cx.subscribe(&editor, |this, editor, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) && this.is_editing {
                    let text = editor.read(cx).text(cx);
                    this.filter = (text != this.state.address.as_ref()).then_some(text);
                    this.selected = None;
                    cx.notify();
                }
            }),
        ];
        Self {
            project_name,
            other_project_name,
            state: AddressBarState::default(),
            editor,
            is_editing: false,
            filter: None,
            visited: Vec::new(),
            selected: None,
            list_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn set_state(&mut self, state: AddressBarState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }

    pub fn set_visited(&mut self, visited: Vec<VisitedPage>, cx: &mut Context<Self>) {
        self.visited = visited;
        self.selected = None;
        cx.notify();
    }

    fn start_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_editing = true;
        self.filter = None;
        self.selected = None;
        self.list_scroll = ScrollHandle::new();
        let address = self.state.address.clone();
        self.editor.update(cx, |editor, cx| {
            editor.set_text(address.to_string(), window, cx);
            editor.select_all(&SelectAll, window, cx);
        });
        window.focus(&self.editor.focus_handle(cx), cx);
        cx.emit(AddressBarEvent::ListVisitedPages);
        cx.notify();
    }

    fn stop_editing(&mut self, cx: &mut Context<Self>) {
        self.is_editing = false;
        cx.notify();
    }

    fn shown_pages(&self) -> Vec<&VisitedPage> {
        filter_pages(&self.visited, self.filter.as_deref().unwrap_or_default())
    }

    fn open(&mut self, address: String, cx: &mut Context<Self>) {
        self.stop_editing(cx);
        cx.emit(if address.trim().is_empty() {
            AddressBarEvent::Leave
        } else {
            AddressBarEvent::Open(address)
        });
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let selected = self
            .selected
            .and_then(|index| Some(self.shown_pages().get(index)?.route.clone()));
        let address =
            selected.unwrap_or_else(|| self.editor.read(cx).text(cx).replace(['\n', '\r'], ""));
        self.open(address, cx);
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.is_editing {
            self.stop_editing(cx);
            cx.emit(AddressBarEvent::Leave);
        } else {
            cx.propagate();
        }
    }

    fn select(&mut self, is_next: bool, cx: &mut Context<Self>) {
        let count = self.shown_pages().len();
        self.selected = next_selection(self.selected, count, is_next);
        if let Some(selected) = self.selected {
            self.list_scroll.scroll_to_item(selected);
        }
        cx.notify();
    }

    fn button(
        id: &'static str,
        icon: Icon,
        tooltip: SharedString,
        event: fn() -> AddressBarEvent,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        ButtonLike::new(id)
            // The narrow padding of this size leaves the room to the address.
            .size(ButtonSize::Default)
            .height(px(BUTTON_HEIGHT).into())
            .child(
                icon.size(IconSize::Custom(rems_from_px(BUTTON_ICON_SIZE)))
                    .color(Color::Default),
            )
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(event())))
    }

    fn render_address(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let project_name = self.project_name.clone();
        let (path, parameters) = split_address(&self.state.address);
        let lines = match &self.state.notice {
            Some(notice) => {
                v_flex().child(Label::new(notice.clone()).color(Color::Muted).truncate())
            }
            None if parameters.is_empty() && path.len() <= SHORT_PATH_LENGTH => {
                v_flex().child(Label::new(path.to_string()).truncate())
            }
            None if parameters.is_empty() => v_flex().child(
                div()
                    .text_ui_sm(cx)
                    .line_height(relative(ADDRESS_LINE_HEIGHT))
                    .line_clamp(2)
                    .child(path.to_string()),
            ),
            None => v_flex()
                .line_height(relative(ADDRESS_LINE_HEIGHT))
                .child(
                    Label::new(path.to_string())
                        .size(LabelSize::Small)
                        .truncate(),
                )
                .child(
                    Label::new(parameters.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
        };
        let tooltip = self
            .state
            .notice
            .clone()
            .unwrap_or_else(|| self.state.address.clone());
        h_flex()
            .id("address")
            .flex_1()
            .min_w_0()
            .h(px(ADDRESS_HEIGHT))
            .px_2()
            .rounded_sm()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.editor_background)
            .cursor_text()
            // It would lie over the address being edited.
            .when(!self.is_editing, |this| {
                this.tooltip(move |_, cx| {
                    Tooltip::with_meta(project_name.clone(), None, tooltip.clone(), cx)
                })
            })
            .on_click(cx.listener(|this, _, window, cx| this.start_editing(window, cx)))
            .child(lines.flex_1().min_w_0())
    }

    /// Lies over the bar and the phone, so that the whole address fits however
    /// long it is.
    fn render_editing(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        v_flex()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .occlude()
            // The address keeps the focus, whose loss closes this.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .rounded_md()
            .border_1()
            .border_color(colors.border_focused)
            .bg(colors.elevated_surface_background)
            .shadow_md()
            .child(
                h_flex()
                    .w_full()
                    .min_h(px(ADDRESS_BAR_HEIGHT - 2.))
                    .items_start()
                    .p_2()
                    .gap_1()
                    .bg(colors.editor_background)
                    .rounded_t_md()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(div().flex_1().min_w_0().child(self.editor.clone()))
                    .child(
                        IconButton::new("copy-address", IconName::Copy)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text(t("Copy Full Address")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.state.url.to_string(),
                                ));
                            })),
                    ),
            )
            .child(self.render_visited_pages(cx))
    }

    fn render_errors(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let count = self.state.error_count;
        if count == 0 {
            return None;
        }
        let label = if count > MAX_SHOWN_ERRORS {
            format!("{MAX_SHOWN_ERRORS}+")
        } else {
            count.to_string()
        };
        Some(
            ButtonLike::new("page-errors")
                .size(ButtonSize::Medium)
                .child(
                    h_flex()
                        .gap_1()
                        .child(Indicator::dot().color(Color::Error))
                        .child(Label::new(label).size(LabelSize::Small).color(Color::Error)),
                )
                .tooltip(Tooltip::text(t("Show the Latest Error")))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(AddressBarEvent::ShowErrors))),
        )
    }

    fn render_visited_pages(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let pages = self.shown_pages();
        let rows = pages
            .iter()
            .enumerate()
            .map(|(index, page)| {
                let route = page.route.clone();
                v_flex()
                    .id(("visited-page", index))
                    .w_full()
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .hover(|this| this.bg(colors.element_hover))
                    .when(self.selected == Some(index), |this| {
                        this.bg(colors.element_selected)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.open(route.clone(), cx)))
                    .child(Label::new(display_route(&page.route).to_string()).truncate())
                    .when(!page.name.is_empty(), |this| {
                        this.child(
                            Label::new(page.name.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                    })
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .justify_between()
                    .child(
                        Label::new(if pages.is_empty() {
                            t("No visited pages")
                        } else {
                            t("Visited Pages")
                        })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    )
                    .when(!self.visited.is_empty(), |this| {
                        this.child(
                            Button::new("forget-visited-pages", t("Clear"))
                                .label_size(LabelSize::XSmall)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_visited(Vec::new(), cx);
                                    cx.emit(AddressBarEvent::ForgetVisitedPages);
                                })),
                        )
                    }),
            )
            .child(
                v_flex()
                    .id("visited-pages")
                    .w_full()
                    .max_h(px(MAX_LIST_HEIGHT))
                    .overflow_y_scroll()
                    .track_scroll(&self.list_scroll)
                    .children(rows),
            )
    }
}

impl Render for AddressBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_compact = self.state.width < COMPACT_WIDTH;
        let colors = cx.theme().colors();
        let (border, background) = (colors.border, colors.elevated_surface_background);
        h_flex()
            .relative()
            .w_full()
            .h(px(ADDRESS_BAR_HEIGHT))
            .px_1()
            .gap_0p5()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(background)
            .on_action(cx.listener(Self::confirm))
            // The editor would move its cursor between the lines of a long
            // address instead of leaving these keys to the list.
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.select(true, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.select(false, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select(false, cx)))
            .child(Self::button(
                "page-back",
                Icon::new(IconName::ArrowLeft),
                t("Back").into(),
                || AddressBarEvent::Back,
                cx,
            ))
            .when(!is_compact, |this| {
                this.child(Self::button(
                    "page-forward",
                    Icon::new(IconName::ArrowRight),
                    t("Forward").into(),
                    || AddressBarEvent::Forward,
                    cx,
                ))
            })
            .child(Self::button(
                "page-reload",
                Icon::new(IconName::RotateCw),
                t("Reload This Phone").into(),
                || AddressBarEvent::Reload,
                cx,
            ))
            .when(!is_compact, |this| {
                this.child(Self::button(
                    "page-home",
                    Icon::from_path("icons/project_launcher/house.svg"),
                    t("Home Page").into(),
                    || AddressBarEvent::Home,
                    cx,
                ))
            })
            .child(self.render_address(cx))
            .children(self.render_errors(cx))
            .children(self.other_project_name.clone().map(|name| {
                Self::button(
                    "open-in-other",
                    Icon::new(IconName::ArrowRightLeft),
                    format!("{} {name}", t("Open This Page in")).into(),
                    || AddressBarEvent::OpenInOther,
                    cx,
                )
            }))
            .when(self.is_editing, |this| {
                this.child(deferred(self.render_editing(cx)).with_priority(1))
            })
    }
}

/// Routes are shown without the part that all of them start with.
pub fn display_route(route: &str) -> &str {
    let route = route.strip_prefix('/').unwrap_or(route);
    match route.strip_prefix("#/").unwrap_or(route) {
        "" => "/",
        route => route,
    }
}

/// The path and the parameters after it.
fn split_address(address: &str) -> (&str, &str) {
    address.split_once('?').unwrap_or((address, ""))
}

fn filter_pages<'a>(pages: &'a [VisitedPage], filter: &str) -> Vec<&'a VisitedPage> {
    let filter = filter.trim().to_lowercase();
    pages
        .iter()
        .filter(|page| {
            display_route(&page.route).to_lowercase().contains(&filter)
                || page.name.to_lowercase().contains(&filter)
        })
        .collect()
}

fn next_selection(selected: Option<usize>, count: usize, is_next: bool) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match (selected, is_next) {
        (Some(index), true) if index < last => index + 1,
        (Some(index), false) if index > 0 => index - 1,
        (_, true) => 0,
        (_, false) => last,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visited_pages_match_their_address_or_name() {
        let page = |route: &str, name: &str| VisitedPage {
            route: route.to_string(),
            name: name.to_string(),
        };
        let pages = [page("/#/pages/list", "商品"), page("/about?from=List", "")];
        assert_eq!(filter_pages(&pages, "").len(), 2);
        assert_eq!(filter_pages(&pages, " LIST ").len(), 2);
        assert_eq!(filter_pages(&pages, "商品"), [&pages[0]]);
        assert!(filter_pages(&pages, "#/").is_empty());
        assert_eq!(display_route("/#/pages/list"), "pages/list");
        assert_eq!(display_route("/#/"), "/");
    }

    #[test]
    fn addresses_split_into_path_and_parameters() {
        assert_eq!(
            split_address("pages/list?a=1&b=?"),
            ("pages/list", "a=1&b=?")
        );
        assert_eq!(split_address("pages/list"), ("pages/list", ""));
    }

    #[test]
    fn the_selection_wraps_around() {
        assert_eq!(next_selection(None, 0, true), None);
        assert_eq!(next_selection(None, 3, true), Some(0));
        assert_eq!(next_selection(None, 3, false), Some(2));
        assert_eq!(next_selection(Some(2), 3, true), Some(0));
        assert_eq!(next_selection(Some(0), 3, false), Some(2));
        assert_eq!(next_selection(Some(1), 3, false), Some(0));
    }
}
