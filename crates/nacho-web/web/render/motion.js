import { captureLabels } from "./handoff.js";

/**
 * @typedef {import("../types.js").UiNode} UiNode
 * @typedef {import("../types.js").UiActionReq} UiActionReq
 * @typedef {import("../types.js").SubmitPreview} SubmitPreview
 */

/**
 * @param {UiNode} node
 * @param {string} id
 * @param {string} text
 * @returns {boolean}
 */
function bindText(node, id, text) {
  if (node.type === "selectable_text" && node.id === id) {
    node.value = text;
    return true;
  }
  if (node.type === "split_pane") return bindText(node.first, id, text) || bindText(node.second, id, text);
  return "children" in node && Boolean(node.children?.some((child) => bindText(child, id, text)));
}

/**
 * @param {SubmitPreview} spec
 * @param {UiActionReq} request
 * @returns {UiNode | null}
 */
export function previewNode(spec, request) {
  if (request.service !== spec.service || request.action_id !== spec.action_id) return null;
  const payload = /** @type {{fields?: Record<string, unknown>, text?: unknown, images?: unknown[], attachments?: unknown[], audio?: unknown[]} | null} */ (request.payload);
  const field = payload?.fields?.[spec.field_id] ?? (request.surface_id === spec.field_id ? payload?.text : null);
  if (typeof field !== "string") return null;
  const media = payload?.images?.length || payload?.attachments?.length || payload?.audio?.length;
  const text = field.trim() || (media ? "Attachment" : "");
  if (!text || (spec.skip_prefix && text.startsWith(spec.skip_prefix))) return null;
  const node = structuredClone(spec.replacement);
  return bindText(node, spec.text_id, text) ? node : null;
}

/** @type {WeakMap<HTMLElement, { phase: string, animation?: Animation }>} */
const previews = new WeakMap();

/** @param {UiNode} source @param {UiNode} node */
function previewPhase(source, node) {
  if (source.type === "dropdown" && node.type === "dropdown" && source.items !== node.items) {
    const selected = node.items?.find((item, i) => item.active && !source.items?.[i]?.active);
    if (selected) return "select:" + selected.id;
  }
  if (source.type === "dropdown") return "idle";
  if (source.type === "clickable" && source.style?.action_preview?.kind === "choice" && node.type === "box") return "choice";
  if (source.type !== "box") return;
  const spec = source.style?.action_preview;
  if (spec?.kind === "navigate") return node === source ? "page" : "loading";
  if (spec?.kind === "replace") return node === source ? "idle" : "replace";
  if (spec?.kind === "disclosure") {
    if (node !== source && !spec.expanded) return "opening";
    if (node !== source) return "closed";
    return spec.expanded ? "open" : "closed";
  }
}

/**
 * @param {import("./h.js").VElement} out
 * @param {UiNode} source
 * @param {UiNode} node
 * @param {MediaQueryList | undefined} preference
 */
export function previewMotion(out, source, node, preference) {
  const phase = previewPhase(source, node);
  if (!phase) return;
  const fold = phase === "open" || phase === "opening" || phase === "closed";
  const hooks = out.hooks;
  let height = 0;
  /** @param {HTMLElement} el */
  function sync(el) {
    const old = previews.get(el);
    if (!phase || old?.phase === phase) return;
    old?.animation?.cancel();
    previews.set(el, { phase });
    if (phase === "idle" || !el.animate || preference?.matches) return;
    const easing = "cubic-bezier(.33,1,.68,1)";
    if (fold) {
      if (!old || !height) return;
      const next = el.getBoundingClientRect().height;
      if (height === next) return;
      const animation = el.animate([
        { height: height + "px", overflow: "hidden" },
        { height: next + "px", overflow: "hidden" },
      ], { duration: next > height ? 160 : 120, easing });
      previews.set(el, { phase, animation });
      return;
    }
    if (phase === "page" && old?.phase !== "loading") return;
    const selection = phase.startsWith("select:") || phase === "choice";
    const lift = selection ? 2 : 4;
    const animation = el.animate([
      { opacity: selection ? 0.7 : 0.35, transform: "translateY(" + lift + "px)" },
      { opacity: 1, transform: "translateY(0)" },
    ], { duration: selection ? 120 : 160, easing });
    previews.set(el, { phase, animation });
  }
  out.hooks = {
    prepatch(el) {
      hooks?.prepatch?.(el);
      const old = previews.get(el);
      if (fold && !preference?.matches && old && old.phase !== phase) {
        height = el.getBoundingClientRect().height;
        old.animation?.cancel();
        old.animation = undefined;
      }
    },
    create(el) { hooks?.create?.(el); sync(el); },
    update(el) { hooks?.update?.(el); sync(el); },
  };
}

/** @type {WeakMap<Element, Animation>} */
const moving = new WeakMap();

/** @param {Element} container */
function targets(container) {
  const elements = Array.from(container.querySelectorAll("[data-layout-duration], .n-composer, .n-scroll-tail"));
  return elements.map((el) => {
    const column = el.classList.contains("n-scroll-tail");
    const composer = el.classList.contains("n-composer");
    const key = column ? el.getAttribute("data-list-key") : composer
      ? el.querySelector("textarea")?.getAttribute("data-field") : el.getAttribute("data-layout-key");
    const measure = column ? el.firstElementChild ?? el : el;
    return { el, id: key && JSON.stringify([column, composer, key]), horizontal: column || composer, measure };
  });
}

/** @param {Element} el @param {number} x @param {number} y @param {number} duration @param {boolean} crossing */
function move(el, x, y, duration, crossing) {
  const previous = moving.get(el);
  if (previous?.playState === "running") {
    const [dx, dy] = getComputedStyle(el).translate.split(" ").map(parseFloat);
    x += dx || 0;
    y += dy || 0;
    previous.cancel();
  }
  /** @type {Keyframe[]} */
  const frames = [{ translate: `${x}px ${y}px` }];
  if (crossing) frames.push({ opacity: 0, offset: 0.32 }, { opacity: 0, offset: 0.68 });
  frames.push({ translate: "0 0" });
  const animation = el.animate(frames, {
    duration, easing: "cubic-bezier(.22,.61,.36,1)",
  });
  moving.set(el, animation);
}

/**
 * @param {Element} container
 * @param {string | undefined} action
 * @param {Window} win
 */
export function capturePositions(container, action, win) {
  const preference = win.matchMedia("(prefers-reduced-motion: reduce)");
  if (preference.matches) return null;
  const handoff = captureLabels(container, win, preference);
  const before = targets(container).map((target) => ({ ...target, rect: target.measure.getBoundingClientRect() }));
  return () => {
    const after = targets(container);
    const byId = new Map(after.map((target) => [target.id, target]));
    const byElement = new Map(after.map((target) => [target.el, target]));
    const changes = [];
    for (const old of before) {
      const target = byElement.get(old.el) ?? (old.id && byId.get(old.id));
      if (!target || !target.el.animate) continue;
      const { el, measure, horizontal } = target;
      if (el.hasAttribute("data-layout-action") && el.getAttribute("data-layout-action") !== action) continue;
      const next = measure.getBoundingClientRect();
      const dock = !horizontal && el.querySelector(".n-composer");
      const x = dock ? 0 : old.rect.left - next.left;
      const anchor = dock && el.hasAttribute("data-layout-action") ? "bottom" : "top";
      const y = horizontal ? 0 : old.rect[anchor] - next[anchor];
      const duration = horizontal ? 210 : Number(el.getAttribute("data-layout-duration"));
      if (duration > 0 && (x || y)) changes.push({ el, x, y, duration });
    }
    const rising = new Set(changes.filter(({ y }) => y > 0).map(({ el }) => el.parentElement));
    for (const { el, x, y, duration } of changes) {
      const parent = el.parentElement;
      const crossing = y < 0 && rising.has(parent) && Boolean(parent?.hasAttribute("data-reorder"));
      move(el, x, y, duration, crossing);
    }
    handoff();
  };
}

/** @type {Map<Element, Animation>} */
const exits = new Map();

/** @param {Node} node */
export function leaveSurface(node) {
  if (!(node instanceof HTMLElement) || !node.animate) return;
  const modal = node.classList.contains("n-overlay");
  if (!modal && !node.classList.contains("n-menu-layer")) return;
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
  if (reduced.matches) return;
  const sheet = modal || node.classList.contains("is-sheet");
  const panel = node.querySelector(".n-overlay-content, .n-menu, .n-ctx");
  if (!(panel instanceof HTMLElement)) return;
  node.inert = true;
  node.setAttribute("aria-hidden", "true");
  node.setAttribute("data-exiting", "");
  node.querySelector("[aria-modal]")?.removeAttribute("aria-modal");
  document.body.appendChild(node);
  const options = { duration: sheet ? 140 : 100, easing: "ease-out", fill: /** @type {const} */ ("forwards") };
  panel.animate([{ translate: "0 0" }, { translate: sheet ? "0 8px" : "0 -4px" }], options);
  const fade = node.animate([{ opacity: 1 }, { opacity: 0 }], options);
  exits.set(node, fade);
  const remove = () => {
    reduced.removeEventListener("change", remove);
    exits.delete(node);
    node.remove();
  };
  reduced.addEventListener("change", remove);
  fade.finished.then(remove, remove);
}

/** @param {Element} mount */
export function settleExits(mount) {
  if (exits.size && mount.querySelector(".n-menu-layer, .n-overlay")) {
    for (const animation of exits.values()) animation.cancel();
  }
}

/**
 * @typedef {import("../types.js").TextMotion} TextMotion
 * @typedef {{ child: HTMLElement, identity: string, animation?: Animation }} MountedText
 * @typedef {{ start: number, seen: number, consumed: boolean, pulse: boolean }} Playback
 */

const LOOP_LIMIT = 60_000;
const SMOOTH = "cubic-bezier(.33333,0,.66667,1)";
const OUT = "cubic-bezier(.33333,1,.66667,1)";

/** @param {boolean} pulse @returns {Keyframe[]} */
function textFrames(pulse) {
  if (pulse) {
    return [
      { offset: 0, "--n-text-tint": "0%", opacity: 1, easing: SMOOTH },
      { offset: 0.4, "--n-text-tint": "40%", opacity: 0.94, easing: SMOOTH },
      { offset: 0.8, "--n-text-tint": "0%", opacity: 1 },
      { offset: 1, "--n-text-tint": "0%", opacity: 1 },
    ];
  }
  return [
    { offset: 0, "--n-text-tint": "68%", opacity: 0.82, translate: "0 2px", easing: OUT },
    { offset: 0.625, opacity: 1, translate: "0 0" },
    { offset: 1, "--n-text-tint": "0%", opacity: 1, translate: "0 0" },
  ];
}

export class TextPlayback {
  /** @type {Map<string, MountedText>} */
  mounted = new Map();
  /** @type {Map<string, Playback>} */
  history = new Map();

  /** @param {MediaQueryList} preference */
  constructor(preference) {
    this.preference = preference;
  }

  /**
   * @param {HTMLElement} wrapper
   * @param {string} key
   * @param {TextMotion | null | undefined} spec
   */
  update(wrapper, key, spec) {
    const child = wrapper.firstChild;
    if (!(child instanceof HTMLElement)) return;
    const old = this.mounted.get(key);
    const identity = spec ? JSON.stringify([key, spec.token, spec.effect]) : "";
    const same = old?.identity === identity;
    const reduced = this.preference.matches;
    const now = performance.now();
    const pulse = spec?.effect === "tint_pulse";
    const previous = this.history.get(identity);
    if (previous) previous.seen = now;
    if (same && child === old.child && !reduced && (old.animation || !pulse)) return;
    old?.animation?.cancel();
    /** @type {MountedText} */
    const entry = { child, identity };
    this.mounted.set(key, entry);
    if (!spec) return;
    const state = previous ?? { start: now, seen: now, consumed: false, pulse };
    this.history.set(identity, state);
    const elapsed = now - state.start;
    const skip = !pulse && (!old || same || state.consumed);
    if (!pulse) state.consumed = true;
    if (skip || reduced || !child.animate || elapsed >= LOOP_LIMIT) return;
    const duration = Math.max(1, spec.duration_ms);
    const delay = spec.delay_ms ?? 0;
    const iterations = pulse ? Math.max(0, LOOP_LIMIT - delay) / duration : 1;
    entry.animation = child.animate(textFrames(pulse), { duration, delay, iterations });
    if (previous) entry.animation.currentTime = elapsed;
  }

  /** @param {HTMLElement} root */
  settle(root) {
    for (const [key, entry] of this.mounted) {
      if (!root.contains(entry.child) || entry.child.parentElement?.getAttribute("data-text-key") !== key) {
        entry.animation?.cancel();
        this.mounted.delete(key);
      }
    }
    const now = performance.now();
    for (const [id, state] of this.history) {
      if (now - state.seen >= (state.pulse ? LOOP_LIMIT : 3000) || this.history.size > 1024) {
        this.history.delete(id);
      }
    }
  }

  destroy() {
    for (const entry of this.mounted.values()) entry.animation?.cancel();
    this.mounted.clear();
    this.history.clear();
  }
}
