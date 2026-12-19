//! The window's own title bar: the product name over the session list, the
//! open session's project and title over the feed (with its agent and
//! state while the window shows one pane), the panel toggles and the window
//! buttons.
//!
//! The bar replaces the system caption. Windows moves the window from the
//! drag areas and handles the three window buttons itself through their
//! hit-test areas (`WindowControlArea`), so snapping, double-click to
//! maximize and the maximize button's snap layouts work as usual. The
//! toggles sit outside the drag areas, so a click on them is a click.

use gpui_kit::component::{IconName, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Action, AnyElement, App, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Rems, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    WindowControlArea, div,
};

use super::{half_px, icon, icon_button, project_mark_in, vertical_divider};
use crate::theme::{NavakTokens, px_rems};
use crate::ui::strings::TitleBarStrings;

/// Height of the bar and of the window buttons.
pub const BAR_PX: u16 = 44;
/// Width of a window button.
const WINDOW_BUTTON_PX: u16 = 46;
/// The red of the close button under the pointer, as Windows draws it.
const CLOSE_HOVER: u32 = 0xc42b1c;

/// The open session, as the bar names it.
#[derive(Clone, Debug, PartialEq)]
pub struct Heading {
    /// The project's name.
    pub project: SharedString,
    /// The session's title.
    pub title: SharedString,
    /// The hue of the project's mark, the one the session list and the
    /// feed give it.
    pub hue: usize,
}

/// One toggle of a panel.
pub struct Toggle {
    /// Stable id.
    pub id: &'static str,
    /// Its icon.
    pub icon: IconName,
    /// Its name, for the tooltip.
    pub label: &'static str,
    /// Whether the panel shows.
    pub on: bool,
    /// What a click does.
    pub action: Box<dyn Action>,
}

/// Everything the bar shows.
pub struct TitleBarModel<'a> {
    /// The product name over the session list.
    pub app_name: &'static str,
    /// Width of the session list under the left part.
    pub list_width: Rems,
    /// The session in front, if any.
    pub heading: Option<Heading>,
    /// What the session runs and its state, right of the title; only while
    /// the window shows one pane (see [`header_plan`]).
    pub details: Option<AnyElement>,
    /// The panel toggles, left to right.
    pub toggles: Vec<Toggle>,
    /// Texts.
    pub strings: &'a TitleBarStrings,
    /// Whether this is the window's own bar: its free space moves the window
    /// and its buttons act on it. A preview of the bar draws the same and
    /// does neither.
    pub live: bool,
}

/// The bar.
pub fn title_bar(
    t: &NavakTokens,
    model: TitleBarModel<'_>,
    window: &Window,
    _cx: &App,
) -> AnyElement {
    let bar = px_rems(BAR_PX);
    h_flex()
        .id("title-bar")
        .flex_none()
        .w_full()
        .h(bar)
        .bg(t.surface.canvas)
        .text_color(t.text.primary)
        .child(brand(t, model.app_name, model.list_width, model.live))
        .child(heading(
            t,
            model.heading.as_ref(),
            model.strings,
            model.live,
        ))
        // Outside the drag area, so its link takes clicks.
        .children(model.details.map(|details| {
            h_flex()
                .flex_none()
                .h_full()
                .pr(px_rems(16))
                .items_center()
                .child(details)
        }))
        .child(
            h_flex().flex_none().gap(px_rems(4)).children(
                model
                    .toggles
                    .into_iter()
                    .map(|toggle| toggle_button(t, toggle)),
            ),
        )
        .child(vertical_divider(t, 18).mx(px_rems(8)))
        .child(window_button(
            t,
            "window-minimize",
            IconName::WindowMinimize,
            WindowControlArea::Min,
            false,
            model.live,
        ))
        .child(window_button(
            t,
            "window-maximize",
            if window.is_maximized() {
                IconName::WindowRestore
            } else {
                IconName::WindowMaximize
            },
            WindowControlArea::Max,
            false,
            model.live,
        ))
        .child(window_button(
            t,
            "window-close",
            IconName::WindowClose,
            WindowControlArea::Close,
            true,
            model.live,
        ))
        .into_any_element()
}

/// The product name over the session list, in the list's own tone.
fn brand(t: &NavakTokens, name: &'static str, width: Rems, live: bool) -> Div {
    h_flex()
        .flex_none()
        .w(width)
        .h_full()
        .pl(px_rems(16))
        .gap(px_rems(12))
        .items_center()
        .bg(t.surface.panel)
        .border_r_1()
        .border_color(t.border.hairline)
        .when(live, |part| {
            part.window_control_area(WindowControlArea::Drag)
        })
        .child(icon(IconName::PanelLeft, 16, t.text.tertiary))
        .child(
            div()
                .text_size(half_px(14.5))
                .line_height(px_rems(19))
                .font_weight(FontWeight::SEMIBOLD)
                .child(name),
        )
}

/// Project / title of the open session; the free space is a drag area.
fn heading(
    t: &NavakTokens,
    heading: Option<&Heading>,
    strings: &TitleBarStrings,
    live: bool,
) -> Div {
    let line = |text: SharedString, color| {
        div()
            .text_size(px_rems(14))
            .line_height(px_rems(19))
            .text_color(color)
            .child(text)
    };
    let row = h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .pl(px_rems(20))
        .pr(px_rems(12))
        .gap(px_rems(9))
        .items_center()
        .when(live, |row| row.window_control_area(WindowControlArea::Drag));
    match heading {
        Some(heading) => row
            .child(project_mark_in(t, &heading.project, heading.hue))
            // A long project name gives way before the title does.
            .child(
                line(heading.project.clone(), t.text.secondary)
                    .flex_shrink(2.)
                    .min_w(px_rems(48))
                    .max_w(px_rems(220))
                    .truncate(),
            )
            .child(line("/".into(), t.text.faint).flex_none())
            .child(
                line(heading.title.clone(), t.text.primary)
                    .font_weight(crate::theme::fonts::EMPHASIS)
                    .min_w_0()
                    .truncate(),
            ),
        None => row.child(line(strings.no_session.into(), t.text.tertiary)),
    }
}

fn toggle_button(t: &NavakTokens, toggle: Toggle) -> AnyElement {
    let Toggle {
        id,
        icon: name,
        label,
        on,
        action,
    } = toggle;
    icon_button(t, name, on)
        .id(ElementId::Name(id.into()))
        .role(gpui_kit::Role::Button)
        .aria_label(label)
        .aria_toggled(if on {
            gpui_kit::Toggled::True
        } else {
            gpui_kit::Toggled::False
        })
        .cursor_pointer()
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx)
        })
        .on_click(move |_, window, cx| {
            window.dispatch_action(action.boxed_clone(), cx);
        })
        .into_any_element()
}

fn window_button(
    t: &NavakTokens,
    id: &'static str,
    name: IconName,
    area: WindowControlArea,
    close: bool,
    live: bool,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .w(px_rems(WINDOW_BUTTON_PX))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(t.text.secondary)
        .when(live, |button| button.window_control_area(area))
        .map(|button| {
            if close {
                button.hover(|b| {
                    b.bg(gpui_kit::rgb(CLOSE_HOVER))
                        .text_color(gpui_kit::rgb(0xffffff))
                })
            } else {
                button.hover(|b| b.bg(t.surface.hover).text_color(t.text.primary))
            }
        })
        .child(gpui_kit::component::Icon::new(name).size(px_rems(15)))
        .into_any_element()
}

/// Where the session's heading and details show, by how many panes the
/// window holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderPlan {
    /// The window's bar shows the agent and the state of the session in
    /// front, right of its title.
    pub bar_details: bool,
    /// Each pane's feed shows its own header line.
    pub feed_header: bool,
}

/// One pane: the window's bar already names the session, so it carries the
/// details too and the feed draws no header of its own. Several panes: each
/// feed keeps its header, the bar names the pane in front only.
pub fn header_plan(panes: usize) -> HeaderPlan {
    let split = panes > 1;
    HeaderPlan {
        bar_details: !split,
        feed_header: split,
    }
}

/// The open session for the bar, from the feed's header.
pub fn heading_of(header: Option<&crate::feed_view::Header>) -> Option<Heading> {
    header.map(|header| Heading {
        project: header.project.clone(),
        title: header.title.clone(),
        hue: crate::feed_view::project_color_index(&header.project),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_status::SessionStatus;
    use navak_core::model::AgentKind;

    #[test]
    fn one_pane_moves_the_details_into_the_bar_and_a_split_keeps_feed_headers() {
        let one = header_plan(1);
        assert!(one.bar_details);
        assert!(!one.feed_header);
        for panes in 2..=4 {
            let split = header_plan(panes);
            assert!(!split.bar_details, "{panes} panes");
            assert!(split.feed_header, "{panes} panes");
        }
        // Never both, never neither: the session's state shows once.
        for panes in 0..=4 {
            let plan = header_plan(panes);
            assert_ne!(plan.bar_details, plan.feed_header, "{panes} panes");
        }
    }

    #[test]
    fn the_heading_names_the_project_and_the_title() {
        assert_eq!(heading_of(None), None);
        let header = crate::feed_view::Header {
            title: "Fix the parser".into(),
            project: "navak".into(),
            status: SessionStatus::Working,
            agent: AgentKind::Claude,
            branch: None,
            handed_from: None,
        };
        assert_eq!(
            heading_of(Some(&header)),
            Some(Heading {
                project: "navak".into(),
                title: "Fix the parser".into(),
                hue: crate::feed_view::project_color_index("navak"),
            })
        );
    }
}
