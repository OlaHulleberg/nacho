const guides = [
  {
    title: "The local stack",
    summary: "Run models, edit files, and execute code on your own machine.",
    guide: "Start Ollama and pull a model. Choose the model and select “This machine” in your thread. Add tools so the agent can work with your files.",
    steps: [["nacho.provider.ollama", "Choose a local model"], ["nacho.runtime.local", "Run threads on this machine"],
      ["nacho.tools.core", "Work with project files"], ["nacho.codemode", "Execute code"]]
  },
  {
    title: "Better together",
    summary: "Give agents a shared board and split a big job across threads.",
    guide: "Give each agent a thread and assign tasks on a shared board. Review the changes together in GitHub.",
    steps: [["nacho.orchestration", "Delegate the work"], ["nacho.swarm", "Track shared tasks"],
      ["nacho.github", "Bring changes back to GitHub"]]
  },
  {
    title: "After hours",
    summary: "Make a quieter workspace for late nights, long reads, and careful reviews.",
    guide: "Choose the dark palette, keep your thread in the center, and open the workbench only when you need to review a change.",
    steps: [["nacho.ui.theme-obsidian", "Set the tone"], ["nacho.ui.conversation", "Center the conversation"],
      ["nacho.ui.workbench", "Review each change"], ["nacho.ui.sidebar", "Keep threads nearby"]]
  }
];

function collections() {
  const groups = guides.map((g, scene) => ({...g, scene})).filter(g => g.steps.every(([id]) => byId.has(id)));
  if (groups.length) return groups;
  return tabs.slice(1).map((tab, i) => {
    const title = tab.textContent;
    const steps = catalog.filter(p => p.group === tab.dataset.v).map(p => [p.id, p.title]);
    const summary = steps.map(([, name]) => name).join(" · ");
    return { title, scene: i % 3, summary, guide: summary, steps };
  });
}

const groups = collections();
const art = scene => `<div class="landscape scene-${scene}" aria-hidden="true"></div>`;

function gallery() {
  if (!groups.length) return "<h1>Collections</h1><p>This repository has no plugins yet.</p>";
  return `<h1>Collections</h1><div class="gallery">${groups.map((group, i) => `
    <article class="feature">${art(group.scene)}<div class="featureBody">
      <div class="row between"><span>${group.steps.length} plugins</span>${icon("arrow-right", 18)}</div>
      <h2><button data-act="group" data-v="${i}">${esc(group.title)}</button></h2>
      <p>${esc(group.summary)}</p>
    </div></article>`).join("")}</div>`;
}

function collection(group) {
  return `<div class="guide"><div>
    <span class="row">${icon("layers", 16)} Collection · ${group.steps.length} plugins</span>
    <h1>${esc(group.title)}</h1><p>${esc(group.guide)}</p></div>${art(group.scene)}</div>
    <div class="cardGrid roles" role="list">${group.steps.map(([id, prompt], i) => `
      <section class="role" role="listitem">
        <h2 class="row"><span class="mono">${String(i + 1).padStart(2, "0")}</span>${esc(prompt)}</h2>
        ${byId.get(id).card.outerHTML}
      </section>`).join("")}</div>`;
}

function showCollections(i) {
  const group = groups[i];
  state.saved = false;
  $(".hero").hidden = $("#store").hidden = true;
  const page = $("#editorial");
  page.hidden = false;
  $('[data-act="collections"]').setAttribute("aria-pressed", true);
  page.innerHTML = `<nav class="trail row" aria-label="Breadcrumb">
    <button data-act="reset">${icon("arrow-left", 15)} Plugin Store</button>${icon("chevron-right", 14)}
    ${group ? `<button data-act="collections">Collections</button>${icon("chevron-right", 14)}
      <span>${esc(group.title)}</span>` : "<span>Collections</span>"}</nav>
    ${group ? collection(group) : gallery()}`;
  document.title = (group?.title || "Collections") + " · " + repo.name;
  updateBookmarks();
  window.scrollTo(0, 0);
  const title = $("h1", page);
  title.tabIndex = -1;
  title.focus({ preventScroll: true });
}
