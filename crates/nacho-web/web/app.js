import { capturePreview, exitKey, SUBMISSION } from "./render/preview.js";
import { capturePositions, settleExits, TextPlayback } from "./render/motion.js";
import { h } from "./render/h.js";
import { applyPatchOps } from "./patch.js";
import { deepEqual, patchChildren, renderNode } from "./render/index.js";
import { EMPTY_PLAN, collectHoverGroups, planLayout } from "./render/layout.js";
import { focusStack, renderOverlayLayer } from "./render/overlays.js";
import { LightboxViewport, lightboxKey } from "./lightbox.js";
import { lightboxCommand } from "./render/lightbox.js";
import { handleDropdownKey } from "./render/dropdown.js";
import { spinner, syncPlayback } from "./render/content.js";
import { RefreshGate } from "./transport.js";
import { DARK, applyTheme, applyThemePatch } from "./theme.js";
import { applyComposerDraft } from "./render/composer.js";
import { createClientState, fieldState, markInvalidField } from "./state.js";
import { isTextEntry, matchKeybinding } from "./keybindings.js";
import { readViewport, trackButtonTouches, trackViewport } from "./mobile.js";
import { icon } from "./icons.js";
import { loadThumbnail, openDownload, saveDownload } from "./downloads.js";

/**
 * @typedef {import("./transport.js").HostTransport} HostTransport
 * @typedef {import("./transport.js").RouteStatus} RouteStatus
 * @typedef {import("./types.js").UiSnapshot} UiSnapshot
 * @typedef {import("./types.js").UiActionReq} UiActionReq
 * @typedef {import("./render/index.js").RenderCtx} RenderCtx
 * @typedef {import("./render/h.js").VChild} VChild
 *
 * @typedef {{ root?: HTMLElement | null, window?: Window }} BootOptions
 * @typedef {{ state: import("./state.js").ClientState, dispatch: (req: UiActionReq, opts?: { background?: boolean }) => Promise<boolean | void>, refresh: () => Promise<void>, render: () => void, destroy: () => void }} App
 */

const TOAST_MS = 2600;

export { saveDownload } from "./downloads.js";

/**
 * @param {string} text
 * @param {Document} doc
 * @returns {Promise<void>}
 */
async function writeClipboard(text, doc) {
  if (navigator.clipboard && window.isSecureContext) return navigator.clipboard.writeText(text);
  const area = doc.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.position = "fixed";
  area.style.opacity = "0";
  doc.body.appendChild(area);
  area.select();
  try {
    if (!doc.execCommand("copy")) throw new Error("copy failed");
  } finally {
    area.remove();
  }
}

/**
 * @param {HostTransport} transport
 * @param {BootOptions} [options]
 * @returns {App}
 */
export function boot(transport, options = {}) {
  const win = options.window ?? window;
  const doc = win.document;
  const mount = options.root ?? doc.getElementById("nacho-root") ?? doc.body;
  const appEl = doc.createElement("div");
  appEl.className = "n-app";
  const overlayEl = doc.createElement("div");
  overlayEl.className = "n-overlay-root";
  const authEl = doc.createElement("div");
  authEl.className = "n-auth-root";
  authEl.hidden = true;
  mount.replaceChildren(appEl, overlayEl, authEl);
  const hoverStyle = doc.createElement("style");
  doc.head.appendChild(hoverStyle);
  let hoverCss = "";

  const focus = focusStack(mount);
  const state = createClientState();
  const reduced = win.matchMedia("(prefers-reduced-motion: reduce)");
  const textPlayback = new TextPlayback(reduced);
  const settleMotion = () => {
    schedule(true);
    if (!reduced.matches) return;
    for (const animation of mount.getAnimations?.({ subtree: true }) ?? []) animation.cancel();
    state.collapsing.clear();
  };
  reduced.addEventListener("change", settleMotion);
  /** @type {UiSnapshot | null} */
  let snapshot = null;
  /** @type {"connecting" | "ready" | "auth" | "error"} */
  let mode = "connecting";
  let errorDetail = "";
  /** @type {RouteStatus | null} */
  let status = null;
  let snapshotGen = 0;
  let appliedGen = 0;
  let renderQueued = false;
  /** @type {string | undefined} */
  let frameAction;
  let hadRightDrawer = false;
  let lastFromAction = false;
  applyTheme(doc, DARK);

  /** @param {boolean} bump */
  const schedule = (bump) => {
    if (bump) ctx.version += 1;
    if (renderQueued) return;
    renderQueued = true;
    win.requestAnimationFrame(render);
  };

  /**
   * @param {string} message
   * @param {"default" | "danger"} [tone]
   */
  const toast = (message, tone = "default") => {
    const id = state.nextToastId;
    state.nextToastId += 1;
    let timer = 0;
    let holds = 0;
    const pause = () => {
      holds++;
      win.clearTimeout(timer);
    };
    const resume = () => {
      if (holds && --holds) return;
      timer = win.setTimeout(() => {
        state.toasts = state.toasts.filter((item) => item.id !== id);
        schedule(false);
      }, TOAST_MS);
    };
    state.toasts = [...state.toasts.slice(-2), { id, message, tone, pause, resume }];
    resume();
    schedule(false);
  };

  /** @type {Map<string, import("./render/preview.js").Preview>} */
  const previews = new Map();
  /** @type {RenderCtx} */
  const ctx = {
    previews,
    state,
    textPlayback,
    viewport: readViewport(win),
    layout: EMPTY_PLAN,
    overlays: [],
    version: 0,
    inDrawer: false,
    portalDropdown: null,
    dispatch: (req, opts) => dispatch(req, opts),
    uploadFile: (file, scopeId) => transport.uploadFile(file, scopeId),
    invoke: (req) => transport.dispatchAction(req),
    assetUrl: (path) => transport.assetUrl(path),
    loadThumbnail: (image, req) => loadThumbnail(image, req, transport),
    requestRender: () => schedule(true),
    copyText: (text) => {
      return writeClipboard(text, doc).then(
        () => { toast("Copied to clipboard"); return true; },
        () => { toast("Couldn't copy to the clipboard.", "danger"); return false; },
      );
    },
    openLightbox: (entries, index) => {
      state.dropdown = null;
      state.contextMenu = null;
      state.lightbox?.binding?.dispose();
      state.lightbox = { entries, index, view: new LightboxViewport() };
      schedule(true);
    },
    closeDrawers: () => {
      state.drawer = null;
      schedule(true);
    },
    armTailFollow: () => {
      for (const scroll of state.scrolls.values()) if (scroll.tail) scroll.pinned = true;
    },
    toast,
  };

  const LIVE_PROGRESS_ACTIONS = new Set([
    "send_prompt",
    "send_quick_prompt",
    "resume",
    "sign_in",
    "update_all_plugins",
    "install_repo_plugin",
    "update_all",
    "install_plugin",
    "update_plugin",
  ]);
  const PENDING_SPINNER_DELAY_MS = 400;
  /** @type {Set<string>} */
  const livePendingActions = new Set();
  let foregroundWaiting = 0;
  /** @type {Map<string, symbol>} */
  const owners = new Map();
  /** @type {Map<string, ReturnType<typeof setTimeout>>} */
  const spinnerTimers = new Map();
  /** @type {Map<HTMLElement, () => void>} */
  const settledExits = new Map();

  /** @param {string} id */
  const clearSpinnerTimer = (id) => {
    const timer = spinnerTimers.get(id);
    if (timer !== undefined) {
      clearTimeout(timer);
      spinnerTimers.delete(id);
    }
  };

  /**
   * @param {HTMLElement} el
   * @param {string} service
   * @param {string} actionId
   * @returns {{ el: HTMLElement, spec: { kind?: string, duration_ms?: number, collapse?: boolean } } | null}
   */
  const matchExitEl = (el, service, actionId) => {
    const raw = el.getAttribute("data-exit-spec");
    if (!raw) return null;
    try {
      const spec = /** @type {import("./types.js").ExitMotion} */ (JSON.parse(raw));
      if (Array.isArray(spec.on) && spec.on.some((m) => m.service === service && m.action_id === actionId)) {
        return { el, spec };
      }
    } catch {}
    return null;
  };

  /**
   * @param {HTMLElement} el
   * @param {{ kind?: string, duration_ms?: number, collapse?: boolean }} spec
   * @returns {() => void}
   */
  const startOptimisticExit = (el, spec) => {
    const prevDisplay = el.style.display;
    const prevOverflow = el.style.overflow;
    const prevPointer = el.style.pointerEvents;
    const prevInert = el.inert;
    el.inert = true;
    el.style.pointerEvents = "none";
    if (reduced.matches || typeof el.animate !== "function") {
      el.style.display = "none";
      return () => {
        el.inert = prevInert;
        el.style.display = prevDisplay;
        el.style.pointerEvents = prevPointer;
      };
    }
    const h = el.getBoundingClientRect().height;
    const travel = {
      fade: "translate(0px, 0px)",
      slide_up: "translate(0px, -8px)",
      slide_down: "translate(0px, 8px)",
      slide_left: "translate(-8px, 0px)",
      slide_right: "translate(8px, 0px)",
    }[spec.kind ?? "fade"] ?? "translate(0px, 0px)";
    const from = /** @type {Keyframe} */ ({ opacity: 1, transform: "translate(0px, 0px)" });
    const to = /** @type {Keyframe} */ ({ opacity: 0, transform: travel });
    if (spec.collapse && h > 0) {
      el.style.overflow = "hidden";
      from.height = `${h}px`;
      to.height = "0px";
    }
    const anim = el.animate([from, to], {
      duration: Math.max(16, spec.duration_ms ?? 180),
      easing: "cubic-bezier(0.33, 1, 0.68, 1)",
      fill: "forwards",
    });
    anim.oncancel = () => { el.style.display = "none"; };
    return () => {
      const reverse = !reduced.matches && el.isConnected && anim.playState !== "idle";
      const painted = reverse ? getComputedStyle(el) : null;
      const start = painted && { opacity: painted.opacity, transform: painted.transform, height: painted.height };
      anim.oncancel = null;
      anim.cancel();
      el.inert = prevInert;
      el.style.display = prevDisplay;
      el.style.overflow = prevOverflow;
      el.style.pointerEvents = prevPointer;
      if (!start) return;
      const end = { opacity: 1, transform: "none" };
      const frames = spec.collapse
        ? [{ ...start, overflow: "hidden" }, { ...end, overflow: "hidden", height: el.getBoundingClientRect().height + "px" }]
        : [{ opacity: start.opacity, transform: start.transform }, end];
      el.animate(frames, { duration: 160, easing: "cubic-bezier(.33,1,.68,1)" });
    };
  };

  /** @param {UiSnapshot} next */
  const applySnapshot = (next) => {
    if (!next.root) {
      handleFailure(new Error(snapshot ? "UI refresh failed. Keeping the last working view." : "No UI root is available. Retry or check disabled plugins on the host."));
      return;
    }
    if (!snapshot || !deepEqual(snapshot.theme, next.theme)) applyTheme(doc, applyThemePatch(next.theme));
    if (previews.has(SUBMISSION) && !deepEqual(snapshot?.root, next.root)) previews.delete(SUBMISSION);
    snapshot = next;
    mode = "ready";
    authEl.hidden = true;
    for (const id of livePendingActions) {
      clearSpinnerTimer(id);
      state.pendingActions.delete(id);
      state.pendingSpinners.delete(id);
    }
    livePendingActions.clear();
    schedule(false);
  };

  /** @param {unknown} error */
  const handleFailure = (error) => {
    if (transport.authState() !== "ready") {
      mode = "auth";
      authEl.hidden = false;
      transport.renderAuthView(authEl, transport.authState());
      schedule(false);
      return;
    }
    const message = error instanceof Error ? error.message : String(error);
    if (snapshot === null) {
      mode = "error";
      errorDetail = message;
      schedule(false);
    } else {
      toast(message || "Couldn't reach the host.", "danger");
    }
  };

  /**
   * @param {boolean} fromAction
   * @returns {Promise<void>}
   */
  const fetchAndApply = async (fromAction) => {
    snapshotGen += 1;
    const seq = snapshotGen;
    const baseVersion = !fromAction && snapshot && typeof snapshot.version === "number" && snapshot.version > 0 ? snapshot.version : 0;
    if (baseVersion > 0 && typeof transport.fetchUpdate === "function") {
      const result = await transport.fetchUpdate(baseVersion).then(
        (update) => ({ ok: /** @type {const} */ (true), update }),
        (error) => ({ ok: /** @type {const} */ (false), error }),
      );
      if (seq < appliedGen) return;
      if (!result.ok) {
        appliedGen = seq;
        handleFailure(result.error);
        return;
      }
      const { update } = result;
      if (update.kind === "unchanged") {
        appliedGen = seq;
        if (snapshot) snapshot.version = update.version;
        return;
      }
      if (
        update.kind === "patch" &&
        snapshot &&
        snapshot.root &&
        update.patch.base_version === snapshot.version
      ) {
        const patchedRoot = applyPatchOps(snapshot.root, update.patch.ops);
        if (patchedRoot !== null) {
          appliedGen = seq;
          snapshot.root = patchedRoot;
          snapshot.version = update.patch.version;
          schedule(false);
          return;
        }
      }
      if (update.kind === "snapshot") {
        appliedGen = seq;
        lastFromAction = fromAction;
        applySnapshot(update.snapshot);
        return;
      }
    }
    const result = await transport.fetchSnapshot().then(
      (snap) => ({ ok: /** @type {const} */ (true), snap }),
      (error) => ({ ok: /** @type {const} */ (false), error }),
    );
    if (seq < appliedGen) return;
    appliedGen = seq;
    if (result.ok) {
      lastFromAction = fromAction;
      applySnapshot(result.snap);
    } else {
      handleFailure(result.error);
    }
  };

  const refresh = () => fetchAndApply(false);
  const gate = new RefreshGate({ fetch: refresh });

  /**
   * @param {UiActionReq} req
   * @param {{ background?: boolean }} [opts]
   * @returns {Promise<boolean | void>}
   */
  async function dispatch(req, opts) {
    if (req.service === "client.input" && req.action_id === "insert") {
      const payload = /** @type {{ field_id?: string, text?: string } | null} */ (req.payload);
      if (!payload?.field_id || typeof payload.text !== "string") return;
      const field = fieldState(state, state.draftKeys.get(payload.field_id) ?? payload.field_id);
      field.value = field.value ? field.value + " " + payload.text : payload.text;
      field.dirty = true;
      field.selection = undefined;
      schedule(true);
      const target = doc.querySelector('textarea[data-field="' + CSS.escape(payload.field_id) + '"]');
      if (target instanceof HTMLTextAreaElement) target.focus();
      return;
    }
    if (req.service === "client.clipboard") {
      const payload = /** @type {{ text?: unknown } | null} */ (req.payload);
      if (payload && typeof payload.text === "string") ctx.copyText(payload.text);
      return;
    }
    const background = Boolean(opts?.background);
    const root = !background && snapshot?.root;
    if (!background) frameAction = req.action_id;
    const isLiveAction = LIVE_PROGRESS_ACTIONS.has(req.action_id);
    const skipsGate = background || isLiveAction;
    const actionKey = typeof req.surface_id === "string" && req.surface_id.length > 0 ? req.surface_id : null;
    const preview = root ? capturePreview(root, req, deepEqual) : undefined;
    if (preview) {
      previews.set(preview.key, preview);
      schedule(true);
    }
    const key = root && actionKey ? exitKey(root, req) : undefined;
    const exiting = key && Array.from(mount.querySelectorAll("[data-exit-key]")).find((el) => el.getAttribute("data-exit-key") === key);
    const exitMatch = exiting instanceof HTMLElement ? matchExitEl(exiting, req.service, req.action_id) : null;
    const restoreExit = exitMatch ? startOptimisticExit(exitMatch.el, exitMatch.spec) : null;
    const waiting = !background && !preview && !restoreExit;
    if (waiting) {
      foregroundWaiting++;
      schedule(true);
    }
    const owner = Symbol();
    if (actionKey) {
      owners.set(actionKey, owner);
      state.pendingActions.add(actionKey);
      if (isLiveAction) {
        livePendingActions.add(actionKey);
        state.pendingSpinners.add(actionKey);
      } else {
        clearSpinnerTimer(actionKey);
        spinnerTimers.set(
          actionKey,
          setTimeout(() => {
            spinnerTimers.delete(actionKey);
            if (state.pendingActions.has(actionKey)) {
              state.pendingSpinners.add(actionKey);
              if (!background) schedule(true);
            }
          }, PENDING_SPINNER_DELAY_MS),
        );
      }
      if (!background) schedule(true);
    }
    if (!skipsGate) gate.beginAction();
    let sent = false;
    let snapshotStartedAt = Number.NEGATIVE_INFINITY;
    try {
      const outcome = await transport.dispatchAction(req).then(
        (res) => ({ ok: /** @type {const} */ (true), res }),
        (error) => {
          if (!background) handleFailure(error);
          return { ok: /** @type {const} */ (false), res: null };
        },
      );
      sent = outcome.ok;
      snapshotStartedAt = performance.now();
      const unchanged =
        background &&
        outcome.res &&
        typeof outcome.res.data === "object" &&
        outcome.res.data !== null &&
        /** @type {{ changed?: unknown }} */ (outcome.res.data).changed === false;
      if ((req.action_id === "download_file" || req.action_id === "open_download") && outcome.res?.ok) {
        try {
          if (req.action_id === "open_download") await openDownload(doc, req, outcome.res.data, ctx);
          else saveDownload(doc, req.payload, outcome.res.data);
          return true;
        } catch {
          toast("Couldn't retrieve this file. Please try again.", "danger");
          return false;
        }
      }
      const draft = /** @type {{composer_draft?: import("./render/composer.js").ComposerDraft} | null} */ (outcome.res?.data)?.composer_draft;
      if (outcome.res?.ok && draft?.field_id) {
        applyComposerDraft(state, draft);
        schedule(true);
        const target = doc.querySelector('textarea[data-field="' + CSS.escape(draft.field_id) + '"]');
        if (target instanceof HTMLTextAreaElement) target.focus();
      }
      if (sent && !unchanged) {
        if (outcome.res?.ok) await fetchAndApply(true);
        else void fetchAndApply(true);
      }
      const msg = outcome.res && typeof outcome.res.message === "string" ? outcome.res.message.trim() : "";
      if (msg && outcome.res?.ok === false && markInvalidField(state, req, outcome.res.data, msg)) {
        schedule(true);
      } else if (msg) {
        toast(msg, outcome.res?.ok === false ? "danger" : "default");
      }
      const accepted = sent && outcome.res?.ok === true;
      if (restoreExit && exitMatch) {
        if (!accepted) {
          restoreExit();
        } else {
          settledExits.set(exitMatch.el, restoreExit);
        }
      }
      return accepted;
    } finally {
      if (preview && previews.get(preview.key) === preview) {
        previews.delete(preview.key);
        if (preview.key === SUBMISSION) frameAction ??= req.action_id;
        schedule(true);
      }
      if (waiting) {
        foregroundWaiting--;
        schedule(true);
      }
      if (actionKey && owners.get(actionKey) === owner) {
        owners.delete(actionKey);
        clearSpinnerTimer(actionKey);
        state.pendingActions.delete(actionKey);
        state.pendingSpinners.delete(actionKey);
        livePendingActions.delete(actionKey);
        if (!background) schedule(true);
      }
      if (!skipsGate) gate.endAction(sent ? snapshotStartedAt : Number.NEGATIVE_INFINITY);
    }
  }

  /** @returns {VChild} */
  const statusView = () => {
    if (mode === "error") {
      return h("div", { class: "n-splash" }, [
        h("div", { class: "n-splash-card" }, [
          icon("circle-alert", 22, { color: "var(--nacho-danger)" }),
          h("h1", { class: "n-splash-title" }, "Can't reach this Nacho host"),
          h("p", { class: "n-splash-text" }, errorDetail || "The host didn't answer."),
          h(
            "button",
            {
              type: "button",
              class: "n-btn n-btn-secondary",
              on: {
                click: () => {
                  mode = "connecting";
                  schedule(false);
                  void refresh();
                },
              },
            },
            [icon("refresh-cw", 14, { class: "n-btn-glyph" }), h("span", { class: "n-btn-label" }, "Try again")],
          ),
        ]),
      ]);
    }
    if (mode === "ready") {
      return h("div", { class: "n-splash" }, h("div", { class: "n-splash-card" }, [
        h("img", { class: "n-splash-logo", src: transport.assetUrl("assets/nacho-logo.png"), alt: "", width: 40, height: 40 }),
        h("h1", { class: "n-splash-title" }, "Nothing to show yet"),
        h("p", { class: "n-splash-text" }, "No plugin is rendering a window on this host."),
      ]));
    }
    return h("div", { class: "n-splash" }, spinner("Connecting to Nacho…", 28, ctx));
  };

  function render() {
    renderQueued = false;
    const root = mode === "ready" ? snapshot?.root ?? null : null;
    ctx.layout = planLayout(root, ctx.viewport.width);
    const panes = root?.type === "box" && root.style?.full_height && root.style.axis === "horizontal"
      ? root.children?.filter((child) => child.type !== "overlay") : null;
    const solo = panes?.length === 1 && panes[0].type === "box" && panes[0].style?.flex_grow;
    appEl.classList.toggle("is-solo-stage", Boolean(solo));
    if (state.drawer && !ctx.layout[state.drawer]) state.drawer = null;
    if (ctx.layout.right && !hadRightDrawer && lastFromAction) state.drawer = "right";
    hadRightDrawer = ctx.layout.right;
    lastFromAction = false;
    state.draftKeys.clear();
    ctx.overlays = [];
    ctx.portalDropdown = null;
    ctx.inDrawer = false;
    appEl.hidden = mode === "auth";
    appEl.setAttribute("aria-busy", String(foregroundWaiting > 0));
    const updateFocus = focus.beforePatch();
    const animate = capturePositions(appEl, frameAction, win);
    frameAction = undefined;
    patchChildren(appEl, [root ? renderNode(root, ctx) : statusView()]);
    for (const [id, draft] of state.forms) {
      if (!draft.visible && !state.pendingActions.has(id)) state.forms.delete(id);
      draft.visible = false;
    }
    if (state.voice && !Array.from(state.draftKeys.values()).includes(state.voice.key)) state.voice.stop(false);
    animate?.();
    if (state.dropdown && ctx.portalDropdown === null) state.dropdown = null;
    patchChildren(overlayEl, renderOverlayLayer(ctx, mode === "ready" ? status : null));
    textPlayback.settle(mount);
    settleExits(mount);
    if (settledExits.size > 0) {
      for (const [el, restore] of settledExits) {
        if (el.isConnected) restore();
      }
      settledExits.clear();
    }
    updateFocus();
    const css = Array.from(collectHoverGroups(root), (name) => {
      const id = CSS.escape(name);
      return `[data-hg=${id}]:hover [data-reveal=${id}],[data-hg=${id}]:focus-within [data-reveal=${id}]{opacity:1}`;
    }).join("\n");
    if (css !== hoverCss) {
      hoverCss = css;
      hoverStyle.textContent = css;
    }
  }

  /** @param {KeyboardEvent} event */
  const onKeyDown = (event) => {
    if (event.defaultPrevented || event.isComposing) return;
    if (event.key === "Tab") {
      focus.trap(event);
      return;
    }
    if (state.lightbox) {
      if (event.key === "Escape" && state.lightbox.menu) {
        state.lightbox.menu = null;
        event.preventDefault();
        schedule(true);
        return;
      }
      const command = lightboxKey(event);
      if (command) {
        event.preventDefault();
        lightboxCommand(ctx, command);
      }
      return;
    }
    if (state.contextMenu && event.key === "Escape") {
      state.contextMenu = null;
      event.preventDefault();
      schedule(true);
      return;
    }
    if (state.dropdown && ctx.portalDropdown && handleDropdownKey(ctx.portalDropdown, ctx, event)) return;
    if (ctx.overlays.length && event.key === "Escape") {
      const dismiss = ctx.overlays.at(-1);
      if (dismiss) {
        event.preventDefault();
        void dispatch(dismiss);
      }
      return;
    }
    if (event.key === "Escape" && state.drawer) {
      state.drawer = null;
      event.preventDefault();
      schedule(true);
      return;
    }
    if (event.defaultPrevented || mode !== "ready") return;
    const binding = matchKeybinding(snapshot?.keybindings ?? [], event, isTextEntry(doc.activeElement), ctx.viewport.mac);
    if (!binding) return;
    event.preventDefault();
    void dispatch({
      surface_id: binding.id,
      plugin_id: binding.plugin_id ?? "",
      service: binding.service,
      action_id: binding.action_id,
      payload: binding.payload ?? null,
    });
  };

  win.addEventListener("keydown", onKeyDown);
  const stopButtonTouches = trackButtonTouches(mount);
  const stopViewport = trackViewport(win, (viewport) => {
    ctx.viewport = viewport;
    doc.documentElement.dataset.pointer = viewport.coarse ? "coarse" : "fine";
    schedule(true);
  });
  const unsubscribe = transport.subscribe(
    () => gate.noteEvent(),
    (next) => {
      const retrying = next.phase === "connecting" && status !== null && status.phase !== "connected";
      if (!retrying) status = next;
      schedule(false);
    },
  );
  void refresh();

  return {
    state,
    dispatch,
    refresh,
    render,
    destroy: () => {
      for (const timer of spinnerTimers.values()) clearTimeout(timer);
      spinnerTimers.clear();
      settledExits.clear();
      state.voice?.stop(false);
      for (const toast of state.toasts) toast.pause();
      for (const images of state.attachments.values()) {
        for (const item of images) URL.revokeObjectURL(item.url);
      }
      syncPlayback(mount);
      state.lightbox?.binding?.dispose();
      textPlayback.destroy();
      focus.destroy();
      reduced.removeEventListener("change", settleMotion);
      unsubscribe();
      stopViewport();
      stopButtonTouches();
      win.removeEventListener("keydown", onKeyDown);
      hoverStyle.remove();
    },
  };
}
