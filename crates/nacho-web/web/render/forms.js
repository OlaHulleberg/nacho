import { deepEqual } from "./index.js";
import { objectPayload } from "./controls.js";

/**
 * @typedef {import("../types.js").UiNode} UiNode
 * @typedef {import("../types.js").FormInput} FormInput
 * @typedef {import("../types.js").LocalForm} LocalForm
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 * @typedef {{ source: LocalForm, page: number, inputs: FormInput[], visible: boolean }} FormDraft
 */

/** @param {FormInput} input */
function textField(input) {
  return input.type === "text" ? input : input.options.find((o) => o.selected)?.text_input;
}

/** @param {FormInput} input */
function error(input) {
  if (input.type === "text") {
    const text = input.value.trim();
    if (input.required && !text) return "An answer is required.";
    if (input.max_length != null && Array.from(text).length > input.max_length) {
      return `Answer must be at most ${input.max_length} characters.`;
    }
  } else {
    const field = textField(input);
    if (field && !field.value?.trim()) return "An answer is required.";
    const count = input.options.filter((o) => o.selected).length;
    if (count < input.min || (input.max != null && count > input.max)) return "Check the number of selections.";
  }
  return null;
}

/** @param {FormDraft} draft */
function submission(draft) {
  const { submit, next_id, pages } = draft.source;
  const answers = draft.inputs.map((input, i) => {
    const step_id = pages[i].id;
    if (input.type === "text") return { step_id, text: input.value.trim() || null };
    const field = textField(input);
    if (field) return { step_id, text: field.value?.trim() || null };
    return { step_id, selected: input.options.filter((o) => o.selected).map((o) => o.value) };
  });
  return {
    surface_id: next_id, plugin_id: submit.plugin_id ?? "", service: submit.service,
    action_id: submit.action_id, payload: { ...objectPayload(submit.payload), answers },
  };
}

/**
 * @param {FormDraft} draft
 * @param {RenderCtx} ctx
 * @returns {RenderCtx["dispatch"]}
 */
function actions(draft, ctx) {
  const { next_id, back_id } = draft.source;
  const page = draft.page;
  const input = draft.inputs[page];
  return async (req) => {
    if (ctx.state.pendingActions.has(next_id) || draft.page !== page || ctx.state.forms.get(next_id) !== draft) return;
    const id = req.surface_id;
    const field = textField(input);
    if (id === back_id) {
      draft.page = Math.max(0, page - 1);
    } else if (id === next_id || id === field?.field_id) {
      if (field) field.value = ctx.state.fields.get(field.field_id)?.value.trim() ?? field.value ?? "";
      const last = page + 1 === draft.inputs.length;
      const invalid = last ? draft.inputs.findIndex((field) => error(field)) : error(input) ? page : -1;
      if (invalid >= 0) {
        draft.page = invalid;
        const field = draft.inputs[invalid];
        const message = error(field) ?? "";
        const key = textField(field)?.field_id;
        const entry = key && ctx.state.fields.get(key);
        if (entry) entry.error = message;
        else ctx.toast(message, "danger");
      } else if (last) {
        return ctx.dispatch(submission(draft));
      } else {
        draft.page += 1;
      }
    } else {
      const option = input.type === "choice" && input.options.find((o) => o.id === id);
      if (input.type !== "choice" || !option) return ctx.dispatch(req);
      if (!input.multiple) {
        for (const o of input.options) o.selected = o === option;
      } else if (option.selected || input.max == null || input.options.filter((o) => o.selected).length < input.max) {
        option.selected = !option.selected;
      }
    }
    ctx.requestRender();
  };
}

/**
 * @param {import("../types.js").BoxNode} node
 * @param {LocalForm} form
 * @param {RenderCtx} ctx
 */
export function bindForm(node, form, ctx) {
  if (!form.pages[form.initial]) return { node, ctx };
  let draft = ctx.state.forms.get(form.next_id);
  if (!draft || !deepEqual(draft.source, form)) {
    draft = { source: form, page: form.initial, inputs: form.pages.map((p) => structuredClone(p.input)), visible: true };
    ctx.state.forms.set(form.next_id, draft);
  }
  draft.visible = true;
  const input = draft.inputs[draft.page];
  const options = new Map(input.type === "choice" ? input.options.map((o) => [o.id, o]) : []);
  const count = input.type === "choice" ? input.options.filter((o) => o.selected).length : 0;
  const custom = input.type === "choice" ? input.options.find((o) => o.text_input) : undefined;
  const field = textField(input);
  const ready = !!field || !error(input);
  const pending = ctx.state.pendingActions.has(form.next_id);
  /** @param {UiNode[]} children @returns {UiNode[]} */
  function bindChildren(children) {
    if (!custom?.text_input) return children.map(bind);
    const text = custom.text_input;
    return children.flatMap((child) => {
      if (child.type === "text_input" && child.field_id === text.field_id) return [];
      if (child.type === "clickable" && child.id === custom.id && custom.selected) return [bind(child), text];
      return [bind(child)];
    });
  }
  /** @param {UiNode} child @returns {UiNode} */
  function bind(child) {
    if (child.type === "action_button" && child.id === form.next_id) {
      return { ...child, field_ids: field ? [field.field_id] : [], variant: ready ? "primary" : "secondary", disabled: pending || !ready, loading: pending };
    }
    if (child.type === "action_button" && child.id === form.back_id) return { ...child, disabled: pending };
    if (child.type === "box" && input.type === "choice" && input.count_key && child.style?.key === input.count_key) {
      return { ...child, children: child.children?.map((c) => c.type === "rich_text" ? { ...c, value: `${count} selected` } : c) };
    }
    if (child.type === "clickable" && input.type === "choice") {
      const option = options.get(child.id);
      if (!option) return child;
      const active = option.selected;
      const disabled = pending || (input.multiple && !active && input.max != null && count >= input.max);
      const preview = child.style?.action_preview;
      const alt = preview?.kind === "choice" && preview.alternate;
      const row = alt && alt.type === "box" && !!child.active !== active ? alt : child;
      const style = { ...row.style, action_preview: undefined, opacity: disabled ? 65 : undefined };
      const children = row.children;
      return disabled ? { type: "box", style, children } : { ...child, active, style, children };
    }
    return "children" in child ? { ...child, children: child.children && bindChildren(child.children) } : child;
  }
  const children = draft.page === form.initial ? node.children : form.pages[draft.page].children;
  return { node: { ...node, children: children && bindChildren(children) }, ctx: { ...ctx, dispatch: actions(draft, ctx) } };
}
