const menu = document.querySelector('#menu');
const toggle = document.querySelector('.menu-toggle');
const narrow = window.matchMedia('(max-width: 68rem)');

function showMenu(open) {
  toggle.setAttribute('aria-expanded', String(open));
  menu.hidden = narrow.matches && !open;
}

function resizeMenu() {
  toggle.hidden = !narrow.matches;
  showMenu(false);
}

resizeMenu();
narrow.addEventListener('change', resizeMenu);
toggle.addEventListener('click', () => showMenu(menu.hidden));
document.addEventListener('click', event => {
  if (narrow.matches && !toggle.contains(event.target)) showMenu(false);
});
document.addEventListener('focusin', event => {
  if (!menu.contains(event.target) && event.target !== toggle) showMenu(false);
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && narrow.matches && !menu.hidden) {
    showMenu(false);
    toggle.focus();
  }
});

// The guide has its own contents list. Only track section links on the landing page.
if (menu.querySelector('a[href="#top"]')) {
  const sections = [...document.querySelectorAll('main > section')];
  let current = menu.querySelector('[aria-current]');

  function markSection() {
    const atEnd = window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 1;
    const section = atEnd ? sections.at(-1) : sections.findLast(
      item => item.getBoundingClientRect().top <= window.innerHeight * 0.3
    );
    const next = menu.querySelector(`a[href="#${section?.id || 'top'}"]`);
    if (next === current) return;
    current?.removeAttribute('aria-current');
    next?.setAttribute('aria-current', 'location');
    current = next;
  }

  window.addEventListener('scroll', markSection, { passive: true });
  window.addEventListener('resize', markSection);
  markSection();
}
