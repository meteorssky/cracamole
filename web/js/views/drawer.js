import { $, el } from '../util/dom.js';
import { toast } from '../ui/toast.js';

// The connection library: always visible when idle, tucked away during a session to give the terminal the space.
export function setDrawerOpen(open) {
  $('library').hidden = !open;
  if (!open) {
    setMenuOpen(false);
    closeCardMenu();
  }
  const button = $('toggle-library');
  button.setAttribute('aria-expanded', String(open));
  button.setAttribute('aria-label', open ? '收合連線庫' : '開啟連線庫');
}

function setMenuOpen(open) {
  $('library-menu').hidden = !open;
  $('library-more').setAttribute('aria-expanded', String(open));
}

// 抽屜底部的「⋯」選單：Esc、點選單外或焦點移出時關閉。
function initLibraryMenu() {
  const toggle = $('library-more');
  const menu = $('library-menu');
  const foot = toggle.parentElement;
  toggle.addEventListener('click', () => setMenuOpen(menu.hidden));
  // 在項目自身的處理前收合並把焦點交給「⋯」，對話框關閉後才有可見的焦點可歸還。
  menu.addEventListener('click', event => {
    if (!event.target.closest('button')) return;
    toggle.focus();
    setMenuOpen(false);
  }, true);
  foot.addEventListener('keydown', event => {
    if (event.key !== 'Escape' || menu.hidden) return;
    event.preventDefault();
    event.stopPropagation();
    setMenuOpen(false);
    toggle.focus();
  });
  // relatedTarget 為 null 時不關閉：Safari 點按鈕不會給焦點，否則點擊會落空。
  foot.addEventListener('focusout', event => {
    if (event.relatedTarget && !foot.contains(event.relatedTarget)) setMenuOpen(false);
  });
  document.addEventListener('pointerdown', event => {
    if (!menu.hidden && !foot.contains(event.target)) setMenuOpen(false);
  }, true);
}

// 卡片的「⋯」選單：整個抽屜共用一個（所以同時只開一個），清單重繪時不會被銷毀。
let cardMenu = null; // { id, anchor }

export function openCardMenuId() {
  return cardMenu?.id ?? null;
}

// keep：不關閉，只把選單改掛到重繪後的新按鈕。
export function closeCardMenu({ anchor = null, keep = false, restoreFocus = false } = {}) {
  if (!cardMenu) return;
  if (keep) {
    cardMenu.anchor = anchor;
    return;
  }
  const { anchor: trigger } = cardMenu;
  cardMenu = null;
  $('card-menu').hidden = true;
  trigger.setAttribute('aria-expanded', 'false');
  if (restoreFocus) trigger.focus({ preventScroll: true });
}

export function openCardMenu(id, anchor, items) {
  const same = cardMenu?.id === id;
  closeCardMenu();
  if (same) return;
  const menu = $('card-menu');
  menu.setAttribute('aria-label', anchor.getAttribute('aria-label'));
  menu.replaceChildren(...items.map(item => el('button', {
    class: 'btn btn--quiet btn--small card-menu__item', type: 'button', role: 'menuitem',
    tabindex: '-1', 'data-action': item.action, 'aria-label': item.label,
    // 先把焦點交回「⋯」，之後開啟的對話框關閉時才有地方可歸還。
    onclick: () => {
      closeCardMenu({ restoreFocus: true });
      item.run();
    },
  }, item.text)));
  cardMenu = { id, anchor };
  anchor.setAttribute('aria-expanded', 'true');
  menu.hidden = false;
  // fixed 定位避免被可捲動的清單裁切；下方放不下（含狀態列）就往上開。
  const button = anchor.getBoundingClientRect();
  const bar = $('statusbar');
  const bottom = bar.hidden ? window.innerHeight : bar.getBoundingClientRect().top;
  const top = button.bottom + menu.offsetHeight <= bottom
    ? button.bottom : Math.max(0, button.top - menu.offsetHeight);
  menu.style.top = top + 'px';
  menu.style.left = Math.max(0, button.right - menu.offsetWidth) + 'px';
  menu.firstElementChild.focus({ preventScroll: true });
}

function initCardMenu() {
  const menu = $('card-menu');
  menu.addEventListener('keydown', event => {
    const items = [...menu.children];
    const index = items.indexOf(document.activeElement);
    const next = {
      ArrowDown: items[(index + 1) % items.length],
      ArrowUp: items.at(index - 1),
      Home: items[0],
      End: items.at(-1),
    }[event.key];
    if (next) {
      event.preventDefault();
      next.focus();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      closeCardMenu({ restoreFocus: true });
    } else if (event.key === 'Tab') {
      closeCardMenu({ restoreFocus: true });
    }
  });
  document.addEventListener('pointerdown', event => {
    if (cardMenu && !menu.contains(event.target) && !cardMenu.anchor.contains(event.target)) {
      closeCardMenu();
    }
  }, true);
  $('library-scroll').addEventListener('scroll', () => closeCardMenu({ restoreFocus:
    menu.contains(document.activeElement) }));
  window.addEventListener('resize', () => closeCardMenu());
}

export function isDrawerOpen() {
  return !$('library').hidden;
}

// During an active session, the drawer floats over the stage so opening it never resizes the remote desktop/PTY.
export function setDrawerOverlay(overlay) {
  const library = $('library');
  if (overlay) library.dataset.overlay = 'true';
  else delete library.dataset.overlay;
}

// Collapses the bottom status dock so the SSH/RDP stage gets 100% of the viewport height.
export function setChromeCollapsed(collapsed) {
  const workspace = $('workspace');
  if (collapsed) {
    workspace.dataset.chrome = 'collapsed';
    setDrawerOpen(false);
  } else {
    delete workspace.dataset.chrome;
  }
  $('statusbar').hidden = collapsed;
  $('chrome-pill').hidden = !collapsed;
  $('collapse-chrome').setAttribute('aria-expanded', String(!collapsed));
}

export function isChromeCollapsed() {
  return $('workspace').dataset.chrome === 'collapsed';
}

export function initDrawer() {
  initLibraryMenu();
  initCardMenu();
  // 狀態列浮在抽屜底部上方且窄視窗會換列；依實際高度留白，固定頁尾才不會被蓋住。
  new ResizeObserver(() => {
    $('library').style.setProperty('--dock-h', $('statusbar').offsetHeight + 'px');
  }).observe($('statusbar'));
  $('toggle-library').addEventListener('click', () => setDrawerOpen(!isDrawerOpen()));
  $('close-library').addEventListener('click', () => {
    setDrawerOpen(false);
    $('toggle-library').focus();
  });
  $('library').addEventListener('keydown', event => {
    if (event.key === 'Escape' && ($('library').dataset.overlay === 'true' || window.matchMedia('(max-width: 1024px)').matches)) {
      event.stopPropagation();
      setDrawerOpen(false);
      $('toggle-library').focus();
    }
  });
  // On tablets/phones or during an active session, tapping the terminal stage dismisses the floating drawer.
  $('terminal').addEventListener('pointerdown', () => {
    if (isDrawerOpen() && ($('library').dataset.overlay === 'true' || window.matchMedia('(max-width: 1024px)').matches)) {
      setDrawerOpen(false);
    }
  });
  $('collapse-chrome').addEventListener('click', () => {
    setChromeCollapsed(true);
    $('terminal').focus();
  });
  $('expand-chrome').addEventListener('click', () => {
    setChromeCollapsed(false);
    $('terminal').focus();
  });
  $('toggle-fullscreen').addEventListener('click', async () => {
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else await document.documentElement.requestFullscreen();
    } catch {
      toast('瀏覽器不允許切換全螢幕模式。');
    }
  });
  document.addEventListener('fullscreenchange', () => {
    const full = Boolean(document.fullscreenElement);
    $('toggle-fullscreen').setAttribute('aria-pressed', String(full));
    $('toggle-fullscreen').textContent = full ? '離開全螢幕' : '全螢幕';
  });
}
