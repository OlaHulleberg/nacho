use gpui::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{Disableable as _, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::UiSlot;

use crate::app::NachoApp;
use crate::state::{InspectorTab, KernelStatusSnapshot, PluginStateDto, PluginSummary};
use crate::theme::NachoPalette;
use crate::ui_renderer::render_ui_surface;

pub fn render_inspector(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    v_flex()
        .w(px(app.view.inspector_width()))
        .h_full()
        .flex_shrink_0()
        .bg(palette.panel)
        .border_l_1()
        .border_color(palette.border)
        .child(render_drawer_header(app, palette, cx))
        .child(match &app.view.inspector_tab {
            InspectorTab::Plugins => render_plugins_tab(app, palette, cx).into_any_element(),
            InspectorTab::Workspace => render_workspace_tab(app, palette, cx).into_any_element(),
            InspectorTab::PluginSurface(surface_id) => {
                render_plugin_surface_tab(app, surface_id, palette, cx).into_any_element()
            }
        })
}

fn render_drawer_header(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let dynamic_tabs = app
        .view
        .surfaces_for_slot(|slot| matches!(slot, UiSlot::InspectorTab { .. }));
    let mut tab_buttons = vec![
        drawer_tab_button(
            "Plugins".to_owned(),
            InspectorTab::Plugins,
            app.view.inspector_tab == InspectorTab::Plugins,
            palette,
            cx,
        ),
        drawer_tab_button(
            "Files".to_owned(),
            InspectorTab::Workspace,
            app.view.inspector_tab == InspectorTab::Workspace,
            palette,
            cx,
        ),
    ];
    for surface in dynamic_tabs {
        if let UiSlot::InspectorTab { title } = &surface.slot {
            let tab = InspectorTab::PluginSurface(surface.id.clone());
            let active = app.view.inspector_tab == tab;
            tab_buttons.push(drawer_tab_button(title.clone(), tab, active, palette, cx));
        }
    }

    h_flex()
        .h(px(48.))
        .px_3()
        .items_center()
        .justify_between()
        .gap_2()
        .border_b_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1()
                .children(tab_buttons),
        )
        .child(
            Button::new("close-inspector")
                .ghost()
                .compact()
                .with_size(Size::Small)
                .label("×")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.close_inspector(cx);
                })),
        )
}

fn drawer_tab_button(
    label: String,
    tab: InspectorTab,
    active: bool,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement + use<> {
    let id_key = match &tab {
        InspectorTab::Plugins => "plugins".to_owned(),
        InspectorTab::Workspace => "workspace".to_owned(),
        InspectorTab::PluginSurface(id) => format!("surface-{id}"),
    };
    div()
        .id(SharedString::from(format!("insp-tab-{id_key}")))
        .px_2p5()
        .py_1()
        .rounded(px(7.))
        .bg(if active { palette.hover } else { palette.panel })
        .text_xs()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active { palette.text } else { palette.muted })
        .cursor_pointer()
        .hover(|s| s.bg(palette.hover).text_color(palette.text))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.set_inspector_tab(tab.clone(), cx);
        }))
        .child(label)
}

fn render_plugin_surface_tab(
    app: &NachoApp,
    surface_id: &str,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let surface = app.view.ui.surfaces.iter().find(|s| {
        s.id == surface_id && matches!(s.slot, UiSlot::InspectorTab { .. })
    });
    let content = match surface {
        Some(s) => render_ui_surface(s, palette, cx),
        None => empty_hint("Plugin panel unavailable.", palette).into_any_element(),
    };
    div()
        .id("inspector-plugin-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .p_3()
        .child(content)
}

fn render_plugins_tab(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let plugins = app.view.plugin_summaries();
    let is_empty = plugins.is_empty();
    let mut rows = Vec::with_capacity(plugins.len());
    for plugin in &plugins {
        rows.push(render_plugin_row(plugin, app, palette, cx));
    }
    v_flex()
        .flex_1()
        .min_h_0()
        .child(render_telemetry_strip(&app.view.kernel_status, palette))
        .child(
            div()
                .id("plugins-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_2p5()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(rows)
                .when(is_empty, |el| {
                    el.child(empty_hint("No plugins reported by host.", palette))
                }),
        )
}

fn render_telemetry_strip(
    status: &KernelStatusSnapshot,
    palette: NachoPalette,
) -> impl IntoElement {
    h_flex()
        .px_3()
        .py_2()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(palette.border)
        .font_family("monospace")
        .text_xs()
        .text_color(palette.muted)
        .child(format!(
            "{} svc · {} scopes · {} handles",
            status.active_services.len(),
            status.active_scopes,
            status.active_handles
        ))
}

fn render_plugin_row(
    plugin: &PluginSummary,
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement + use<> {
    let busy = app.view.busy_label.is_some();
    let local_only = !app.view.endpoint.is_local();
    let unload_id = plugin.id.clone();
    let reload_id = plugin.id.clone();
    let dot_color = match &plugin.state {
        PluginStateDto::Active => palette.active_fg,
        PluginStateDto::Pending { .. } => palette.pending_fg,
        PluginStateDto::Failed(_) => palette.failed_fg,
    };

    v_flex()
        .gap_1p5()
        .px_2p5()
        .py_2()
        .rounded(px(8.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(render_plugin_name(plugin, dot_color, palette))
                .child(render_plugin_actions(
                    reload_id, unload_id, busy || local_only, cx,
                )),
        )
        .when_some(plugin_detail_text(&plugin.state), |el, detail| {
            el.child(div().text_xs().text_color(palette.pending_fg).child(detail))
        })
        .when(!plugin.provides.is_empty(), |el| {
            el.child(capability_tags("→", &plugin.provides, palette.active_fg, palette))
        })
        .when(!plugin.requires.is_empty(), |el| {
            el.child(capability_tags("←", &plugin.requires, palette.muted, palette))
        })
}

fn render_plugin_name(
    plugin: &PluginSummary,
    dot_color: gpui::Hsla,
    palette: NachoPalette,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .flex_1()
        .child(div().size(px(6.)).rounded(px(99.)).bg(dot_color).flex_shrink_0())
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text)
                .truncate()
                .child(plugin.id.clone()),
        )
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.muted)
                .child(format!("v{}", plugin.version)),
        )
}

fn render_plugin_actions(
    reload_id: String,
    unload_id: String,
    disabled: bool,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement + use<> {
    h_flex()
        .items_center()
        .gap_0p5()
        .child(
            Button::new(SharedString::from(format!("reload-{reload_id}")))
                .ghost()
                .compact()
                .with_size(Size::Small)
                .disabled(disabled)
                .label("↻")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.reload_plugin(reload_id.clone(), cx);
                })),
        )
        .child(
            Button::new(SharedString::from(format!("unload-{unload_id}")))
                .ghost()
                .compact()
                .with_size(Size::Small)
                .disabled(disabled)
                .label("×")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.unload_plugin(unload_id.clone(), cx);
                })),
        )
}

fn plugin_detail_text(state: &PluginStateDto) -> Option<String> {
    match state {
        PluginStateDto::Active => None,
        PluginStateDto::Pending { missing } => Some(format!("Waiting: {}", missing.join(", "))),
        PluginStateDto::Failed(err) => Some(err.clone()),
    }
}

fn capability_tags(
    arrow: &'static str,
    items: &[String],
    fg: gpui::Hsla,
    palette: NachoPalette,
) -> impl IntoElement {
    h_flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .children(items.iter().map(|item| {
            div()
                .px_1p5()
                .py_0p5()
                .rounded(px(4.))
                .bg(palette.panel)
                .font_family("monospace")
                .text_xs()
                .text_color(fg)
                .child(format!("{arrow} {item}"))
        }))
}

fn render_workspace_tab(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let selected = app.view.selected_workspace_file.clone();
    let mut file_rows = Vec::with_capacity(app.view.workspace_files.len());
    for (path, content) in &app.view.workspace_files {
        let is_selected = selected.as_deref() == Some(path.as_str());
        file_rows.push(render_workspace_file_row(
            path,
            content.len(),
            is_selected,
            palette,
            cx,
        ));
    }
    v_flex()
        .flex_1()
        .min_h_0()
        .child(
            div()
                .id("workspace-files-scroll")
                .h(px(200.))
                .overflow_y_scrollbar()
                .p_2()
                .border_b_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_0p5()
                .children(file_rows)
                .when(app.view.workspace_files.is_empty(), |el| {
                    el.child(empty_hint("Workspace VFS is empty.", palette))
                }),
        )
        .child(render_file_preview(app, palette))
}

fn render_workspace_file_row(
    path: &str,
    bytes: usize,
    selected: bool,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement + use<> {
    let owned_path = path.to_owned();
    div()
        .id(SharedString::from(format!("vfs-{path}")))
        .px_2p5()
        .py_1p5()
        .rounded(px(6.))
        .bg(if selected { palette.hover } else { palette.panel })
        .cursor_pointer()
        .hover(|s| s.bg(palette.hover))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_workspace_file(owned_path.clone(), cx);
        }))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(if selected { palette.accent } else { palette.text })
                        .truncate()
                        .child(path.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(palette.muted)
                        .child(format!("{bytes}B")),
                ),
        )
}

fn render_file_preview(app: &NachoApp, palette: NachoPalette) -> impl IntoElement {
    let preview = app.view.selected_file_content();
    v_flex()
        .flex_1()
        .min_h_0()
        .p_3()
        .gap_2()
        .when_some(preview, |el, (path, content)| {
            el.child(
                div()
                    .text_xs()
                    .font_family("monospace")
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent)
                    .child(path.to_owned()),
            )
            .child(
                div()
                    .id("workspace-preview-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_2p5()
                    .rounded(px(8.))
                    .bg(palette.code_bg)
                    .border_1()
                    .border_color(palette.border)
                    .font_family("monospace")
                    .text_xs()
                    .text_color(palette.text)
                    .child(content.to_owned()),
            )
        })
        .when(preview.is_none(), |el| {
            el.child(empty_hint("Select a file to preview.", palette))
        })
}

fn empty_hint(text: &str, palette: NachoPalette) -> impl IntoElement {
    div()
        .p_3()
        .text_xs()
        .text_color(palette.muted)
        .child(text.to_owned())
}

trait FluentWhen: Sized {
    fn when(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if condition { f(self) } else { self }
    }

    fn when_some<T>(self, value: Option<T>, f: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(v) => f(self, v),
            None => self,
        }
    }
}

impl<T> FluentWhen for T {}
