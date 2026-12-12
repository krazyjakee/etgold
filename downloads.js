// Keep the links usable without JavaScript and never start a download automatically.
async function highlightDownload() {
  const hints = navigator.userAgentData;
  const agent = navigator.userAgent;
  const platform = hints?.platform || navigator.platform || agent;
  if (hints?.mobile || /Android|iPhone|iPad|iPod|CrOS|Mobile/i.test(agent)) return;
  // iPadOS can request a desktop site and report itself as a Mac.
  if (/Mac/i.test(platform) && navigator.maxTouchPoints > 1) return;

  const os = /Windows|^Win(32|64)/i.test(platform) ? 'windows'
    : /Mac|Darwin/i.test(platform) ? 'macos'
    : /Linux/i.test(platform) ? 'linux' : null;
  if (!os) return;

  const card = document.getElementById(os);
  const badge = card.querySelector('.detected-badge');
  badge.hidden = false;
  card.classList.add('is-detected');
  if (window.matchMedia('(max-width: 780px)').matches) card.parentElement.prepend(card);

  // Reduced user agents can report Intel even on Apple silicon or ARM Linux.
  let arch;
  if (hints?.getHighEntropyValues) {
    try {
      const { architecture, bitness } = await hints.getHighEntropyValues(['architecture', 'bitness']);
      if (bitness === '64' && architecture === 'arm') arch = 'aarch64';
      if (bitness === '64' && architecture === 'x86') arch = 'x86_64';
    } catch {
      // The browser may withhold processor details. Keep the platform highlight.
    }
  } else if (/aarch64|arm64/i.test(platform + ' ' + agent)) {
    arch = 'aarch64';
  } else if (os !== 'macos' && /x86_64|amd64|Win64|x64/i.test(platform + ' ' + agent)) {
    arch = 'x86_64';
  }

  const build = arch && card.querySelector(`[data-arch="${arch}"]`);
  if (build) {
    build.classList.add('recommended');
    badge.textContent = arch === 'aarch64' ? 'Your OS · ARM64' : 'Your OS · x64';
  }
}

highlightDownload();
