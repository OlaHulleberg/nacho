/**
 * @typedef {import("./types.js").DropdownItem} DropdownItem
 * @typedef {import("./types.js").ImageAttachment} ImageAttachment
 *
 * @typedef {{ value: string, dirty: boolean, error?: string, revision?: number, selection?: [number, number, "forward" | "backward" | "none"] }} FieldState
 * @typedef {{ pinned: boolean, tail: boolean, count: number, nearStartFired: boolean, nearEndFired: boolean, nearStartKey: string | null, nearStartAt: number }} ScrollState
 * @typedef {{ id: string, name: string, mime_type: string, size_bytes: number }} AttachmentRef
 * @typedef {{ attachment: ImageAttachment, url: string, reading?: boolean }} PendingImage
 * @typedef {{ src: string, name: string, sizeBytes?: number }} LightboxEntry
 * @typedef {{ entries: LightboxEntry[], index: number, view: import("./lightbox.js").LightboxViewport, menu?: { x: number, y: number } | null, binding?: { paint: () => void, dispose: () => void } }} LightboxState
 * @typedef {{ id: string, items: DropdownItem[], x: number, y: number }} ContextMenuState
 * @typedef {{ id: string, query: string, highlight: number, reveal?: boolean, preview?: boolean, inDrawer?: boolean, settings?: boolean, limit?: number }} OpenDropdown
 * @typedef {{ id: number, message: string, tone: "default" | "danger", pause: () => void, resume: () => void }} Toast
 * @typedef {{ channel: string, payload: unknown }} DragState
 * @typedef {{ trigger: string, start: number, query: string }} SuggestToken
 * @typedef {{ fieldId: string, token: SuggestToken, selected: number, dismissed: boolean, pressed: boolean }} SuggestPopup
 * @typedef {"left" | "inner" | "right"} DrawerSlot
 *
 * @typedef {{
 *   draftKeys: Map<string, string>,
 *   fields: Map<string, FieldState>,
 *   forms: Map<string, import("./render/forms.js").FormDraft>,
 *   revealed: Set<string>,
 *   masked: Set<string>,
 *   scrolls: Map<string, ScrollState>,
 *   collapsibles: Map<string, boolean>,
 *   collapsing: Map<string, number>,
 *   splits: Map<string, number>,
 *   pendingWidths: Map<string, number>,
 *   dropdown: OpenDropdown | null,
 *   dropdownGroups: Map<string, string | null>,
 *   contextMenu: ContextMenuState | null,
 *   suggest: SuggestPopup | null,
 *   lightbox: LightboxState | null,
 *   drawer: DrawerSlot | null,
 *   voice: import("./render/voice.js").VoiceSession | null,
 *   audio: Map<string, import("./types.js").AudioAttachment[]>,
 *   uploading: Map<string, number>,
 *   files: Map<string, AttachmentRef[]>,
 *   attachments: Map<string, PendingImage[]>,
 *   composerSupports: Map<string, boolean>,
 *   pendingActions: Set<string>,
 *   pendingSpinners: Set<string>,
 *   toasts: Toast[],
 *   drag: DragState | null,
 *   nextAttachmentId: number,
 *   nextToastId: number,
 * }} ClientState
 */

/** @returns {ClientState} */
export function createClientState() {
  return {
    draftKeys: new Map(),
    fields: new Map(),
    forms: new Map(),
    revealed: new Set(),
    masked: new Set(),
    scrolls: new Map(),
    collapsibles: new Map(),
    collapsing: new Map(),
    splits: new Map(),
    pendingWidths: new Map(),
    dropdown: null,
    dropdownGroups: new Map(),
    contextMenu: null,
    suggest: null,
    lightbox: null,
    drawer: null,
    audio: new Map(),
    voice: null,
    uploading: new Map(),
    files: new Map(),
    attachments: new Map(),
    composerSupports: new Map(),
    pendingActions: new Set(),
    pendingSpinners: new Set(),
    toasts: [],
    drag: null,
    nextAttachmentId: 1,
    nextToastId: 1,
  };
}

/**
 * @param {ClientState} state
 * @param {string} fieldId
 * @returns {FieldState}
 */
export function fieldState(state, fieldId) {
  let entry = state.fields.get(fieldId);
  if (!entry) {
    entry = { value: "", dirty: false };
    state.fields.set(fieldId, entry);
  }
  return entry;
}

/**
 * @param {ClientState} state
 * @param {string} id
 * @returns {ScrollState}
 */
export function scrollState(state, id) {
  let entry = state.scrolls.get(id);
  if (!entry) {
    entry = { pinned: true, tail: false, count: 0, nearStartFired: false, nearEndFired: false, nearStartKey: null, nearStartAt: 0 };
    state.scrolls.set(id, entry);
  }
  return entry;
}

/**
 * @param {ClientState} state
 * @param {string[]} fieldIds
 * @returns {Record<string, string>}
 */
export function collectFields(state, fieldIds) {
  /** @type {Record<string, string>} */
  const out = {};
  for (const id of fieldIds) {
    const entry = state.fields.get(id);
    if (entry) out[id] = entry.value;
  }
  return out;
}

/**
 * @param {ClientState} state
 * @param {string[]} fieldIds
 * @returns {ImageAttachment[]}
 */
export function collectImages(state, fieldIds) {
  return fieldIds.flatMap((id) => (state.attachments.get(id) ?? []).map((item) => item.attachment));
}

/**
 * @param {ClientState} state
 * @param {string[]} fieldIds
 * @returns {boolean}
 */
export function composersAcceptImages(state, fieldIds) {
  return fieldIds.every((id) => state.composerSupports.get(id) === true);
}

/**
 * Hold the submitted objects until dispatch settles. An edit, even back to
 * the empty string, owns the new draft and must win over late failures.
 * @param {ClientState} state
 * @param {string[]} fieldIds
 */
export function takeDrafts(state, fieldIds) {
  /** @type {{id: string, entry: FieldState, saved: FieldState, images: PendingImage[], files: AttachmentRef[], audio: import("./types.js").AudioAttachment[]}[]} */
  const drafts = [];
  for (const id of fieldIds) {
    if (!state.composerSupports.has(id)) continue;
    const entry = fieldState(state, id);
    const images = state.attachments.get(id) ?? [];
    drafts.push({ id, entry, saved: { ...entry }, images, files: state.files.get(id) ?? [], audio: state.audio.get(id) ?? [] });
    state.files.delete(id);
    state.audio.delete(id);
    Object.assign(entry, { value: "", dirty: false, selection: undefined, revision: (entry.revision ?? 0) + 1 });
    state.attachments.delete(id);
    if (state.suggest?.fieldId === id) state.suggest = null;
  }
  return (/** @type {boolean} */ accepted) => {
    for (const { id, entry, saved, images, files, audio } of drafts) {
      if (accepted) {
        for (const item of images) if (item.url.startsWith("blob:")) URL.revokeObjectURL(item.url);
      } else {
        if (!entry.dirty && entry.revision === (saved.revision ?? 0) + 1) Object.assign(entry, saved);
        if (files.length) state.files.set(id, [...files, ...(state.files.get(id) ?? [])]);
        if (audio.length) state.audio.set(id, [...audio, ...(state.audio.get(id) ?? [])]);
        if (images.length) state.attachments.set(id, [...images, ...(state.attachments.get(id) ?? [])]);
      }
    }
  };
}

/**
 * @param {ClientState} state
 * @param {string[]} fieldIds
 */
export function clearMaskedFields(state, fieldIds) {
  for (const id of fieldIds) {
    const entry = state.fields.get(id);
    if (entry && state.masked.has(id)) entry.value = "";
  }
}

/**
 * @param {ClientState} state
 * @param {import("./types.js").UiActionReq} request
 * @param {unknown} data
 * @param {string} message
 */
export function markInvalidField(state, request, data, message) {
  const id = /** @type {{invalid_field?: unknown} | null} */ (data)?.invalid_field;
  const fields = /** @type {{fields?: Record<string, unknown>} | null} */ (request.payload)?.fields;
  if (typeof id !== "string" || !fields || !Object.hasOwn(fields, id) || state.masked.has(id)) return false;
  const entry = state.fields.get(id);
  if (!entry || entry.value !== fields[id]) return false;
  entry.error = message;
  return true;
}
