/**
 * @typedef {import("./types.js").ThemePatch} ThemePatch
 * @typedef {import("./types.js").UiTone} UiTone
 *
 * @typedef {{
 *   mode: "dark" | "light",
 *   canvas: string, panel: string, card: string, control: string, hover: string, pressed: string,
 *   codeBg: string, userBubble: string, border: string, borderStrong: string,
 *   hairline: string, hairlineSoft: string, floatingEdge: string,
 *   text: string, muted: string, accent: string, accentSoft: string, accentHover: string,
 *   accentPressed: string, accentInk: string, successFg: string, successBg: string, warningFg: string,
 *   warningBg: string, dangerFg: string, dangerBg: string, radius: number,
 * }} Palette
 */

/** @type {Palette} */
export const DARK = derivePalette({
  mode: "dark",
  canvas: "#09090B",
  panel: "#0E0F12",
  card: "#141519",
  control: "#141519",
  hover: "#1C1E24",
  pressed: "#24272F",
  codeBg: "#0C0D10",
  userBubble: "#1B1D23",
  border: "#22242B",
  borderStrong: "#343742",
  hairline: "rgba(244, 245, 247, 0.07)",
  hairlineSoft: "rgba(244, 245, 247, 0.06)",
  floatingEdge: "rgba(244, 245, 247, 0.08)",
  text: "#F4F5F7",
  muted: "#9498A4",
  accent: "#5B76FF",
  accentSoft: "rgba(91, 118, 255, 0.1)",
  accentHover: "#6F88FF",
  accentPressed: "#7D94FF",
  accentInk: "#FFFFFF",
  successFg: "#34D399",
  successBg: "rgba(52, 211, 153, 0.14)",
  warningFg: "#FBBF24",
  warningBg: "rgba(251, 191, 36, 0.14)",
  dangerFg: "#F87171",
  dangerBg: "rgba(248, 113, 113, 0.14)",
  radius: 10,
});

/** @type {Palette} */
export const LIGHT = derivePalette({
  mode: "light",
  canvas: "#FAFAFB",
  panel: "#F4F4F6",
  card: "#FFFFFF",
  control: "#FFFFFF",
  hover: "#ECECEF",
  pressed: "#E2E2E8",
  codeBg: "#F2F2F5",
  userBubble: "#EBEBF0",
  border: "#E4E4E8",
  borderStrong: "#CFCFD8",
  hairline: "rgba(24, 24, 27, 0.07)",
  hairlineSoft: "rgba(24, 24, 27, 0.06)",
  floatingEdge: "rgba(24, 24, 27, 0.08)",
  text: "#18181B",
  muted: "#6E6E78",
  accent: "#3B5BDB",
  accentSoft: "rgba(59, 91, 219, 0.1)",
  accentHover: "#4C6EF5",
  accentPressed: "#364FC7",
  accentInk: "#FFFFFF",
  successFg: "#059669",
  successBg: "rgba(5, 150, 105, 0.14)",
  warningFg: "#D97706",
  warningBg: "rgba(217, 119, 6, 0.14)",
  dangerFg: "#DC2626",
  dangerBg: "rgba(220, 38, 38, 0.14)",
  radius: 10,
});

/**
 * @param {string | null | undefined} raw
 * @returns {string | null}
 */
export function parseHexColor(raw) {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  return /^#[0-9a-fA-F]{6}$/.test(trimmed) ? trimmed.toUpperCase() : null;
}

/**
 * @param {string} hex
 * @returns {[number, number, number]}
 */
function hexToRgb(hex) {
  const value = Number.parseInt(hex.slice(1), 16);
  return [(value >> 16) & 255, (value >> 8) & 255, value & 255];
}

/**
 * @param {string} hex
 * @param {number} alpha
 * @returns {string}
 */
export function withAlpha(hex, alpha) {
  const [r, g, b] = hexToRgb(hex);
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

/**
 * @param {string} hex
 * @param {number} delta
 * @returns {string}
 */
export function shiftLightness(hex, delta) {
  const [r, g, b] = hexToRgb(hex).map((c) => c / 255);
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const l = (max + min) / 2;
  const d = max - min;
  let hue = 0;
  let sat = 0;
  if (d !== 0) {
    sat = l > 0.5 ? d / (2 - max - min) : d / (max + min);
    if (max === r) hue = (g - b) / d + (g < b ? 6 : 0);
    else if (max === g) hue = (b - r) / d + 2;
    else hue = (r - g) / d + 4;
    hue /= 6;
  }
  const nl = Math.min(1, Math.max(0, l + delta));
  const q = nl < 0.5 ? nl * (1 + sat) : nl + sat - nl * sat;
  const p = 2 * nl - q;
  /** @param {number} t */
  const channel = (t) => {
    const tt = t < 0 ? t + 1 : t > 1 ? t - 1 : t;
    if (tt < 1 / 6) return p + (q - p) * 6 * tt;
    if (tt < 1 / 2) return q;
    if (tt < 2 / 3) return p + (q - p) * (2 / 3 - tt) * 6;
    return p;
  };
  const out = sat === 0 ? [nl, nl, nl] : [channel(hue + 1 / 3), channel(hue), channel(hue - 1 / 3)];
  return `#${out
    .map((c) => Math.round(c * 255).toString(16).padStart(2, "0"))
    .join("")
    .toUpperCase()}`;
}

/**
 * @param {string} baseHex
 * @param {string} targetHex
 * @param {number} weight
 * @returns {string}
 */
export function mixHex(baseHex, targetHex, weight) {
  const [r0, g0, b0] = hexToRgb(baseHex);
  const [r1, g1, b1] = hexToRgb(targetHex);
  const mix = (/** @type {number} */ a, /** @type {number} */ b) =>
    Math.max(0, Math.min(255, Math.round(a + (b - a) * weight)))
      .toString(16)
      .padStart(2, "0");
  return `#${mix(r0, r1)}${mix(g0, g1)}${mix(b0, b1)}`.toUpperCase();
}

/**
 * @param {string} hex
 * @returns {number}
 */
function relativeLuminance(hex) {
  const channels = hexToRgb(hex).map((byte) => {
    const c = byte / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

/**
 * @param {string} a
 * @param {string} b
 * @returns {number}
 */
export function contrastRatio(a, b) {
  const la = relativeLuminance(a);
  const lb = relativeLuminance(b);
  return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05);
}

/** @param {Palette} palette */
function linkColor(palette) {
  const { accent, text, canvas, panel, card, userBubble, codeBg } = palette;
  const surfaces = [canvas, panel, card, userBubble, codeBg];
  for (let step = 0; step < 10; step++) {
    const ink = mixHex(accent, text, step / 10);
    if (surfaces.every((bg) => contrastRatio(ink, bg) >= 5.5)) return ink;
  }
  return text;
}

/**
 * @param {string} bgHex
 * @returns {string}
 */
function bestContrastInk(bgHex) {
  return contrastRatio("#171619", bgHex) >= contrastRatio("#FFFFFF", bgHex) ? "#171619" : "#FFFFFF";
}

/**
 * @param {Palette} out
 * @returns {Palette}
 */
function derivePalette(out) {
  out.hairline = withAlpha(out.text, 0.07);
  out.hairlineSoft = withAlpha(out.text, 0.06);
  out.floatingEdge = withAlpha(out.text, 0.08);
  out.borderStrong = mixHex(out.border, out.text, 0.08);
  out.pressed = mixHex(out.hover, out.text, 0.045);
  out.control = mixHex(out.card, out.text, 0.045);
  out.accentSoft = withAlpha(out.accent, 0.1);
  out.accentHover = mixHex(out.accent, out.text, 0.08);
  out.accentPressed = mixHex(out.accent, out.text, 0.14);
  out.accentInk = bestContrastInk(out.accent);
  out.successBg = withAlpha(out.successFg, 0.14);
  out.warningBg = withAlpha(out.warningFg, 0.14);
  out.dangerBg = withAlpha(out.dangerFg, 0.14);
  return out;
}

/**
 * @param {string | null | undefined} mode
 * @returns {"dark" | "light" | null}
 */
function parseMode(mode) {
  const value = typeof mode === "string" ? mode.trim().toLowerCase() : "";
  return value === "light" || value === "dark" ? value : null;
}

/**
 * @param {ThemePatch | null | undefined} patch
 * @param {Palette} [base]
 * @returns {Palette}
 */
export function applyThemePatch(patch, base = DARK) {
  const p = patch ?? {};
  const mode = parseMode(p.mode);
  const out = { ...(mode === "light" ? LIGHT : mode === "dark" ? DARK : base) };
  out.canvas = parseHexColor(p.canvas) ?? out.canvas;
  out.card = parseHexColor(p.surface) ?? out.card;
  out.panel = parseHexColor(p.panel) ?? out.panel;
  out.hover = parseHexColor(p.hover) ?? out.hover;
  out.codeBg = parseHexColor(p.code_bg) ?? out.codeBg;
  out.userBubble = parseHexColor(p.user_bubble) ?? out.userBubble;
  out.border = parseHexColor(p.border) ?? out.border;
  out.text = parseHexColor(p.text) ?? out.text;
  out.muted = parseHexColor(p.muted) ?? out.muted;
  out.accent = parseHexColor(p.accent) ?? out.accent;
  out.successFg = parseHexColor(p.success) ?? out.successFg;
  out.warningFg = parseHexColor(p.warning) ?? out.warningFg;
  out.dangerFg = parseHexColor(p.danger) ?? out.dangerFg;
  derivePalette(out);
  if (typeof p.radius === "number" && Number.isFinite(p.radius)) out.radius = p.radius;
  return out;
}

/**
 * @param {Palette} palette
 * @returns {Record<string, string>}
 */
export function paletteToCssVars(palette) {
  return {
    "--nacho-canvas": palette.canvas,
    "--nacho-panel": palette.panel,
    "--nacho-card": palette.card,
    "--nacho-control": palette.control,
    "--nacho-hover": palette.hover,
    "--nacho-pressed": palette.pressed,
    "--nacho-code-bg": palette.codeBg,
    "--nacho-user-bubble": palette.userBubble,
    "--nacho-border": palette.border,
    "--nacho-border-strong": palette.borderStrong,
    "--nacho-hairline": palette.hairline,
    "--nacho-hairline-soft": palette.hairlineSoft,
    "--nacho-floating-edge": palette.floatingEdge,
    "--nacho-text": palette.text,
    "--nacho-muted": palette.muted,
    "--nacho-link": linkColor(palette),
    "--nacho-accent": palette.accent,
    "--nacho-accent-soft": palette.accentSoft,
    "--nacho-accent-hover": palette.accentHover,
    "--nacho-accent-pressed": palette.accentPressed,
    "--nacho-accent-ink": palette.accentInk,
    "--nacho-success": palette.successFg,
    "--nacho-success-bg": palette.successBg,
    "--nacho-warning": palette.warningFg,
    "--nacho-warning-bg": palette.warningBg,
    "--nacho-danger": palette.dangerFg,
    "--nacho-danger-ink": bestContrastInk(palette.dangerFg),
    "--nacho-danger-bg": palette.dangerBg,
    "--nacho-radius": `${palette.radius}px`,
  };
}

/**
 * @param {Document} doc
 * @param {Palette} palette
 */
export function applyTheme(doc, palette) {
  const root = doc.documentElement;
  for (const [name, value] of Object.entries(paletteToCssVars(palette))) {
    root.style.setProperty(name, value);
  }
  root.style.setProperty("color-scheme", palette.mode);
  root.dataset.theme = palette.mode;
  let meta = doc.querySelector('meta[name="theme-color"]');
  if (!meta) {
    meta = doc.createElement("meta");
    meta.setAttribute("name", "theme-color");
    doc.head.appendChild(meta);
  }
  meta.setAttribute("content", palette.canvas);
}

/**
 * @param {UiTone | undefined} tone
 * @returns {string}
 */
export function toneFg(tone) {
  switch (tone) {
    case "accent":
      return "var(--nacho-accent)";
    case "muted":
      return "var(--nacho-muted)";
    case "success":
      return "var(--nacho-success)";
    case "warning":
      return "var(--nacho-warning)";
    case "danger":
      return "var(--nacho-danger)";
    default:
      return "var(--nacho-text)";
  }
}

/**
 * @param {UiTone | undefined} tone
 * @returns {string}
 */
export function toneDot(tone) {
  return tone === "default" || tone === "muted" || tone === undefined ? "var(--nacho-muted)" : toneFg(tone);
}

/**
 * @param {UiTone | undefined} tone
 * @returns {{ fg: string, bg: string }}
 */
export function toneBadge(tone) {
  switch (tone) {
    case "accent":
      return { fg: "var(--nacho-accent)", bg: "var(--nacho-accent-soft)" };
    case "muted":
      return { fg: "var(--nacho-muted)", bg: "var(--nacho-panel)" };
    case "success":
      return { fg: "var(--nacho-success)", bg: "var(--nacho-success-bg)" };
    case "warning":
      return { fg: "var(--nacho-warning)", bg: "var(--nacho-warning-bg)" };
    case "danger":
      return { fg: "var(--nacho-danger)", bg: "var(--nacho-danger-bg)" };
    default:
      return { fg: "var(--nacho-text)", bg: "var(--nacho-card)" };
  }
}

/**
 * @param {UiTone | undefined} tone
 * @returns {{ bg: string, border: string, title: string }}
 */
export function toneCard(tone) {
  switch (tone) {
    case "accent":
      return { bg: "var(--nacho-accent-soft)", border: "transparent", title: "var(--nacho-accent)" };
    case "muted":
      return { bg: "var(--nacho-card)", border: "transparent", title: "var(--nacho-muted)" };
    case "success":
      return { bg: "var(--nacho-success-bg)", border: "transparent", title: "var(--nacho-success)" };
    case "warning":
      return { bg: "var(--nacho-warning-bg)", border: "transparent", title: "var(--nacho-warning)" };
    case "danger":
      return { bg: "var(--nacho-danger-bg)", border: "transparent", title: "var(--nacho-danger)" };
    default:
      return { bg: "var(--nacho-card)", border: "transparent", title: "var(--nacho-text)" };
  }
}
