import { $, el } from '../util/dom.js';
import { toast } from '../ui/toast.js';
import { hidePeek } from './peek.js';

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

// ---- bottom toolbar: one row; what does not fit lives in the "more" menu ----

export const TOOLBAR_LABELS_MIN = 720; // below: the library button drops its text too
export const TOOLBAR_SESSION_MIN = 480; // below: fullscreen and disconnect move into the menu
export const TOOLBAR_RECENT_MIN = 1000; // from here: recent hosts are one click away on the row
export const TOOLBAR_TOOLS_MIN = 1200; // from here: the connection tools are on the row too
export const SHORT_VIEWPORT = 500;

// Pure: decides from the toolbar's own width what stays on the row.
export function toolbarLayout(width, { hasSession = false, connected = false } = {}) {
  const roomy = hasSession && width >= TOOLBAR_SESSION_MIN;
  return {
    labels: width >= TOOLBAR_LABELS_MIN,
    sessionGroup: roomy,
    pasteGroup: hasSession && connected,
    recent: width >= TOOLBAR_RECENT_MIN ? 'bar' : 'menu',
    tools: width >= TOOLBAR_TOOLS_MIN ? 'bar' : 'menu',
    // without a session the middle group is gone, so fullscreen is reached through the menu
    fullscreen: roomy ? 'bar' : 'menu',
    disconnect: !hasSession ? 'none' : roomy ? 'bar' : 'menu',
  };
}

// Pure: on short screens a new session starts collapsed, until the user has expanded once.
export function shouldAutoCollapse(viewportHeight, userExpanded) {
  return !userExpanded && viewportHeight < SHORT_VIEWPORT;
}

let toolbarState = { hasSession: false, connected: false };
let userExpandedChrome = false;
// Fullscreen hides the toolbar while connected. Expanding it by hand keeps it open until
// fullscreen is left; entering fullscreen again hides it again.
let fullscreenCollapsed = false; // hidden by fullscreen, so leaving fullscreen brings it back
let fullscreenExpanded = false; // expanded by hand during this fullscreen

export function noteChromeExpanded() {
  if (document.fullscreenElement) {
    fullscreenExpanded = true;
    fullscreenCollapsed = false;
  } else {
    userExpandedChrome = true;
  }
}

export function collapseChromeForFullscreen() {
  if (!document.fullscreenElement || fullscreenExpanded || !toolbarState.connected || isChromeCollapsed()) return;
  setChromeCollapsed(true);
  fullscreenCollapsed = true;
}

function onFullscreenChange() {
  renderFullscreen();
  fullscreenExpanded = false;
  if (document.fullscreenElement) {
    collapseChromeForFullscreen();
    return;
  }
  if (fullscreenCollapsed && isChromeCollapsed()) setChromeCollapsed(false);
  fullscreenCollapsed = false;
}

export function autoCollapseChrome() {
  if (shouldAutoCollapse(window.innerHeight, userExpandedChrome)) setChromeCollapsed(true);
}

export function setToolbarState(next) {
  toolbarState = next;
  renderToolbar();
}

// Move (never copy) a button between the row and the menu, keeping its state.
function place(id, inMenu) {
  const button = $(id);
  const parent = $(inMenu ? 'menu-session' : 'toolbar-session');
  if (button.parentElement !== parent) {
    // Order is fullscreen, then disconnect, wherever they are.
    const after = id === 'toggle-fullscreen' ? $('disconnect') : null;
    parent.insertBefore(button, after?.parentElement === parent ? after : null);
  }
  button.classList.toggle('statusbar__item', inMenu);
  if (inMenu) button.tabIndex = -1;
  else button.removeAttribute('tabindex');
  return button;
}

// Move a whole group between the row and the menu. Menu roles are only valid inside the menu.
function placeGroup(id, inMenu, menuAnchor, barAnchor) {
  const group = $(id);
  const anchor = inMenu ? menuAnchor : barAnchor;
  if (group.parentElement === anchor.parentElement) return;
  anchor.before(group);
  for (const button of group.querySelectorAll('button')) {
    button.classList.toggle('statusbar__item', inMenu);
    const checkable = button.hasAttribute('aria-checked');
    if (inMenu) {
      button.setAttribute('role', checkable ? 'menuitemcheckbox' : 'menuitem');
      button.tabIndex = -1;
    } else {
      if (checkable) button.setAttribute('role', 'switch');
      else button.removeAttribute('role');
      button.removeAttribute('tabindex');
    }
  }
}

function renderFullscreen() {
  const button = $('toggle-fullscreen');
  const inMenu = button.classList.contains('statusbar__item');
  const full = Boolean(document.fullscreenElement);
  if (inMenu) {
    button.setAttribute('role', 'menuitemcheckbox');
    button.setAttribute('aria-checked', String(full));
    button.removeAttribute('aria-pressed');
  } else {
    button.removeAttribute('role');
    button.removeAttribute('aria-checked');
    button.setAttribute('aria-pressed', String(full));
  }
  const label = full && !inMenu ? '離開全螢幕' : '全螢幕';
  button.querySelector('.statusbar__label').textContent = label;
  button.title = label;
}

function renderToolbar() {
  const bar = $('statusbar');
  const width = bar.clientWidth || window.innerWidth; // 0 while collapsed
  const layout = toolbarLayout(width, toolbarState);
  bar.dataset.labels = String(layout.labels);
  bar.dataset.session = String(toolbarState.hasSession);
  $('toolbar-session').hidden = !layout.sessionGroup && !layout.pasteGroup;
  $('paste-group').hidden = !layout.pasteGroup;
  $('menu-connection').hidden = !toolbarState.connected;
  $('menu-session').hidden = !toolbarState.hasSession && layout.fullscreen !== 'menu';
  placeGroup('menu-connection', layout.tools === 'menu', $('menu-session'), $('toolbar-session'));
  placeGroup('recent-connections', layout.recent === 'menu', $('keep-separator'), $('toolbar-spacer'));
  place('toggle-fullscreen', layout.fullscreen === 'menu');
  renderFullscreen();
  const disconnect = place('disconnect', layout.disconnect === 'menu');
  disconnect.hidden = layout.disconnect === 'none';
  if (layout.disconnect === 'menu') disconnect.setAttribute('role', 'menuitem');
  else disconnect.removeAttribute('role');
}

function setToolbarMenu(open) {
  if (!open) hidePeek(); // its button vanishes without a pointerleave
  $('toolbar-menu').hidden = !open;
  $('toolbar-more').setAttribute('aria-expanded', String(open));
}

function menuItems() {
  return [...$('toolbar-menu').querySelectorAll('button')]
    .filter(item => !item.disabled && !item.closest('[hidden]'));
}

function openToolbarMenu(last = false) {
  setToolbarMenu(true);
  menuItems().at(last ? -1 : 0)?.focus();
}

// Esc, outside click and Tab close the menu; arrows move inside it.
function initToolbarMenu() {
  const toggle = $('toolbar-more');
  const menu = $('toolbar-menu');
  const root = toggle.parentElement;
  toggle.addEventListener('click', () => {
    if (menu.hidden) openToolbarMenu();
    else setToolbarMenu(false);
  });
  // Close first and hand focus to the button, so a dialog opened by the item can give it back.
  menu.addEventListener('click', event => {
    if (!event.target.closest('button')) return;
    toggle.focus();
    setToolbarMenu(false);
  }, true);
  root.addEventListener('keydown', event => {
    if (menu.hidden) {
      if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
      event.preventDefault();
      openToolbarMenu(event.key === 'ArrowUp');
      return;
    }
    if (event.key === 'Tab') {
      toggle.focus();
      setToolbarMenu(false);
      return;
    }
    const items = menuItems();
    const index = items.indexOf(document.activeElement);
    const next = {
      ArrowDown: items[(index + 1) % items.length],
      ArrowUp: items.at(index < 0 ? -1 : index - 1),
      Home: items[0],
      End: items.at(-1),
    }[event.key];
    if (next) {
      event.preventDefault();
      next.focus();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      setToolbarMenu(false);
      toggle.focus();
    }
  });
  document.addEventListener('pointerdown', event => {
    if (!menu.hidden && !root.contains(event.target)) setToolbarMenu(false);
  }, true);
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
  if (collapsed) setToolbarMenu(false);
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
  initToolbarMenu();
  window.addEventListener('resize', hidePeek);
  // 狀態列浮在抽屜底部上方；依實際高度留白（含安全區域），固定頁尾才不會被蓋住。
  // 同一個觀察者也依工具列自身寬度重新配置按鈕。
  new ResizeObserver(() => {
    $('library').style.setProperty('--dock-h', $('statusbar').offsetHeight + 'px');
    renderToolbar();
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
  $('terminal').addEventListener('pointerdown', event => {
    if (event.target.closest('#terminal-placeholder button')) return; // moving it now would lose the click
    if (isDrawerOpen() && ($('library').dataset.overlay === 'true' || window.matchMedia('(max-width: 1024px)').matches)) {
      setDrawerOpen(false);
    }
  });
  $('collapse-chrome').addEventListener('click', () => {
    setChromeCollapsed(true);
    $('terminal').focus();
  });
  $('expand-chrome').addEventListener('click', () => {
    noteChromeExpanded();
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
  document.addEventListener('fullscreenchange', onFullscreenChange);
}
