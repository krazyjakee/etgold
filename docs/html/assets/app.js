/* ETGold Documentation — Progressive Enhancements & W:ET Drop-Down Console */
(function () {
  'use strict';

  /* ------------------------------------------------------------------
     1. Mobile Sidebar Drawer
     ------------------------------------------------------------------ */
  const menuBtn = document.getElementById('menu-toggle');
  const sidebar = document.getElementById('sidebar');
  if (menuBtn && sidebar) {
    menuBtn.addEventListener('click', () => {
      sidebar.classList.toggle('open');
    });
    document.addEventListener('click', (e) => {
      if (
        sidebar.classList.contains('open') &&
        !sidebar.contains(e.target) &&
        !menuBtn.contains(e.target)
      ) {
        sidebar.classList.remove('open');
      }
    });
  }

  /* ------------------------------------------------------------------
     2. Auto-Build "On This Page" TOC + Scrollspy
     ------------------------------------------------------------------ */
  const tocContainer = document.getElementById('toc-list');
  const mainContent = document.querySelector('.content-wrap');
  if (tocContainer && mainContent) {
    const headings = Array.from(mainContent.querySelectorAll('h2[id], h3[id]'));
    const tocLinks = [];
    headings.forEach((h) => {
      const li = document.createElement('li');
      const a = document.createElement('a');
      a.href = '#' + h.id;
      a.textContent = h.textContent.trim();
      if (h.tagName === 'H3') a.classList.add('toc-sub');
      li.appendChild(a);
      tocContainer.appendChild(li);
      tocLinks.push({ id: h.id, el: h, link: a });
    });

    if (tocLinks.length > 0 && 'IntersectionObserver' in window) {
      const observer = new IntersectionObserver(
        (entries) => {
          entries.forEach((entry) => {
            if (entry.isIntersecting) {
              tocLinks.forEach((item) => item.link.classList.remove('active'));
              const match = tocLinks.find((item) => item.id === entry.target.id);
              if (match) match.link.classList.add('active');
            }
          });
        },
        { rootMargin: '-80px 0px -70% 0px', threshold: 0.05 }
      );
      tocLinks.forEach((item) => observer.observe(item.el));
      tocLinks[0].link.classList.add('active');
    }
  }

  /* ------------------------------------------------------------------
     3. Interactive Crate Filter (Technical Spec)
     ------------------------------------------------------------------ */
  const filterBtns = document.querySelectorAll('.filter-btn[data-filter]');
  const crateRows = document.querySelectorAll('tr[data-status]');
  if (filterBtns.length && crateRows.length) {
    filterBtns.forEach((btn) => {
      btn.addEventListener('click', () => {
        filterBtns.forEach((b) => b.classList.remove('active'));
        btn.classList.add('active');
        const mode = btn.getAttribute('data-filter');
        crateRows.forEach((row) => {
          const status = row.getAttribute('data-status');
          row.style.display = mode === 'all' || status === mode ? '' : 'none';
        });
      });
    });
  }

  /* ------------------------------------------------------------------
     4. Classic W:ET Drop-Down Console (~)
     ------------------------------------------------------------------ */
  const consoleEl = document.createElement('div');
  consoleEl.className = 'et-console';
  consoleEl.setAttribute('aria-hidden', 'true');
  consoleEl.innerHTML = `
    <div class="et-console-bar">
      <span>ETGOLD 0.0.1-DESIGN // PROTOCOL 84 // BEVY 0.20.1</span>
      <button type="button" class="et-console-close" id="et-console-close">CLOSE [ESC / ~]</button>
    </div>
    <div class="et-console-log" id="et-console-log">
      <div><span class="q3">ETGold</span> <span class="q7">Documentation Console initialized.</span></div>
      <div>Type <span class="q2">help</span> for commands, or <span class="q2">goto &lt;home|mission|guidelines|product|tech&gt;</span> to navigate.</div>
    </div>
    <div class="et-console-input-row">
      <span class="et-console-prompt">]</span>
      <input type="text" class="et-console-input" id="et-console-input" placeholder="Enter command (e.g. help, status, goto tech)..." autocomplete="off" spellcheck="false" />
    </div>
  `;
  document.body.appendChild(consoleEl);

  const consoleBtn = document.getElementById('console-toggle');
  const closeBtn = document.getElementById('et-console-close');
  const consoleLog = document.getElementById('et-console-log');
  const consoleInput = document.getElementById('et-console-input');

  function toggleConsole(force) {
    const open = typeof force === 'boolean' ? force : !consoleEl.classList.contains('open');
    consoleEl.classList.toggle('open', open);
    consoleEl.setAttribute('aria-hidden', String(!open));
    if (open) {
      setTimeout(() => consoleInput.focus(), 40);
    } else {
      consoleInput.blur();
    }
  }

  function appendLine(html) {
    const div = document.createElement('div');
    div.innerHTML = html;
    consoleLog.appendChild(div);
    consoleLog.scrollTop = consoleLog.scrollHeight;
  }

  const routes = {
    home: 'index.html',
    index: 'index.html',
    overview: 'index.html',
    mission: 'mission-statement.html',
    guidelines: 'design-guidelines.html',
    design: 'design-guidelines.html',
    product: 'product-spec.html',
    tech: 'technical-spec.html',
    technical: 'technical-spec.html',
  };

  function runCommand(raw) {
    const cmd = raw.trim();
    if (!cmd) return;
    appendLine(`<span class="q3">]</span> <span class="q7">${cmd.replace(/</g, '&lt;')}</span>`);
    const parts = cmd.toLowerCase().split(/\s+/);
    const head = parts[0].replace(/^\//, '');

    if (head === 'help') {
      appendLine(`<span class="q2">Available commands:</span>`);
      appendLine(`  <span class="q3">goto &lt;page&gt;</span>  — Navigate to: home, mission, guidelines, product, tech`);
      appendLine(`  <span class="q3">status</span>       — Show ETGold target engine &amp; protocol telemetry`);
      appendLine(`  <span class="q3">sv_pure</span>      — Show pure-server policy`);
      appendLine(`  <span class="q3">clear</span>        — Clear console buffer`);
    } else if (head === 'status') {
      appendLine(`<span class="q4">engine</span>:   Bevy 0.20.1 (rustc 1.100.0)`);
      appendLine(`<span class="q4">protocol</span>: 84 (ET 2.60b / ET:Legacy)`);
      appendLine(`<span class="q4">physics</span>:  CM_BoxTrace + bg_pmove (pmove_fixed 1, pmove_msec 8)`);
      appendLine(`<span class="q4">audio</span>:    bevy_seedling 0.9.0 (Firewheel / Symphonia)`);
    } else if (head === 'sv_pure') {
      appendLine(`<span class="q3">"sv_pure"</span> is: <span class="q2">"1"</span> — MD4/CRC32 pak manifest verified via etgold-vfs`);
    } else if (head === 'clear') {
      consoleLog.innerHTML = '';
    } else if (head === 'goto' || head === 'map') {
      const target = parts[1];
      if (target && routes[target]) {
        appendLine(`<span class="q2">Loading ${routes[target]}...</span>`);
        window.location.href = routes[target];
      } else {
        appendLine(`<span class="q1">Unknown target.</span> Valid targets: home, mission, guidelines, product, tech`);
      }
    } else {
      appendLine(`<span class="q1">Unknown command "${head}".</span> Type <span class="q2">help</span>.`);
    }
  }

  if (consoleBtn) consoleBtn.addEventListener('click', () => toggleConsole());
  closeBtn.addEventListener('click', () => toggleConsole(false));

  consoleInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      runCommand(consoleInput.value);
      consoleInput.value = '';
    }
  });

  document.addEventListener('keydown', (e) => {
    if (e.key === '`' || e.key === '~') {
      e.preventDefault();
      toggleConsole();
    } else if (e.key === 'Escape' && consoleEl.classList.contains('open')) {
      toggleConsole(false);
    }
  });
})();
