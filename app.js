/* ETGold Website Interactive Behaviour
 * - Auto-detects visitor OS/architecture to highlight the matching platform download
 * - Resolves GitHub Pages owner/repo dynamically & enriches links from latest release API (with silent static fallback)
 * - Interactive visual preset switcher (Enhanced / Ultra / Classic)
 * - 9-crate workspace architecture inspector
 * - Platform installation tabs & clipboard copy
 * - Authentic W:ET drop-down developer console (~)
 */
(function () {
  "use strict";

  const DEFAULT_OWNER = "krazyjakee";
  const DEFAULT_REPO = "etgold";
  const DEFAULT_VERSION = "v0.1.0";

  // Resolve repository slug when hosted on <owner>.github.io/<repo>/
  function resolveRepoSlug() {
    const host = window.location.hostname || "";
    const pathParts = (window.location.pathname || "/").split("/").filter(Boolean);
    if (host.endsWith(".github.io")) {
      const owner = host.slice(0, -".github.io".length);
      const repo = pathParts[0] || DEFAULT_REPO;
      if (owner && repo) {
        return { owner, repo };
      }
    }
    return { owner: DEFAULT_OWNER, repo: DEFAULT_REPO };
  }

  const { owner, repo } = resolveRepoSlug();
  const repoBaseUrl = `https://github.com/${owner}/${repo}`;
  const latestDownloadBase = `${repoBaseUrl}/releases/latest/download`;

  // Update repo links if running on a fork's GitHub Pages
  function syncRepoLinks() {
    const map = {
      "repo-nav-link": repoBaseUrl,
      "all-releases-link": `${repoBaseUrl}/releases`,
      "doc-quickstart": `${repoBaseUrl}/blob/main/docs/QUICKSTART.md`,
      "doc-signing": `${repoBaseUrl}/blob/main/docs/release-signing.md`,
      "doc-changelog": `${repoBaseUrl}/blob/main/CHANGELOG.md`,
      "footer-repo": repoBaseUrl,
      "footer-issues": `${repoBaseUrl}/issues`,
      "footer-license": `${repoBaseUrl}/blob/main/LICENSE`,
    };
    Object.entries(map).forEach(([id, href]) => {
      const el = document.getElementById(id);
      if (el) el.href = href;
    });
    document.querySelectorAll("[data-asset]").forEach((el) => {
      const asset = el.getAttribute("data-asset");
      if (asset) {
        el.href = `${latestDownloadBase}/${asset}`;
      }
    });
  }

  // Format bytes to human-readable MB
  function formatSize(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return "";
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  // Opportunistically fetch latest GitHub Release metadata (graceful silent fallback)
  async function hydrateLatestRelease() {
    if (window.location.protocol === "file:") return;
    try {
      const res = await fetch(`https://api.github.com/repos/${owner}/${repo}/releases/latest`, {
        headers: { Accept: "application/vnd.github+json" },
      });
      if (!res.ok) return;
      const release = await res.json();
      if (!release || !release.tag_name) return;

      const versionTag = release.tag_name;
      const pill = document.getElementById("release-version-pill");
      const deckVer = document.getElementById("deck-version");
      if (pill) pill.textContent = versionTag;
      if (deckVer) deckVer.textContent = versionTag;

      if (Array.isArray(release.assets) && release.assets.length > 0) {
        const byName = new Map();
        release.assets.forEach((a) => byName.set(a.name, a));

        document.querySelectorAll("[data-asset]").forEach((el) => {
          const name = el.getAttribute("data-asset");
          const match = byName.get(name);
          if (!match) return;
          if (match.browser_download_url) {
            el.href = match.browser_download_url;
          }
          const sizeStr = formatSize(match.size);
          const archBadge = el.querySelector(".dl-btn-arch");
          if (sizeStr && archBadge && !archBadge.textContent.includes("MB") && !archBadge.textContent.includes("KB")) {
            archBadge.textContent = `${archBadge.textContent} · ${sizeStr}`;
          }
        });
      }
    } catch (_) {
      // Static fallback URLs remain active with zero user-facing errors.
    }
  }

  // Detect visitor OS & architecture to highlight the recommended platform card
  function detectPlatform() {
    const ua = (navigator.userAgent || "").toLowerCase();
    const plat = ((navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || "").toLowerCase();

    let os = null;
    if (plat.includes("win") || ua.includes("windows")) {
      os = "windows";
    } else if (plat.includes("mac") || ua.includes("mac os") || ua.includes("macintosh")) {
      os = "macos";
    } else if (plat.includes("linux") || ua.includes("linux") || ua.includes("x11")) {
      os = "linux";
    }

    let arch = "x86_64";
    if (ua.includes("arm64") || ua.includes("aarch64")) {
      arch = "arm64";
    } else if (os === "macos") {
      // Modern macOS browsers report Intel in UA even on Apple Silicon; Apple Silicon is primary recommendation.
      arch = "arm64";
    }

    return { os, arch };
  }

  function applyPlatformHighlight() {
    const { os, arch } = detectPlatform();
    if (!os) return;

    const labels = {
      windows: "DETECTED: WINDOWS (x86_64)",
      macos: arch === "arm64" ? "DETECTED: MACOS (APPLE SILICON / INTEL)" : "DETECTED: MACOS (INTEL)",
      linux: arch === "arm64" ? "DETECTED: LINUX (ARM64)" : "DETECTED: LINUX (x86_64)",
    };

    const statusEl = document.getElementById("detected-os-label");
    if (statusEl && labels[os]) {
      statusEl.textContent = labels[os];
    }

    const card = document.querySelector(`.platform-card[data-platform="${os}"]`);
    if (card) {
      card.classList.add("detected");
      const badge = card.querySelector(".detected-badge");
      if (badge) badge.hidden = false;

      // On Linux ARM64, promote the ARM64 button to primary
      if (os === "linux" && arch === "arm64") {
        const primary = card.querySelector('[data-arch="x86_64"]');
        const armBtn = card.querySelector('[data-arch="arm64"]');
        if (primary && armBtn) {
          primary.classList.replace("dl-btn-primary", "dl-btn-secondary");
          armBtn.classList.replace("dl-btn-secondary", "dl-btn-primary");
          armBtn.parentNode.insertBefore(armBtn, primary);
        }
      }
    }

    // Sync the install guide tab to match the detected OS
    activateInstallTab(os);
  }

  // =========================================================================
  // Visual Presets Switcher
  // =========================================================================
  const PRESETS = {
    enhanced: {
      cvar: "r_visualPreset enhanced",
      badge: "DEFAULT",
      badgeClass: "badge badge-adopt",
      title: "Enhanced — Balanced Modern Fidelity",
      desc: "Preserves the warmth and bounce of original baked BSP lightmaps while layering real-time directional sun shadows, dynamic combat point lights, material-aware PBR surface response, subtle SSAO, and GPU-accelerated particles—without obscuring player silhouettes.",
      fps: "≥ 144 FPS (1080p)",
      p99: "< 7.0 ms",
      lighting: "Baked Lightmaps + CSM Sun + Combat Lights",
      vfx: "SSAO, Subtle HDR Bloom, bevy_hanabi VFX",
      vpFps: "≥ 144 FPS // P99 < 7.0 ms",
      vpPipe: "HYBRID PBR + LIGHTMAP + CSM + GPU VFX",
    },
    ultra: {
      cvar: "r_visualPreset ultra",
      badge: "MAXIMUM FIDELITY",
      badgeClass: "badge badge-info",
      title: "Ultra — Maximum Atmosphere & Detail",
      desc: "Pushes cascaded shadow resolution, SSAO depth, volumetric sun accents, dynamic combat lighting, reflective water shaders, persistent scorch/bullet decals, and GPU particle density to maximum for modern GPUs.",
      fps: "High Refresh (Modern GPU)",
      p99: "Pooled Light & Particle Budgets",
      lighting: "High-Res CSM + Full PBR Normals + Dynamic Lights",
      vfx: "High SSAO, HDR Tonemapping/Bloom, Max GPU Particles",
      vpFps: "MAX DETAIL // POOLED GPU BUDGET",
      vpPipe: "ULTRA CSM + FULL PBR + HDR BLOOM + MAX VFX",
    },
    classic: {
      cvar: "r_visualPreset classic",
      badge: "ESPORTS / COMPETITIVE",
      badgeClass: "badge badge-warn",
      title: "Classic / Competitive — Pure Readability",
      desc: "Disables bloom, SSAO, extra dynamic shadows, and heavy post-processing with one click. Delivers crisp, high-contrast enemy silhouettes and maximum locked frame rates faithful to classic competitive W:ET configs.",
      fps: "≥ 250 FPS (1080p)",
      p99: "< 4.5 ms",
      lighting: "Classic Baked BSP Lightmaps (Zero Post Noise)",
      vfx: "Clean Competitive Silhouettes & Minimal Overdraw",
      vpFps: "≥ 250 FPS // P99 < 4.5 ms",
      vpPipe: "CLASSIC BSP LIGHTMAP // ZERO POST-PROCESSING",
    },
  };

  function setPreset(mode) {
    const data = PRESETS[mode];
    if (!data) return false;

    const vp = document.getElementById("preset-viewport");
    if (vp) vp.setAttribute("data-mode", mode);

    const setText = (id, val) => {
      const el = document.getElementById(id);
      if (el) el.textContent = val;
    };

    setText("vp-preset-tag", data.cvar);
    setText("vp-fps-tag", data.vpFps);
    setText("vp-pipeline-tag", data.vpPipe);
    setText("preset-cvar", data.cvar);
    setText("preset-title", data.title);
    setText("preset-desc", data.desc);
    setText("spec-fps", data.fps);
    setText("spec-p99", data.p99);
    setText("spec-lighting", data.lighting);
    setText("spec-vfx", data.vfx);

    const badge = document.getElementById("preset-badge");
    if (badge) {
      badge.textContent = data.badge;
      badge.className = data.badgeClass;
    }

    document.querySelectorAll("[data-preset]").forEach((btn) => {
      const active = btn.getAttribute("data-preset") === mode;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", String(active));
    });

    return true;
  }

  document.querySelectorAll("[data-preset]").forEach((btn) => {
    btn.addEventListener("click", () => setPreset(btn.getAttribute("data-preset")));
  });

  // =========================================================================
  // 9-Crate Architecture Inspector
  // =========================================================================
  const CRATES = {
    "etgold-client": {
      dep: "DEPENDS ON BEVY",
      depClass: "badge badge-warn",
      desc: "Bevy 0.20 application shell: single Z-up → Y-up coordinate bridge, IBSP/model mesh builders, Q3 shader-to-WGSL hybrid PBR material pipeline, PVS culling, bevy_hanabi GPU VFX, bevy_seedling spatial audio, ET:Legacy-styled UI, drop-down console, and raw mouse + controller input.",
    },
    "etgold-cgame": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Client-side game logic for etmain and ET:Legacy behind a clean ClientEngineApi trait boundary: configstring decoding, snapshot interpolation, client-side prediction smoothing, entity event dispatch, weapon state machines, bone posing, and HUD/limbo/command-map view-models.",
    },
    "etgold-net": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Protocol 84 UDP transport (socket2), OOB server browser & challenge/connect handshake, Netchan fragmentation and XOR scrambling, bit-exact adaptive Huffman bitstream (msg.c), delta-compressed entityState_t / playerState_t snapshots, and ET:Legacy protocol extensions.",
    },
    "etgold-physics": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Exact BSP ClipMap (CM_BoxTrace, CM_TransformedBoxTrace, CM_PointContents, dynamic brush-model movers) and exact Rust port of bg_pmove (ground/air/water/ladder, strafe-jumping, step-slide, SnapVector, pmove_fixed, crouch/prone, stamina) in native Z-up Quake units.",
    },
    "etgold-bsp": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Wolfenstein: Enemy Territory IBSP v47 parser: entity lumps, planes, BSP nodes/leaves, brushes, inline brush models (*0, *1...), polygon/mesh/billboard faces, quadratic 3×3 Bezier patch tessellation, lightmaps, lightgrid, and PVS cluster visibility.",
    },
    "etgold-models": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Parsers and runtime evaluators for .md3 vertex morph meshes & tags, .mds skeletal models, .mdm/.mdx ET split mesh + skeleton animations, .tag attachments, .skin overrides, and character animation configs.",
    },
    "etgold-shader": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Zero-copy winnow parser and semantic Material IR for Quake 3 / W:ET .shader scripts: surfaceparm flags, cull, skyParms, fogParms, deformVertexes, multi-stage map/clampMap/animMap/$lightmap, blendFunc, rgbGen, alphaGen, tcGen, and tcMod.",
    },
    "etgold-vfs": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Layered virtual filesystem over fs_game and etmain directories + .pk3 (ZIP) archives in exact reverse-alphabetical precedence; case-insensitive lookup; sv_pure 1 MD4/CRC32 pak checksums; and path-sanitized HTTP/HTTPS .pk3 autodownloads.",
    },
    "etgold-cvar": {
      dep: "PURE RUST // NO BEVY",
      depClass: "badge badge-adopt",
      desc: "Typed cvars with id Tech 3 flags (ARCHIVE, USERINFO, SERVERINFO, CHEAT, LATCH, ROM), Quake InfoStrings (\\key\\val), console command tokenizer, etconfig.cfg parser/writer, and canonical ^0–^z Quake color code spans.",
    },
  };

  document.querySelectorAll("[data-crate]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const name = btn.getAttribute("data-crate");
      const info = CRATES[name];
      if (!info) return;
      document.querySelectorAll("[data-crate]").forEach((b) => b.classList.toggle("active", b === btn));
      const nameEl = document.getElementById("inspector-name");
      const depEl = document.getElementById("inspector-dep");
      const descEl = document.getElementById("inspector-desc");
      if (nameEl) nameEl.textContent = name;
      if (depEl) {
        depEl.textContent = info.dep;
        depEl.className = info.depClass;
      }
      if (descEl) descEl.textContent = info.desc;
    });
  });

  // =========================================================================
  // Platform Install Tabs & Copy Buttons
  // =========================================================================
  function activateInstallTab(target) {
    const valid = document.querySelector(`[data-install-panel="${target}"]`);
    if (!valid) return;
    document.querySelectorAll("[data-install]").forEach((btn) => {
      const active = btn.getAttribute("data-install") === target;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", String(active));
    });
    document.querySelectorAll("[data-install-panel]").forEach((panel) => {
      panel.classList.toggle("active", panel.getAttribute("data-install-panel") === target);
    });
  }

  document.querySelectorAll("[data-install]").forEach((btn) => {
    btn.addEventListener("click", () => activateInstallTab(btn.getAttribute("data-install")));
  });

  document.querySelectorAll(".copy-btn").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const text = btn.getAttribute("data-copy") || "";
      try {
        await navigator.clipboard.writeText(text);
        const orig = btn.textContent;
        btn.textContent = "Copied";
        setTimeout(() => {
          btn.textContent = orig;
        }, 1600);
      } catch (_) {
        btn.textContent = "Select & Copy";
      }
    });
  });

  // =========================================================================
  // Mobile Navigation Drawer
  // =========================================================================
  const menuToggle = document.getElementById("menu-toggle");
  const topnav = document.getElementById("topnav");
  if (menuToggle && topnav) {
    menuToggle.addEventListener("click", () => {
      const open = topnav.classList.toggle("open");
      menuToggle.setAttribute("aria-expanded", String(open));
    });
    topnav.querySelectorAll("a").forEach((link) => {
      link.addEventListener("click", () => {
        topnav.classList.remove("open");
        menuToggle.setAttribute("aria-expanded", "false");
      });
    });
  }

  // =========================================================================
  // Interactive W:ET Drop-Down Console (~)
  // =========================================================================
  const consoleEl = document.getElementById("et-console");
  const consoleToggle = document.getElementById("console-toggle");
  const consoleClose = document.getElementById("console-close");
  const consoleForm = document.getElementById("console-form");
  const consoleInput = document.getElementById("console-input");
  const consoleLog = document.getElementById("console-log");
  const history = [];
  let historyIdx = -1;

  function setConsoleOpen(open) {
    if (!consoleEl) return;
    consoleEl.classList.toggle("open", open);
    consoleEl.setAttribute("aria-hidden", String(!open));
    if (consoleToggle) consoleToggle.setAttribute("aria-expanded", String(open));
    if (open && consoleInput) {
      setTimeout(() => consoleInput.focus(), 40);
    }
  }

  function appendConsoleLine(html) {
    if (!consoleLog) return;
    const div = document.createElement("div");
    div.innerHTML = html;
    consoleLog.appendChild(div);
    consoleLog.scrollTop = consoleLog.scrollHeight;
  }

  function escapeHtml(str) {
    return str
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function runCommand(raw) {
    const trimmed = raw.trim();
    if (!trimmed) return;
    history.unshift(trimmed);
    historyIdx = -1;
    appendConsoleLine(`<span class="q3">]</span> ${escapeHtml(trimmed)}`);

    const normalized = trimmed.replace(/^\/+/, "");
    const parts = normalized.split(/\s+/);
    const cmd = parts[0].toLowerCase();
    const arg = (parts[1] || "").toLowerCase();

    if (cmd === "help") {
      appendConsoleLine('<span class="q3">Commands:</span> <span class="q7">download</span>, <span class="q7">r_visualPreset &lt;enhanced|ultra|classic&gt;</span>, <span class="q7">versionInfo</span>, <span class="q7">status</span>, <span class="q7">manual</span>, <span class="q7">clear</span>');
    } else if (cmd === "clear") {
      if (consoleLog) consoleLog.innerHTML = "";
    } else if (cmd === "download" || cmd === "downloads") {
      appendConsoleLine('<span class="q2">Jumping to per-platform download deck...</span>');
      setConsoleOpen(false);
      document.getElementById("downloads")?.scrollIntoView({ behavior: "smooth" });
    } else if (cmd === "manual") {
      appendConsoleLine('<span class="q2">Opening ETGold Tactical Field Manual (manual.html)...</span>');
      window.location.href = "manual.html";
    } else if (cmd === "versioninfo" || cmd === "version") {
      const ver = document.getElementById("release-version-pill")?.textContent || DEFAULT_VERSION;
      appendConsoleLine(`<span class="q3">ETGold</span> ${escapeHtml(ver)} — Rust Edition 2024 // Bevy 0.20.1 // Protocol 84 (ET:Legacy &amp; etmain)`);
      appendConsoleLine(`Repo: <span class="q4">${escapeHtml(repoBaseUrl)}</span> | License: <span class="q2">GPL-3.0-or-later</span>`);
    } else if (cmd === "status") {
      const { os, arch } = detectPlatform();
      const mode = document.getElementById("preset-viewport")?.getAttribute("data-mode") || "enhanced";
      appendConsoleLine(`Detected OS: <span class="q3">${escapeHtml(os || "unknown")}</span> (${escapeHtml(arch)}) | Active Preset: <span class="q2">${escapeHtml(mode)}</span> | sv_pure: <span class="q2">1</span>`);
    } else if (cmd === "r_visualpreset" || cmd === "presets" || cmd === "preset") {
      if (PRESETS[arg]) {
        setPreset(arg);
        appendConsoleLine(`<span class="q2">r_visualPreset</span> set to <span class="q3">${escapeHtml(arg)}</span>`);
        document.getElementById("presets")?.scrollIntoView({ behavior: "smooth" });
      } else {
        appendConsoleLine('Usage: <span class="q3">r_visualPreset</span> <span class="q7">enhanced | ultra | classic</span>');
      }
    } else {
      appendConsoleLine(`<span class="q1">Unknown command:</span> "${escapeHtml(trimmed)}". Type <span class="q3">help</span>.`);
    }
  }

  if (consoleToggle) {
    consoleToggle.addEventListener("click", () => {
      setConsoleOpen(!consoleEl.classList.contains("open"));
    });
  }
  if (consoleClose) {
    consoleClose.addEventListener("click", () => setConsoleOpen(false));
  }
  if (consoleForm && consoleInput) {
    consoleForm.addEventListener("submit", (e) => {
      e.preventDefault();
      runCommand(consoleInput.value);
      consoleInput.value = "";
    });
    consoleInput.addEventListener("keydown", (e) => {
      if (e.key === "ArrowUp" && history.length > 0) {
        e.preventDefault();
        historyIdx = Math.min(historyIdx + 1, history.length - 1);
        consoleInput.value = history[historyIdx];
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        historyIdx = Math.max(historyIdx - 1, -1);
        consoleInput.value = historyIdx >= 0 ? history[historyIdx] : "";
      }
    });
  }

  document.addEventListener("keydown", (e) => {
    const tag = (e.target && e.target.tagName) || "";
    const inField = tag === "INPUT" || tag === "TEXTAREA";
    if ((e.key === "`" || e.key === "~") && !e.ctrlKey && !e.metaKey && !e.altKey) {
      if (!inField || e.target === consoleInput) {
        e.preventDefault();
        setConsoleOpen(!consoleEl.classList.contains("open"));
      }
    } else if (e.key === "Escape" && consoleEl && consoleEl.classList.contains("open")) {
      setConsoleOpen(false);
    }
  });

  // Boot
  syncRepoLinks();
  applyPlatformHighlight();
  hydrateLatestRelease();
})();
