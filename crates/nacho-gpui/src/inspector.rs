use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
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
        .child(render_inspector_header(app, palette, cx))
        .child(match &app.view.inspector_tab {
            InspectorTab::Plugins => render_plugins_tab(app, palette, cx).into_any_element(),
            InspectorTab::Workspace => render_workspace_tab(app, palette, cx).into_any_element(),
            InspectorTab::PluginSurface(surface_id) => {
                render_plugin_surface_tab(app, surface_id, palette, cx).into_any_element()
            }
        })
}

fn render_inspector_header(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let dynamic_tabs = app
        .view
        .surfaces_for_slot(|slot| matches!(slot, UiSlot::InspectorTab { .. }));
    let mut tab_buttons = vec![
        inspector_tab_button(
            "Plugins".to_owned(),
            InspectorTab::Plugins,
            app.view.inspector_tab == InspectorTab::Plugins,
            palette,
            cx,
        ),
        inspector_tab_button(
            "Workspace".to_owned(),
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
            tab_buttons.push(inspector_tab_button(
                title.clone(),
                tab,
                active,
                palette,
                cx,
            ));
        }
    }

    v_flex()
        .gap_2p5()
        .p_3p5()
        .border_b_1()
        .border_color(palette.border)
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.text)
                .child("Malleability Inspector"),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_1()
                .p_1()
                .rounded(px(palette.radius))
                .bg(palette.canvas)
                .border_1()
                .border_color(palette.border)
                .children(tab_buttons),
        )
}

fn inspector_tab_button(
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
    let bg = if active {
        palette.accent
    } else {
        palette.canvas
    };
    let fg = if active {
        palette.accent_ink
    } else {
        palette.muted
    };
    div()
        .id(SharedString::from(format!("insp-tab-{id_key}")))
        .flex_1()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .bg(bg)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .flex()
        .justify_center()
        .cursor_pointer()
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
        None => empty_box("Plugin inspector surface unavailable.", palette).into_any_element(),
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
    let mut cards = Vec::with_capacity(plugins.len());
    for plugin in &plugins {
        cards.push(render_plugin_card(plugin, app, palette, cx));
    }
    v_flex()
        .flex_1()
        .min_h_0()
        .child(render_kernel_metrics(&app.view.kernel_status, palette))
        .child(
            div()
                .id("plugins-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_3()
                .flex()
                .flex_col()
                .gap_2p5()
                .children(cards)
                .when(is_empty, |el| {
                    el.child(empty_box("No plugins reported by host yet.", palette))
                }),
        )
}

fn render_kernel_metrics(
    status: &KernelStatusSnapshot,
    palette: NachoPalette,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .p_3()
        .border_b_1()
        .border_color(palette.border)
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.muted)
                .child("CORDIS KERNEL"),
        )
        .child(
            h_flex()
                .gap_2()
                .child(metric_tile("Services", status.active_services.len(), palette))
                .child(metric_tile("Scopes", status.active_scopes, palette))
                .child(metric_tile("Handles", status.active_handles, palette)),
        )
}

fn metric_tile(label: &str, count: usize, palette: NachoPalette) -> impl IntoElement {
    v_flex()
        .flex_1()
        .p_2()
        .rounded(px(8.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(palette.text)
                .child(count.to_string()),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child(label.to_owned()),
        )
}

fn render_plugin_card(
    plugin: &PluginSummary,
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement + use<> {
    let busy = app.view.busy_label.is_some();
    let local_only = !app.view.endpoint.is_local();
    let unload_id = plugin.id.clone();
    let reload_id = plugin.id.clone();

    v_flex()
        .gap_2()
        .p_3()
        .rounded(px(10.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .child(render_plugin_title_row(plugin, palette))
        .when_some(plugin_detail_text(&plugin.state), |el, detail| {
            el.child(div().text_xs().text_color(palette.muted).child(detail))
        })
        .when(!plugin.provides.is_empty(), |el| {
            el.child(pill_row(
                "provides",
                &plugin.provides,
                palette.active_fg,
                palette.active_bg,
                palette,
            ))
        })
        .when(!plugin.requires.is_empty(), |el| {
            el.child(pill_row(
                "requires",
                &plugin.requires,
                palette.muted,
                palette.panel,
                palette,
            ))
        })
        .child(
            h_flex()
                .gap_2()
                .pt_1()
                .child(
                    Button::new(SharedString::from(format!("reload-{}", plugin.id)))
                        .secondary()
                        .compact()
                        .with_size(Size::Small)
                        .disabled(busy || local_only)
                        .label("Reload")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reload_plugin(reload_id.clone(), cx);
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("unload-{}", plugin.id)))
                        .danger()
                        .compact()
                        .with_size(Size::Small)
                        .disabled(busy || local_only)
                        .label("Unload")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.unload_plugin(unload_id.clone(), cx);
                        })),
                ),
        )
}

fn render_plugin_title_row(plugin: &PluginSummary, palette: NachoPalette) -> impl IntoElement {
    let (state_label, state_fg, state_bg) = match &plugin.state {
        PluginStateDto::Active => ("Active", palette.active_fg, palette.active_bg),
        PluginStateDto::Pending { .. } => ("Pending", palette.pending_fg, palette.pending_bg),
        PluginStateDto::Failed(_) => ("Failed", palette.failed_fg, palette.failed_bg),
    };

    h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            v_flex()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .truncate()
                        .child(plugin.id.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(format!("v{}", plugin.version)),
                ),
        )
        .child(
            div()
                .px_2()
                .py_0p5()
                .rounded(px(5.))
                .bg(state_bg)
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(state_fg)
                .child(state_label),
        )
}

fn plugin_detail_text(state: &PluginStateDto) -> Option<String> {
    match state {
        PluginStateDto::Active => None,
        PluginStateDto::Pending { missing } => {
            Some(format!("Waiting for: {}", missing.join(", ")))
        }
        PluginStateDto::Failed(err) => Some(err.clone()),
    }
}

fn pill_row(
    prefix: &str,
    items: &[String],
    fg: gpui::Hsla,
    bg: gpui::Hsla,
    palette: NachoPalette,
) -> impl IntoElement {
    h_flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child(format!("{prefix}:")),
        )
        .children(items.iter().map(|item| {
            div()
                .px_1p5()
                .py_0p5()
                .rounded(px(4.))
                .bg(bg)
                .border_1()
                .border_color(palette.border)
                .text_xs()
                .text_color(fg)
                .child(item.clone())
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
                .px_3()
                .py_2p5()
                .border_b_1()
                .border_color(palette.border)
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.muted)
                .child(format!(
                    "SQLITE VFS ({} FILES)",
                    app.view.workspace_files.len()
                )),
        )
        .child(
            div()
                .id("workspace-files-scroll")
                .h(px(210.))
                .overflow_y_scrollbar()
                .p_2p5()
                .border_b_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_1()
                .children(file_rows)
                .when(app.view.workspace_files.is_empty(), |el| {
                    el.child(empty_box("Workspace VFS is empty.", palette))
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
    let bg = if selected {
        palette.accent_soft
    } else {
        palette.panel
    };
    let fg = if selected {
        palette.accent
    } else {
        palette.text
    };

    div()
        .id(SharedString::from(format!("vfs-{path}")))
        .px_2p5()
        .py_1p5()
        .rounded(px(6.))
        .bg(bg)
        .border_1()
        .border_color(if selected {
            palette.accent
        } else {
            palette.border
        })
        .cursor_pointer()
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
                        .font_family("DejaVu Sans Mono")
                        .text_color(fg)
                        .truncate()
                        .child(path.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(format!("{bytes} B")),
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
                    .font_family("DejaVu Sans Mono")
                    .font_weight(gpui::FontWeight::SEMIBOLD)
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
                    .font_family("DejaVu Sans Mono")
                    .text_xs()
                    .text_color(palette.text)
                    .child(content.to_owned()),
            )
        })
        .when(preview.is_none(), |el| {
            el.child(empty_box("Select a workspace file to inspect.", palette))
        })
}

fn empty_box(text: &str, palette: NachoPalette) -> impl IntoElement {
    div()
        .p_3()
        .rounded(px(8.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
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
