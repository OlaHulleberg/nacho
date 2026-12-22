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
    let os = "linux";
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
    if (mobile && document.body.classList.contains("home")) return;

    const platform = await detectPlatform();

    document.querySelectorAll("[data-detected-platform-chip]").forEach((el) => {
      el.textContent = `Detected: ${platform.label}`;
    });
    document.querySelectorAll("[data-detected-os-text]").forEach((el) => {
      el.textContent = `Recommended for ${platform.label}`;
    });
    document.querySelectorAll("[data-platform-card]").forEach((card) => {
      if (card.dataset.platformCard === platform.os) {
        card.classList.add("is-detected");
      }
    });

    const primaryLinks = document.querySelectorAll("[data-primary-download]");
    const primaryLabels = document.querySelectorAll("[data-primary-download-label]");
    primaryLabels.forEach((el) => {
      el.textContent = `Download for ${platform.label}`;
    });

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
      const spotlightMeta = document.querySelector("[data-spotlight-meta]");
      if (spotlightMeta) {
        spotlightMeta.textContent =
          "No prebuilt desktop release is published yet. Build from source below or check GitHub Releases.";
      }
      return;
    }

    const version = (release.tag_name || "").replace(/^desktop-/, "");
    document.querySelectorAll("[data-release-badge]").forEach((el) => {
      el.textContent = version;
    });
    document.querySelectorAll("[data-release-version-tag]").forEach((el) => {
      el.textContent = version;
    });
    document.querySelectorAll("[data-release-notes-link]").forEach((el) => {
      el.href = release.html_url || RELEASES_URL;
    });

    const slots = matchSlotAssets(release.assets);
    const primaryOrder = {
      "macos-arm64": ["macos-arm64", "macos-x64"],
      "macos-x64": ["macos-x64", "macos-arm64"],
      "linux-x64": ["linux-x64-appimage", "linux-x64-deb", "linux-x64-flatpak"],
      "linux-arm64": ["linux-arm64", "linux-x64-appimage"],
      "windows-x64": ["windows-x64"],
      "windows-arm64": ["windows-x64"],
    }[platform.key] || ["linux-x64-appimage", "macos-arm64", "windows-x64"];

    const bestAsset = primaryOrder.map((k) => slots[k]).find(Boolean) || release.assets.find((a) => isDesktopAsset(a.name));

    if (bestAsset) {
      const sizeStr = formatBytes(bestAsset.size);
      primaryLinks.forEach((a) => {
        a.href = bestAsset.browser_download_url;
        a.setAttribute("download", bestAsset.name);
      });
      document.querySelectorAll("[data-release-meta-text]").forEach((el) => {
        el.textContent = `${version} · ${bestAsset.name}${sizeStr ? ` (${sizeStr})` : ""}`;
      });
      const heading = document.querySelector("[data-spotlight-heading]");
      if (heading) heading.textContent = `Nacho ${version} for ${platform.label}`;
      const meta = document.querySelector("[data-spotlight-meta]");
      if (meta) {
        meta.textContent = `${bestAsset.name}${sizeStr ? ` · ${sizeStr}` : ""}`;
      }
    }

    Object.entries(slots).forEach(([slotKey, asset]) => {
      const link = document.querySelector(`[data-asset-slot="${slotKey}"]`);
      const meta = document.querySelector(`[data-asset-meta="${slotKey}"]`);
      if (!link) return;
      if (asset) {
        link.hidden = false;
        link.href = asset.browser_download_url;
        link.setAttribute("download", asset.name);
        if (meta) {
          const sz = formatBytes(asset.size);
          meta.textContent = `${asset.name}${sz ? ` · ${sz}` : ""}`;
        }
      } else if (link.hasAttribute("data-optional-slot")) {
        link.hidden = true;
      } else {
        link.href = release.html_url || RELEASES_URL;
        const action = link.querySelector(".dl-row-action");
        if (action) action.textContent = "Releases";
      }
    });

    const extraBox = document.querySelector("[data-extra-assets-box]");
    const extraTag = document.querySelector("[data-extra-assets-tag]");
    const extraList = document.querySelector("[data-extra-assets-list]");
    const visibleAssets = release.assets.filter(
      (a) => a.name !== "latest.json" && !a.name.endsWith(".sig")
    );
    if (extraBox && extraList && visibleAssets.length > 0) {
      extraBox.hidden = false;
      if (extraTag) extraTag.textContent = version;
      extraList.innerHTML = visibleAssets
        .map((a) => {
          const sz = formatBytes(a.size);
          return `<a class="dl-row" href="${a.browser_download_url}" download="${a.name}">
            <div><strong>${a.name}</strong><span>${sz || "Direct GitHub asset"}</span></div>
            <span class="dl-row-action">Download</span>
          </a>`;
        })
        .join("");
    }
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

  const initTocScrollSpy = () => {
    const links = Array.from(document.querySelectorAll("[data-toc-link]"));
    if (!links.length || !("IntersectionObserver" in window)) return;
    const map = new Map(links.map((l) => [l.dataset.tocLink, l]));
    const headings = Array.from(map.keys())
      .map((id) => document.getElementById(id))
      .filter(Boolean);
    if (!headings.length) return;

    const setActive = (id) => {
      links.forEach((l) => l.classList.toggle("is-active", l.dataset.tocLink === id));
    };

    const obs = new IntersectionObserver(
      (entries) => {
        const visible = entries.filter((e) => e.isIntersecting);
        if (visible.length) {
          setActive(visible[0].target.id);
        }
      },
      { rootMargin: "-80px 0px -70% 0px", threshold: 0 }
    );
    headings.forEach((h) => obs.observe(h));
    setActive(headings[0].id);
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
      if (!items.length) {
        results.innerHTML = `<div class="search-empty">No matches for "${query.replace(/</g, "&lt;")}".</div>`;
        return;
      }
      results.innerHTML = items
        .slice(0, 12)
        .map(
          (item) => `<a class="search-result" href="${item.href}">
            <div class="search-result-top">
              <span class="search-result-title">${item.heading}</span>
              <span class="search-result-doc">${item.doc}</span>
            </div>
            ${item.text ? `<div class="search-result-excerpt">${item.text}</div>` : ""}
          </a>`
        )
        .join("");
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
      modal.hidden = false;
      input.focus();
      input.select();
      runQuery();
    };

    const close = () => {
      modal.hidden = true;
    };

    document.querySelectorAll("[data-open-search]").forEach((btn) => btn.addEventListener("click", open));
    document.querySelectorAll("[data-close-search]").forEach((btn) => btn.addEventListener("click", close));
    input.addEventListener("input", runQuery);

    window.addEventListener("keydown", (e) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (modal.hidden) open();
        else close();
      } else if (e.key === "Escape" && !modal.hidden) {
        close();
      }
    });
  };

  initThemeToggle();
  initMobileNav();
  initRuntimeExample();
  initTabs();
  initCopyButtons();
  initPlayground();
  initTocScrollSpy();
  initSearch();
  wireDirectDownloads();
})();
