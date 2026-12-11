const mod = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl";
let commands = [];
let selected = 0;

function shortcuts() {
  const rows = [
    ["Find a plugin", "/"], ["Open commands", mod + " K"], ["Move through results", "↑ ↓ ← →"],
    ["Inspect a plugin", "Enter"], ["Open in Nacho", mod + " Enter"], ["Switch grid and list", "V"],
    ["Show saved plugins", "S"], ["Keyboard shortcuts", "?"], ["Close or clear", "Esc"]
  ];
  popup("Shortcuts", `<div class="pad"><div class="row between"><h2>Keyboard shortcuts</h2>${closeButton}</div>
    ${rows.map(([text, key]) => `<div class="shortcut row between">${text}<kbd>${key}</kbd></div>`).join("")}
    <p class="muted">Filter with <code>type:tools</code>, <code>requires:http</code>, or <code>provides:llm</code>.</p></div>`);
}

function choices() {
  return [
    ["Search plugins", icon("search"), () => search(), "/"],
    ["Browse collections", icon("layers"), () => showCollections()],
    ...groups.map((g, i) => [g.title, icon("layers"), () => showCollections(i)]),
    ["View saved plugins", icon("bookmark"), () => reset("", true), "S"],
    ["Switch to " + (state.list ? "grid" : "list") + " view", icon("list"), () => layout(!state.list), "V"],
    ["Inspect repository", icon("shield-check"), repoDetails],
    ["Copy repository URL", icon("copy"), () => copyText(repo.url)],
    ["Switch theme", icon("moon"), changeTheme],
    ["Keyboard shortcuts", icon("keyboard"), shortcuts, "?"],
    ...tabs.map(tab => ["Browse " + tab.childNodes[1].textContent, $("svg", tab).outerHTML, () => reset(tab.dataset.v)])
  ];
}

function showCommands() {
  popup("Commands", `<div class="cmdSearch row">${icon("search", 20)}
    <input autofocus id="cmdquery" placeholder="Find a plugin or run a command…" aria-label="Search commands"
      aria-controls="options" role="combobox" aria-expanded="true"><kbd>Esc</kbd></div>
    <div id="options" role="listbox" aria-label="Commands"></div>
    <div class="cmdfoot row"><kbd>↑ ↓</kbd> Navigate <kbd>↵</kbd> Select</div>`, "launcher");
  const input = $("#cmdquery");
  input.oninput = () => {
    const term = input.value.trim().toLowerCase();
    const open = term.startsWith("open ");
    const plugins = catalog.filter(p => matches(p, open ? term.slice(5) : term));
    commands = [
      ...choices().filter(([text]) => term.split(/\s+/).every(s => text.toLowerCase().includes(s))),
      ...plugins.map(p => [(open ? "Open in Nacho · " : "") + p.title, p.tile,
        () => location.href = open ? p.app : p.route, p.type])
    ];
    $("#options").innerHTML = commands.map(([text, mark, , key], i) =>
      `<button tabindex="-1" role="option" id="opt${i}" class="cmdopt" data-act="choose" data-v="${i}">
        ${mark}${esc(text)}<span>${esc(key)}</span></button>`).join("") ||
      '<p class="pad muted">No matching plugins or commands.</p>';
    selected = 0;
    moveCommand(0);
  };
  input.oninput();
}

function moveCommand(delta) {
  if (!commands.length) return $("#cmdquery").removeAttribute("aria-activedescendant");
  selected = (selected + delta + commands.length) % commands.length;
  $$(".cmdopt").forEach((option, i) => option.setAttribute("aria-selected", i === selected));
  $("#cmdquery").setAttribute("aria-activedescendant", "opt" + selected);
  $("#opt" + selected).scrollIntoView({block: "nearest"});
}

function chooseCommand(i) {
  if (!commands[i]) return;
  closeModal();
  commands[i][2]();
}

function modalKey(event, key, meta) {
  if ($("#cmdquery") && ["ArrowDown", "ArrowUp", "Enter"].includes(key)) {
    event.preventDefault();
    if (key === "Enter") chooseCommand(selected);
    else moveCommand(key === "ArrowDown" ? 1 : -1);
  } else if (meta && key === "Enter") {
    event.preventDefault();
    $("[data-submit]", dialog)?.click();
  }
}

function resultKey(event, key, meta) {
  const target = event.target;
  const card = target.closest(".entry");
  if (key === "Enter" && (meta || target === query || target === document.body)) {
    const choice = card || results[0]?.card;
    if (!choice) return;
    event.preventDefault();
    $(meta ? ".jump" : ".name", choice).click();
    return;
  }
  if (!(target === query || target === document.body || card?.closest("#results"))) return;
  if (target === query && ["ArrowLeft", "ArrowRight"].includes(key)) return;
  const cols = getComputedStyle($("#results")).gridTemplateColumns.split(" ").length;
  const step = {ArrowUp: -cols, ArrowDown: cols, ArrowLeft: -1, ArrowRight: 1}[key];
  if (!step || !results.length) return;
  event.preventDefault();
  const current = results.findIndex(p => p.card === card);
  const last = results.length - 1;
  const next = current < 0 ? (step < 0 ? last : 0) : Math.max(0, Math.min(last, current + step));
  $(".name", results[next].card).focus({preventScroll: true});
  results[next].card.scrollIntoView({block: "nearest"});
}

function handleKey(event) {
  if (event.isComposing || event.defaultPrevented || event.altKey) return;
  const key = event.key;
  const meta = event.ctrlKey || event.metaKey;
  if (meta && key.toLowerCase() === "k") {
    event.preventDefault();
    if (dialog.open) closeModal();
    else showCommands();
    return;
  }
  if (dialog.open) return modalKey(event, key, meta);
  if (!event.target.matches("input,textarea,select") && !meta) {
    const action = {"/": () => search(), "?": shortcuts, s: actions.saved, v: () => layout(!state.list)}[key.toLowerCase()];
    if (action) {
      event.preventDefault();
      action();
      return;
    }
  }
  if (key === "Escape") {
    if ($("#store").hidden) return $(".guide") ? showCollections() : reset();
    if (query.value) return actions.clear();
    document.activeElement.blur();
  }
  if (!$("#store").hidden && event.target.tagName !== "SELECT") resultKey(event, key, meta);
}
