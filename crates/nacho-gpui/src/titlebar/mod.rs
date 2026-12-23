#[cfg(all(feature = "desktop", target_os = "linux"))]
mod kwin;
mod regions;

use gpui::{
    AnyElement, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, Window, WindowButton, WindowButtonLayout,
    WindowControlArea, div, px,
};
use gpui_component::{Icon, IconName, Sizable as _, h_flex};
use nacho_contracts::ui::UiNode;

use crate::theme::NachoPalette;
pub(crate) use regions::Titlebar;

const BUTTON_WIDTH: u16 = if cfg!(target_os = "windows") { 46 } else { 32 };
const TRAFFIC_LIGHT_INSET: u16 = 76;
pub(crate) const EMPTY: WindowButtonLayout = WindowButtonLayout {
    left: [None; 3],
    right: [None; 3],
};

#[cfg(feature = "desktop")]
pub(crate) fn desktop_layout(cx: &gpui::App) -> WindowButtonLayout {
    #[cfg(all(feature = "desktop", target_os = "linux"))]
    if let Some(layout) = kwin::layout() {
        return layout;
    }
    cx.button_layout().unwrap_or(WindowButtonLayout {
        right: [
            Some(WindowButton::Minimize),
            Some(WindowButton::Maximize),
            Some(WindowButton::Close),
        ],
        ..EMPTY
    })
}

impl<'a> Titlebar<'a> {
    pub fn new(
        root: &'a UiNode,
        layout: WindowButtonLayout,
        system: bool,
        window: &Window,
    ) -> Self {
        let server = cfg!(target_os = "linux")
            && matches!(window.window_decorations(), gpui::Decorations::Server);
        if system || server || window.is_fullscreen() {
            return Self::default();
        }
        if cfg!(target_os = "macos") {
            return Self::arrange(root, EMPTY, TRAFFIC_LIGHT_INSET, 0);
        }
        Self::custom(root, layout, window.window_controls())
    }

    fn custom(
        root: &'a UiNode,
        mut layout: WindowButtonLayout,
        supported: gpui::WindowControls,
    ) -> Self {
        for button in layout.left.iter_mut().chain(&mut layout.right) {
            if matches!(button, Some(WindowButton::Minimize) if !supported.minimize)
                || matches!(button, Some(WindowButton::Maximize) if !supported.maximize)
            {
                *button = None;
            }
        }
        let width = |buttons: &[Option<WindowButton>]| {
            buttons.iter().flatten().count() as u16 * BUTTON_WIDTH
        };
        Self::arrange(root, layout, width(&layout.left), width(&layout.right))
    }

    pub fn controls(&self, palette: NachoPalette, maximized: bool) -> Vec<AnyElement> {
        let mut groups = Vec::new();
        for (left, buttons) in [(true, self.layout.left), (false, self.layout.right)] {
            if buttons.iter().all(Option::is_none) {
                continue;
            }
            let mut group = h_flex().flex_shrink_0().items_center();
            if !self.regions.is_empty() {
                group = group.absolute().top_0();
                group = if left {
                    group.left_0()
                } else {
                    group.right_0()
                };
            }
            groups.push(
                group
                    .h(px(f32::from(self.height)))
                    .children(
                        buttons
                            .into_iter()
                            .flatten()
                            .map(|button| control(button, palette, maximized)),
                    )
                    .into_any_element(),
            );
        }
        groups
    }
}

fn control(button: WindowButton, palette: NachoPalette, maximized: bool) -> AnyElement {
    let (label, icon, area) = match button {
        WindowButton::Close => ("Close", IconName::WindowClose, WindowControlArea::Close),
        WindowButton::Minimize => ("Minimize", IconName::WindowMinimize, WindowControlArea::Min),
        WindowButton::Maximize if maximized => {
            ("Restore", IconName::WindowRestore, WindowControlArea::Max)
        }
        WindowButton::Maximize => ("Maximize", IconName::WindowMaximize, WindowControlArea::Max),
    };
    let mut el = div()
        .id(("window-control", button as usize))
        .role(Role::Button)
        .aria_label(label)
        .occlude()
        .flex()
        .flex_shrink_0()
        .w(px(f32::from(BUTTON_WIDTH)))
        .h_full()
        .items_center()
        .justify_center()
        .text_color(palette.text)
        .hover(move |style| {
            if button == WindowButton::Close {
                style.bg(palette.failed_bg).text_color(palette.failed_fg)
            } else {
                style.bg(palette.hover)
            }
        })
        .active(move |style| style.bg(palette.pressed))
        .child(Icon::new(icon).small());
    if cfg!(target_os = "windows") {
        el = el.window_control_area(area);
    } else {
        el = el
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                match button {
                    WindowButton::Close => window.remove_window(),
                    WindowButton::Minimize => window.minimize_window(),
                    WindowButton::Maximize => window.zoom_window(),
                }
            });
    }
    el.into_any_element()
}
