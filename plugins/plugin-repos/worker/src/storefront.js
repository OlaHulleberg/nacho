(() => {
  const search = document.getElementById("store-search");
  const pills = Array.from(document.querySelectorAll(".cat-pill"));
  const cards = Array.from(document.querySelectorAll(".card"));
  const empty = document.getElementById("store-empty");
  const countEl = document.getElementById("results-count");
  const copyBtn = document.getElementById("copy-repo-url");
  const modal = document.getElementById("plugin-modal");
  const modalClose = document.getElementById("modal-close");

  let activeCat = "all";

  function applyFilter() {
    const q = (search ? search.value : "").trim().toLowerCase();
    let shown = 0;
    for (const card of cards) {
      const cat = card.dataset.cat || "other";
      const hay = card.dataset.search || "";
      const okCat = activeCat === "all" || cat === activeCat;
      const okQ = !q || hay.includes(q);
      const visible = okCat && okQ;
      card.style.display = visible ? "" : "none";
      if (visible) shown += 1;
    }
    if (empty) empty.style.display = shown === 0 ? "block" : "none";
    if (countEl) countEl.textContent = `${shown} plugin${shown === 1 ? "" : "s"}`;
  }

  for (const pill of pills) {
    pill.addEventListener("click", () => {
      activeCat = pill.dataset.cat || "all";
      for (const p of pills) p.classList.toggle("active", p === pill);
      applyFilter();
    });
  }

  if (search) {
    search.addEventListener("input", applyFilter);
    document.addEventListener("keydown", (ev) => {
      if (ev.key === "/" && document.activeElement !== search && !ev.metaKey && !ev.ctrlKey) {
        ev.preventDefault();
        search.focus();
      } else if (ev.key === "Escape") {
        if (modal && modal.classList.contains("open")) {
          modal.classList.remove("open");
        } else if (document.activeElement === search) {
          search.value = "";
          search.blur();
          applyFilter();
        }
      }
    });
  }

  if (copyBtn) {
    copyBtn.addEventListener("click", async () => {
      const url = copyBtn.dataset.url || window.location.origin;
      try {
        await navigator.clipboard.writeText(url);
        const orig = copyBtn.dataset.label || "Copy Repo URL";
        copyBtn.querySelector("span").textContent = "Copied!";
        setTimeout(() => {
          copyBtn.querySelector("span").textContent = orig;
        }, 1600);
      } catch (_) {}
    });
  }

  function openDetails(el) {
    if (!modal) return;
    document.getElementById("m-name").textContent = el.dataset.name || "";
    document.getElementById("m-id").textContent = el.dataset.id || "";
    document.getElementById("m-ver").textContent = `v${el.dataset.version || ""}`;
    document.getElementById("m-size").textContent = `${el.dataset.kb || "0"} KB`;
    document.getElementById("m-sha").textContent = el.dataset.sha || "";
    document.getElementById("m-provides").textContent = el.dataset.provides || "None";
    document.getElementById("m-requires").textContent = el.dataset.requires || "None";
    document.getElementById("m-desc").textContent = el.dataset.desc || "";
    const dl = document.getElementById("m-download");
    if (dl) dl.href = el.dataset.wasm || "#";
    const src = document.getElementById("m-source");
    if (src) {
      if (el.dataset.source) {
        src.href = el.dataset.source;
        src.style.display = "";
      } else {
        src.style.display = "none";
      }
    }
    modal.classList.add("open");
  }

  for (const btn of document.querySelectorAll("[data-open-details]")) {
    btn.addEventListener("click", () => {
      const targetId = btn.dataset.openDetails;
      const card = cards.find((c) => c.dataset.id === targetId);
      if (card) openDetails(card);
    });
  }

  if (modalClose && modal) {
    modalClose.addEventListener("click", () => modal.classList.remove("open"));
    modal.addEventListener("click", (ev) => {
      if (ev.target === modal) modal.classList.remove("open");
    });
  }
})();
