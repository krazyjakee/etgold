/* ETGold Website — OS Detection & Latest Release Enrichment */
(function () {
  "use strict";

  const OWNER = "krazyjakee";
  const REPO = "etgold";

  function detectVisitor() {
    const ua = (navigator.userAgent || "").toLowerCase();
    const plat = ((navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || "").toLowerCase();
    const combined = `${ua} ${plat}`;

    let os = null;
    if (combined.includes("win")) os = "windows";
    else if (combined.includes("mac") || combined.includes("darwin")) os = "macos";
    else if (combined.includes("linux") && !combined.includes("android")) os = "linux";

    let arch = null;
    if (combined.includes("arm64") || combined.includes("aarch64")) arch = "arm64";
    else if (combined.includes("x86_64") || combined.includes("win64") || combined.includes("amd64") || combined.includes("wow64")) arch = "x86_64";

    return { os, arch };
  }

  function highlightPlatform(os, arch) {
    if (!os) return;
    const card = document.querySelector(`.platform-card[data-platform="${os}"]`);
    if (!card) return;

    card.classList.add("is-detected");
    const badge = card.querySelector(".detected-badge");
    if (badge) badge.hidden = false;

    if (arch) {
      const buttons = card.querySelectorAll(".dl-btn[data-arch]");
      const match = card.querySelector(`.dl-btn[data-arch="${arch}"]`);
      if (match && buttons.length > 1) {
        buttons.forEach((btn) => {
          btn.classList.toggle("dl-primary", btn === match);
          btn.classList.toggle("dl-secondary", btn !== match);
        });
      }
    }
  }

  function formatSize(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return "";
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function enrichFromLatestRelease() {
    try {
      const res = await fetch(`https://api.github.com/repos/${OWNER}/${REPO}/releases/latest`, {
        headers: { Accept: "application/vnd.github+json" },
      });
      if (!res.ok) return;
      const release = await res.json();
      if (!release || !release.tag_name) return;

      const verEl = document.getElementById("release-version");
      if (verEl) verEl.textContent = release.tag_name;

      const assets = new Map((release.assets || []).map((a) => [a.name, a]));
      document.querySelectorAll("[data-asset]").forEach((el) => {
        const asset = assets.get(el.getAttribute("data-asset"));
        if (!asset) return;
        if (asset.browser_download_url) el.href = asset.browser_download_url;
        const meta = el.querySelector(".dl-meta");
        const size = formatSize(asset.size);
        if (meta && size && !meta.textContent.includes("MB")) {
          meta.textContent = `${meta.textContent} · ${size}`;
        }
      });
    } catch {
      // Silently keep static fallback links
    }
  }

  const { os, arch } = detectVisitor();
  highlightPlatform(os, arch);

  if (navigator.userAgentData && typeof navigator.userAgentData.getHighEntropyValues === "function") {
    navigator.userAgentData.getHighEntropyValues(["architecture"]).then((vals) => {
      if (vals && vals.architecture) {
        const detectedArch = vals.architecture.toLowerCase().includes("arm") ? "arm64" : "x86_64";
        highlightPlatform(os, detectedArch);
      }
    }).catch(() => {});
  }

  enrichFromLatestRelease();
})();
