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

  /* Interactive Screenshot Gallery (ETGold vs. ET:Legacy) */
  const FALLBACK_GALLERY = {
    presetLabel: "ET Gold",
    items: [
      {
        id: "oasis",
        map: "oasis",
        title: "Siwa Oasis",
        caption: "Default spectator overlook of the Old City courtyard.",
        etgold: "assets/gallery/oasis-etgold.webp",
        etgoldThumb: "assets/gallery/oasis-etgold-thumb.webp",
        etlegacy: "assets/gallery/oasis-etlegacy.webp",
        video: "assets/gallery/oasis-compare.mp4",
        videoLayout: "stacked-vertical",
      },
      {
        id: "goldrush",
        map: "goldrush",
        title: "Gold Rush",
        caption: "Default spectator camera facing the Axis bank courtyard.",
        etgold: "assets/gallery/goldrush-etgold.webp",
        etgoldThumb: "assets/gallery/goldrush-etgold-thumb.webp",
        etlegacy: "assets/gallery/goldrush-etlegacy.webp",
        video: "assets/gallery/goldrush-compare.mp4",
        videoLayout: "stacked-vertical",
      },
      {
        id: "radar",
        map: "radar",
        title: "Würzburg Radar",
        caption: "Default spectator overlook above the rain-soaked radar compound.",
        etgold: "assets/gallery/radar-etgold.webp",
        etgoldThumb: "assets/gallery/radar-etgold-thumb.webp",
        etlegacy: "assets/gallery/radar-etlegacy.webp",
        video: "assets/gallery/radar-compare.mp4",
        videoLayout: "stacked-vertical",
      },
      {
        id: "fueldump",
        map: "fueldump",
        title: "Fuel Dump",
        caption: "Default spectator overlook toward the snowy fuel depot valley.",
        etgold: "assets/gallery/fueldump-etgold.webp",
        etgoldThumb: "assets/gallery/fueldump-etgold-thumb.webp",
        etlegacy: "assets/gallery/fueldump-etlegacy.webp",
        video: "assets/gallery/fueldump-compare.mp4",
        videoLayout: "stacked-vertical",
      },
      {
        id: "battery",
        map: "battery",
        title: "Seawall Battery",
        caption: "Default spectator view from the beach looking up at the coastal bunker.",
        etgold: "assets/gallery/battery-etgold.webp",
        etgoldThumb: "assets/gallery/battery-etgold-thumb.webp",
        etlegacy: "assets/gallery/battery-etlegacy.webp",
        video: "assets/gallery/battery-compare.mp4",
        videoLayout: "stacked-vertical",
      },
      {
        id: "railgun",
        map: "railgun",
        title: "Rail Gun",
        caption: "Default spectator overlook of the alpine railway gun yard.",
        etgold: "assets/gallery/railgun-etgold.webp",
        etgoldThumb: "assets/gallery/railgun-etgold-thumb.webp",
        etlegacy: "assets/gallery/railgun-etlegacy.webp",
        video: "assets/gallery/railgun-compare.mp4",
        videoLayout: "stacked-vertical",
      },
    ],
  };

  function initGallery() {
    const stage = document.getElementById("gallery-stage");
    const thumbsEl = document.getElementById("gallery-thumbs");
    if (!stage || !thumbsEl) return;

    const imgEtGold = document.getElementById("gallery-img-etgold");
    const imgEtLegacy = document.getElementById("gallery-img-etlegacy");
    const stageCanvas = document.getElementById("gallery-canvas");
    const tagEtGold = document.getElementById("gallery-tag-etgold");
    const tagEtLegacy = document.getElementById("gallery-tag-etlegacy");
    const titleEl = document.getElementById("gallery-title");
    const mapCodeEl = document.getElementById("gallery-map-code");
    const captionEl = document.getElementById("gallery-caption");
    const counterEl = document.getElementById("gallery-counter");
    const prevBtn = document.getElementById("gallery-prev");
    const nextBtn = document.getElementById("gallery-next");
    const expandBtn = document.getElementById("gallery-expand-btn");
    const modeBtns = Array.from(document.querySelectorAll("[data-view-mode]"));

    const lightbox = document.getElementById("gallery-lightbox");
    const lbStage = document.getElementById("lightbox-stage");
    const lbImgEtGold = document.getElementById("lightbox-img-etgold");
    const lbImgEtLegacy = document.getElementById("lightbox-img-etlegacy");
    const lbCanvas = document.getElementById("lightbox-canvas");
    const lbTagEtGold = document.getElementById("lightbox-tag-etgold");
    const lbTagEtLegacy = document.getElementById("lightbox-tag-etlegacy");
    const lbTitle = document.getElementById("lightbox-title");
    const lbMapCode = document.getElementById("lightbox-map-code");
    const lbCaption = document.getElementById("lightbox-caption");
    const lbPrev = document.getElementById("lightbox-prev");
    const lbNext = document.getElementById("lightbox-next");
    const lbClose = document.getElementById("lightbox-close");
    const lbModeBtns = Array.from(document.querySelectorAll("[data-lb-mode]"));

    const stageCtx = stageCanvas ? stageCanvas.getContext("2d", { alpha: false }) : null;
    const lbCtx = lbCanvas ? lbCanvas.getContext("2d", { alpha: false }) : null;

    let items = FALLBACK_GALLERY.items;
    let presetLabel = FALLBACK_GALLERY.presetLabel;
    let activeIndex = 0;
    let splitPct = 50;
    let viewMode = "split";

    // Lazy frame-locked MP4 comparison playback (WebP images stay as placeholders until interacted with).
    let videoActivated = false;
    let videoEl = null;
    let loadedVideoUrl = "";
    let videoReadyForActive = false;
    let stageInView = true;
    let rvfcId = 0;
    let rafId = 0;

    const galleryVersion = (() => {
      const scriptEl = document.querySelector("script[data-gallery-v]");
      return scriptEl ? (scriptEl.getAttribute("data-gallery-v") || "").trim() : "";
    })();

    function versionedUrl(url) {
      if (!url || !galleryVersion || url.includes("?v=")) return url;
      return `${url}${url.includes("?") ? "&" : "?"}v=${galleryVersion}`;
    }

    function clampPct(val) {
      return Math.max(0, Math.min(100, val));
    }

    function isLightboxOpen() {
      return Boolean(lightbox && !lightbox.hidden);
    }

    function getEffectivePct(item) {
      const hasCompare = Boolean(item && item.etlegacy);
      const effectiveMode = hasCompare ? viewMode : "etgold";
      return effectiveMode === "etgold" ? 100 : effectiveMode === "etlegacy" ? 0 : clampPct(splitPct);
    }

    function setVideoActiveClass(active) {
      stage.classList.toggle("is-video-active", active);
      if (lbStage) lbStage.classList.toggle("is-video-active", active);
    }

    function drawCompareTo(canvas, ctx) {
      if (!canvas || !ctx || !videoEl || !videoReadyForActive) return;
      const vw = videoEl.videoWidth;
      const vh = videoEl.videoHeight;
      if (vw <= 0 || vh < 2) return;

      const halfH = Math.floor(vh / 2);
      if (canvas.width !== vw || canvas.height !== halfH) {
        canvas.width = vw;
        canvas.height = halfH;
      }

      const item = items[activeIndex];
      const effectivePct = getEffectivePct(item);
      const splitX = Math.round((effectivePct / 100) * vw);

      if (splitX > 0) {
        ctx.drawImage(videoEl, 0, 0, splitX, halfH, 0, 0, splitX, halfH);
      }
      if (splitX < vw) {
        ctx.drawImage(videoEl, splitX, halfH, vw - splitX, halfH, splitX, 0, vw - splitX, halfH);
      }
    }

    function drawCompareFrame() {
      if (!videoReadyForActive) return;
      if (isLightboxOpen() && lbCanvas && lbCtx) {
        drawCompareTo(lbCanvas, lbCtx);
      } else if (stageCanvas && stageCtx) {
        drawCompareTo(stageCanvas, stageCtx);
      }
    }

    function stopFramePump() {
      if (videoEl && rvfcId && typeof videoEl.cancelVideoFrameCallback === "function") {
        videoEl.cancelVideoFrameCallback(rvfcId);
      }
      rvfcId = 0;
      if (rafId) {
        cancelAnimationFrame(rafId);
        rafId = 0;
      }
    }

    function startFramePump() {
      stopFramePump();
      if (!videoEl || !videoReadyForActive || videoEl.paused) return;

      if (typeof videoEl.requestVideoFrameCallback === "function") {
        const onFrame = () => {
          rvfcId = 0;
          if (!videoEl || !videoReadyForActive || videoEl.paused) return;
          drawCompareFrame();
          rvfcId = videoEl.requestVideoFrameCallback(onFrame);
        };
        rvfcId = videoEl.requestVideoFrameCallback(onFrame);
      } else {
        const onRaf = () => {
          rafId = 0;
          if (!videoEl || !videoReadyForActive || videoEl.paused) return;
          drawCompareFrame();
          rafId = requestAnimationFrame(onRaf);
        };
        rafId = requestAnimationFrame(onRaf);
      }
    }

    function shouldPlayVideo() {
      return videoActivated && !document.hidden && (stageInView || isLightboxOpen());
    }

    function updatePlaybackState() {
      if (!videoEl || !loadedVideoUrl) return;
      if (shouldPlayVideo()) {
        if (videoEl.paused) {
          const p = videoEl.play();
          if (p && typeof p.then === "function") {
            p.then(() => {
              if (videoReadyForActive) startFramePump();
            }).catch(() => {});
          }
        } else if (videoReadyForActive) {
          startFramePump();
        }
      } else {
        stopFramePump();
        if (!videoEl.paused) videoEl.pause();
      }
    }

    function ensureVideoElement() {
      if (videoEl) return videoEl;
      const el = document.createElement("video");
      el.muted = true;
      el.defaultMuted = true;
      el.loop = true;
      el.playsInline = true;
      el.preload = "auto";
      el.setAttribute("muted", "");
      el.setAttribute("playsinline", "");

      const onFrameReady = () => {
        if (el !== videoEl || !loadedVideoUrl) return;
        if (el.videoWidth <= 0 || el.videoHeight < 2) return;
        videoReadyForActive = true;
        drawCompareFrame();
        setVideoActiveClass(true);
        if (shouldPlayVideo()) {
          const p = el.play();
          if (p && typeof p.then === "function") {
            p.then(() => startFramePump()).catch(() => {});
          } else {
            startFramePump();
          }
        }
      };

      el.addEventListener("loadeddata", onFrameReady);
      el.addEventListener("playing", () => {
        if (videoReadyForActive) {
          drawCompareFrame();
          startFramePump();
        }
      });
      el.addEventListener("error", () => {
        videoReadyForActive = false;
        stopFramePump();
        setVideoActiveClass(false);
      });

      videoEl = el;
      return el;
    }

    function syncVideoForActive() {
      if (!videoActivated || (!stageCanvas && !lbCanvas)) return;
      const item = items[activeIndex];
      const nextUrl = item && item.video ? versionedUrl(item.video) : "";

      if (!nextUrl) {
        loadedVideoUrl = "";
        videoReadyForActive = false;
        stopFramePump();
        setVideoActiveClass(false);
        if (videoEl && !videoEl.paused) videoEl.pause();
        return;
      }

      if (nextUrl === loadedVideoUrl && videoEl) {
        if (videoReadyForActive) {
          drawCompareFrame();
          setVideoActiveClass(true);
        }
        updatePlaybackState();
        return;
      }

      const el = ensureVideoElement();
      loadedVideoUrl = nextUrl;
      videoReadyForActive = false;
      stopFramePump();
      setVideoActiveClass(false);

      el.pause();
      el.src = nextUrl;
      el.load();
      if (shouldPlayVideo()) {
        const p = el.play();
        if (p && typeof p.catch === "function") p.catch(() => {});
      }
    }

    function activateVideo() {
      if (!videoActivated) {
        videoActivated = true;
      }
      syncVideoForActive();
    }

    function applySplitTo(stageEl, leftTag, rightTag, pct, hasCompare) {
      const effectiveMode = hasCompare ? viewMode : "etgold";
      const effectivePct =
        effectiveMode === "etgold" ? 100 : effectiveMode === "etlegacy" ? 0 : clampPct(pct);

      stageEl.style.setProperty("--split", `${effectivePct.toFixed(2)}%`);
      stageEl.setAttribute("aria-valuenow", String(Math.round(effectivePct)));
      stageEl.classList.toggle("is-single", effectiveMode !== "split");

      if (leftTag) {
        leftTag.textContent = presetLabel === "ET Gold" ? "ET Gold" : `ETGold · ${presetLabel}`;
        leftTag.classList.toggle("is-hidden", effectivePct < 8);
      }
      if (rightTag) {
        rightTag.classList.toggle("is-hidden", !hasCompare || effectivePct > 92);
      }
    }

    function syncViewModeButtons() {
      modeBtns.forEach((btn) => {
        btn.classList.toggle("is-active", btn.getAttribute("data-view-mode") === viewMode);
      });
      lbModeBtns.forEach((btn) => {
        btn.classList.toggle("is-active", btn.getAttribute("data-lb-mode") === viewMode);
      });
    }

    function syncSplit() {
      const item = items[activeIndex];
      const hasCompare = Boolean(item && item.etlegacy);
      applySplitTo(stage, tagEtGold, tagEtLegacy, splitPct, hasCompare);
      if (lbStage) {
        applySplitTo(lbStage, lbTagEtGold, lbTagEtLegacy, splitPct, hasCompare);
      }
      syncViewModeButtons();
      drawCompareFrame();
    }

    function setMode(nextMode) {
      viewMode = nextMode;
      if (viewMode === "split" && (splitPct <= 5 || splitPct >= 95)) {
        splitPct = 50;
      }
      syncSplit();
      activateVideo();
    }

    function preloadItem(item) {
      if (!item) return;
      if (item.etgold) {
        const a = new Image();
        a.src = versionedUrl(item.etgold);
      }
      if (item.etlegacy) {
        const b = new Image();
        b.src = versionedUrl(item.etlegacy);
      }
    }

    function renderActive() {
      const item = items[activeIndex];
      if (!item) return;

      const etGoldAlt = `${item.title} in ETGold ${presetLabel}`;
      const etLegacyAlt = `${item.title} in stock ET:Legacy`;

      imgEtGold.src = versionedUrl(item.etgold);
      imgEtGold.alt = etGoldAlt;
      if (item.etlegacy) {
        imgEtLegacy.src = versionedUrl(item.etlegacy);
        imgEtLegacy.alt = etLegacyAlt;
      } else {
        imgEtLegacy.src = versionedUrl(item.etgold);
        imgEtLegacy.alt = etGoldAlt;
      }

      titleEl.textContent = item.title;
      mapCodeEl.textContent = item.map;
      captionEl.textContent = item.caption || "";
      counterEl.textContent = `${activeIndex + 1} / ${items.length}`;

      if (lbImgEtGold && lbImgEtLegacy) {
        lbImgEtGold.src = versionedUrl(item.etgold);
        lbImgEtGold.alt = etGoldAlt;
        lbImgEtLegacy.src = versionedUrl(item.etlegacy || item.etgold);
        lbImgEtLegacy.alt = item.etlegacy ? etLegacyAlt : etGoldAlt;
      }
      if (lbTitle) lbTitle.textContent = item.title;
      if (lbMapCode) lbMapCode.textContent = item.map;
      if (lbCaption) lbCaption.textContent = item.caption || "";

      thumbsEl.querySelectorAll(".gallery-thumb").forEach((btn, idx) => {
        const isCurrent = idx === activeIndex;
        btn.classList.toggle("is-active", isCurrent);
        btn.setAttribute("aria-selected", String(isCurrent));
      });

      syncSplit();
      syncVideoForActive();
      preloadItem(items[(activeIndex + 1) % items.length]);
    }

    function renderThumbs() {
      thumbsEl.textContent = "";
      items.forEach((item, idx) => {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "gallery-thumb";
        btn.setAttribute("role", "option");
        btn.setAttribute("aria-selected", String(idx === activeIndex));

        const media = document.createElement("span");
        media.className = "gallery-thumb-media";
        const thumbImg = document.createElement("img");
        thumbImg.src = versionedUrl(item.etgoldThumb || item.etgold);
        thumbImg.alt = item.title;
        thumbImg.loading = "lazy";
        thumbImg.decoding = "async";
        media.appendChild(thumbImg);

        const label = document.createElement("span");
        label.className = "gallery-thumb-label";
        label.textContent = item.title;

        btn.appendChild(media);
        btn.appendChild(label);
        btn.addEventListener("click", () => {
          activeIndex = idx;
          videoActivated = true;
          renderActive();
        });
        thumbsEl.appendChild(btn);
      });
    }

    function bindCompareDrag(stageEl) {
      if (!stageEl) return;
      let dragging = false;

      function updateFromClientX(clientX) {
        const rect = stageEl.getBoundingClientRect();
        if (rect.width <= 0) return;
        const pct = clampPct(((clientX - rect.left) / rect.width) * 100);
        splitPct = pct;
        if (viewMode !== "split") {
          viewMode = "split";
        }
        syncSplit();
      }

      stageEl.addEventListener("pointerdown", (ev) => {
        const item = items[activeIndex];
        if (!item) return;
        if (ev.button !== 0 && ev.pointerType === "mouse") return;
        activateVideo();
        if (!item.etlegacy) return;
        dragging = true;
        stageEl.setPointerCapture(ev.pointerId);
        updateFromClientX(ev.clientX);
      });

      stageEl.addEventListener("pointermove", (ev) => {
        if (!dragging) return;
        updateFromClientX(ev.clientX);
      });

      function stopDrag(ev) {
        if (!dragging) return;
        dragging = false;
        if (stageEl.hasPointerCapture(ev.pointerId)) {
          stageEl.releasePointerCapture(ev.pointerId);
        }
      }

      stageEl.addEventListener("pointerup", stopDrag);
      stageEl.addEventListener("pointercancel", stopDrag);

      stageEl.addEventListener("keydown", (ev) => {
        const item = items[activeIndex];
        if (!item || !item.etlegacy) return;
        const step = ev.shiftKey ? 10 : 3;
        if (ev.key === "ArrowLeft") {
          ev.preventDefault();
          viewMode = "split";
          splitPct = clampPct(splitPct - step);
          syncSplit();
          activateVideo();
        } else if (ev.key === "ArrowRight") {
          ev.preventDefault();
          viewMode = "split";
          splitPct = clampPct(splitPct + step);
          syncSplit();
          activateVideo();
        } else if (ev.key === "Home") {
          ev.preventDefault();
          viewMode = "split";
          splitPct = 0;
          syncSplit();
          activateVideo();
        } else if (ev.key === "End") {
          ev.preventDefault();
          viewMode = "split";
          splitPct = 100;
          syncSplit();
          activateVideo();
        }
      });
    }

    function stepMap(delta) {
      activeIndex = (activeIndex + delta + items.length) % items.length;
      videoActivated = true;
      renderActive();
    }

    function openLightbox() {
      if (!lightbox) return;
      lightbox.hidden = false;
      document.body.style.overflow = "hidden";
      activateVideo();
      syncSplit();
      if (lbStage) lbStage.focus();
    }

    function closeLightbox() {
      if (!lightbox || lightbox.hidden) return;
      lightbox.hidden = true;
      document.body.style.overflow = "";
      drawCompareFrame();
      updatePlaybackState();
      if (expandBtn) expandBtn.focus();
    }

    if (typeof IntersectionObserver === "function") {
      const io = new IntersectionObserver(
        (entries) => {
          for (const entry of entries) {
            stageInView = entry.isIntersecting;
          }
          updatePlaybackState();
        },
        { threshold: 0.05 }
      );
      io.observe(stage);
    }

    document.addEventListener("visibilitychange", updatePlaybackState);

    bindCompareDrag(stage);
    bindCompareDrag(lbStage);

    modeBtns.forEach((btn) => {
      btn.addEventListener("click", () => setMode(btn.getAttribute("data-view-mode")));
    });
    lbModeBtns.forEach((btn) => {
      btn.addEventListener("click", () => setMode(btn.getAttribute("data-lb-mode")));
    });

    if (prevBtn) prevBtn.addEventListener("click", () => stepMap(-1));
    if (nextBtn) nextBtn.addEventListener("click", () => stepMap(1));
    if (lbPrev) lbPrev.addEventListener("click", () => stepMap(-1));
    if (lbNext) lbNext.addEventListener("click", () => stepMap(1));
    if (expandBtn) expandBtn.addEventListener("click", openLightbox);
    if (lbClose) lbClose.addEventListener("click", closeLightbox);
    if (lightbox) {
      lightbox.querySelectorAll("[data-close-lightbox]").forEach((el) => {
        el.addEventListener("click", closeLightbox);
      });
    }

    document.addEventListener("keydown", (ev) => {
      if (!lightbox || lightbox.hidden) return;
      if (ev.key === "Escape") {
        ev.preventDefault();
        closeLightbox();
      } else if (document.activeElement !== lbStage && ev.key === "ArrowLeft") {
        ev.preventDefault();
        stepMap(-1);
      } else if (document.activeElement !== lbStage && ev.key === "ArrowRight") {
        ev.preventDefault();
        stepMap(1);
      }
    });

    renderThumbs();
    renderActive();

    // Hydrate dynamically from assets/gallery/gallery.json so adding new viewpoints works automatically.
    fetch(versionedUrl("assets/gallery/gallery.json"))
      .then((res) => (res.ok ? res.json() : null))
      .then((data) => {
        if (!data || !Array.isArray(data.items) || data.items.length === 0) return;
        items = data.items;
        if (typeof data.presetLabel === "string" && data.presetLabel) {
          presetLabel = data.presetLabel;
        }
        activeIndex = Math.min(activeIndex, items.length - 1);
        renderThumbs();
        renderActive();
      })
      .catch(() => {
        // Keep built-in fallback gallery items (e.g. when opened directly via file://)
      });
  }

  function initDevlogChapters() {
    const iframe = document.getElementById("devlog-iframe");
    if (!iframe) return;
    const videoId = iframe.getAttribute("data-video-id");
    if (!videoId) return;

    const links = Array.from(document.querySelectorAll("#devlog [data-devlog-start]"));
    if (links.length === 0) return;

    links.forEach((link) => {
      link.addEventListener("click", (ev) => {
        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button !== 0) return;
        const start = parseInt(link.getAttribute("data-devlog-start") || "0", 10);
        if (!Number.isFinite(start) || start < 0) return;

        ev.preventDefault();
        iframe.src = `https://www.youtube-nocookie.com/embed/${encodeURIComponent(videoId)}?start=${start}&autoplay=1&rel=0`;
        links.forEach((el) => el.classList.toggle("is-active", el === link));
      });
    });
  }

  initDevlogChapters();
  initGallery();
})();
