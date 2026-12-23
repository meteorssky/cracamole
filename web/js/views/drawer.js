import { $ } from '../util/dom.js';
import { toast } from '../ui/toast.js';

// The connection library: always visible when idle, tucked away during a session to give the terminal the space.
export function setDrawerOpen(open) {
  $('library').hidden = !open;
  if (!open) setMenuOpen(false);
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
