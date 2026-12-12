// Keep the links usable without JavaScript and never start a download automatically.
async function highlightDownload() {
  const hints = navigator.userAgentData;
  const agent = navigator.userAgent;
  const platform = hints?.platform || navigator.platform || agent;
  if (hints?.mobile || /Android|iPhone|iPad|iPod|CrOS|Mobile/i.test(agent)) return;
  // iPadOS can request a desktop site and report itself as a Mac.
  if (/Mac/i.test(platform) && navigator.maxTouchPoints > 1) return;

  const os = /Win/i.test(platform) ? 'windows'
    : /Mac/i.test(platform) ? 'macos'
    : /Linux/i.test(platform) ? 'linux' : null;
  if (!os) return;

  const card = document.getElementById(os);
  const badge = document.createElement('span');
  badge.className = 'tag';
  badge.textContent = 'Your platform';
  card.querySelector('h3').append(badge);
  card.classList.add('recommended');
  document.querySelector(`.platforms a[href="#${os}"]`).classList.add('recommended');
  if (window.matchMedia('(max-width: 54rem)').matches) card.parentElement.prepend(card);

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
    badge.textContent = arch === 'aarch64' ? 'Your platform · ARM64' : 'Your platform · x64';
  }
}

highlightDownload();
