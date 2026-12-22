(() => {
  const REPO = document.body.dataset.repo || "OlaHulleberg/nacho";
  const API_URL = `https://api.github.com/repos/${REPO}/releases?per_page=15`;
  const RELEASES_URL = `https://github.com/${REPO}/releases`;

  const formatBytes = (bytes) => {
    if (!bytes || bytes <= 0) return "";
    const mb = bytes / (1024 * 1024);
    return mb >= 1 ? `${mb.toFixed(1)} MB` : `${Math.round(bytes / 1024)} KB`;
  };

  const detectPlatform = async () => {
    const ua = navigator.userAgent || "";
    const plat = (navigator.platform || "").toLowerCase();
    let os = "";
    let arch = "x64";

    if (/win/i.test(plat) || /windows/i.test(ua)) {
      os = "windows";
    } else if (/mac/i.test(plat) || /macintosh|mac os x/i.test(ua)) {
      os = "macos";
    } else if (/linux|x11/i.test(plat) || /linux/i.test(ua)) {
      os = "linux";
    }

    if (/arm64|aarch64/i.test(ua)) {
      arch = "arm64";
    }

    if (navigator.userAgentData && navigator.userAgentData.getHighEntropyValues) {
      try {
        const hi = await navigator.userAgentData.getHighEntropyValues(["architecture", "platform"]);
        if (hi.platform) {
          const p = hi.platform.toLowerCase();
          if (p.includes("mac")) os = "macos";
          else if (p.includes("win")) os = "windows";
          else if (p.includes("linux")) os = "linux";
        }
        if (hi.architecture) {
          const a = hi.architecture.toLowerCase();
          if (a.includes("arm")) arch = "arm64";
          else if (a.includes("x86") || a.includes("64")) arch = "x64";
        }
      } catch (_) {}
    }

    if (os === "macos" && arch !== "arm64") {
      try {
        const canvas = document.createElement("canvas");
        const gl = canvas.getContext("webgl");
        const dbg = gl && gl.getExtension("WEBGL_debug_renderer_info");
        const renderer = dbg ? gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL) : "";
        if (/apple/i.test(renderer) && !/intel/i.test(renderer)) {
          arch = "arm64";
        }
      } catch (_) {}
    }

    const labels = {
      "macos-arm64": "macOS (Apple Silicon)",
      "macos-x64": "macOS (Intel)",
      "linux-x64": "Linux (x86_64)",
      "linux-arm64": "Linux (ARM64)",
      "windows-x64": "Windows (x64)",
      "windows-arm64": "Windows (x64)",
    };

    const key = `${os}-${arch}`;
    return { os, arch, key, label: labels[key] || "Desktop" };
  };

  const isDesktopAsset = (name) => {
    const n = name.toLowerCase();
    if (
      n.endsWith(".wasm") ||
      n.endsWith(".sig") ||
      n.endsWith(".sha256") ||
      n.endsWith(".json") ||
      n.endsWith(".app.tar.gz") ||
      n.includes("checksum")
    ) {
      return false;
    }
    return /\.(dmg|appimage|deb|flatpak|rpm|msi|exe|zip|tar\.gz|tgz|tar\.xz|pkg)$/.test(n);
  };

  const matchSlotAssets = (assets) => {
    const desktop = assets.filter((a) => isDesktopAsset(a.name));
    const pick = (predicates) => {
      for (const fn of predicates) {
        const found = desktop.find((a) => fn(a.name.toLowerCase()));
        if (found) return found;
      }
      return null;
    };

    return {
      "macos-arm64": pick([
        (n) => n.endsWith(".dmg") && (n.includes("arm64") || n.includes("aarch64")),
        (n) => n.endsWith(".dmg") && !n.includes("x86_64") && !n.includes("x64") && !n.includes("intel"),
      ]),
      "macos-x64": pick([
        (n) => n.endsWith(".dmg") && (n.includes("x86_64") || n.includes("x64") || n.includes("intel")),
      ]),
      "linux-x64-appimage": pick([
        (n) => n.endsWith(".appimage") && !n.includes("arm64") && !n.includes("aarch64"),
      ]),
      "linux-x64-deb": pick([
        (n) => n.endsWith(".deb") && !n.includes("arm64") && !n.includes("aarch64"),
      ]),
      "linux-x64-flatpak": pick([
        (n) => n.endsWith(".flatpak") && !n.includes("arm64") && !n.includes("aarch64"),
      ]),
      "linux-arm64": pick([
        (n) => n.endsWith(".appimage") && (n.includes("arm64") || n.includes("aarch64")),
      ]),
      "linux-arm64-deb": pick([
        (n) => n.endsWith(".deb") && (n.includes("arm64") || n.includes("aarch64")),
      ]),
      "windows-x64": pick([
        (n) => (n.endsWith(".exe") || n.endsWith(".msi")) && !n.includes("arm64"),
      ]),
    };
  };

  const wireDirectDownloads = async () => {
    const mobile = /android|iphone|ipad|ipod/i.test(navigator.userAgent)
      || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
    const primary = document.querySelector("[data-primary-download]");
    if (!primary || (mobile && document.body.classList.contains("home"))) return;
    const platform = mobile ? null : await detectPlatform();
    const meta = document.querySelector("[data-release-meta-text]");

    let release = null;
    try {
      const res = await fetch(API_URL, { headers: { Accept: "application/vnd.github+json" } });
      if (res.ok) {
        const list = await res.json();
        if (Array.isArray(list)) {
          const desktopReleases = list.filter((r) => {
            const tag = r.tag_name || "";
            if (
              r.draft ||
              tag.startsWith("plugins-") ||
              tag.startsWith("acp-proxy-") ||
              tag === "desktop-latest" ||
              tag === "desktop-beta"
            ) {
              return false;
            }
            return Array.isArray(r.assets) && r.assets.some((a) => isDesktopAsset(a.name));
          });
          const prefixed = desktopReleases.filter((r) => (r.tag_name || "").startsWith("desktop-v"));
          const candidates = prefixed.length > 0 ? prefixed : desktopReleases;
          release = candidates.find((r) => !r.prerelease) || candidates[0] || null;
        }
      }
    } catch (_) {}

    if (!release) {
      if (meta) meta.textContent = "Check GitHub Releases for the latest installers.";
      return;
    }

    const version = (release.tag_name || "").replace(/^desktop-/, "");
    const versionTag = document.querySelector("[data-release-version-tag]");
    if (versionTag) versionTag.textContent = version;
    const releaseLink = document.querySelector("[data-release-notes-link]");
    if (releaseLink) releaseLink.href = release.html_url || RELEASES_URL;

    const slots = matchSlotAssets(release.assets);
    const primaryOrder = {
      "macos-arm64": ["macos-arm64"],
      "macos-x64": ["macos-x64"],
      "linux-x64": ["linux-x64-appimage", "linux-x64-deb", "linux-x64-flatpak"],
      "linux-arm64": ["linux-arm64", "linux-arm64-deb"],
      "windows-x64": ["windows-x64"],
    }[platform?.key] || [];

    const bestAsset = primaryOrder.map((k) => slots[k]).find(Boolean);
    if (bestAsset) {
      primary.href = bestAsset.browser_download_url;
      primary.download = bestAsset.name;
      const label = primary.querySelector("[data-primary-download-label]");
      if (label) label.textContent = `Download for ${platform.label}`;
      if (meta) meta.textContent = [bestAsset.name, formatBytes(bestAsset.size)].filter(Boolean).join(" · ");
      document.querySelector(`[data-platform-card="${platform.os}"]`)?.classList.add("is-detected");
    }

    const extraBox = document.querySelector("[data-extra-assets-box]");
    if (!extraBox) return;
    const template = extraBox.querySelector("[data-asset-template]");
    for (const link of document.querySelectorAll("[data-asset-slot]")) {
      const asset = slots[link.dataset.assetSlot];
      if (!asset) {
        link.href = release.html_url || RELEASES_URL;
        continue;
      }
      link.hidden = false;
      link.href = asset.browser_download_url;
      link.download = asset.name;
      link.title = asset.name;
      link.querySelector(".dl-action").replaceChildren(template.content.querySelector("svg").cloneNode(true));
    }

    const list = extraBox.querySelector("[data-extra-assets-list]");
    for (const asset of release.assets) {
      if (asset.name === "latest.json" || asset.name.endsWith(".sig")) continue;
      const link = template.content.firstElementChild.cloneNode(true);
      link.href = asset.browser_download_url;
      link.download = asset.name;
      link.querySelector("strong").textContent = asset.name;
      link.querySelector("span").textContent = formatBytes(asset.size);
      list.append(link);
    }
    extraBox.querySelector("[data-extra-assets-tag]").textContent = version;
    extraBox.hidden = !list.childElementCount;
  };

  const initThemeToggle = () => {
    document.querySelectorAll("[data-toggle-theme]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const cur = document.documentElement.getAttribute("data-theme") || "dark";
        const next = cur === "dark" ? "light" : "dark";
        document.documentElement.setAttribute("data-theme", next);
        try {
          localStorage.setItem("nacho-site-theme", next);
        } catch (_) {}
      });
    });
  };

  const initMobileNav = () => {
    const btn = document.querySelector("[data-toggle-mobile-nav]");
    const nav = document.querySelector("[data-mobile-nav]");
    if (!btn || !nav) return;
    const toggle = (open) => {
      nav.hidden = !open;
      btn.setAttribute("aria-expanded", String(open));
      btn.setAttribute("aria-label", open ? "Close menu" : "Open menu");
    };
    btn.addEventListener("click", () => toggle(nav.hidden));
    nav.addEventListener("click", () => toggle(false));
  };

  const initRuntimeExample = () => {
    const example = document.querySelector("[data-runtime-example]");
    if (!example) return;
    const slider = example.querySelector("input");
    const runtime = example.querySelector("[data-runtime]");
    const savings = example.querySelector("[data-savings]");
    const update = () => {
      const hours = slider.valueAsNumber;
      const saved = slider.max - hours;
      example.style.setProperty("--runtime", `${100 * hours / slider.max}%`);
      slider.setAttribute("aria-valuetext", `${hours} hour${hours === 1 ? "" : "s"}`);
      runtime.textContent = `${hours} h`;
      savings.textContent = saved === 0
        ? "Same runtime as an always-on VM"
        : `${saved} fewer hour${saved === 1 ? "" : "s"} of runtime`;
    };
    slider.addEventListener("input", update);
    update();
    slider.hidden = false;
  };

  const initTabs = () => {
    document.querySelectorAll("[data-tabs]").forEach((root) => {
      const buttons = root.querySelectorAll("[data-tab]");
      const panels = root.querySelectorAll("[data-tab-panel]");
      buttons.forEach((btn) => {
        btn.addEventListener("click", () => {
          const target = btn.dataset.tab;
          buttons.forEach((b) => {
            const active = b.dataset.tab === target;
            b.classList.toggle("is-active", active);
            b.setAttribute("aria-selected", active ? "true" : "false");
          });
          panels.forEach((p) => {
            const active = p.dataset.tabPanel === target;
            p.hidden = !active;
            p.classList.toggle("is-active", active);
          });
        });
      });
    });
  };

  const initCopyButtons = () => {
    document.querySelectorAll("[data-copy-code]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const block = btn.closest(".code-block");
        const code = block && block.querySelector("pre code");
        if (!code) return;
        try {
          await navigator.clipboard.writeText(code.innerText);
          const span = btn.querySelector("span");
          const prev = span ? span.textContent : "";
          btn.classList.add("is-copied");
          if (span) span.textContent = "Copied";
          setTimeout(() => {
            btn.classList.remove("is-copied");
            if (span) span.textContent = prev || "Copy";
          }, 1500);
        } catch (_) {}
      });
    });
  };

  const initPlayground = () => {
    const root = document.querySelector("[data-playground]");
    if (!root) return;
    const preview = root.querySelector("[data-pg-preview]");
    const codeEl = root.querySelector("[data-pg-code]");
    const themes = {
      obsidian: { accent: "#5B76FF", bg: "#09090B", panel: "#0E0F12", surface: "#141519", border: "#22242B", radius: 10 },
      amber: { accent: "#F97316", bg: "#0C0A09", panel: "#14110F", surface: "#1C1714", border: "#2E251F", radius: 12 },
      emerald: { accent: "#10B981", bg: "#070D0B", panel: "#0C1512", surface: "#111F1A", border: "#1E332B", radius: 8 },
      rose: { accent: "#F43F5E", bg: "#0E090B", panel: "#160E12", surface: "#1F1419", border: "#332029", radius: 12 },
    };

    root.querySelectorAll("[data-pg-theme]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const key = btn.dataset.pgTheme;
        const t = themes[key];
        if (!t || !preview) return;
        root.querySelectorAll("[data-pg-theme]").forEach((b) => {
          b.classList.toggle("is-active", b === btn);
          b.setAttribute("aria-pressed", String(b === btn));
        });
        preview.style.setProperty("--pg-accent", t.accent);
        preview.style.setProperty("--pg-bg", t.bg);
        preview.style.setProperty("--pg-panel", t.panel);
        preview.style.setProperty("--pg-surface", t.surface);
        preview.style.setProperty("--pg-border", t.border);
        if (codeEl) {
          codeEl.textContent = JSON.stringify({
            tool: "ui_set_theme",
            arguments: { accent: t.accent, canvas: t.bg, radius: t.radius },
          });
        }
      });
    });

    root.querySelectorAll("[data-pg-slot]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const slot = btn.dataset.pgSlot;
        const active = !btn.classList.contains("is-active");
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-pressed", String(active));
        const target = preview && preview.querySelector(`[data-pg-target="${slot}"]`);
        if (target) target.hidden = !active;
        if (codeEl) {
          codeEl.textContent = active
            ? JSON.stringify({ tool: "ui_register_surface", arguments: { surface_id: `demo-${slot}`, slot } })
            : JSON.stringify({ tool: "ui_remove_surface", arguments: { surface_id: `demo-${slot}` } });
        }
      });
    });
  };

  const initReaderNav = () => {
    const menus = document.querySelectorAll("[data-reader-nav]");
    if (!menus.length) return;
    const compact = matchMedia("(max-width: 1080px)");
    const reset = () => menus.forEach((menu) => { menu.open = !compact.matches; });
    compact.addEventListener("change", reset);
    reset();

    menus.forEach((menu) => {
      menu.addEventListener("click", (event) => {
        if (compact.matches && event.target.closest("a")) reset();
      });
    });

    const links = Array.from(document.querySelectorAll("[data-toc-link]"));
    const headings = links.map((link) => document.getElementById(link.dataset.tocLink));
    const rail = document.querySelector(".contents");
    let active;
    const update = () => {
      const index = headings.findLastIndex((heading) => heading.getBoundingClientRect().top <= 125);
      const current = links[Math.max(index, 0)];
      if (!current || active === current) return;
      active?.removeAttribute("aria-current");
      active = current;
      active.setAttribute("aria-current", "location");
      if (!compact.matches) {
        const top = active.offsetTop;
        if (top < rail.scrollTop || top + active.offsetHeight > rail.scrollTop + rail.clientHeight) {
          rail.scrollTop = top - rail.clientHeight / 3;
        }
      }
    };
    window.addEventListener("scroll", update, { passive: true });
    update();
  };

  const initSearch = () => {
    const modal = document.querySelector("[data-search-modal]");
    const input = document.querySelector("[data-search-input]");
    const results = document.querySelector("[data-search-results]");
    if (!modal || !input || !results) return;

    let index = null;
    const loadIndex = async () => {
      if (index) return index;
      try {
        const res = await fetch("/search-index.json");
        if (res.ok) index = await res.json();
      } catch (_) {}
      return index || [];
    };

    const render = (items, query) => {
      results.replaceChildren();
      results.scrollTop = 0;
      if (!items.length) {
        const message = document.createElement("div");
        message.className = "search-empty";
        message.textContent = `No matches for “${query}”.`;
        results.append(message);
        return;
      }

      const template = modal.querySelector("template");
      for (const item of items.slice(0, 12)) {
        const link = template.content.firstElementChild.cloneNode(true);
        link.href = item.href;
        link.querySelector(".search-result-title").textContent = item.heading;
        link.querySelector(".search-result-doc").textContent = item.doc;
        link.querySelector(".search-result-excerpt").textContent = item.text.replace(/\*\*|`/g, "");
        results.append(link);
      }
    };

    const runQuery = async () => {
      const data = await loadIndex();
      const q = input.value.trim().toLowerCase();
      if (!q) {
        render(data.slice(0, 8), "");
        return;
      }
      const terms = q.split(/\s+/);
      const matched = data.filter((entry) => {
        const hay = `${entry.doc} ${entry.heading} ${entry.text}`.toLowerCase();
        return terms.every((t) => hay.includes(t));
      });
      render(matched, q);
    };

    const open = () => {
      modal.showModal();
      input.select();
      runQuery();
    };

    document.querySelectorAll("[data-open-search]").forEach((btn) => btn.addEventListener("click", open));
    modal.addEventListener("click", (event) => {
      if (event.target === modal || event.target.closest("[data-close-search], a")) modal.close();
    });
    input.addEventListener("input", runQuery);
    input.addEventListener("keydown", (event) => {
      if (event.key === "Escape") {
        event.preventDefault();
        modal.close();
        return;
      }
      const first = results.querySelector("a");
      if (event.key === "Enter") first?.click();
      if (event.key === "ArrowDown") first?.focus();
    });
    window.addEventListener("keydown", (e) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (modal.open) modal.close();
        else open();
      }
    });
  };

  initThemeToggle();
  initMobileNav();
  initRuntimeExample();
  initTabs();
  initCopyButtons();
  initPlayground();
  initReaderNav();
  initSearch();
  wireDirectDownloads();
})();
