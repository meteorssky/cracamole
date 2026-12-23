import { $ } from '../util/dom.js';
import { toast } from '../ui/toast.js';

// The connection library: always visible when idle, tucked away during a session to give the terminal the space.
export function setDrawerOpen(open) {
  $('library').hidden = !open;
  const button = $('toggle-library');
  button.setAttribute('aria-expanded', String(open));
  button.setAttribute('aria-label', open ? '收合連線庫' : '開啟連線庫');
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

// 有工作階段時，鍵盤焦點要交給顯示中的畫面，而不是外層容器。
function focusStage() {
  ($('terminal').querySelector('.terminal-pane:not([hidden])') || $('terminal')).focus();
}

export function initDrawer() {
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
    focusStage();
  });
  $('expand-chrome').addEventListener('click', () => {
    setChromeCollapsed(false);
    focusStage();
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
