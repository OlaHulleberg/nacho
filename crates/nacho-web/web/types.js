/**
 * @typedef {"default" | "accent" | "muted" | "success" | "warning" | "danger"} UiTone
 * @typedef {"xs" | "sm" | "base" | "lg" | "xl"} TextSize
 * @typedef {"primary" | "split_primary" | "split_menu" | "secondary" | "ghost" | "icon" | "compact_icon" | "circle_send" | "circle_stop" | "danger"} ButtonVariant
 * @typedef {"transparent" | "canvas" | "panel" | "card" | "hover" | "code" | "accent" | "accent_soft" | "success_soft" | "warning_soft" | "danger_soft" | "user_bubble"} SurfaceBg
 * @typedef {"all" | "top" | "bottom" | "left" | "right"} BorderSide
 * @typedef {"start" | "center" | "end" | "stretch"} Align
 * @typedef {"start" | "center" | "end" | "between"} Justify
 * @typedef {"vertical" | "horizontal"} Axis
 * @typedef {"fade_in" | "slide_up" | "slide_down" | "slide_left" | "slide_right" | "scale_in" | "collapse_out" | "spin" | "pulse"} AnimationKind
 * @typedef {{ token: string, effect: "tint_pulse" | "tint_rise", duration_ms: number, tint: UiTone, delay_ms?: number }} TextMotion
 * @typedef {"linear" | "ease_out" | "ease_in_out"} AnimationEasing
 * @typedef {{ service: string, action_id: string, field_id: string, text_id: string, skip_prefix?: string, replacement: UiNode }} SubmitPreview
 * @typedef {{ kind: AnimationKind, duration_ms: number, easing?: AnimationEasing, repeat?: boolean, live?: boolean }} AnimationSpec
 * @typedef {"normal" | "medium" | "semibold" | "bold"} FontWeightSpec
 * @typedef {{ bg?: string, border?: string, hover_bg?: string, hover_border?: string, text?: string, hover_text?: string }} NodeColors
 * @typedef {{ kind: "url", url: string } | { kind: "asset", name: string } | { kind: "base64", mime_type: string, data_base64: string } | { kind: "download", service: string, plugin_id: string, payload: unknown }} ImageSourceSpec
 * @typedef {"contain" | "cover" | "fill" | "scale_down"} ImageFit
 * @typedef {{ atlas_x: number, atlas_y: number, x: number, y: number, width: number, height: number }} ImagePatchFrame
 * @typedef {{ frame?: number | null, hold_ms: number }} ImagePatchHold
 * @typedef {{ source_width: number, source_height: number, atlas_width: number, atlas_height: number, rgba_base64: string, frames: ImagePatchFrame[], timeline: ImagePatchHold[] }} ImagePatchAtlas
 * @typedef {{ kind: "relative" } | { kind: "absolute", top?: number, right?: number, bottom?: number, left?: number }} PositionSpec
 * @typedef {"auto" | "visible" | "hidden" | "scroll_x" | "scroll_y"} OverflowMode
 * @typedef {"none" | "sm" | "md" | "lg"} ShadowSize
 * @typedef {{ min_px: number, max_px: number, min_remaining_px: number, default_px: number, on_resize: UiActionTarget }} WidthResize
 * @typedef {{ channel: string, payload?: unknown, preview_label?: string }} DragSpec
 * @typedef {{ channel: string, service: string, plugin_id?: string, action_id: string, payload?: unknown }} DropSpec
 * @typedef {"standard" | "virtualized_top" | "virtualized_tail"} ScrollMode
 * @typedef {"bottom" | "top"} MenuPlacement
 * @typedef {"default" | "profile"} DropdownTriggerStyle
 * @typedef {"context" | "add" | "remove"} DiffLineKind
 * @typedef {{ kind?: DiffLineKind, line_no?: number | null, text: string }} DiffLine
 *
 * @typedef {"fade" | "slide_up" | "slide_down" | "slide_left" | "slide_right"} ExitKind
 * @typedef {{ service: string, action_id: string }} ActionMatch
 * @typedef {{ kind?: ExitKind, duration_ms: number, collapse?: boolean, on?: ActionMatch[] }} ExitMotion
 *
 * @typedef {{
 *   image_patch_atlas?: ImagePatchAtlas,
 *   lightbox_group?: boolean,
 *   local_form?: LocalForm,
 *   label_handoff?: {target_id: string, duration_ms: number},
 *   key?: string, layout_transition?: {duration_ms: number, on_action?: string}, submit_preview?: SubmitPreview,
 *   compact_pane?: { primary_selection?: string },
 *   session_actions?: boolean | null,
 *   action_preview?: { kind: "navigate", on: ActionMatch[], placeholder: UiNode } | { kind: "choice", group?: string, alternate: UiNode }
 *     | { kind: "replace", on: ActionMatch[], replacement: UiNode }
 *     | { kind: "segments", selected: ButtonVariant, unselected: ButtonVariant }
 *     | { kind: "disclosure", on: ActionMatch, expanded: boolean }
 *     | { kind: "reorder", earlier?: ActionMatch, later?: ActionMatch },
 *   axis?: Axis, gap?: number | null, width?: number | null, max_width?: number | null,
 *   height?: number | null, max_height?: number | null, max_height_pct?: number | null, padding_x?: number | null,
 *   padding_y?: number | null, flex_grow?: number | null, bg?: SurfaceBg | null,
 *   border?: BorderSide | null, radius?: number | null, align?: Align | null,
 *   justify?: Justify | null, animation?: AnimationSpec | null, exit?: ExitMotion | null, text_motion?: TextMotion | null, center_x?: boolean,
 *   full_height?: boolean, hover_group?: string | null, reveal_on_hover_group?: string | null,
 *   hover_timestamp_ms?: number,
 *   window_region?: "none" | "drag", colors?: NodeColors, position?: PositionSpec,
 *   overflow?: OverflowMode, z_index?: number, opacity?: number, shadow?: ShadowSize,
 *   drag?: DragSpec, drop?: DropSpec, resize_width?: WidthResize,
 *   font_family?: "sans" | "serif" | "mono", italic?: boolean, change_action?: string,
 * }} NodeStyle
 *
 * @typedef {{ id: string, value: string, selected: boolean, text_input?: TextInputNode }} FormOption
 * @typedef {{ type: "choice", multiple: boolean, min: number, max: number | null, options: FormOption[], count_key: string | null }} ChoiceInput
 * @typedef {{ type: "text", field_id: string, value: string, required: boolean, max_length: number | null } | ChoiceInput} FormInput
 * @typedef {{ id: string, input: FormInput, children?: UiNode[] }} FormPage
 * @typedef {{ next_id: string, back_id: string, submit: UiActionTarget, initial: number, pages: FormPage[] }} LocalForm
 *
 * @typedef {{ pinned?: boolean, action_id?: string, payload?: unknown }} DropdownPin
 *
 * @typedef {{
 *   id: string, label: string, subtitle?: string | null, icon?: string | null,
 *   badge?: string | null, group?: string | null, group_icon?: string | null,
 *   subgroup?: string | null, subgroup_icon?: string | null,
 *   divider?: "none" | "before", active?: boolean, disabled?: boolean, tone?: UiTone,
 *   service?: string, plugin_id?: string, action_id?: string, payload?: unknown,
 *   pin?: DropdownPin | null,
 *   detail?: { identifier?: string | null, description?: string | null, tags?: string[] } | null,
 * }} DropdownItem
 *
 * @typedef {{ id: string, icon: string, tooltip: string, spin_while_pending?: boolean, keep_open?: boolean, service?: string, plugin_id?: string, action_id: string, payload?: unknown }} DropdownAction
 * @typedef {{ id: string, label: string, description?: string, icon: string, active?: boolean, disabled?: boolean, service?: string, plugin_id?: string, action_id?: string, payload?: unknown }} DropdownSegmentOption
 * @typedef {{ title: string, options?: DropdownSegmentOption[] }} DropdownSegmentPicker
 * @typedef {{ title: string, subtitle?: string | null, items?: DropdownItem[], footer_picker?: DropdownSegmentPicker | null }} DropdownSidePanel
 * @typedef {{ service: string, plugin_id?: string, action_id: string, payload?: unknown }} UiActionTarget
 * @typedef {{ id: string, name: string, mime_type: string, size_bytes: number, data_base64: string }} ImageAttachment
 *
 * @typedef {{ type: "box", style?: NodeStyle, children?: UiNode[] }} BoxNode
 * @typedef {{ type: "clickable", id: string, style?: NodeStyle, active?: boolean, service?: string, plugin_id?: string, action_id: string, payload?: unknown, children?: UiNode[], context_menu?: DropdownItem[] }} ClickableNode
 * @typedef {{ type: "scroll", id: string, style?: NodeStyle, mode?: ScrollMode, on_near_start?: UiActionTarget, on_near_end?: UiActionTarget, children?: UiNode[] }} ScrollNode
 * @typedef {{ type: "overlay", id: string, dim_backdrop?: boolean, dismiss?: UiActionTarget, children?: UiNode[] }} OverlayNode
 * @typedef {{ type: "split_pane", id: string, axis?: Axis, initial_ratio_pct?: number, min_first_px?: number, min_second_px?: number, first: UiNode, second: UiNode }} SplitPaneNode
 * @typedef {{ type: "spacer" }} SpacerNode
 * @typedef {{ type: "column", gap?: number, children?: UiNode[] }} ColumnNode
 * @typedef {{ type: "row", gap?: number, children?: UiNode[] }} RowNode
 * @typedef {{ type: "grid", columns: number, gap?: number, children?: UiNode[] }} GridNode
 * @typedef {{ type: "spinner", label?: string | null, size?: number | null }} SpinnerNode
 * @typedef {{ type: "dropdown", id: string, label: string, search_placeholder?: string | null, subtitle?: string | null, icon?: string | null, avatar?: string | null, status_tone?: UiTone | null, variant?: ButtonVariant, trigger_style?: DropdownTriggerStyle, placement?: MenuPlacement, menu_animation?: AnimationSpec | null, items?: DropdownItem[], side_panel?: DropdownSidePanel | null, header_action?: DropdownAction | null, rail_actions?: DropdownAction[], on_open_action?: DropdownAction | null }} DropdownNode
 * @typedef {{ type: "card", title?: string | null, tone?: UiTone, children?: UiNode[] }} CardNode
 * @typedef {{ type: "text", value: string, tone?: UiTone, bold?: boolean }} TextNode
 * @typedef {{ type: "selectable_text", id: string, value: string, size?: TextSize, tone?: UiTone }} SelectableTextNode
 * @typedef {{ type: "rich_text", value: string, size?: TextSize, tone?: UiTone, bold?: boolean, mono?: boolean, truncate?: boolean, color?: string | null, size_px?: number | null, weight?: FontWeightSpec | null }} RichTextNode
 * @typedef {{ type: "markdown", id: string, content: string, stream_smooth?: boolean }} MarkdownNode
 * @typedef {{ type: "icon", name: string, size?: number | null, tone?: UiTone, color?: string | null }} IconNode
 * @typedef {{ type: "image", id: string, source: ImageSourceSpec, width?: number | null, height?: number | null, radius?: number | null, fit?: ImageFit, alt?: string | null, lightbox?: boolean }} ImageNode
 * @typedef {{ type: "avatar", asset: string, size?: number | null, rounded?: number | null }} AvatarNode
 * @typedef {{ type: "status_dot", tone?: UiTone, size?: number | null }} StatusDotNode
 * @typedef {{ type: "code", value: string, language?: string | null }} CodeNode
 * @typedef {{ type: "diff_view", path: string, additions?: number, deletions?: number, lines?: DiffLine[] }} DiffViewNode
 * @typedef {{ type: "badge", label: string, tone?: UiTone }} BadgeNode
 * @typedef {{ type: "action_button", id: string, label?: string | null, icon?: string | null, tooltip?: string | null, variant?: ButtonVariant, service?: string, plugin_id?: string, action_id: string, payload?: unknown, hold_menu?: DropdownItem[], field_ids?: string[], disabled?: boolean, loading?: boolean }} ActionButtonNode
 * @typedef {{ type: "list_item", id: string, icon?: string | null, title: string, subtitle?: string | null, trailing?: string | null, badge?: string | null, active?: boolean, service?: string, plugin_id?: string, action_id: string, payload?: unknown }} ListItemNode
 * @typedef {{ type: "toggle_switch", id: string, label?: string | null, checked: boolean, service?: string, plugin_id?: string, action_id: string, payload?: unknown }} ToggleSwitchNode
 * @typedef {{ type: "collapsible", id: string, title: string, subtitle?: string | null, trailing?: string | null, icon?: string | null, tone?: UiTone, default_open?: boolean, live?: boolean, children?: UiNode[] }} CollapsibleNode
 * @typedef {{ type: "text_input" | "text_area", field_id: string, placeholder?: string, value?: string, icon?: string | null, shortcut_hint?: string | null, masked?: boolean, service?: string, plugin_id?: string, submit_action?: string | null, change_action?: string }} TextInputNode
 * @typedef {{ label: string, detail?: string | null, insert: string }} Suggestion
 * @typedef {{ trigger: string, items?: Suggestion[] }} SuggestGroup
 * @typedef {{ service: string, plugin_id?: string, action_id: string, payload?: Record<string, unknown> }} ComposerSubmitTarget
 * @typedef {{ chord: string, label: string, target: ComposerSubmitTarget }} ComposerSubmitBinding
 * @typedef {{ id: string, name: string, mime_type: string, size_bytes: number, data_base64: string, duration_ms: number }} AudioAttachment
 * @typedef {{ label: string, start: Omit<UiActionReq, "surface_id">, stop: Omit<UiActionReq, "surface_id"> }} InteractiveDictation
 * @typedef {InteractiveDictation | { transcribe: Omit<UiActionReq, "surface_id"> }} Dictation
 * @typedef {{ type: "composer", supports_audio?: boolean, dictation?: Dictation, field_id: string, placeholder?: string, service?: string, plugin_id?: string, action_id: string, attachment_scope?: string | null, supports_attachments?: boolean, attachment_hint?: string | null, bottom_left?: UiNode[], bottom_right?: UiNode[], suggest?: SuggestGroup[], submit_bindings?: ComposerSubmitBinding[] | null }} ComposerNode
 * @typedef {{ type: "image_gallery", id: string, images?: ImageAttachment[], thumb_size?: number | null }} ImageGalleryNode
 * @typedef {{ type: "key_value", key: string, value: string }} KeyValueNode
 * @typedef {{ type: "progress", value: number, max: number, label?: string | null, tone?: UiTone, compact?: boolean, marker?: number | null, color?: string | null }} ProgressNode
 * @typedef {{ kind: "rect" | "circle" | "line" | "text", id?: string, label?: string, fill?: string, stroke?: string, stroke_width?: number, tone?: UiTone, [k: string]: unknown }} CanvasShape
 * @typedef {{ type: "canvas", id: string, width: number, height: number, background?: string, shapes?: CanvasShape[], on_click?: UiActionTarget, alt?: string }} CanvasNode
 * @typedef {{ type: "window_controls" }} WindowControlsNode
 * @typedef {{ type: "divider" }} DividerNode
 *
 * @typedef {BoxNode | ClickableNode | ScrollNode | OverlayNode | SplitPaneNode | SpacerNode | ColumnNode | RowNode | GridNode | SpinnerNode | DropdownNode | CardNode | TextNode | SelectableTextNode | RichTextNode | MarkdownNode | IconNode | ImageNode | AvatarNode | StatusDotNode | CodeNode | DiffViewNode | BadgeNode | ActionButtonNode | ListItemNode | ToggleSwitchNode | CollapsibleNode | TextInputNode | ComposerNode | ImageGalleryNode | KeyValueNode | ProgressNode | CanvasNode | WindowControlsNode | DividerNode} UiNode
 *
 * @typedef {{
 *   mode?: string | null, canvas?: string | null, surface?: string | null, panel?: string | null,
 *   hover?: string | null, code_bg?: string | null, user_bubble?: string | null, border?: string | null,
 *   text?: string | null, muted?: string | null, accent?: string | null, success?: string | null,
 *   warning?: string | null, danger?: string | null, radius?: number | null,
 * }} ThemePatch
 *
 * @typedef {{ id: string, plugin_id?: string, chord: string, scope?: "global" | "outside_inputs", service: string, action_id: string, payload?: unknown, priority?: number }} UiKeybinding
 *
 * @typedef {{
 *   version?: number,
 *   root?: UiNode | null,
 *   surfaces?: unknown[],
 *   theme?: ThemePatch,
 *   layout?: { use_system_titlebar?: boolean | null },
 *   keybindings?: UiKeybinding[],
 * }} UiSnapshot
 *
 * @typedef {{ op: "set_markdown_content", id: string, content: string, append?: boolean }
 *   | { op: "set_collapsible_code", id: string, value: string, append?: boolean }
 *   | { op: "replace_node_by_id", id: string, node: UiNode }} UiPatchOp
 * @typedef {{ base_version: number, version: number, ops: UiPatchOp[] }} UiPatch
 * @typedef {{ kind: "unchanged", version: number }
 *   | { kind: "patch", patch: UiPatch }
 *   | { kind: "snapshot", snapshot: UiSnapshot }} UiUpdateRes
 *
 * @typedef {{ surface_id: string, plugin_id: string, service: string, action_id: string, payload: unknown }} UiActionReq
 * @typedef {{ ok: boolean, message?: string | null, data?: unknown }} UiActionRes
 */

export {};
