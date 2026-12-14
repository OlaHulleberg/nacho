/**
 * @typedef {{ x: number, y: number }} Point
 * @typedef {"close" | "prev" | "next" | "out" | "actual" | "in" | "fit"} Command
 */

export const MAX_SCALE = 8;
const STEP = 1.25;
const center = { x: 0, y: 0 };

/** @param {number} value @param {number} min @param {number} max */
const clamp = (value, min, max) => Math.max(min, Math.min(value, max));

/** @param {Point} a @param {Point} b */
const distance = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);

/** @param {Point} a @param {Point} b */
const midpoint = (a, b) => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 });

/** @param {KeyboardEvent} event @returns {Command | null} */
export function lightboxKey(event) {
  if (event.altKey || event.ctrlKey || event.metaKey) return null;
  if (event.key === "+" || event.key === "=") return "in";
  if (event.shiftKey) return null;
  switch (event.key) {
    case "Escape": return "close";
    case "ArrowLeft": return "prev";
    case "ArrowRight": return "next";
    case "-": return "out";
    case "0": return "fit";
    case "1": return "actual";
    default: return null;
  }
}

/** @param {number} deltaY @param {number} mode @param {number} height */
export function wheelFactor(deltaY, mode, height) {
  const unit = mode === 1 ? 16 : mode === 2 ? height : 1;
  return STEP ** clamp(-deltaY * unit / 48, -2, 2);
}

export class LightboxViewport {
  width = 0;
  height = 0;
  stageWidth = 0;
  stageHeight = 0;
  pan = center;
  /** @type {number | null} */
  zoom = null;
  /** @type {Map<number, Point>} */
  pointers = new Map();
  /** @type {{ start: Point, backdrop: boolean, swipe: boolean } | null} */
  tap = null;
  dragging = false;

  get ready() {
    return this.width > 0 && this.height > 0 && this.stageWidth > 0 && this.stageHeight > 0;
  }

  get fit() {
    return this.ready ? Math.min(1, this.stageWidth / this.width, this.stageHeight / this.height) : 1;
  }

  get scale() {
    return this.zoom ?? this.fit;
  }

  get magnified() {
    return this.ready && this.scale > this.fit;
  }

  /** @param {number} width @param {number} height */
  resize(width, height) {
    this.stageWidth = width;
    this.stageHeight = height;
    if (!this.ready) return;
    if (this.zoom !== null) this.zoom = clamp(this.zoom, this.fit, MAX_SCALE);
    this.setPan(this.pan.x, this.pan.y);
  }

  /** @param {number} x @param {number} y */
  setPan(x, y) {
    if (!this.magnified) {
      this.pan = center;
      return;
    }
    /** @param {number} n @param {number} stage */
    const limit = (n, stage) => {
      const d = n * this.scale;
      return Math.max(0, Math.min((d - n * this.fit) / 2, Math.max(0, (d - stage) / 2) + 0.15 * stage));
    };
    const lx = limit(this.width, this.stageWidth);
    const ly = limit(this.height, this.stageHeight);
    this.pan = { x: clamp(x, -lx, lx), y: clamp(y, -ly, ly) };
  }

  /** @param {number} requested @param {Point} [from] @param {Point} [to] */
  zoomAt(requested, from = center, to = from) {
    if (!this.ready || !Number.isFinite(requested)) return;
    const next = clamp(requested, this.fit, MAX_SCALE);
    const ratio = next / this.scale;
    this.zoom = next;
    this.setPan(to.x - (from.x - this.pan.x) * ratio, to.y - (from.y - this.pan.y) * ratio);
  }

  /** @param {Command} command */
  command(command) {
    switch (command) {
      case "fit":
        this.zoom = null;
        this.pan = center;
        this.cancel();
        break;
      case "actual": this.zoomAt(1); break;
      case "in": this.zoomAt(this.scale * STEP); break;
      case "out": this.zoomAt(this.scale / STEP); break;
    }
  }

  /** @param {Point} p */
  contains(p) {
    return this.ready && Math.abs(p.x) <= this.stageWidth / 2 && Math.abs(p.y) <= this.stageHeight / 2
      && Math.abs(p.x - this.pan.x) <= this.width * this.scale / 2
      && Math.abs(p.y - this.pan.y) <= this.height * this.scale / 2;
  }

  /** @param {Point} point */
  toggle(point) {
    if (!this.contains(point)) return;
    if (this.magnified) this.command("fit");
    else this.zoomAt(this.fit * 2, point);
  }

  /** @param {number} id @param {Point} p @param {boolean} touch */
  press(id, p, touch) {
    this.pointers.set(id, p);
    const single = this.pointers.size === 1;
    const image = this.contains(p);
    this.dragging = single && image && this.magnified;
    this.tap = single && !this.dragging ? { start: p, backdrop: !image, swipe: touch && !this.magnified } : null;
  }

  /** @param {number} id @param {Point} p */
  move(id, p) {
    const last = this.pointers.get(id);
    if (!last) return;
    this.pointers.set(id, p);
    if (this.pointers.size === 2) {
      const [a, b] = this.pointers.values();
      const other = a === p ? b : a;
      const before = distance(last, other);
      if (before > 0) this.zoomAt(this.scale * distance(p, other) / before, midpoint(last, other), midpoint(p, other));
    } else if (this.dragging) {
      this.setPan(this.pan.x + p.x - last.x, this.pan.y + p.y - last.y);
    } else if (this.tap && distance(this.tap.start, p) >= 4) {
      this.tap.backdrop = false;
    }
  }

  /** @param {number} id @param {Point} p @returns {Command | null} */
  release(id, p) {
    if (!this.pointers.delete(id)) return null;
    const tap = this.tap;
    this.tap = null;
    this.dragging = this.pointers.size === 1 && this.magnified;
    if (!tap) return null;
    const dx = p.x - tap.start.x;
    if (tap.swipe && !this.magnified && Math.abs(dx) > 56 && Math.abs(dx) > Math.abs(p.y - tap.start.y) * 1.4) {
      return dx < 0 ? "next" : "prev";
    }
    return tap.backdrop && !this.contains(p) && distance(tap.start, p) < 4 ? "close" : null;
  }

  cancel() {
    this.pointers.clear();
    this.tap = null;
    this.dragging = false;
  }
}
