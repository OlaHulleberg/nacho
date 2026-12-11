const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => Array.from(root.querySelectorAll(selector));
const esc = value => String(value ?? "").replace(/[&<>"]/g, c => ({
  "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;"
})[c]);
const icon = (name, size = 17) =>
  `<svg aria-hidden="true" width="${size}" height="${size}"><use href="#i-${name}"/></svg>`;
const query = $("#query");
const repo = { ...$(".repo").dataset, name: $(".repo span").textContent };
const index = JSON.parse($("#signed-index").textContent);
const signedIndex = index.signature ? index : null;
const records = new Map();
for (const item of index.plugins ?? []) {
  if (!records.has(item.id)) records.set(item.id, item);
}
const state = { category: "", saved: false, list: false, offset: 0 };
const savedKey = "nacho-store-saved:" + repo.url + ":" + repo.fp;
const themeKey = "nacho-store-theme";
const tabs = $$("#categories button");

function readPlugin(card) {
  const item = {category: "", summary: "", requires: [], provides: [], size_bytes: 0, ...records.get(card.dataset.id)};
  const plugin = {
    ...item, card, group: card.dataset.cat, title: $(".name span", card).textContent,
    type: $(".type", card).textContent, description: $(".desc", card).textContent,
    short: $(".mono", card).textContent, tile: $(".tile", card).outerHTML,
    app: $(".jump", card).getAttribute("href"), route: $(".name", card).getAttribute("href")
  };
  return withManifest(plugin);
}

const catalog = $$("#results .entry").map(readPlugin);
const byId = new Map(catalog.map(p => [p.id, p]));
const picks = [...catalog].sort((a, b) => a.card.dataset.pick - b.card.dataset.pick);
const saved = new Set();
let results = [];
let toastTimer;

function initialize() {
  let theme = "light";
  try {
    theme = localStorage.getItem(themeKey);
    const ids = JSON.parse(localStorage.getItem(savedKey) || "[]");
    if (Array.isArray(ids)) ids.filter(id => byId.has(id)).forEach(id => saved.add(id));
  } catch {}
  setTheme(theme);
  $("#pickControls").hidden = picks.length <= 3;
  $(".command").textContent = mod + " K";
  $(".command").setAttribute("aria-label", "Commands " + mod + " K");
  const small = matchMedia("(max-width:380px)");
  const hint = () => query.placeholder = small.matches ? "Search plugins…" : "Search plugins, services, or IDs…";
  small.addEventListener("change", hint);
  hint();
  query.addEventListener("input", render);
  $("select").addEventListener("change", render);
  window.addEventListener("hashchange", route);
  document.addEventListener("click", handleClick);
  document.addEventListener("keydown", handleKey);
  render();
  route();
  verifyIndex();
}

function flash(text) {
  const toast = $("#toast");
  toast.textContent = text;
  toast.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => toast.classList.remove("show"), 2400);
}

function setTheme(theme) {
  const dark = theme === "dark";
  document.documentElement.dataset.theme = dark ? "dark" : "light";
  const toggle = $("#theme");
  toggle.innerHTML = icon(dark ? "sun" : "moon", 18);
  toggle.title = "Switch to " + (dark ? "light" : "dark") + " mode";
  toggle.setAttribute("aria-label", toggle.title);
}

function changeTheme() {
  const theme = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  setTheme(theme);
  try { localStorage.setItem(themeKey, theme); } catch {}
}

function matches(p, term) {
  return term.trim().toLowerCase().split(/\s+/).every(token => {
    let fields = [p.id, p.title, p.name, p.summary, p.description, p.type, p.category,
      p.group, repo.owner, ...p.provides, ...p.requires];
    const prefix = token.split(":")[0];
    if (token.includes(":") && ["provides", "requires", "type"].includes(prefix)) {
      fields = prefix === "type" ? [p.type, p.category, p.group] : p[prefix];
      token = token.slice(prefix.length + 1);
    }
    return fields.some(field => field.toLowerCase().includes(token));
  });
}

function render() {
  const term = query.value.trim();
  results = catalog.filter(p => (!state.saved || saved.has(p.id)) &&
    (!state.category || p.group === state.category) && matches(p, term));
  const select = $("select");
  if (select.selectedIndex === 1) results.sort((a, b) => a.title.localeCompare(b.title));
  if (select.selectedIndex === 2) results.sort((a, b) => a.size_bytes - b.size_bytes);
  $(".order span").textContent = select.value;
  const grid = $("#results");
  grid.replaceChildren(...results.map(p => p.card));
  grid.hidden = !results.length;
  grid.classList.toggle("list", state.list);
  for (const tab of tabs) tab.setAttribute("aria-pressed", tab.dataset.v === state.category);
  $(".number").textContent = state.saved ? saved.size : catalog.length;
  $('[data-act="grid"]').setAttribute("aria-pressed", !state.list);
  $('[data-act="list"]').setAttribute("aria-pressed", state.list);
  $("#picks").hidden = !picks.length || !!term || state.saved || state.list || !!state.category;
  $("#clear").innerHTML = term
    ? `<button class="square small" aria-label="Clear search" data-act="clear">${icon("x")}</button>`
    : "<kbd>/</kbd>";
  updateSummary(term);
  updateBookmarks();
}

function updateSummary(term) {
  const count = results.length + (results.length === 1 ? " plugin" : " plugins");
  const label = (state.saved ? "Saved · " : "") + count + (term ? " for “" + term + "”" : "");
  $("#summary").innerHTML = term || state.saved
    ? `<span>${esc(label)}</span><button data-act="reset">Show all</button>` : "";
  $("#empty").hidden = !!results.length;
  const noneSaved = state.saved && !saved.size;
  $("#empty h3").textContent = noneSaved ? "No saved plugins yet" : "No matches";
  $("#empty p").textContent = noneSaved
    ? "Use the bookmark on any plugin to keep it here."
    : "Try a shorter query or browse all categories.";
}

function updateBookmarks() {
  const button = $('[data-act="saved"]');
  button.classList.toggle("picked", state.saved);
  button.setAttribute("aria-pressed", state.saved);
  $(".save-label").textContent = "Saved" + (saved.size ? " (" + saved.size + ")" : "");
  for (const mark of $$(".bookmark")) {
    const p = byId.get(mark.dataset.v);
    const active = saved.has(p.id);
    mark.classList.toggle("picked", active);
    mark.setAttribute("aria-pressed", active);
    mark.title = (active ? "Remove from saved" : "Save") + " " + p.title;
    mark.setAttribute("aria-label", mark.title);
  }
}

function toggleSaved(id) {
  if (saved.has(id)) saved.delete(id);
  else saved.add(id);
  try { localStorage.setItem(savedKey, JSON.stringify([...saved])); } catch {}
  if (state.saved) render();
  else updateBookmarks();
  if (!dialog.open) flash(saved.has(id) ? "Saved " + byId.get(id).title : "Removed from saved");
}

function browsePicks(step) {
  const grid = $("#pickCards");
  const width = $(".entry", grid).getBoundingClientRect().width + parseFloat(getComputedStyle(grid).gap);
  const atEdge = step > 0 ? grid.scrollLeft + grid.clientWidth >= grid.scrollWidth - 2 : grid.scrollLeft < 2;
  if (!atEdge) return grid.scrollBy({ left: width * step });
  state.offset = (state.offset + step * 3 + picks.length) % picks.length;
  const cards = picks.slice(state.offset).concat(picks.slice(0, state.offset)).slice(0, 3);
  grid.replaceChildren(...cards.map(p => p.card.cloneNode(true)));
  grid.scrollLeft = step < 0 ? grid.scrollWidth : 0;
  updateBookmarks();
}

function reset(category = "", savedOnly = false) {
  $("#editorial").hidden = true;
  $("#editorial").replaceChildren();
  $("#store").hidden = $(".hero").hidden = false;
  $('[data-act="collections"]').setAttribute("aria-pressed", false);
  state.category = category;
  state.saved = savedOnly;
  query.value = "";
  document.title = "Plugin Store · " + repo.name;
  render();
  window.scrollTo(0, 0);
}

function layout(list) {
  if ($("#store").hidden) reset();
  state.list = list;
  render();
}

function search(value) {
  if ($("#store").hidden || value !== undefined) reset();
  if (value !== undefined) {
    query.value = value;
    render();
  }
  query.focus();
  query.select();
}

const actions = {
  theme: changeTheme,
  repo: repoDetails,
  cmd: showCommands,
  help: shortcuts,
  save: toggleSaved,
  saved: () => reset("", !state.saved),
  reset: () => reset(),
  grid: () => layout(false),
  list: () => layout(true),
  previous: () => browsePicks(-1),
  next: () => browsePicks(1),
  clear: () => { query.value = ""; render(); query.focus(); },
  category: (category, tab) => {
    state.category = category;
    render();
    tab.scrollIntoView({block: "nearest", inline: "nearest"});
  },
  collections: () => showCollections(),
  group: i => showCollections(Number(i)),
  close: closeModal,
  copy: copyText,
  choose: chooseCommand,
  service: value => { closeModal(); search(value); }
};

function handleClick(event) {
  const target = event.target.closest("[data-act]");
  if (target) actions[target.dataset.act]?.(target.dataset.v, target);
}
