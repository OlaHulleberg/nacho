import { h, cx } from "./h.js";
import { clickDownload, downloadBlob } from "../downloads.js";
import { icon } from "../icons.js";
import { formatBytes } from "./content.js";
import { LightboxViewport, MAX_SCALE, wheelFactor } from "../lightbox.js";

/**
 * @typedef {import("../lightbox.js").Command} Command
 * @typedef {import("../state.js").LightboxEntry} LightboxEntry
 * @typedef {import("../state.js").LightboxState} LightboxState
 * @typedef {import("./index.js").RenderCtx} RenderCtx
 */

/** @param {RenderCtx} ctx @param {Command} command */
export function lightboxCommand(ctx, command) {
  const box = ctx.state.lightbox;
  if (!box) return;
  dismissMenu(box, ctx);
  const count = box.entries.length;
  if (command === "close") {
    box.binding?.dispose();
    ctx.state.lightbox = null;
  } else if (command === "prev" || command === "next") {
    if (count < 2) return;
    box.binding?.dispose();
    box.binding = undefined;
    box.index = (box.index + count + (command === "next" ? 1 : -1)) % count;
    box.view = new LightboxViewport();
  } else {
    box.view.command(command);
    box.binding?.paint();
    return;
  }
  ctx.requestRender();
}

/** @param {LightboxState} box */
function details(box) {
  const { view, entries, index } = box;
  const bytes = entries[index].sizeBytes;
  return (view.ready ? ` · ${view.width} × ${view.height}` : "")
    + (bytes === undefined ? "" : ` · ${formatBytes(bytes)}`)
    + (entries.length > 1 ? ` · ${index + 1} / ${entries.length}` : "");
}

/** @param {LightboxViewport} view */
const percent = (view) => view.ready ? `${Math.round(view.scale * 100)}%` : "—";

/** @param {Command} command @param {LightboxViewport} view */
function disabled(command, view) {
  switch (command) {
    case "out": return !view.magnified;
    case "in": return !view.ready || view.scale >= MAX_SCALE;
    case "fit": case "actual": return !view.ready;
    default: return false;
  }
}

/** @param {HTMLElement} root @param {LightboxState} box @param {RenderCtx} ctx */
function bind(root, box, ctx) {
  if (box.binding) return;
  const { view } = box;
  const stage = /** @type {HTMLElement} */ (root.querySelector(".n-lightbox-stage"));
  const frame = /** @type {HTMLElement} */ (stage.querySelector(".n-lightbox-frame"));
  const image = /** @type {HTMLImageElement} */ (frame.querySelector("img"));
  const label = /** @type {HTMLElement} */ (root.querySelector(".n-lightbox-actual"));
  const metadata = /** @type {HTMLElement} */ (root.querySelector(".n-lightbox-details"));
  const controls = root.querySelectorAll("button");
  let lastScale = 0;
  let pending = 0;
  let disposed = false;

  const draw = () => {
    pending = 0;
    if (disposed) return;
    const scale = view.scale;
    const x = (view.stageWidth - view.width * scale) / 2 + view.pan.x;
    const y = (view.stageHeight - view.height * scale) / 2 + view.pan.y;
    frame.style.transform = `translate3d(${x}px, ${y}px, 0) scale(${scale})`;
    root.dataset.dragging = String(view.dragging);
    if (lastScale === scale) return;
    lastScale = scale;
    frame.style.setProperty("--lb-unit", `${1 / scale}px`);
    root.dataset.zoomed = String(view.magnified);
    root.dataset.ready = String(view.ready);
    if (label.firstChild instanceof Text) label.firstChild.data = percent(view);
    if (metadata.firstChild instanceof Text) metadata.firstChild.data = details(box);
    for (const button of controls) {
      button.disabled = disabled(/** @type {Command} */ (button.getAttribute("data-command")), view);
    }
  };
  const paint = () => {
    if (!pending && !disposed) pending = window.requestAnimationFrame(draw);
  };
  const resize = () => {
    lastScale = 0;
    view.resize(stage.clientWidth, stage.clientHeight);
    paint();
  };
  const loaded = () => {
    if (disposed) return;
    view.width = image.naturalWidth;
    view.height = image.naturalHeight;
    image.width = view.width;
    image.height = view.height;
    root.dataset.failed = String(!view.width || !view.height);
    resize();
  };
  /** @param {MouseEvent} event */
  const contextmenu = (event) => {
    if (!view.ready || !(event.target instanceof Element) || !event.target.closest(".n-lightbox-frame img")) return;
    event.preventDefault();
    event.stopPropagation();
    box.menu = { x: event.clientX, y: event.clientY };
    ctx.requestRender();
  };
  const cancel = () => {
    dismissMenu(box, ctx);
    for (const id of view.pointers.keys()) {
      if (root.hasPointerCapture(id)) root.releasePointerCapture(id);
    }
    view.cancel();
    paint();
  };
  /** @param {MouseEvent} event */
  const point = (event) => {
    const rect = stage.getBoundingClientRect();
    return { x: event.clientX - rect.left - rect.width / 2, y: event.clientY - rect.top - rect.height / 2 };
  };
  /** @param {WheelEvent} event */
  const wheel = (event) => {
    event.preventDefault();
    event.stopPropagation();
    dismissMenu(box, ctx);
    view.zoomAt(view.scale * wheelFactor(event.deltaY, event.deltaMode, view.stageHeight), point(event));
    paint();
  };
  const observer = new ResizeObserver(resize);
  observer.observe(stage);
  image.addEventListener("load", loaded);
  image.addEventListener("error", loaded);
  root.addEventListener("contextmenu", contextmenu);
  root.addEventListener("wheel", wheel, { passive: false });
  window.addEventListener("blur", cancel);
  const detach = bindPointers(root, view, point, paint, (command) => lightboxCommand(ctx, command));
  box.binding = {
    paint,
    dispose() {
      disposed = true;
      detach();
      cancel();
      observer.disconnect();
      image.removeEventListener("load", loaded);
      image.removeEventListener("error", loaded);
      root.removeEventListener("contextmenu", contextmenu);
      root.removeEventListener("wheel", wheel);
      window.removeEventListener("blur", cancel);
      if (pending) window.cancelAnimationFrame(pending);
    },
  };
  root.dataset.ready = "false";
  root.dataset.failed = "false";
  if (image.complete) loaded();
  else resize();
}

/**
 * @param {HTMLElement} root
 * @param {LightboxViewport} view
 * @param {(event: MouseEvent) => import("../lightbox.js").Point} point
 * @param {() => void} paint
 * @param {(command: Command) => void} run
 */
function bindPointers(root, view, point, paint, run) {
  /** @param {EventTarget | null} target */
  const chrome = (target) => target instanceof Element && target.closest(".n-lightbox-chrome");
  /** @param {PointerEvent} event */
  const down = (event) => {
    if (event.button !== 0 || chrome(event.target)) return;
    root.setPointerCapture(event.pointerId);
    view.press(event.pointerId, point(event), event.pointerType === "touch");
    paint();
  };
  /** @param {PointerEvent} event */
  const cancel = (event) => {
    if (!view.pointers.has(event.pointerId)) return;
    view.cancel();
    paint();
  };
  /** @param {PointerEvent} event */
  const move = (event) => {
    if (!view.pointers.has(event.pointerId)) return;
    if (!(event.buttons & 1)) return cancel(event);
    view.move(event.pointerId, point(event));
    paint();
  };
  /** @param {PointerEvent} event */
  const up = (event) => {
    if (!view.pointers.has(event.pointerId)) return;
    const command = view.release(event.pointerId, point(event));
    paint();
    if (command === "close" && chrome(root.ownerDocument.elementFromPoint(event.clientX, event.clientY))) return;
    if (command) run(command);
  };
  /** @param {MouseEvent} event */
  const toggle = (event) => {
    if (chrome(event.target)) return;
    view.toggle(point(event));
    paint();
  };
  root.addEventListener("pointerdown", down);
  root.addEventListener("pointermove", move);
  root.addEventListener("pointerup", up);
  root.addEventListener("pointercancel", cancel);
  root.addEventListener("lostpointercapture", cancel);
  root.addEventListener("dblclick", toggle);
  return () => {
    root.removeEventListener("pointerdown", down);
    root.removeEventListener("pointermove", move);
    root.removeEventListener("pointerup", up);
    root.removeEventListener("pointercancel", cancel);
    root.removeEventListener("lostpointercapture", cancel);
    root.removeEventListener("dblclick", toggle);
  };
}

/** @param {LightboxState} box @param {RenderCtx} ctx */
export function lightbox(box, ctx) {
  const { entries, index, view } = box;
  const entry = entries[index];
  const gallery = entries.length > 1;
  /** @param {Command} command @param {string} name @param {string} title */
  const button = (command, name, title) => h("button", {
    type: "button", class: `n-lightbox-chrome n-lightbox-btn n-lightbox-${command}`,
    "aria-label": title, title, "data-command": command, disabled: disabled(command, view),
    on: { click: () => lightboxCommand(ctx, command) },
  }, name ? icon(name, command === "prev" || command === "next" ? 18 : 16) : percent(view));
  /** @param {HTMLElement} el */
  const mount = (el) => bind(el, box, ctx);
  return h("div", {
    key: "lightbox", class: cx("n-lightbox", gallery && "is-gallery"), role: "dialog",
    "aria-modal": "true", "aria-label": entry.name, hooks: { create: mount, update: mount },
  }, [
    h("div", { class: "n-lightbox-stage" }, [
      h("div", { key: index, class: "n-lightbox-frame" },
        h("img", { src: entry.src, alt: entry.name, draggable: "false", referrerpolicy: "no-referrer" })),
      h("span", { class: "n-lightbox-error" }, "Image unavailable"),
    ]),
    h("div", { class: "n-lightbox-chrome n-lightbox-caption" }, [
      h("span", { title: entry.name }, entry.name),
      h("span", { class: "n-lightbox-details" }, details(box)),
    ]),
    button("close", "x", "Close (Esc)"),
    gallery ? button("prev", "chevron-left", "Previous (←)") : null,
    gallery ? button("next", "chevron-right", "Next (→)") : null,
    h("div", { class: "n-lightbox-chrome n-lightbox-hud" }, [
      button("out", "minus", "Zoom out (−)"),
      button("actual", "", "Actual size (1)"),
      button("in", "plus", "Zoom in (+)"),
      h("span", { "aria-hidden": "true" }),
      button("fit", "maximize", "Fit (0)"),
    ]),
    imageMenu(box, ctx),
  ]);
}

const MENU_MARGIN = 8;

/** @param {LightboxState} box @param {RenderCtx} ctx */
function dismissMenu(box, ctx) {
  if (!box.menu) return;
  box.menu = null;
  ctx.requestRender();
}

/** @param {LightboxState} box @param {RenderCtx} ctx */
function imageMenu(box, ctx) {
  const { menu, view } = box;
  if (!menu) return null;
  const entry = box.entries[box.index];
  /** @param {MouseEvent} event */
  const close = (event) => {
    event.preventDefault();
    event.stopPropagation();
    dismissMenu(box, ctx);
  };
  /** @param {HTMLElement} card */
  const position = (card) => {
    const left = Math.min(menu.x, window.innerWidth - card.offsetWidth - MENU_MARGIN);
    const top = Math.min(menu.y, window.innerHeight - card.offsetHeight - MENU_MARGIN);
    card.style.left = `${Math.max(MENU_MARGIN, left)}px`;
    card.style.top = `${Math.max(MENU_MARGIN, top)}px`;
  };
  /** @param {string} name @param {string} label @param {() => void} run */
  const row = (name, label, run) => h("button", {
    class: "n-ctx-item", type: "button", role: "menuitem",
    on: { click: (event) => { close(event); run(); } },
  }, [icon(name, 13), h("span", { class: "n-ctx-label" }, label)]);
  return h("div", { class: "n-lightbox-chrome n-lightbox-menu-layer" }, [
    h("div", { class: "n-menu-backdrop", on: { click: close, contextmenu: close } }),
    h("div", {
      class: "n-ctx", role: "menu",
      hooks: {
        create: (card) => {
          position(card);
          if (!ctx.viewport.coarse) card.querySelector("button")?.focus({ preventScroll: true });
        },
        update: position,
      },
    }, [
      row("copy", "Copy image", () => copyImage(entry, view, ctx)),
      row("download", "Save image…", () => saveImage(entry, document, ctx)),
    ]),
  ]);
}

/** @param {string} src */
async function imageBlob(src) {
  const response = await fetch(src, { referrerPolicy: "no-referrer" });
  if (!response.ok) throw new Error("Image unavailable");
  return response.blob();
}

/** @param {string} src @param {Document} doc @param {LightboxViewport} view @returns {Promise<Blob>} */
async function toPngBlob(src, doc, view) {
  const blob = await imageBlob(src);
  if (blob.type === "image/png") return blob;
  const url = URL.createObjectURL(blob);
  try {
    const image = doc.createElement("img");
    image.src = url;
    await image.decode();
    const canvas = doc.createElement("canvas");
    canvas.width = image.naturalWidth || view.width;
    canvas.height = image.naturalHeight || view.height;
    const context = canvas.getContext("2d");
    if (!context) throw new Error("Canvas unavailable");
    context.drawImage(image, 0, 0, canvas.width, canvas.height);
    return await new Promise((resolve, reject) => {
      canvas.toBlob((png) => png ? resolve(png) : reject(new Error("PNG encoding failed")), "image/png");
    });
  } finally {
    URL.revokeObjectURL(url);
  }
}

/** @param {LightboxEntry} entry @param {LightboxViewport} view @param {RenderCtx} ctx */
async function copyImage(entry, view, ctx) {
  try {
    if (!window.isSecureContext || typeof ClipboardItem === "undefined" || !navigator.clipboard?.write) {
      throw new Error("Clipboard unavailable");
    }
    const png = toPngBlob(entry.src, document, view);
    const write = navigator.clipboard.write([new ClipboardItem({ "image/png": png })]);
    await Promise.all([write, png]);
    ctx.toast("Copied to clipboard");
  } catch {
    ctx.toast("Couldn't copy image.", "danger");
  }
}

/** @param {string} name @param {string} mimeType */
function lightboxFilename(name, mimeType) {
  const clean = (name.split(/[\\/]/).pop() ?? "").replace(/[:\x00-\x1f\x7f-\x9f]/g, "")
    .replaceAll("..", "_").trim().replace(/^[.\s]+/, "") || "image";
  const known = clean.match(/\.(png|jpe?g|webp|gif|svg)$/i)?.[0];
  const ext = known ?? new Map([
    ["image/jpeg", ".jpg"], ["image/jpg", ".jpg"], ["image/webp", ".webp"],
    ["image/gif", ".gif"], ["image/svg+xml", ".svg"],
  ]).get(mimeType.split(";")[0]) ?? ".png";
  const stem = known ? clean.slice(0, -known.length) : clean;
  const encoder = new TextEncoder();
  const { read } = encoder.encodeInto(stem, new Uint8Array(200 - ext.length));
  return stem.slice(0, read) + ext;
}

/** @param {LightboxEntry} entry @param {Document} doc @param {RenderCtx} ctx */
async function saveImage(entry, doc, ctx) {
  try {
    const blob = await imageBlob(entry.src);
    downloadBlob(doc, blob, lightboxFilename(entry.name, blob.type));
  } catch (error) {
    if (error instanceof TypeError && /^https:\/\//i.test(entry.src)) {
      clickDownload(doc, entry.src, lightboxFilename(entry.name, ""), true);
    } else {
      ctx.toast("Couldn't save image.", "danger");
    }
  }
}
