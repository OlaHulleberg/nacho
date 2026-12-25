import { cx, h, memo, px } from "./h.js";
import { deepEqual, hoverTitle } from "./index.js";
import { icon } from "../icons.js";
import { codeBlock, renderMarkdown } from "../markdown.js";
import { parseHexColor, toneBadge, toneDot, toneFg } from "../theme.js";
import { renderCanvas } from "./canvas.js";

/**
 * @typedef {import("./h.js").VNode} VNode
 * @typedef {import("./h.js").VElement} VElement
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 * @typedef {import("../types.js").UiNode} UiNode
 * @typedef {import("../types.js").TextSize} TextSize
 * @typedef {import("../types.js").ImagePatchAtlas} ImagePatchAtlas
 * @typedef {import("../types.js").ImageNode} ImageNode
 * @typedef {import("../types.js").ImageSourceSpec} ImageSourceSpec
 * @typedef {import("../types.js").DiffViewNode} DiffViewNode
 * @typedef {import("../types.js").ImageAttachment} ImageAttachment
 */

const SELECTABLE_SIZES = /** @type {Record<TextSize, [number, number]>} */ ({
  xs: [12, 17],
  sm: [13, 19],
  base: [13.5, 20.5],
  lg: [17, 23],
  xl: [26, 32],
});

const RICH_SIZES = /** @type {Record<TextSize, [number, number]>} */ ({
  xs: [12, 16],
  sm: [13, 18],
  base: [14, 20],
  lg: [18, 24],
  xl: [28, 34],
});

const WEIGHTS = { normal: "400", medium: "500", semibold: "600", bold: "700" };

const SAFE_IMAGE_URL = /^(https?:|data:image\/|blob:|\/(?!\/)|\.{1,2}\/)/i;

/**
 * @param {number} bytes
 * @returns {string}
 */
export function formatBytes(bytes) {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${Math.ceil(bytes / 1024)} KB`;
  return `${bytes} B`;
}

/**
 * @param {ImageSourceSpec} source
 * @param {RenderCtx} ctx
 * @returns {string | null}
 */
export function imageSourceUrl(source, ctx) {
  switch (source.kind) {
    case "url":
      return SAFE_IMAGE_URL.test(source.url.trim()) ? source.url.trim() : null;
    case "asset":
      return ctx.assetUrl(`assets/${source.name.replace(/^.*\//, "")}`);
    case "base64":
      return /^image\/[\w.+-]+$/i.test(source.mime_type) ? `data:${source.mime_type};base64,${source.data_base64.trim()}` : null;
    default:
      return null;
  }
}

/**
 * @param {ImageAttachment} attachment
 * @returns {string | null}
 */
export function attachmentUrl(attachment) {
  return /^image\/[\w.+-]+$/i.test(attachment.mime_type) ? `data:${attachment.mime_type};base64,${attachment.data_base64.trim()}` : null;
}

/** @type {Record<string, (event: Event) => void>} */
const IMAGE_EVENTS = {
  load: (event) => /** @type {Element} */ (event.currentTarget).classList.add("is-loaded"),
  error: (event) => /** @type {Element} */ (event.currentTarget).classList.add("is-error"),
};

/**
 * @param {ImageNode} node
 * @param {RenderCtx} ctx
 * @param {ImagePatchAtlas} [atlas]
 * @param {boolean} [grouped]
 * @returns {VElement}
 */
export function renderImage(node, ctx, atlas, grouped) {
  const src = imageSourceUrl(node.source, ctx);
  const name = node.alt?.trim() || "Image";
  const request = node.source.kind === "download" ? {
    surface_id: node.id, action_id: "open_download", service: node.source.service,
    plugin_id: node.source.plugin_id, payload: node.source.payload,
  } : null;
  const zoom = node.lightbox && (src !== null || request !== null);
  /** @param {EventTarget | null} target */
  const open = (target) => {
    if (grouped && target) {
      const button = /** @type {HTMLElement} */ (target);
      const current = button.querySelector("img");
      const loaded = Array.from(button.parentElement?.querySelectorAll("img") ?? [])
        .filter((image) => image.src && !image.classList.contains("is-error"));
      const index = current ? loaded.indexOf(current) : -1;
      if (index >= 0) {
        ctx.openLightbox(loaded.map((image) => ({
          src: image.src, name: image.getAttribute("alt") || "Image",
          sizeBytes: Number(image.getAttribute("data-size")) || undefined,
        })), index);
        return;
      }
    }
    if (request) {
      void ctx.dispatch(request);
      return;
    }
    if (!src) return;
    const data = node.source.kind === "base64" ? node.source.data_base64.trim().replace(/=+$/, "") : null;
    const sizeBytes = data === null ? undefined : Math.floor(data.length * 3 / 4);
    ctx.openLightbox([{ src, name, sizeBytes }], 0);
  };
  return h(
    "span",
    {
      class: cx("n-img", grouped && "n-thumb", zoom && "is-zoomable"),
      title: grouped ? hoverTitle(ctx, name) : undefined,
      style: { width: px(node.width), height: px(node.height), "border-radius": px(node.radius) },
      role: zoom ? "button" : undefined,
      tabindex: zoom ? "0" : undefined,
      "aria-label": zoom ? `Open ${name}` : undefined,
      on: zoom
        ? {
            click: (/** @type {MouseEvent} */ event) => {
              event.stopPropagation();
              open(event.currentTarget);
            },
            keydown: (/** @type {KeyboardEvent} */ event) => {
              if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                open(event.currentTarget);
              }
            },
          }
        : {},
    },
    [
      src === null && !request
        ? null
        : h("img", {
            key: src ?? JSON.stringify(request),
            hooks: request ? { create: (image) => ctx.loadThumbnail(image, request) } : undefined,
            referrerpolicy: request ? "no-referrer" : undefined,
            class: "n-img-el",
            src,
            alt: node.alt ?? "",
            "data-size": grouped && request ? /** @type {{size_bytes?: number} | null} */ (request.payload)?.size_bytes : undefined,
            loading: "lazy",
            decoding: "async",
            style: {
              "object-fit": (node.fit ?? "contain").replace("_", "-"),
              "image-rendering": !grouped && node.fit === "cover" && node.source.kind === "base64" && node.source.mime_type === "image/png" ? "pixelated" : undefined,
            },
            on: IMAGE_EVENTS,
          }),
      src && atlas ? patchCanvas(src, atlas) : null,
      h("span", { class: cx("n-img-fallback", src === null && !request && "is-shown") }, icon("image-off", 16)),
    ],
  );
}

/**
 * @param {DiffViewNode} node
 * @returns {VElement}
 */
function renderDiff(node) {
  return h("div", { class: "n-diff" }, [
    h("div", { class: "n-diff-head" }, [
      h("div", { class: "n-diff-file" }, [icon("file-code", 14), h("span", { class: "n-diff-path", title: node.path }, node.path)]),
      h("div", { class: "n-diff-stats" }, [
        h("span", { class: "n-add" }, `+${node.additions ?? 0}`),
        h("span", { class: "n-del" }, `-${node.deletions ?? 0}`),
      ]),
    ]),
    h(
      "div",
      { class: "n-diff-body n-scrollbar" },
      h(
        "div",
        { class: "n-diff-lines" },
        (node.lines ?? []).map((line) => {
          const kind = line.kind ?? "context";
          return h("div", { class: `n-diff-line is-${kind}` }, [
            h("span", { class: "n-diff-no" }, line.line_no === null || line.line_no === undefined ? "" : String(line.line_no)),
            h("span", { class: "n-diff-sigil" }, kind === "add" ? "+" : kind === "remove" ? "-" : " "),
            h("span", { class: "n-diff-text" }, line.text),
          ]);
        }),
      ),
    ),
  ]);
}

/**
 * @param {string | null | undefined} label
 * @param {number | null | undefined} size
 * @param {RenderCtx} ctx
 * @returns {VElement}
 */
export function spinner(label, size, ctx) {
  const dim = Math.max(size ?? 20, 14);
  const text = label?.trim();
  return h("div", { class: "n-spinner", role: "status" }, [
    h("img", { class: "n-spinner-img", src: ctx.assetUrl("assets/nacho-spinner.webp"), alt: "", width: dim, height: dim, style: { width: px(dim), height: px(dim) } }),
    text ? h("span", { class: "n-spinner-label", "data-text": text }, text) : h("span", { class: "n-sr-only" }, "Loading"),
  ]);
}

/**
 * @param {UiNode} node
 * @param {RenderCtx} ctx
 * @returns {VNode}
 */
export function renderContentNode(node, ctx) {
  switch (node.type) {
    case "text":
      return h("div", { class: cx("n-text", node.bold && "is-bold"), style: { color: toneFg(node.tone) } }, node.value);
    case "selectable_text": {
      const [size, line] = SELECTABLE_SIZES[node.size ?? "sm"] ?? SELECTABLE_SIZES.sm;
      return h("div", { class: "n-selectable", style: { color: toneFg(node.tone), "font-size": px(size), "line-height": px(line) } }, node.value);
    }
    case "rich_text": {
      const custom = node.size_px ? Math.min(96, Math.max(8, node.size_px)) : null;
      const [size, line] = custom ? [custom, custom * 1.35] : RICH_SIZES[node.size ?? "sm"] ?? RICH_SIZES.sm;
      const weight = node.weight ? WEIGHTS[node.weight] : node.bold ? (node.size === "xl" ? "500" : "600") : undefined;
      return h(
        "div",
        {
          class: cx("n-rich", node.mono && "is-mono", node.truncate && "n-truncate"),
          title: node.truncate ? hoverTitle(ctx, node.value) : undefined,
          style: { color: parseHexColor(node.color) ?? toneFg(node.tone), "font-size": px(size), "line-height": px(line), "font-weight": weight },
        },
        node.value,
      );
    }
    case "markdown":
      return memo(undefined, [node.content], () => h("div", { class: "n-markdown" }, renderMarkdown(node.content, { copy: ctx.copyText })));
    case "icon":
      return icon(node.name, node.size ?? 16, { color: parseHexColor(node.color) ?? toneFg(node.tone) });
    case "image":
      return renderImage(node, ctx);
    case "canvas":
      return renderCanvas(node, ctx);
    case "avatar": {
      const size = node.size ?? 24;
      return h("img", {
        class: "n-avatar",
        src: ctx.assetUrl("assets/nacho-logo.png"),
        alt: "",
        style: { width: px(size), height: px(size), "border-radius": px(node.rounded ?? (size >= 40 ? 12 : 6)) },
      });
    }
    case "status_dot": {
      const size = node.size ?? 8;
      return h("span", { class: "n-dot", style: { width: px(size), height: px(size), background: toneDot(node.tone) } });
    }
    case "badge": {
      const colors = toneBadge(node.tone);
      return h("span", { class: "n-badge", style: { color: colors.fg, background: colors.bg } }, node.label);
    }
    case "code":
      return codeBlock(node.value, node.language?.trim() ?? "", ctx.copyText);
    case "diff_view":
      return renderDiff(node);
    case "key_value":
      return h("div", { class: "n-kv" }, [h("span", { class: "n-kv-key" }, node.key), h("span", { class: "n-kv-value" }, node.value)]);
    case "progress": {
      const ratio = node.max === 0 ? 0 : Math.min(1, Math.max(0, node.value / node.max));
      const fillColor =
        parseHexColor(node.color) ?? (!node.tone || node.tone === "default" ? "var(--nacho-accent)" : toneDot(node.tone));
      const track = h(
        "div",
        {
          class: cx("n-progress-track", node.compact && "is-compact"),
          style: { "--n-fill": fillColor },
          role: "progressbar",
          "aria-label": node.label ?? "Progress",
          "aria-valuemin": "0",
          "aria-valuemax": String(node.max),
          "aria-valuenow": String(node.value),
        },
        h("div", { class: "n-progress-fill", style: { width: `${ratio * 100}%` } }),
      );
      const marker = node.marker;
      const bar =
        marker !== null && marker !== undefined && node.max > 0
          ? h("div", { class: "n-progress-bar" }, [
              track,
              h("div", {
                class: "n-progress-marker",
                style: { left: `${Math.min(100, Math.max(0, (marker / node.max) * 100))}%` },
              }),
            ])
          : track;
      if (node.compact) {
        return h("div", { class: "n-progress is-compact" }, [bar]);
      }
      return h("div", { class: "n-progress" }, [
        h("div", { class: "n-progress-head" }, [h("span", null, node.label ?? "Progress"), h("span", { class: "n-mono" }, `${node.value}/${node.max}`)]),
        bar,
      ]);
    }
    case "spinner":
      return spinner(node.label, node.size, ctx);
    case "image_gallery": {
      const size = node.thumb_size ?? 72;
      const entries = (node.images ?? []).flatMap((image) => {
        const src = attachmentUrl(image);
        return src ? [{ src, name: image.name, sizeBytes: image.size_bytes }] : [];
      });
      return h(
        "div",
        { class: "n-gallery" },
        entries.map((entry, index) =>
          h(
            "button",
            {
              type: "button",
              class: "n-thumb",
              style: { width: px(size), height: px(size) },
              title: hoverTitle(ctx, entry.name),
              "aria-label": `Open ${entry.name}`,
              on: {
                click: (/** @type {MouseEvent} */ event) => {
                  event.stopPropagation();
                  ctx.openLightbox(entries, index);
                },
              },
            },
            h("img", { src: entry.src, alt: "", loading: "lazy", decoding: "async" }),
          ),
        ),
      );
    }
    default:
      return h("div", { hidden: true });
  }
}

/** @param {unknown} value @param {string[]} fields */
function knownFields(value, fields) {
  return !!value && typeof value === "object" && !Array.isArray(value)
    && Object.keys(value).every((key) => fields.includes(key));
}

/** @param {number} n */
function dimension(n) {
  return Number.isInteger(n) && n > 0 && n <= 65535;
}

/** @param {number} start @param {number} size @param {number} limit */
function fits(start, size, limit) {
  return Number.isInteger(start) && start >= 0 && dimension(size) && start + size <= limit;
}

/** @param {ImagePatchAtlas} hint */
export function validAtlas(hint) {
  if (!knownFields(hint, ["source_width", "source_height", "atlas_width", "atlas_height", "frames", "timeline", "rgba_base64"])) return false;
  const { source_width: w, source_height: h, atlas_width: aw, atlas_height: ah, frames, timeline, rgba_base64: data } = hint;
  if (![w, h, aw, ah].every(dimension) || 4 * (w * h + aw * ah) > 4194304) return false;
  const bytes = aw * ah * 4;
  if (typeof data !== "string" || data.length > 262144 || data.length !== 4 * Math.ceil(bytes / 3)) return false;
  const padding = (3 - bytes % 3) % 3;
  if (!data.endsWith("=".repeat(padding)) || /[^A-Za-z0-9+/]/.test(data.slice(0, data.length - padding))) return false;
  const last = data[data.length - padding - 1];
  if ((padding === 2 && !/[AQgw]/.test(last)) || (padding === 1 && !/[AEIMQUYcgkosw048]/.test(last))) return false;
  if (!Array.isArray(frames) || !frames.length || frames.length > 16) return false;
  for (const f of frames) {
    if (!knownFields(f, ["atlas_x", "atlas_y", "x", "y", "width", "height"]) ||
      !fits(f.x, f.width, w) || !fits(f.y, f.height, h) || !fits(f.atlas_x, f.width, aw) || !fits(f.atlas_y, f.height, ah)) return false;
  }
  if (!Array.isArray(timeline) || !timeline.length || timeline.length > 300) return false;
  let total = 0;
  for (const hold of timeline) {
    if (!knownFields(hold, ["frame", "hold_ms"]) || !Number.isInteger(hold.hold_ms) || hold.hold_ms < 100) return false;
    if (hold.frame != null && !fits(hold.frame, 1, frames.length)) return false;
    total += hold.hold_ms;
  }
  return total <= 30000;
}

const UNFOCUSED_STILL_SCALE = 2;

/** @param {ImagePatchAtlas["timeline"]} timeline @param {number} index */
export function nextChange(timeline, index) {
  const current = timeline[index].frame ?? null;
  let delay = 0;
  for (let n = 0; n < timeline.length; n++) {
    delay += timeline[index].hold_ms;
    index = (index + 1) % timeline.length;
    if ((timeline[index].frame ?? null) !== current) return { index, delay };
  }
  return null;
}

/** @param {number | null | undefined} frame @param {number} delay @param {boolean} focused */
export function atlasHoldDelay(frame, delay, focused) {
  return frame == null && !focused ? delay * UNFOCUSED_STILL_SCALE : delay;
}

/** @type {Map<string, {canvas: HTMLCanvasElement, refs: number}>} */
const decoded = new Map();

/** @param {ImagePatchAtlas} hint */
function acquireAtlas(hint) {
  const { atlas_width: width, atlas_height: height, rgba_base64: data } = hint;
  // Map hashes the canonical content and compares the full key on collision.
  const key = width + ":" + data;
  let entry = decoded.get(key);
  if (!entry) {
    const bytes = atob(data);
    const pixels = new ImageData(width, height);
    for (let i = 0; i < bytes.length; i++) pixels.data[i] = bytes.charCodeAt(i);
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const context = canvas.getContext("2d");
    if (!context) throw new Error("Canvas unavailable");
    context.putImageData(pixels, 0, 0);
    entry = { canvas, refs: 0 };
    decoded.set(key, entry);
  }
  entry.refs++;
  return {
    canvas: entry.canvas,
    release: () => { if (--entry.refs === 0) decoded.delete(key); },
  };
}

/** @param {HTMLImageElement} img @param {HTMLCanvasElement} canvas @param {HTMLCanvasElement} source */
function paintImage(img, canvas, source) {
  const { objectFit, objectPosition } = getComputedStyle(img);
  const [x, y] = objectPosition.split(" ").map(parseFloat);
  const rect = img.getBoundingClientRect();
  const ratio = window.devicePixelRatio;
  const width = Math.round(rect.right * ratio) - Math.round(rect.left * ratio);
  const height = Math.round(rect.bottom * ratio) - Math.round(rect.top * ratio);
  if (width <= 0 || height <= 0) return;
  if (canvas.width !== width) canvas.width = width;
  if (canvas.height !== height) canvas.height = height;
  const sx = width / source.width, sy = height / source.height;
  const scale = objectFit === "cover" ? Math.max(sx, sy) : Math.min(sx, sy, objectFit === "scale-down" ? ratio : Infinity);
  const w = objectFit === "fill" ? width : Math.round(source.width * scale);
  const h = objectFit === "fill" ? height : Math.round(source.height * scale);
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas unavailable");
  ctx.imageSmoothingEnabled = false;
  ctx.clearRect(0, 0, width, height);
  ctx.drawImage(source, Math.round((width - w) * x / 100), Math.round((height - h) * y / 100), w, h);
  canvas.hidden = false;
  img.classList.add("is-composited");
}

/** @type {Map<HTMLCanvasElement, ReturnType<typeof player>>} */
const players = new Map();

/** @param {Element} [destroy] */
export function syncPlayback(destroy) {
  for (const [canvas, playback] of players) {
    if (!canvas.isConnected || destroy?.contains(canvas) || canvas.closest("[data-exiting]")) {
      playback.dispose();
      players.delete(canvas);
    } else playback.sync();
  }
}

/** @param {string} src @param {ImagePatchAtlas} hint */
function patchCanvas(src, hint) {
  const update = (/** @type {HTMLCanvasElement} */ canvas) => {
    if (typeof IntersectionObserver !== "function" || typeof ResizeObserver !== "function") return;
    const old = players.get(canvas);
    const img = canvas.parentElement?.querySelector("img");
    if (!img || (old?.img === img && deepEqual(hint, old.hint))) return;
    old?.dispose();
    players.set(canvas, player(canvas, img, hint));
  };
  return h("canvas", {
    key: "patch:" + src, class: "n-image-patch", "aria-hidden": "true", hidden: true,
    hooks: { create: update, update },
  });
}

/** @param {HTMLCanvasElement} canvas @param {HTMLImageElement} img @param {ImagePatchAtlas} hint */
function player(canvas, img, hint) {
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
  const controller = new AbortController();
  const options = { signal: controller.signal };
  const source = document.createElement("canvas");
  const context = source.getContext("2d");
  /** @type {ReturnType<typeof acquireAtlas> | undefined} */
  let atlas;
  /** @type {number | null} */
  let current = null;
  /** @type {{ index: number, nextIndex: number, delay: number, started: number } | null} */
  let step = null;
  let timer = 0;
  let visible = false;
  let failed = false;

  function cancel() {
    window.clearTimeout(timer);
    timer = 0;
  }

  /** @param {number | null} frame */
  function paint(frame) {
    if (!context) return;
    try {
      if (!atlas) {
        source.width = hint.source_width;
        source.height = hint.source_height;
        atlas = acquireAtlas(hint);
      }
      context.clearRect(0, 0, source.width, source.height);
      context.drawImage(img, 0, 0);
      if (frame !== null) {
        const f = hint.frames[frame];
        context.drawImage(atlas.canvas, f.atlas_x, f.atlas_y, f.width, f.height, f.x, f.y, f.width, f.height);
      }
      paintImage(img, canvas, source);
      current = frame;
    } catch {
      failed = true;
      cancel();
      canvas.hidden = true;
      img.classList.remove("is-composited");
    }
  }

  function inactive() {
    return document.hidden || !visible || reduced.matches || !canvas.isConnected ||
      !!canvas.closest(".is-solo-stage") || !!document.querySelector('[aria-modal="true"], .n-menu-layer:not([data-exiting]), .n-suggest');
  }

  function reset() {
    cancel();
    step = null;
    if (current !== null) paint(null);
  }

  /** @param {number} nextIndex @param {number} wait */
  function arm(nextIndex, wait) {
    timer = window.setTimeout(() => {
      timer = 0;
      step = null;
      if (inactive()) return reset();
      paint(hint.timeline[nextIndex].frame ?? null);
      schedule(nextIndex);
    }, wait);
  }

  /** @param {number} index */
  function schedule(index) {
    const next = index < 0 ? { delay: 100, index: 0 } : nextChange(hint.timeline, index);
    if (!next || failed) return;
    step = { index, nextIndex: next.index, delay: next.delay, started: performance.now() };
    const frame = index < 0 ? null : (hint.timeline[index].frame ?? null);
    arm(next.index, atlasHoldDelay(frame, next.delay, document.hasFocus()));
  }

  function reschedule() {
    if (inactive()) return reset();
    if (!step) return sync();
    if (current !== null) return;
    cancel();
    const frame = step.index < 0 ? null : (hint.timeline[step.index].frame ?? null);
    const target = atlasHoldDelay(frame, step.delay, document.hasFocus());
    const remaining = Math.max(0, target - (performance.now() - step.started));
    arm(step.nextIndex, remaining);
  }

  function sync() {
    if (failed || !context || img.naturalWidth !== hint.source_width || img.naturalHeight !== hint.source_height) return;
    if (!visible || document.hidden) return reset();
    if (!atlas) paint(null);
    if (inactive()) return reset();
    if (!timer) schedule(hint.timeline[0].frame == null ? 0 : -1);
  }

  const observer = new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    if (visible && atlas && !failed && !document.hidden) paint(null);
    sync();
  });
  const resize = new ResizeObserver(() => {
    if (visible && atlas && !failed && !document.hidden) paint(current);
  });
  observer.observe(img);
  resize.observe(img);
  img.addEventListener("load", sync, options);
  window.addEventListener("blur", reschedule, options);
  window.addEventListener("focus", reschedule, options);
  document.addEventListener("visibilitychange", sync, options);
  window.addEventListener("resize", () => {
    if (visible && !document.hidden && atlas && !failed) paint(current);
  }, options);
  reduced.addEventListener("change", sync, options);
  document.addEventListener("input", () => { reset(); sync(); }, options);
  return {
    img, hint, sync,
    dispose() {
      cancel();
      controller.abort();
      resize.disconnect();
      observer.disconnect();
      atlas?.release();
      canvas.hidden = true;
      img.classList.remove("is-composited");
    },
  };
}
