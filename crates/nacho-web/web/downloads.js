/**
 * @typedef {import("./types.js").UiActionReq} UiActionReq
 * @typedef {import("./state.js").LightboxEntry} LightboxEntry
 * @typedef {{ name: string, id: string, size_bytes: number, mime_type?: string }} FileInfo
 * @typedef {{ file: FileInfo, bytes_base64?: string, download_url?: string }} Download
 */

const IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/jpg", "image/webp", "image/gif"]);

/** @param {unknown} request @returns {boolean} */
function canPreview(request) {
  const file = /** @type {FileInfo | null} */ (request);
  return !!file && IMAGE_TYPES.has(file.mime_type?.toLowerCase() ?? "") &&
    Number.isSafeInteger(file.size_bytes) && file.size_bytes > 0 && file.size_bytes <= 10 * 1024 * 1024;
}

/** @param {unknown} request @param {unknown} data */
function checkedDownload(request, data) {
  const expected = /** @type {Partial<FileInfo> | null} */ (request);
  const result = /** @type {{ download?: Download } | null} */ (data);
  const file = result?.download?.file;
  const encoded = result?.download?.bytes_base64;
  if (!file || !file.id || file.id !== expected?.id || file.name !== expected.name ||
      (expected.size_bytes !== undefined && expected.size_bytes !== file.size_bytes) ||
      (expected.mime_type !== undefined && expected.mime_type !== file.mime_type) ||
      typeof file.name !== "string" || !file.name.trim() || file.name.trimStart().startsWith(".") ||
      /[\\/:\x00-\x1f\x7f]/.test(file.name) ||
      !Number.isSafeInteger(file.size_bytes) || file.size_bytes < 0 || file.size_bytes > 512 * 1024 * 1024) {
    throw new Error("Invalid download");
  }
  const remote = result?.download?.download_url;
  if (remote !== undefined) {
    if (typeof remote !== "string" || encoded !== undefined) throw new Error("Invalid download");
    const url = new URL(remote);
    if (url.protocol !== "https:" || url.username || url.password) throw new Error("Unsafe download");
    return { file, remote: url.href };
  }
  if (typeof encoded !== "string" || (!canPreview(file) && file.size_bytes > 4 * 1024 * 1024) ||
      encoded.length !== 4 * Math.ceil(file.size_bytes / 3)) throw new Error("Invalid download");
  const raw = atob(encoded);
  if (raw.length !== file.size_bytes) throw new Error("Incomplete download");
  return { file, raw, encoded };
}

/** @param {ReturnType<typeof checkedDownload>} download @returns {LightboxEntry | null} */
function preview({ file, encoded, remote }) {
  if (!canPreview(file)) return null;
  const src = remote ?? `data:${file.mime_type};base64,${encoded}`;
  return { src, name: file.name, sizeBytes: file.size_bytes };
}

/**
 * @param {HTMLImageElement} image
 * @param {UiActionReq} request
 * @param {import("./transport.js").HostTransport} transport
 */
export function loadThumbnail(image, request, transport) {
  const load = async () => {
    try {
      if (!canPreview(request.payload)) throw new Error("Not an image");
      const res = await transport.dispatchAction({ ...request, action_id: "download_file" });
      const entry = res.ok && preview(checkedDownload(request.payload, res.data));
      if (!entry) throw new Error("Image unavailable");
      if (image.isConnected) image.src = entry.src;
    } catch {
      image.classList.add("is-error");
    }
  };
  if (typeof IntersectionObserver === "undefined") {
    void load();
    return;
  }
  const observer = new IntersectionObserver(([entry]) => {
    if (!image.isConnected || entry.isIntersecting) observer.disconnect();
    if (image.isConnected && entry.isIntersecting) void load();
  }, { rootMargin: "200px" });
  observer.observe(image);
}

/**
 * @param {Document} doc
 * @param {UiActionReq} req
 * @param {unknown} data
 * @param {import("./render/index.js").RenderCtx} ctx
 */
export async function openDownload(doc, req, data, ctx) {
  const download = checkedDownload(req.payload, data);
  const entry = preview(download);
  if (entry) {
    const image = doc.createElement("img");
    image.referrerPolicy = "no-referrer";
    image.src = entry.src;
    if (await image.decode().then(() => true, () => false)) {
      ctx.openLightbox([entry], 0);
      return;
    }
  }
  save(doc, download);
}

/** @param {Document} doc @param {unknown} request @param {unknown} data */
export function saveDownload(doc, request, data) {
  save(doc, checkedDownload(request, data));
}

/** @param {Document} doc @param {ReturnType<typeof checkedDownload>} download */
function save(doc, { file, remote, raw }) {
  if (remote !== undefined) {
    clickDownload(doc, remote, file.name, true);
    return;
  }
  const bytes = Uint8Array.from(raw, (ch) => ch.charCodeAt(0));
  downloadBlob(doc, bytes, file.name);
}

/** @param {Document} doc @param {BlobPart} bytes @param {string} name */
export function downloadBlob(doc, bytes, name) {
  const url = URL.createObjectURL(new Blob([bytes], { type: "application/octet-stream" }));
  try {
    clickDownload(doc, url, name, false);
  } finally {
    setTimeout(() => URL.revokeObjectURL(url), 30000);
  }
}

/** @param {Document} doc @param {string} url @param {string} name @param {boolean} remote */
export function clickDownload(doc, url, name, remote) {
  const link = doc.createElement("a");
  link.href = url;
  link.download = name;
  if (remote) {
    link.rel = "noopener noreferrer";
    link.target = "_blank";
  }
  doc.body.appendChild(link);
  try {
    link.click();
  } finally {
    link.remove();
  }
}
