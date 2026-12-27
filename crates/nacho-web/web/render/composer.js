import { attachmentUrl } from "./content.js";
import { voiceControl, voiceTray } from "./voice.js";
import { cx, h } from "./h.js";
import { renderChildren } from "./index.js";
import { icon } from "../icons.js";
import { keepFocus } from "./controls.js";
import { takeDrafts, fieldState } from "../state.js";
import { handleSuggestKey, renderSuggestMenu, trackSuggest } from "./suggest.js";

/**
 * @typedef {import("./h.js").VElement} VElement
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 * @typedef {import("../types.js").ComposerNode} ComposerNode
 * @typedef {import("../types.js").ComposerSubmitBinding} ComposerSubmitBinding
 * @typedef {import("../state.js").ClientState} ClientState
 * @typedef {import("../state.js").PendingImage} PendingImage
 */

/**
 * @typedef {{field_id: string, text: string, images?: import("../types.js").ImageAttachment[], attachments?: import("../state.js").AttachmentRef[], audio?: import("../types.js").AudioAttachment[]}} ComposerDraft
 */

/**
 * @template T
 * @param {T[]} restored
 * @param {T[] | undefined} staged
 * @param {(item: T) => string} key
 */
function prepend(restored, staged, key) {
  const seen = new Set();
  return [...restored, ...(staged ?? [])].filter((item) => {
    const id = key(item);
    if (seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}

/** @param {ClientState} state @param {ComposerDraft} draft */
export function applyComposerDraft(state, draft) {
  const id = state.draftKeys.get(draft.field_id) ?? draft.field_id;
  const entry = fieldState(state, id);
  entry.value = [draft.text, entry.value].filter(Boolean).join("\n\n");
  entry.dirty = true;
  entry.selection = undefined;
  entry.revision = (entry.revision ?? 0) + 1;
  const images = (draft.images ?? []).map((attachment) => ({ attachment, url: attachmentUrl(attachment) ?? "", reading: false }));
  if (images.length) state.attachments.set(id, prepend(images, state.attachments.get(id), (item) => item.attachment.id));
  if (draft.attachments?.length) state.files.set(id, prepend(draft.attachments, state.files.get(id), (file) => file.id));
  if (draft.audio?.length) state.audio.set(id, prepend(draft.audio, state.audio.get(id), (clip) => clip.id));
}

export const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
export const MAX_FILE_BYTES = 50 * 1024 * 1024;
export const MAX_ATTACHMENTS = 10;
const ACCEPTED_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif"];
const LINE_HEIGHT = 20;
const MIN_ROWS = 2;
const MAX_ROWS = 6;
const owners = new WeakMap();

/**
 * @param {File} file
 * @returns {Promise<string>}
 */
function readBase64(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = String(reader.result ?? "");
      resolve(result.slice(result.indexOf(",") + 1));
    };
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

/**
 * @param {{ type: string, size: number }} file
 * @returns {boolean}
 */
export function acceptsImage(file) {
  return ACCEPTED_TYPES.includes(file.type) && file.size > 0 && file.size <= MAX_IMAGE_BYTES;
}

/**
 * @param {string} fieldId
 * @param {File[]} files
 * @param {RenderCtx} ctx
 */
async function addFiles(fieldId, files, ctx) {
  const list = ctx.state.attachments.get(fieldId) ?? [];
  const accepted = files.filter(acceptsImage).slice(0, Math.max(0, MAX_ATTACHMENTS - list.length));
  if (accepted.length < files.length) ctx.toast("Images must be PNG, JPEG, WebP or GIF under 10 MB, up to 10 per message.", "danger");
  await Promise.all(accepted.map(async (file) => {
    const id = `img_${ctx.state.nextAttachmentId}`;
    ctx.state.nextAttachmentId += 1;
    const ext = file.type.split("/")[1] === "jpeg" ? "jpg" : file.type.split("/")[1];
    const current = ctx.state.attachments.get(fieldId) ?? [];
    const item = {
      attachment: { id, name: file.name || `image.${ext}`, mime_type: file.type, size_bytes: file.size, data_base64: "" },
      url: URL.createObjectURL(file),
      reading: true,
    };
    ctx.state.attachments.set(fieldId, [...current, item]);
    ctx.requestRender();
    const data = await readBase64(file).catch(() => null);
    const latest = ctx.state.attachments.get(fieldId);
    if (!latest?.includes(item)) return;
    if (data === null) {
      if (item.url.startsWith("blob:")) URL.revokeObjectURL(item.url);
      ctx.state.attachments.set(fieldId, latest.filter((other) => other !== item));
      ctx.toast("Could not read " + item.attachment.name + ". Please try again.", "danger");
    } else {
      item.attachment.data_base64 = data;
      item.reading = false;
    }
    ctx.requestRender();
  }));
}

/**
 * @param {string} fieldId
 * @param {string} scope
 * @param {File[]} files
 * @param {RenderCtx} ctx
 */
async function uploadFiles(fieldId, scope, files, ctx) {
  const { state, requestRender, toast } = ctx;
  const pending = state.uploading.get(fieldId) ?? 0;
  const used = pending + (state.files.get(fieldId)?.length ?? 0) + (state.attachments.get(fieldId)?.length ?? 0);
  const accepted = files.filter((file) => file.size <= MAX_FILE_BYTES).slice(0, Math.max(0, MAX_ATTACHMENTS - used));
  if (accepted.length < files.length) toast("Attach up to 10 files per message, each up to 50 MiB.", "danger");
  if (!accepted.length) return;
  state.uploading.set(fieldId, pending + accepted.length);
  requestRender();
  for (const file of accepted) {
    try {
      const ref = await ctx.uploadFile(file, scope);
      state.files.set(fieldId, [...(state.files.get(fieldId) ?? []), ref]);
    } catch {
      toast("Could not upload " + file.name + ". Please try again.", "danger");
    } finally {
      const remaining = (state.uploading.get(fieldId) ?? 1) - 1;
      if (remaining) state.uploading.set(fieldId, remaining);
      else state.uploading.delete(fieldId);
      requestRender();
    }
  }
}

/**
 * @param {boolean} scoped
 * @param {DataTransfer | null} transfer
 * @returns {File[]}
 */
function transferFiles(scoped, transfer) {
  if (!transfer) return [];
  return Array.from(transfer.files).filter((file) => scoped || file.type.startsWith("image/"));
}

/**
 * @param {HTMLTextAreaElement} el
 */
function autoGrow(el) {
  el.style.height = "auto";
  const height = Math.min(Math.max(el.scrollHeight, LINE_HEIGHT * MIN_ROWS), LINE_HEIGHT * MAX_ROWS);
  el.style.height = `${height}px`;
  el.style.overflowY = el.scrollHeight > LINE_HEIGHT * MAX_ROWS ? "auto" : "hidden";
}

/**
 * @param {ComposerNode} node
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
export function renderComposer(node, ctx) {
  const fieldId = ctx.draftScope || node.attachment_scope
    ? JSON.stringify([node.plugin_id, node.service, node.field_id, ctx.draftScope, node.attachment_scope])
    : node.field_id;
  ctx.state.draftKeys.set(node.field_id, fieldId);
  const entry = fieldState(ctx.state, fieldId);
  const scope = node.attachment_scope;
  const scoped = Boolean(scope);
  const attach = (/** @type {File[]} */ files) => scope
    ? uploadFiles(fieldId, scope, files, ctx)
    : addFiles(fieldId, files, ctx);
  const supports = Boolean(node.supports_attachments);
  ctx.state.composerSupports.set(fieldId, supports);
  const pending = ctx.state.attachments.get(fieldId) ?? [];
  const attachments = ctx.state.files.get(fieldId) ?? [];
  const audio = ctx.state.audio.get(fieldId) ?? [];
  const hint = node.attachment_hint?.trim() || undefined;
  const groups = node.suggest ?? [];
  const suggesting = groups.length > 0;
  const track = (/** @type {Event} */ event) => trackSuggest(/** @type {HTMLTextAreaElement} */ (event.currentTarget), fieldId, groups, ctx);
  /** @param {ComposerSubmitBinding | null} binding */
  const submit = async (binding = null) => {
    if (ctx.state.uploading.has(fieldId)) return;
    const attachments = ctx.state.files.get(fieldId) ?? [];
    const text = entry.value.trim();
    const files = ctx.state.attachments.get(fieldId) ?? [];
    if (files.some((item) => item.reading)) return;
    const images = files.map((item) => item.attachment);
    if (ctx.state.voice?.key === fieldId) return;
    if (text === "" && audio.length === 0 && images.length === 0 && !attachments.length) return;
    const settle = images.length === 0 || supports ? takeDrafts(ctx.state, [fieldId]) : null;
    const target = binding?.target;
    /** @type {Record<string, unknown>} */
    const payload = { ...(target?.payload && typeof target.payload === "object" ? target.payload : {}), text };
    if (attachments.length) payload.attachments = attachments;
    if (audio.length > 0) payload.audio = audio;
    if (images.length > 0) payload.images = images;
    ctx.armTailFollow();
    ctx.requestRender();
    const accepted = await ctx.dispatch({
      surface_id: node.field_id,
      plugin_id: target?.plugin_id || node.plugin_id || "",
      service: target?.service || node.service || "",
      action_id: target?.action_id || node.action_id,
      payload,
    });
    settle?.(accepted !== false);
    ctx.requestRender();
  };
  const bindingFor = (/** @type {KeyboardEvent} */ event) => {
    const bindings = Array.isArray(node.submit_bindings) ? node.submit_bindings : null;
    if (!bindings || ctx.viewport.coarse) return null;
    if (event.shiftKey || event.ctrlKey || event.metaKey || event.altKey) return null;
    const chord = event.key === "Enter" ? "Enter" : event.key === "Tab" ? "Tab" : null;
    if (!chord) return null;
    if (chord === "Tab" && entry.value.trim() === "" && audio.length === 0 && pending.length === 0 && !attachments.length) return null;
    return bindings.find((binding) => binding && binding.chord === chord) ?? null;
  };
  /** @param {HTMLTextAreaElement} el */
  const sync = (el) => {
    if (el.value !== entry.value || owners.get(el) !== entry) {
      owners.set(el, entry);
      el.value = entry.value;
      if (entry.selection) el.setSelectionRange(...entry.selection);
    }
    syncSend(el);
    autoGrow(el);
  };
  /** @param {HTMLTextAreaElement} el */
  const syncSend = (el) => {
    const send = el.closest(".n-composer")?.querySelector(".n-btn-circle-send");
    if (!send) return;
    const empty = ctx.state.uploading.has(fieldId) || pending.some((item) => item.reading) || ctx.state.voice?.key === fieldId || (!el.value.trim() && !pending.length && !audio.length && !attachments.length);
    send.classList.toggle("is-empty", empty);
    send.setAttribute("aria-disabled", String(empty || send.hasAttribute("disabled")));
  };
  const remember = (/** @type {Event} */ event) => {
    const el = /** @type {HTMLTextAreaElement} */ (event.currentTarget);
    if (entry.value === el.value) entry.selection = [el.selectionStart, el.selectionEnd, el.selectionDirection];
  };
  const lightboxEntries = pending.map((item) => ({ src: item.url, name: item.attachment.name, sizeBytes: item.attachment.size_bytes }));
  const right = renderChildren(node.bottom_right, ctx);
  const options = node.bottom_right?.some(item => item.type === "action_button" && item.hold_menu?.length);
  const control = voiceControl(node, ctx, fieldId);
  if (control) right.splice(Math.max(0, right.length - 1), 0, control);
  return h(
    "div",
    {
      class: "n-composer",
      on: {
        dragover: (/** @type {DragEvent} */ event) => {
          if (!event.dataTransfer?.types.includes("Files")) return;
          event.preventDefault();
          /** @type {Element} */ (event.currentTarget).classList.add("is-drop");
        },
        dragleave: (/** @type {DragEvent} */ event) => {
          const target = /** @type {Element} */ (event.currentTarget);
          if (!(event.relatedTarget instanceof Node) || !target.contains(event.relatedTarget)) target.classList.remove("is-drop");
        },
        drop: (/** @type {DragEvent} */ event) => {
          const files = transferFiles(scoped, event.dataTransfer);
          /** @type {Element} */ (event.currentTarget).classList.remove("is-drop");
          if (files.length === 0) return;
          event.preventDefault();
          void attach(files);
        },
      },
    },
    [
      pending.length > 0
        ? h(
            "div",
            { class: "n-tray" },
            pending.map((item, index) =>
              h("div", { key: item.attachment.id, class: "n-tray-thumb" }, [
                h(
                  "button",
                  {
                    type: "button",
                    class: "n-tray-open",
                    title: item.attachment.name,
                    "aria-label": `Preview ${item.attachment.name}`,
                    on: { click: () => ctx.openLightbox(lightboxEntries, index) },
                  },
                  h("img", { src: item.url, alt: "" }),
                ),
                h(
                  "button",
                  {
                    type: "button",
                    class: "n-tray-remove",
                    "aria-label": `Remove ${item.attachment.name}`,
                    title: "Remove",
                    on: {
                      mousedown: keepFocus,
                      click: (/** @type {MouseEvent} */ event) => {
                        event.stopPropagation();
                        if (item.url.startsWith("blob:")) URL.revokeObjectURL(item.url);
                        ctx.state.attachments.set(
                          fieldId,
                          (ctx.state.attachments.get(fieldId) ?? []).filter((other) => other !== item),
                        );
                        ctx.requestRender();
                      },
                    },
                  },
                  icon("x", 11),
                ),
              ]),
            ),
          )
        : null,
      pending.length > 0 && !supports
        ? h("div", { class: "n-vision-warning", role: "status" }, [icon("triangle-alert", 12), h("span", null, hint ?? "Selected model does not support images")])
        : null,
      attachments.length ? h("div", { class: "n-tray" }, attachments.map((file) =>
        h("button", {
          key: file.id, type: "button", class: "n-tray-file", title: file.name,
          "aria-label": "Remove " + file.name,
          on: {
            mousedown: keepFocus,
            click: () => {
              ctx.state.files.set(fieldId, (ctx.state.files.get(fieldId) ?? []).filter((other) => other !== file));
              ctx.requestRender();
            },
          },
        }, [icon("file-text", 13), h("span", null, file.name), icon("x", 11)])
      )) : null,
      ctx.state.uploading.has(fieldId) ? h("div", { role: "status" }, "Uploading files…") : null,
      voiceTray(ctx, fieldId),
      h("textarea", {
        key: "editor",
        class: "n-composer-input",
        rows: MIN_ROWS,
        placeholder: node.placeholder ?? "",
        "aria-label": node.placeholder || "Message",
        enterkeyhint: ctx.viewport.coarse ? "enter" : "send",
        "data-field": node.field_id,
        on: {
          select: remember,
          selectionchange: remember,
          input: (/** @type {Event} */ event) => {
            const el = /** @type {HTMLTextAreaElement} */ (event.currentTarget);
            entry.value = el.value;
            entry.dirty = true;
            entry.revision = (entry.revision ?? 0) + 1;
            remember(event);
            syncSend(el);
            autoGrow(el);
            if (suggesting) track(event);
          },
          keydown: (/** @type {KeyboardEvent} */ event) => {
            if (event.isComposing) return;
            if (event.key === "Escape" && ctx.state.voice?.key === fieldId && ctx.state.voice.phase !== "dictating") {
              event.preventDefault();
              event.stopPropagation();
              ctx.state.voice.stop(false);
              return;
            }
            if (suggesting && handleSuggestKey(event, fieldId, groups, ctx)) return;
            const binding = bindingFor(event);
            if (binding) {
              event.preventDefault();
              remember(event);
              void submit(binding);
              return;
            }
            if (event.key !== "Enter" || event.shiftKey || ctx.viewport.coarse) return;
            event.preventDefault();
            remember(event);
            void submit();
          },
          keyup: suggesting ? track : undefined,
          click: suggesting ? track : undefined,
          focus: suggesting ? track : undefined,
          blur: suggesting
            ? (/** @type {FocusEvent} */ event) => {
                if (!ctx.state.suggest?.pressed) track(event);
              }
            : undefined,
          paste: (/** @type {ClipboardEvent} */ event) => {
            const files = transferFiles(scoped, event.clipboardData);
            if (files.length === 0) return;
            event.preventDefault();
            void attach(files);
          },
        },
        hooks: { create: sync, update: sync },
      }),
      h("div", { key: "footer", class: options ? "n-composer-footer has-options" : "n-composer-footer" }, [
        h("div", { class: "n-composer-left" }, [
          h("input", {
            type: "file",
            class: "n-file-input",
            accept: scoped ? undefined : ACCEPTED_TYPES.join(","),
            multiple: true,
            tabindex: "-1",
            "aria-hidden": "true",
            "data-attach": fieldId,
            on: {
              change: (/** @type {Event} */ event) => {
                const input = /** @type {HTMLInputElement} */ (event.currentTarget);
                const files = Array.from(input.files ?? []);
                input.value = "";
                if (files.length > 0) void attach(files);
              },
            },
          }),
          h(
            "button",
            {
              type: "button",
              class: cx("n-btn", "n-btn-icon", "is-icon-only", "n-attach"),
              title: scoped ? "Attach files" : hint ?? "Attach images",
              "aria-label": scoped ? "Attach files" : hint ?? "Attach images",
              disabled: !(scoped || supports),
              on: {
                mousedown: keepFocus,
                click: (/** @type {MouseEvent} */ event) => {
                  event.stopPropagation();
                  const input = /** @type {Element} */ (event.currentTarget).parentElement?.querySelector(".n-file-input");
                  if (input instanceof HTMLInputElement) input.click();
                },
              },
            },
            icon("paperclip", 14, { class: "n-btn-glyph" }),
          ),
          renderChildren(node.bottom_left, ctx),
        ]),
        h("div", { class: "n-composer-right" }, right),
      ]),
      suggesting ? renderSuggestMenu(fieldId, groups, ctx) : null,
    ],
  );
}
