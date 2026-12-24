use std::cell::Cell;
use std::collections::HashMap;

use gpui::{
    AnyElement, Context, Entity, ExternalPaths, Focusable as _, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, div, px,
};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, h_flex, v_flex};
use nacho_contracts::ui::UiNode;

use crate::app::{ComposerSpec, NachoApp};
use crate::assets::resolve_icon_path;
use crate::media::{
    PendingImage, TokenImageMeta, render_composer_file_tray, render_composer_tray,
    render_inline_token_chip,
};
use crate::render_layout::responsive::Viewport;
use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, render_children};

pub fn render_composer(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Composer {
        field_id,
        placeholder,
        service,
        plugin_id,
        action_id,
        supports_attachments,
        supports_audio,
        dictation,
        attachment_scope,
        attachment_hint,
        bottom_left,
        bottom_right,
        suggest,
        submit_bindings,
    } = node
    else {
        return div().into_any_element();
    };
    let spec = ComposerSpec { field_id, placeholder, service, plugin_id, action_id, submit_bindings: submit_bindings.as_deref().unwrap_or(&[]) };
    let scope = attachment_scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let key = spec.key(&rctx.keys, scope);
    let scope = scope.filter(|_| rctx.app.supports_file_uploads());
    rctx.app.drafts.active.insert(field_id.clone(), key.clone());
    let field_id = key.as_str();
    sync_composer_modes(rctx.app, field_id, *supports_attachments, scope);
    rctx.app.sync_composer_suggest(field_id, suggest);
    let state = composer_editor(rctx, &spec, field_id);
    let focused = state.focus_handle(rctx.cx).is_focused(rctx.window);
    let viewport = rctx.viewport();
    let pending = rctx.app.composer_attachments.get(field_id).cloned().unwrap_or_default();
    let mut left_nodes = vec![render_attach_button(
        rctx,
        field_id,
        scope.is_some() || *supports_attachments,
        scope,
        attachment_hint.as_deref(),
    )];
    left_nodes.extend(render_children(rctx, bottom_left, path, "cl"));
    let mut right_nodes = render_children(rctx, bottom_right, path, "cr");
    if let Some(mic) = crate::voice::control(rctx, field_id, *supports_audio, dictation.as_deref()) {
        right_nodes.insert(right_nodes.len().saturating_sub(1), mic);
    }

    let shell = composer_shell(focused, field_id, rctx.palette, viewport, rctx.cx);
    let legacy = (*supports_attachments, attachment_hint.as_deref(), pending.as_slice());
    let box_el = attach_composer_tray(rctx, shell, field_id, scope.is_some(), legacy)
        .children(crate::voice::tray(rctx, field_id))
        .child(render_composer_textarea(rctx, &state, field_id, &pending, placeholder));
    let box_el = box_el.child(render_composer_footer(left_nodes, right_nodes, rctx.media_viewport()));
    let editor = crate::suggest::wrap_composer(rctx, field_id, box_el);
    fit_editor(editor, field_id, viewport)
}

fn fit_editor(editor: AnyElement, field_id: &str, viewport: Viewport) -> AnyElement {
    if !viewport.short() && !viewport.tight() {
        return editor;
    }
    div()
        .id(SharedString::from(format!("composer-scroll-{field_id}")))
        .w_full()
        .min_h_0()
        .max_h(px((viewport.height - 168.).max(96.)))
        .overflow_y_scroll()
        .child(editor)
        .into_any_element()
}

fn composer_editor(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ComposerSpec<'_>,
    field_id: &str,
) -> Entity<TextareaState> {
    let state = rctx
        .app
        .ensure_composer(spec, field_id, rctx.window, rctx.cx);
    let rows = composer_rows(rctx.viewport());
    let previous =
        rctx.window
            .use_keyed_state(("composer-rows", state.entity_id()), rctx.cx, |_, _| {
                Cell::new(None)
            });
    if previous.read(rctx.cx).replace(Some(rows)) != Some(rows) {
        state.update(rctx.cx, |state, cx| state.set_auto_grow(rows.0, rows.1, cx));
    }
    rctx.app
        .drafts
        .focus_editor(field_id, &state, rctx.window, rctx.cx);
    state
}

fn composer_rows(viewport: Viewport) -> (usize, usize) {
    if viewport.height < 280. {
        (1, 1)
    } else if viewport.short() {
        (1, 2)
    } else if viewport.tight() {
        (1, 4)
    } else {
        (2, 6)
    }
}

fn attach_composer_tray(
    rctx: &mut RenderCtx<'_, '_>,
    mut box_el: gpui::Div,
    field_id: &str,
    scoped: bool,
    legacy: (bool, Option<&str>, &[PendingImage]),
) -> gpui::Div {
    if scoped {
        let pending_files = rctx
            .app
            .composer_files
            .get(field_id)
            .cloned()
            .unwrap_or_default();
        if !pending_files.is_empty() {
            box_el = box_el.child(render_composer_file_tray(rctx, field_id, &pending_files));
        }
        return box_el;
    }
    let (supports_attachments, attachment_hint, pending) = legacy;
    if !pending.is_empty() {
        box_el = box_el.child(render_composer_tray(rctx, field_id, pending));
        if !supports_attachments {
            box_el = box_el.child(render_vision_warning(attachment_hint, rctx.palette));
        }
    }
    box_el
}

fn sync_composer_modes(
    app: &mut NachoApp,
    field_id: &str,
    supports_attachments: bool,
    scope: Option<&str>,
) {
    if app.composer_supports_attachments.get(field_id) != Some(&supports_attachments) {
        app.composer_supports_attachments
            .insert(field_id.to_owned(), supports_attachments);
    }
    match scope {
        Some(scope_id) => {
            if app.composer_scopes.get(field_id).map(String::as_str) != Some(scope_id) {
                app.composer_scopes
                    .insert(field_id.to_owned(), scope_id.to_owned());
            }
        }
        None => {
            app.composer_scopes.remove(field_id);
        }
    }
}

fn composer_shell(
    focused: bool,
    field_id: &str,
    palette: NachoPalette,
    viewport: Viewport,
    cx: &mut Context<'_, NachoApp>,
) -> gpui::Div {
    let drop_fid = field_id.to_owned();
    let el = v_flex()
        .w_full()
        .rounded(px(18.))
        .bg(palette.card)
        .px_4()
        .pt_3p5()
        .pb_2p5()
        .gap_3()
        .on_drop::<ExternalPaths>(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
            if let Some(scope_id) = this.composer_scopes.get(&drop_fid).cloned() {
                this.attach_scoped_paths(&drop_fid, &scope_id, &paths.0, cx);
            } else {
                this.attach_image_paths(&drop_fid, &paths.0, window, cx);
            }
        }));
    let el = if viewport.tight() || viewport.short() {
        el.px(px(6.)).py(px(4.)).gap(px(2.))
    } else {
        el
    };
    if focused {
        el.shadow(vec![palette.ring()])
    } else {
        el
    }
}

fn render_composer_textarea(
    rctx: &mut RenderCtx<'_, '_>,
    state: &Entity<TextareaState>,
    field_id: &str,
    pending: &[PendingImage],
    placeholder: &str,
) -> AnyElement {
    let palette = rctx.palette;
    let paste_view = rctx.cx.entity().clone();
    let paste_fid = field_id.to_owned();
    let mut textarea = Textarea::new(state)
        .appearance(false)
        .bordered(false)
        .on_paste(move |clipboard, window, cx| {
            paste_view.update(cx, |this, cx| {
                this.handle_composer_paste(&paste_fid, clipboard, window, cx)
            })
        });
    if !pending.is_empty() {
        let token_lookup: HashMap<String, TokenImageMeta> = pending
            .iter()
            .map(|item| {
                (
                    item.attachment.id.clone(),
                    TokenImageMeta {
                        name: item.attachment.name.clone(),
                        size_bytes: item.attachment.size_bytes,
                        image: item.image.clone(),
                    },
                )
            })
            .collect();
        let click_view = rctx.cx.entity().clone();
        let click_fid = field_id.to_owned();
        textarea = textarea
            .token(move |token_ctx, _, _| render_inline_token_chip(token_ctx, &token_lookup, palette))
            .on_token_click(move |event, _, cx| {
                let token_id = event.token().id().to_string();
                click_view.update(cx, |this, cx| {
                    this.open_composer_lightbox_by_id(&click_fid, &token_id, cx);
                });
            });
    }
    let placeholder = placeholder.replace(['\n', '\r'], " ");
    let viewport = rctx.viewport();
    let editor = state.clone();
    let label = placeholder.clone();
    div()
        .w_full()
        .min_h(px(if viewport.tight() || viewport.short() { 36. } else { 56. }))
        .on_children_prepainted(move |bounds, window, cx| {
            let Some(child) = bounds.first() else { return };
            let visible = fit_placeholder(&placeholder, child.size.width, window);
            if editor.read(cx).presentation().placeholder().as_ref() != visible {
                let editor = editor.clone();
                window.on_next_frame(move |window, cx| {
                    editor.update(cx, |state, cx| state.set_placeholder(visible, window, cx))
                });
            }
        })
        .id(SharedString::from(format!("editor-{field_id}")))
        .aria_label(label)
        .child(textarea)
        .into_any_element()
}

fn fit_placeholder(text: &str, width: gpui::Pixels, window: &gpui::Window) -> String {
    let run = window.text_style().to_run(text.len());
    let line = window
        .text_system()
        .shape_line(text.to_owned().into(), px(15.), &[run], None);
    let available = (width - px(24.)).max(px(0.));
    if line.width <= available {
        return text.to_owned();
    }
    let end = line
        .index_for_x((available - px(16.)).max(px(0.)))
        .unwrap_or_default();
    format!("{}…", text.get(..end).unwrap_or_default().trim_end())
}

fn attachment_icon(palette: NachoPalette, group: SharedString, scale: f32) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_color(palette.muted)
        .group_hover(group, move |s| s.text_color(palette.text))
        .child(
            Icon::empty()
                .path(resolve_icon_path("paperclip"))
                .size(px(14. * scale)),
        )
}

fn render_attach_button(
    rctx: &mut RenderCtx<'_, '_>,
    field_id: &str,
    enabled: bool,
    scope: Option<&str>,
    hint: Option<&str>,
) -> AnyElement {
    let palette = rctx.palette;
    let fid = field_id.to_owned();
    let scope_owned = scope.map(str::to_owned);
    let hover_group = SharedString::from(format!("attach-btn-{field_id}"));
    let press = enabled
        .then(|| crate::render_anim::ButtonPress::new(hover_group.clone(), rctx.window, rctx.cx));
    let scale = press.as_ref().map_or(1., |p| p.scale);
    let icon = attachment_icon(palette, hover_group.clone(), scale);
    let mut btn = h_flex()
        .id(SharedString::from(format!("composer-attach-{field_id}")))
        .group(hover_group)
        .size(rctx.viewport().button_size())
        .rounded(px(8.))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(icon);
    let effective_tip = hint
        .filter(|t| !t.trim().is_empty())
        .or_else(|| scope.map(|_| "Attach files"));
    if let Some(tip) = effective_tip {
        let tip_text = tip.to_owned();
        btn = btn.tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx));
    }
    let label = if scope.is_some() {
        "Attach files"
    } else {
        "Attach images"
    };
    let Some(press) = press else {
        return btn
            .role(gpui::Role::Button)
            .aria_label(label)
            .opacity(0.45)
            .into_any_element();
    };
    let btn = if press.held {
        btn.bg(palette.pressed)
    } else {
        btn.hover(move |s| s.bg(palette.hover))
    };
    press
        .wrap(btn, palette.ring())
        .flex_shrink_0()
        .rounded(px(8.))
        .role(gpui::Role::Button)
        .aria_label(label)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            if let Some(scope_id) = scope_owned.clone() {
                this.prompt_attach_files(fid.clone(), scope_id, window, cx);
            } else {
                this.prompt_attach_images(fid.clone(), window, cx);
            }
        }))
        .into_any_element()
}

fn render_vision_warning(hint: Option<&str>, palette: NachoPalette) -> AnyElement {
    let msg = hint.unwrap_or("Selected model does not support images");
    h_flex()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1()
        .rounded(px(7.))
        .bg(palette.pending_bg)
        .child(
            Icon::empty()
                .path(resolve_icon_path("triangle-alert"))
                .size(px(12.))
                .text_color(palette.pending_fg),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.pending_fg)
                .child(msg.to_owned()),
        )
        .into_any_element()
}

fn render_composer_footer(
    left_nodes: Vec<AnyElement>,
    right_nodes: Vec<AnyElement>,
    viewport: Viewport,
) -> AnyElement {
    let footer = h_flex().w_full().min_w_0().items_center();
    if viewport.tight() || viewport.short() {
        return footer
            .gap(px(2.))
            .children(left_nodes)
            .child(div().flex_1().min_w_0())
            .children(right_nodes)
            .into_any_element();
    }
    footer
        .gap_2()
        .flex_wrap()
        .justify_between()
        .child(
            h_flex()
                .flex_grow(1.)
                .flex_basis(px(176.))
                .min_w_0()
                .max_w_full()
                .items_center()
                .gap_1()
                .children(left_nodes),
        )
        .child(
            h_flex()
                .min_w_0()
                .ml_auto()
                .max_w_full()
                .items_center()
                .gap_1p5()
                .children(right_nodes),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Render, TestAppContext, Window, rgb, size};

    struct Toolbar;

    impl Render for Toolbar {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let viewport = Viewport::from_window(window, Default::default());
            let button = || {
                div()
                    .size(px(40.))
                    .flex_shrink_0()
                    .bg(rgb(0xff0000))
                    .into_any_element()
            };
            let selector = || {
                div()
                    .w(px(180.))
                    .min_w(px(40.))
                    .h(px(36.))
                    .bg(rgb(0xff0000))
                    .into_any_element()
            };
            div().w_full().px(px(16.)).child(render_composer_footer(
                vec![button(), selector()],
                vec![selector(), button(), button()],
                viewport,
            ))
        }
    }

    #[gpui::test]
    fn compact_toolbar_keeps_all_targets_in_one_row(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Toolbar);
        for (width, height, rows) in [
            (320., 568., (1, 4)),
            (360., 410., (1, 2)),
            (720., 250., (1, 1)),
            (720., 360., (1, 2)),
            (390., 840., (1, 4)),
        ] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let viewport = Viewport::from_window(window, Default::default());
                assert_eq!(composer_rows(viewport), rows);
                let mut controls = 0;
                let scale = window.scale_factor();
                for quad in window.painted_quads() {
                    if quad.background.as_solid() == Some(rgb(0xff0000).into()) {
                        controls += 1;
                        let bounds = quad.bounds;
                        assert!(bounds.size.width.as_f32() >= 40. * scale);
                        assert!(bounds.right().as_f32() <= (width - 16.) * scale);
                        assert!(bounds.bottom().as_f32() <= 40. * scale);
                    }
                }
                assert_eq!(controls, 5);
            });
        }
    }
}
