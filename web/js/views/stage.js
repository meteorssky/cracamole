// The stage: the remote display plus everything about its state (overlay, status bar, helper keys, clipboard).
import { $, el } from '../util/dom.js';
import { identityText, inspectIdentity, saveIdentity } from './trust.js';
import { endpoint, identityKind, protocolLabel } from '../util/protocols.js';
import { createSession, loadGuacamole } from '../session/guac.js';
import { CTRL_ALT_DEL, KEYS } from '../session/keys.js';
import { toast } from '../ui/toast.js';
import { currentAfterClose, reopenAction, tabForKey } from '../state.js';
import { confirmAction } from '../ui/dialog.js';
import { setChromeCollapsed, setDrawerOpen, setDrawerOverlay } from './drawer.js';

// 每條連線一個 entry：{ id, connection, session, identity, state, status, overlay,
// keybar, modifiers, clipboard, pane, tab }。畫面上的共用元件只反映 current。
const sessions = new Map();
let current = null;
let confirmationPending = false;
let hooks = { onEdit: () => {}, onStatus: () => {}, onCurrent: () => {}, onTrusted: () => {} };

// entry 尚未被關閉或重建；非同步結果回來時用它判斷是否仍有效。
const alive = entry => sessions.get(entry.id) === entry;

function applyStatus({ text, dot }) {
  $('terminal-status').textContent = text;
  for (const id of ['status-dot', 'chip-dot', 'pill-dot', 'overlay-dot']) $(id).dataset.state = dot;
  $('overlay-state').textContent = text;
  $('pill-status').textContent = text;
}

function setStatus(entry, text, dot) {
  entry.status = { text, dot };
  paintTabs();
  hooks.onStatus(entry.id, dot, text);
  if (entry === current) applyStatus(entry.status);
}

function setControls() {
  const connected = current?.state === 'connected';
  for (const id of ['toggle-clipboard', 'toggle-keybar', 'collapse-chrome']) $(id).disabled = !connected;
  const params = current?.connection.params || {};
  const canPaste = connected && params['read-only'] !== 'true' && params['disable-paste'] !== 'true';
  $('quick-paste').disabled = !canPaste;
  $('paste-clipboard').disabled = !canPaste;
  $('disconnect').disabled = !current;
  if (!connected) {
    $('clipboard-panel').hidden = true;
    $('toggle-clipboard').setAttribute('aria-expanded', 'false');
  }
}

function hideClipboard() {
  $('clipboard-panel').hidden = true;
  $('toggle-clipboard').setAttribute('aria-expanded', 'false');
}

function pasteFromPanel() {
  if (current?.session?.paste($('clipboard-text').value)) {
    hideClipboard();
    current.session.focus();
  }
}

function renderOverlay(spec) {
  if (!spec) {
    $('overlay').hidden = true;
    return;
  }
  const {
  connecting = false, title, detail = '', tone = 'neutral',
  canRetry = false, canEdit = false, canTrust = false, identity = null,
  } = spec;
  $('overlay-spinner').hidden = !connecting;
  const heading = $('overlay-title');
  heading.textContent = title;
  heading.dataset.tone = tone;
  $('overlay-detail').textContent = detail;
  $('overlay-detail').hidden = !detail;
  const cert = $('overlay-cert');
  cert.hidden = !identity;
  cert.textContent = identity ? identityText(identity) : '';
  $('overlay-trust').textContent =
    identity?.kind === 'host-key' ? '信任這把主機金鑰並重新連線' : '信任這張憑證並重新連線';
  $('overlay-trust').hidden = !canTrust;
  $('overlay-retry').hidden = !canRetry;
  $('overlay-edit').hidden = !canEdit;
  $('overlay-close').hidden = false;
  $('overlay').hidden = false;
  $('overlay').setAttribute('role', tone === 'error' ? 'alert' : 'status');
}

function setOverlay(entry, spec) {
  entry.overlay = spec;
  if (entry === current) renderOverlay(spec);
}

function renderKeybar(modifiers = { ctrl: false, alt: false }) {
  const buttons = KEYS.map(key =>
    el(
      'button',
      {
        class: 'btn btn--small',
        type: 'button',
        'aria-label': key.aria,
        'aria-pressed': key.modifier ? String(Boolean(modifiers[key.modifier])) : null,
        onmousedown: event => event.preventDefault(),
        onclick: () => {
          if (!current?.session) return;
          if (key.modifier) current.session.toggleModifier(key.modifier);
          else current.session.sendKey(key.keysym);
        },
      },
      key.label,
    ),
  );
  $('keybar').replaceChildren(...buttons);
}

function setKeybarVisible(visible) {
  $('keybar').hidden = !visible;
  $('toggle-keybar').setAttribute('aria-pressed', String(visible));
}

function onSessionState(entry, state, info) {
  if (!alive(entry)) return;
  const { connection } = entry;
  entry.state = state;
  if (state === 'connecting') {
    setStatus(entry, '正在連線…', 'connecting');
    setOverlay(entry, { connecting: true, title: '正在連線到 ' + connection.name + '…' });
    return;
  }
  if (state === 'connected') {
    setOverlay(entry, null);
    setStatus(entry, '已連線', 'connected');
    if (entry === current) {
      setControls();
      entry.session.focus();
    }
    return;
  }
  // 背景分頁只更新自己的狀態，不動前景的控制項、焦點與版面。
  entry.keybar = false;
  if (entry === current) {
    setControls();
    setKeybarVisible(false);
    setChromeCollapsed(false);
  }
  if (info.reason === 'user') {
    setStatus(entry, '未連線', 'idle');
    return;
  }
  setStatus(entry, info.status, info.tone === 'error' ? 'error' : 'closed');
  setOverlay(entry, explainMissingCredentials(connection, info));
  if (
    info.reason === 'upstream' &&
    (identityKind(connection.protocol) === 'host-key' ||
      (identityKind(connection.protocol) === 'certificate' &&
        (connection.params['ignore-cert'] !== 'true' || connection.params['server-cert-sha256'])))
  ) {
    inspectIdentity(entry, () => alive(entry), spec => setOverlay(entry, spec),
      status => setStatus(entry, status, 'error'));
  }
}

// Windows enables NLA by default, which needs the account before the desktop appears.
function explainMissingCredentials(connection, info) {
  if (info.reason !== 'auth' || connection.protocol !== 'rdp') return info;
  const noUser = !connection.params.username;
  const noPassword = !(connection.configured_secrets || []).includes('password');
  if (!noUser && !noPassword) {
    const slash = String.fromCharCode(92);
    return {
      ...info,
      detail:
        info.detail + ' Windows 帳號若屬於網域，請在「編輯連線」填寫網域，或把帳號寫成「網域' + slash + '帳號」。',
    };
  }
  return {
    ...info,
    title: '這條連線還沒有設定' + (noUser ? '帳號' : '密碼'),
    detail:
      'Windows 預設要求先通過網路層級驗證（NLA），必須在連線前提供帳號與密碼。請到「編輯連線」填寫' +
      (noUser && noPassword ? '帳號與密碼' : noUser ? '帳號' : '密碼') +
      '後再連線。',
    canEdit: true,
  };
}

const metaText = connection => protocolLabel(connection.protocol) + ' · ' + endpoint(connection);

function paintTabs() {
  $('session-tabs').hidden = sessions.size === 0;
  for (const entry of sessions.values()) {
    const selected = entry === current;
    const [select, close] = entry.tab.children;
    entry.tab.toggleAttribute('data-active', selected);
    select.setAttribute('aria-selected', String(selected));
    select.title = entry.connection.name + '（' + entry.status.text + '）';
    select.querySelector('.dot').dataset.state = entry.status.dot;
    select.querySelector('.visually-hidden').textContent = '（' + entry.status.text + '）';
    select.tabIndex = close.tabIndex = selected ? 0 : -1;
  }
  $('session-tablist').setAttribute('aria-owns',
    [...sessions.values()].map(entry => entry.tab.firstElementChild.id).join(' '));
}

// 讓共用的狀態列、覆蓋層、輔助鍵與剪貼簿反映 current（沒有工作階段時回到閒置樣貌）。
function renderCurrent() {
  const entry = current;
  $('terminal-placeholder').hidden = sessions.size > 0;
  $('terminal').tabIndex = sessions.size ? -1 : 0;
  $('session-chip').hidden = !entry;
  $('back-to-menu').hidden = !entry;
  $('terminal-name').textContent = entry?.connection.name ?? '準備連線';
  $('pill-name').textContent = entry?.connection.name ?? '';
  const meta = entry ? metaText(entry.connection) : '';
  $('status-meta').textContent = meta;
  $('overlay-endpoint').textContent = meta;
  $('send-cad').hidden = entry?.connection.protocol !== 'rdp';
  $('clipboard-text').value = entry?.clipboard ?? '';
  hideClipboard();
  renderKeybar(entry?.modifiers);
  setKeybarVisible(Boolean(entry?.keybar));
  applyStatus(entry?.status ?? { text: '未連線', dot: 'idle' });
  renderOverlay(entry?.overlay ?? null);
  setControls();
  paintTabs();
}

function switchTo(entry) {
  if (current && current !== entry) {
    current.clipboard = $('clipboard-text').value;
    // 先移走焦點再隱藏，讓鍵盤狀態在 focusout 時重置，不會卡住按鍵。
    if (current.pane.contains(document.activeElement)) document.activeElement.blur();
    current.pane.hidden = true;
  }
  current = entry;
  entry.pane.hidden = false; // ResizeObserver 會在重新顯示時送出正確尺寸
  if (entry.state !== 'connected') setChromeCollapsed(false);
  renderCurrent();
  entry.tab.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  hooks.onCurrent(entry.id);
}

function activate(entry) {
  if (entry !== current) switchTo(entry);
  // 失敗或已結束的分頁不把焦點移到覆蓋層後面的畫面。
  if (entry.state !== 'closed') entry.session?.focus();
}

function createEntry(connection) {
  const entry = {
    id: connection.id, connection, session: null, identity: null, state: 'connecting',
    status: { text: '正在連線…', dot: 'connecting' }, overlay: null,
    keybar: false, modifiers: { ctrl: false, alt: false }, clipboard: '',
  };
  const tabId = 'session-tab-' + connection.id;
  const paneId = 'session-pane-' + connection.id;
  entry.pane = el('div', {
    id: paneId, class: 'terminal-pane', tabindex: '0', role: 'tabpanel', 'aria-labelledby': tabId,
    hidden: true,
  });
  entry.tab = el('div', { class: 'session-tab', role: 'presentation' },
    el('button', {
      id: tabId, class: 'btn btn--quiet btn--small session-tab__select', type: 'button', role: 'tab',
      'aria-controls': paneId, onclick: () => activate(entry),
    },
    el('span', { class: 'dot', 'aria-hidden': 'true' }),
    el('span', { class: 'session-tab__name' }, connection.name),
    el('span', { class: 'visually-hidden' })),
    el('button', {
      class: 'btn btn--quiet btn--small session-tab__close', type: 'button',
      'aria-label': '關閉 ' + connection.name, onclick: () => requestClose(entry),
    }, '×'));
  return entry;
}

function onTabKey(event) {
  const tab = event.target.closest('[role="tab"]');
  if (!tab) return;
  const entries = [...sessions.values()];
  const from = entries.find(entry => entry.tab.contains(tab));
  const id = tabForKey([...sessions.keys()], from?.id, event.key);
  if (id === null) return;
  event.preventDefault();
  for (const entry of entries) {
    for (const button of entry.tab.children) button.tabIndex = entry.id === id ? 0 : -1;
  }
  sessions.get(id).tab.firstElementChild.focus();
}

function release(entry) {
  entry.session?.dispose();
  entry.pane.remove();
}

// 沒有任何工作階段：回到連線庫。
function resetStage() {
  current = null;
  if (location.hash === '#session') {
    history.replaceState({ cracamole: 'menu' }, '', location.pathname + location.search);
  }
  setChromeCollapsed(false);
  setDrawerOverlay(false);
  renderCurrent();
  hooks.onCurrent(null);
  setDrawerOpen(true);
}

function closeEntry(entry) {
  if (!alive(entry)) return;
  const nextId = currentAfterClose([...sessions.keys()], entry.id, current?.id ?? null);
  const wasCurrent = entry === current;
  const hadTabFocus = $('session-tabs').contains(document.activeElement);
  release(entry);
  entry.tab.remove();
  sessions.delete(entry.id);
  hooks.onStatus(entry.id, 'idle', '未連線');
  if (!sessions.size) {
    resetStage();
    return;
  }
  if (wasCurrent) {
    current = null;
    setChromeCollapsed(false);
    switchTo(sessions.get(nextId));
  } else paintTabs();
  if (hadTabFocus) current.tab.firstElementChild.focus();
  else if (wasCurrent && current.state !== 'closed') current.session?.focus();
}

// 分頁上的 ×：已連線者先確認。
async function requestClose(entry) {
  if (entry.state === 'connected') {
    if (confirmationPending) return;
    confirmationPending = true;
    let confirmed;
    try {
      confirmed = await confirmAction({
        title: '中斷「' + entry.connection.name + '」？',
        message: '這會結束這條工作階段，其他分頁不受影響。',
        confirmLabel: '中斷連線',
      });
    } finally {
      confirmationPending = false;
    }
    if (!confirmed) return;
  }
  closeEntry(entry);
}

function showLibrary() {
  setChromeCollapsed(false);
  setDrawerOpen(true);
}

export async function openSession(connection) {
  const existing = sessions.get(connection.id);
  if (reopenAction(existing?.state) === 'switch') {
    setDrawerOpen(false);
    activate(existing);
    return;
  }
  const entry = createEntry(connection);
  if (existing) {
    // Map 覆寫同一個鍵會保留順序，分頁停在原位。
    release(existing);
    existing.tab.replaceWith(entry.tab);
    if (current === existing) current = null;
  } else $('session-tabs').append(entry.tab);
  sessions.set(entry.id, entry);
  $('terminal').append(entry.pane);
  if (history.state?.cracamole !== 'session') {
    history.replaceState({ cracamole: 'menu' }, '');
    history.pushState({ cracamole: 'session', id: connection.id }, '', '#session');
  }
  setDrawerOverlay(true);
  setDrawerOpen(false);
  switchTo(entry);
  onSessionState(entry, 'connecting');
  try {
    await loadGuacamole();
  } catch {
    if (!alive(entry)) return;
    entry.state = 'closed';
    setStatus(entry, '載入失敗', 'error');
    setOverlay(entry, {
      title: '無法載入連線元件',
      detail: '請檢查網路或重新整理頁面，然後再試一次。',
      tone: 'error',
      canRetry: true,
    });
    return;
  }
  if (!alive(entry)) return;
  entry.session = createSession({
    connection,
    mount: entry.pane,
    onState: (state, info) => onSessionState(entry, state, info),
    onClipboard: text => {
      entry.clipboard = text;
      if (entry === current) $('clipboard-text').value = text;
    },
    onClipboardError: message => toast(entry === current ? message : connection.name + '：' + message),
    onModifiers: modifiers => {
      entry.modifiers = modifiers;
      if (entry === current) renderKeybar(modifiers);
    },
    onEscape: () => {
      setChromeCollapsed(false);
      $('toggle-library').focus();
    },
  });
  if (window.matchMedia('(pointer: coarse)').matches) {
    entry.keybar = true;
    if (entry === current) setKeybarVisible(true);
  }
}

export function hasSession(id) {
  return sessions.has(id);
}

export function closeSessionFor(id) {
  const entry = sessions.get(id);
  if (entry) closeEntry(entry);
}

export function closeAllSessions() {
  if (!sessions.size) return;
  for (const entry of sessions.values()) {
    release(entry);
    entry.tab.remove();
    hooks.onStatus(entry.id, 'idle', '未連線');
  }
  sessions.clear();
  resetStage();
}

export function activeConnectionId() {
  return current?.id ?? null;
}

export function showEmptyGuidance(hasConnections) {
  $('empty-actions').hidden = hasConnections;
  $('empty-title').textContent = hasConnections ? '選擇一台主機' : '新增你的第一台主機';
  $('empty-text').textContent = hasConnections
    ? '從左側連線庫選擇主機，終端機會在這裡開啟。'
    : '選擇協定並填寫主機資訊，儲存後就能從這裡連線。';
}

export function initStage(callbacks) {
  hooks = callbacks;
  applyStatus({ text: '未連線', dot: 'idle' });
  if (!history.state?.cracamole) history.replaceState({ cracamole: 'menu' }, '');
  window.addEventListener('popstate', () => {
    if (current) {
      history.pushState({ cracamole: 'session', id: current.id }, '', '#session');
      showLibrary();
    } else setDrawerOpen(true);
  });
  $('session-tabs').addEventListener('keydown', onTabKey);
  $('overlay-trust').addEventListener('click', () => {
    const target = current;
    if (target) saveIdentity(target, () => alive(target), hooks.onTrusted);
  });
  $('overlay-retry').addEventListener('click', () => current && openSession(current.connection));
  $('overlay-edit').addEventListener('click', () => current && hooks.onEdit(current.connection));
  $('overlay-close').addEventListener('click', () => {
    if (!current) return;
    // 連線中只是回到連線庫；失敗或已結束的分頁一併關閉。
    if (current.state === 'closed') closeEntry(current);
    showLibrary();
  });
  $('disconnect').addEventListener('click', () => current && closeEntry(current));
  $('back-to-menu').addEventListener('click', showLibrary);
  $('pill-back').addEventListener('click', () => {
    showLibrary();
    $('toggle-library').focus();
  });
  $('toggle-keybar').addEventListener('click', () => {
    if (!current) return;
    current.keybar = $('keybar').hidden;
    setKeybarVisible(current.keybar);
  });
  $('send-cad').addEventListener('click', () => current?.session?.sendCombo(CTRL_ALT_DEL));
  $('toggle-clipboard').addEventListener('click', () => {
    const panel = $('clipboard-panel');
    panel.hidden = !panel.hidden;
    $('toggle-clipboard').setAttribute('aria-expanded', String(!panel.hidden));
    if (!panel.hidden) $('clipboard-text').focus();
  });
  $('paste-clipboard').addEventListener('click', pasteFromPanel);
  $('clipboard-panel').addEventListener('keydown', event => {
    if (event.key === 'Escape') {
      event.preventDefault();
      hideClipboard();
      current?.session?.focus();
    } else if (event.key === 'Enter' && event.ctrlKey && !$('paste-clipboard').disabled) {
      event.preventDefault();
      pasteFromPanel();
    }
  });
  $('quick-paste').addEventListener('click', async () => {
    const target = current;
    if (!target || target.state !== 'connected') return;
    try {
      const text = await navigator.clipboard.readText();
      if (current === target && target.state === 'connected' && target.session.paste(text)) {
        hideClipboard();
        target.session.focus();
      }
    } catch {
      toast('無法讀取本機剪貼簿，請開啟剪貼簿面板後手動貼入。');
    }
  });
  $('copy-clipboard').addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText($('clipboard-text').value);
      toast('已複製');
    } catch {
      $('clipboard-text').select();
      toast('瀏覽器不允許自動複製，請手動複製所選內容。');
    }
  });
  window.addEventListener('beforeunload', event => {
    if (![...sessions.values()].some(entry => entry.state === 'connected')) return;
    event.preventDefault();
    event.returnValue = '';
  });
  window.addEventListener('pagehide', () => {
    for (const entry of sessions.values()) entry.session?.dispose();
  });
}
