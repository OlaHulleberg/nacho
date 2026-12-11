const dialog = $("#modal");
const closeButton = `<button class="square" data-act="close" aria-label="Close">${icon("x", 19)}</button>`;
const verification = { text: "Ed25519 index", symbol: "repo" };
const originalTitle = () => ($("#editorial h1")?.textContent || "Plugin Store") + " · " + repo.name;

function withManifest(plugin) {
  if (plugin.provides.length || !signedIndex || repo.url !== "https://repo.nachoapp.dev") return plugin;
  const legacy = new Map([
    ["llm", ["service.llm", "service.http"]],
    ["session-log", ["service.session", "service.storage"]],
    ["nacho.providers", ["service.providers"]],
    ["nacho.plugin-repos", ["service.plugin_repos"]]
  ]).get(plugin.id);
  if (!legacy) return plugin;
  const [provided, required] = legacy;
  return { ...plugin, provides: [provided], supplemented: true,
    requires: !plugin.requires.length && required ? [required] : plugin.requires };
}

function hexBytes(hex) {
  if (!/^(?:[a-fA-F0-9]{2})+$/.test(hex)) throw new Error("Invalid hex");
  return Uint8Array.from(hex.match(/../g), pair => parseInt(pair, 16));
}

async function verifyIndex() {
  if (!signedIndex?.signature || !window.crypto?.subtle) {
    verification.text = "Ed25519 verification unavailable";
  } else {
    try {
      const {signature, ...payload} = signedIndex;
      const key = await crypto.subtle.importKey("raw", hexBytes(payload.repo.public_key), "Ed25519", false, ["verify"]);
      const bytes = new TextEncoder().encode(JSON.stringify(payload));
      const valid = await crypto.subtle.verify("Ed25519", key, hexBytes(signature), bytes);
      verification.text = valid ? "Ed25519 verified" : "Ed25519 verification failed";
      verification.symbol = valid ? "badge-check" : "shield-alert";
    } catch {
      verification.text = "Ed25519 verification unavailable";
    }
  }
  $(".repo").title = verification.text;
  $(".repo use").setAttribute("href", "#i-" + verification.symbol);
  for (const label of $$(".verification")) label.textContent = verification.text;
  if (verification.symbol === "shield-alert") flash(verification.text);
}

function popup(label, content, className = "") {
  dialog.className = className;
  dialog.setAttribute("aria-label", label);
  dialog.innerHTML = content;
  if (!dialog.open) dialog.showModal();
  dialog.scrollTop = 0;
  ($("[autofocus]", dialog) || $("button", dialog))?.focus({preventScroll: true});
}

function closeModal() {
  dialog.close();
  dialog.replaceChildren();
  if (location.hash.startsWith("#plugin/")) {
    history.replaceState(null, "", location.pathname + location.search);
    document.title = originalTitle();
  }
}

dialog.addEventListener("cancel", event => {
  event.preventDefault();
  closeModal();
});
dialog.addEventListener("click", event => {
  if (event.target !== dialog) return;
  const b = dialog.getBoundingClientRect();
  if (event.clientX < b.left || event.clientX > b.right || event.clientY < b.top || event.clientY > b.bottom) closeModal();
});

function route() {
  if (!location.hash.startsWith("#plugin/")) {
    if (dialog.open) closeModal();
    document.title = originalTitle();
    return;
  }
  let plugin;
  try { plugin = byId.get(decodeURIComponent(location.hash.slice(8))); } catch {}
  if (!plugin) {
    closeModal();
    flash("This plugin is missing from the catalog.");
    return;
  }
  detail(plugin);
}

function copyButton(value, label, text = "") {
  return `<button class="${text ? "btn" : "square small"}" data-act="copy" data-v="${esc(value)}"
    title="${esc(label)}" aria-label="${esc(label)}">${icon("copy", 15)}${esc(text)}</button>`;
}

async function copyText(value, button) {
  let copied = false;
  try {
    await navigator.clipboard.writeText(value);
    copied = true;
  } catch {
    const field = document.createElement("textarea");
    field.value = value;
    (dialog.open ? dialog : document.body).append(field);
    field.select();
    try { copied = document.execCommand("copy"); } catch {}
    field.remove();
    button?.focus();
  }
  if (!copied) {
    popup("Copy manually", `<div class="pad"><div class="row between"><h2>Copy manually</h2>${closeButton}</div>
      <textarea readonly autofocus>${esc(value)}</textarea></div>`);
    $("textarea", dialog).select();
  } else if (button?.isConnected) {
    const previous = button.innerHTML;
    button.innerHTML = icon("check", 15) + (button.classList.contains("btn") ? " Copied" : "");
    setTimeout(() => { button.innerHTML = previous; }, 1300);
  } else flash("Copied to clipboard");
}

function fact(label, value) {
  if (!value) return "";
  return `<div class="row between"><span>${esc(label)}</span><code>${esc(value)}</code>
    ${copyButton(value, "Copy " + label)}</div>`;
}

function repoDetails() {
  popup(repo.name, `<div class="pad">
    <div class="row between"><h2 class="row">${icon(verification.symbol, 22)}${esc(repo.name)}</h2>${closeButton}</div>
    <p>${repo.owner ? "Published by " + esc(repo.owner) + " · " : ""}${catalog.length} plugins</p>
    ${repo.description ? `<p class="muted">${esc(repo.description)}</p>` : ""}
    <p class="verification">${verification.text}</p>
    <p class="muted">Add this source in Plugins → Repositories in Nacho. Check the fingerprint against the one supplied by the publisher.</p>
    <div class="facts">${fact("source URL", repo.url)}${fact("fingerprint", repo.fp)}</div>
    <div class="row end"><a class="btn" href="/index.json">Signed index ${icon("arrow-up-right", 14)}</a>
    <a class="btn" href="/pubkey">Public key ${icon("arrow-up-right", 14)}</a></div>
  </div>`);
}

const hostAccess = new Map([
  ["service.storage", "Store and retrieve data on this device."],
  ["service.http", "Send network requests to external services."],
  ["service.exec", "Run code in the configured execution environment."],
  ["service.kernel_control", "Inspect the kernel and load or replace plugins."],
  ["service.fs_local", "Read and write local files."],
  ["service.shell_local", "Run local shell commands."],
  ["service.git_local", "Work with local Git repositories."],
  ["service.env", "Read environment variables."],
  ["service.browser_auth", "Open a browser to sign in."],
  ["service.timer", "Schedule timed work."],
  ["service.app_update", "Check for and install app updates."]
]);
const access = new Map([
  ...hostAccess,
  ["service.session", "Read and record conversation events."],
  ["service.providers", "Use configured model providers."],
  ["service.llm", "Send prompts to language models."],
  ["service.tools", "Use tools registered in the workspace."],
  ["service.workspace", "Read and change workspace files."],
  ["service.projects", "Access project information."],
  ["service.loop", "Run and manage agent turns."],
  ["service.codemode", "Execute code in a workspace."],
  ["service.ui", "Register views and controls in the app."],
  ["service.ui.shell", "Interact with the workspace layout."],
  ["service.runtimes", "Use registered execution targets."],
  ["service.sandboxes", "Use sandbox environments."],
  ["service.accounts", "Access connected accounts."],
  ["service.acp_remote", "Communicate with remote agents."]
]);

function accessList(p) {
  if (!p.requires.length) return '<p class="hint">No required services declared.</p>';
  return "<ul>" + p.requires.map(s => `<li>${esc(access.get(s) || "Use the " + s + " service.")}</li>`).join("") + "</ul>";
}

function dependencies(p) {
  if (!p.requires.length) return '<p class="hint">No dependencies listed.</p>';
  const rows = p.requires.map(s => {
    const providers = catalog.filter(other => other.id !== p.id && other.provides.includes(s));
    const links = providers.map(other =>
      `<a href="${other.route}">${esc(other.title)}${other.supplemented ? "*" : ""} ${icon("chevron-right", 13)}</a>`);
    const fallback = hostAccess.has(s) ? "Nacho host" : "Not in this index";
    return `<tr><td><code>${esc(s)}</code></td><td>${links.join(", ") || fallback}</td></tr>`;
  });
  const note = catalog.some(other => other.supplemented && other.provides.some(s => p.requires.includes(s)));
  return `<table><thead><tr><th>Required service</th><th>Provided by</th></tr></thead>
    <tbody>${rows.join("")}</tbody></table>${note ? '<p class="hint">* From the plugin manifest.</p>' : ""}`;
}

function security(p) {
  return `<details><summary>Security &amp; Verification</summary>
    <p class="hint verification">${verification.text}</p><div class="facts">
    ${fact("fingerprint", repo.fp)}${fact("index signature", signedIndex?.signature)}
    ${fact("artifact SHA-256", p.sha256)}</div>
    <p class="hint">Compare the downloaded file’s SHA-256 with the digest in the signed index.</p></details>`;
}

function webLink(url, text, symbol, download = false) {
  if (!/^https?:\/\//i.test(url)) return "";
  return `<a class="sourceLink" href="${esc(url)}" rel="noreferrer" ${download ? "download" : 'target="_blank"'}>
    ${text} ${icon(symbol, 15)}</a>`;
}

function pluginFacts(p) {
  const provides = p.provides.map(s =>
    `<button class="service" data-act="service" data-v="requires:${esc(s)}">${esc(s)} ${icon("search", 13)}</button>`);
  return `<section class="panel"><h3>Details</h3><div class="facts">
    ${fact("Plugin ID", p.id)}${fact("Version", p.version)}${fact("Repository", repo.name)}
    ${fact("Minimum contracts", p.min_contracts_version)}</div>
    <h3>Provides</h3><div class="services">${provides.join("") || "None listed"}</div>
    ${webLink(p.source_url, "Source code", "arrow-up-right")}</section>`;
}

function detail(p) {
  document.title = p.title + " · " + repo.name;
  const link = new URL(p.route, location.href).href;
  popup(p.title, `<div class="pad">
    <div class="row between"><div class="identity row">${p.tile}<div>
      <h2 class="detailName">${esc(p.title)}</h2><span class="type">${esc(p.type)} · ${esc(p.short)}</span>
    </div></div>${closeButton}</div>
    <p>${esc(p.description)}</p>
    <div class="row end"><a class="btn primary" data-submit autofocus href="${esc(p.app)}">Open in Nacho ${icon("arrow-up-right",16)}</a>
      ${copyButton(link, "Copy link", "Copy link")}${$(".bookmark", p.card).outerHTML}</div>
    <div class="row between origin"><span class="row">${icon(verification.symbol, 16)}${esc(repo.name)}</span>
      ${webLink(p.wasm_url, "Download .wasm", "download", true)}</div>
    <section class="panel"><h3>Access</h3>${accessList(p)}
      ${p.supplemented ? '<p class="hint">Service information includes declarations from the plugin manifest.</p>' : ""}
      <h3>Dependencies</h3>${dependencies(p)}</section>
    ${security(p)}${pluginFacts(p)}
  </div>`, "webdetail");
  updateBookmarks();
}
