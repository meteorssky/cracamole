// The stage: the remote display plus everything about its state (overlay, status bar, helper keys, clipboard).
import { $, el } from '../util/dom.js';
import { identityText, inspectIdentity, saveIdentity } from './trust.js';
import { endpoint, identityKind, protocolLabel } from '../util/protocols.js';
import { createSession, loadGuacamole } from '../session/guac.js';
import { CTRL_ALT_DEL, KEYS } from '../session/keys.js';
import { resolveWebrtcEnabled } from '../session/webrtc-gate.js';
import { state as appState } from '../state.js';
import { refreshKeys } from '../keystore.js';
import { KEY_PARAM, keyProblem } from '../util/keys.js';
import { toast } from '../ui/toast.js';
import { confirmAction } from '../ui/dialog.js';
import { initHealth, showHealth } from './health.js';
import { hideStats, initStats, refreshStats } from './stats.js';
import { initSysinfo, refreshSysinfo } from './sysinfo.js';
import { initFiles, refreshFiles } from './files.js';
import { clearUploadNotices, releaseFiles, unfinishedUploads } from './file-state.js';
import {
  autoCollapseChrome, collapseChromeForFullscreen, isChromeCollapsed, noteChromeExpanded, setChromeCollapsed, setDrawerOpen, setDrawerOverlay, setToolbarState,
} from './drawer.js';

// Every open connection is a record; only `current` is on screen, the others stay connected.
const sessions = new Map(); // connection id -> record
let current = null; // { connection, session, pane, attempt, identity, state, clipboard, modifiers }
let attempts = 0;
let confirmationPending = false;
let hooks = { onEdit: () => {}, onActive: () => {}, onBackground: () => {}, onSnapshot: () => {}, onTrusted: () => {}, onUploads: () => {} };

const KEEP_KEY = 'cracamole.keepSessions';
const KEEP_CHOICES = [1, 3, 5, 8]; // 1 = switching disconnects
const KEEP_DEFAULT = 3; // going back to the library must not end the session
let keepLimit = KEEP_DEFAULT;

const alive = record => record.state === 'connecting' || record.state === 'connected';
const retaining = () => keepLimit > 1;

// Added to a confirmation when going ahead would cancel uploads.
function uploadWarning(records) {
  const count = records.reduce((total, record) => total + unfinishedUploads(record), 0);
  return count ? `有 ${count} 個上傳尚未完成，會一併取消。` : '';
}

function setStatus(text, dotState) {
  $('terminal-status').textContent = text;
  for (const id of ['status-dot', 'chip-dot', 'pill-dot', 'overlay-dot']) $(id).dataset.state = dotState;
  $('overlay-state').textContent = text;
  $('pill-status').textContent = text;
  hooks.onActive(current?.connection.id ?? null, dotState, text, new Set(sessions.keys()));
}

function setControls(connected) {
  for (const id of ['toggle-clipboard', 'toggle-keybar', 'toggle-stats', 'collapse-chrome']) $(id).disabled = !connected;
  const params = current?.connection.params || {};
  const canPaste = connected && params['read-only'] !== 'true' && params['disable-paste'] !== 'true';
  $('quick-paste').disabled = !canPaste;
  $('paste-clipboard').disabled = !canPaste;
  $('disconnect').disabled = !current;
  setToolbarState({ hasSession: Boolean(current) && current.state !== 'closed', connected });
  showHealth(connected ? current.health : null);
  if (!connected) hideStats();
  else refreshStats();
  if (!connected) hideClipboard();
  refreshSysinfo();
  refreshFiles();
}

// Selecting the old text lets a following Ctrl+V replace it.
function openClipboard() {
  $('clipboard-panel').hidden = false;
  $('toggle-clipboard').setAttribute('aria-expanded', 'true');
  $('clipboard-text').focus();
  $('clipboard-text').select();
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

// Waits before each automatic attempt to reopen a session lost to a suspended page.
const RECOVERY_DELAYS = [0, 3000, 8000];

function showOverlay({
  connecting = false, title, detail = '', tone = 'neutral',
  canRetry = false, canEdit = false, canTrust = false, identity = null,
}) {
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

function hideOverlay() {
  $('overlay').hidden = true;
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
  $('toggle-keybar').setAttribute('aria-checked', String(visible));
}

function onSessionState(record, state, info) {
  if (sessions.get(record.connection.id) !== record) return;
  record.state = state;
  const cancelled = state === 'closed' && releaseFiles(record);
  if (record !== current) {
    onBackgroundState(record, state, info, cancelled);
    return;
  }
  const connection = record.connection;
  if (state === 'connecting') {
    setStatus('正在連線…', 'connecting');
    showOverlay({ connecting: true, title: '正在連線到 ' + connection.name + '…' });
    return;
  }
  if (state === 'connected') {
    if (record.recovery) {
      record.recovery = 0;
      toast('連線曾因分頁暫停而中斷，已自動重新連線');
    }
    hideOverlay();
    setStatus('已連線', 'connected');
    setControls(true);
    if (!record.autoCollapsed) {
      record.autoCollapsed = true;
      autoCollapseChrome();
    }
    collapseChromeForFullscreen();
    current.session.focus();
    return;
  }
  setControls(false);
  setKeybarVisible(false);
  setChromeCollapsed(false);
  if (info.reason === 'user') {
    setStatus('未連線', 'idle');
    return;
  }
  setStatus(info.status, info.tone === 'error' ? 'error' : 'closed');
  showOverlay(explainMissingCredentials(connection, info));
  if (info.reason === 'suspended') {
    recover(record, RECOVERY_DELAYS.length);
    return;
  }
  // Right after waking the network may not be back yet; anything else needs a person.
  if (record.recovery > 1 && (info.reason === 'network' || info.reason === 'timeout' || info.reason === 'not-found')) {
    recover(record, record.recovery - 1);
    return;
  }
  if (
    info.reason === 'upstream' &&
    (identityKind(connection.protocol) === 'host-key' ||
      (identityKind(connection.protocol) === 'certificate' &&
        (connection.params['ignore-cert'] !== 'true' || connection.params['server-cert-sha256'])))
  ) {
    const target = current;
    inspectIdentity(target, () => current === target, showOverlay,
      status => setStatus(status, 'error'));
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

// A hidden session that ends is dropped; opening it again reconnects and shows any error.
function onBackgroundState(record, state, info, cancelled) {
  const { id, name } = record.connection;
  if (state === 'connected') {
    hooks.onBackground(id, 'connected', '已連線');
  } else if (state === 'closed') {
    destroy(record);
    hooks.onBackground(id, info.tone === 'error' ? 'error' : 'closed', info.status || '連線已結束');
    // The toast about cancelled uploads already names the connection; do not replace it.
    if (!cancelled) toast('「' + name + '」的背景連線已中斷');
  }
}

function destroy(record) {
  if (sessions.get(record.connection.id) === record) {
    sessions.delete(record.connection.id);
    hooks.onSnapshot(record.connection.id, null);
  }
  releaseFiles(record); // the one place where a session ends from this side
  record.session?.dispose();
  record.pane.remove();
}

// Least recently shown first, excluding `keep`.
function surplus(limit, keep) {
  const others = [...sessions.values()].filter(record => record !== keep && alive(record));
  others.sort((a, b) => a.shownAt - b.shownAt);
  return others.slice(0, Math.max(0, others.length - limit));
}

function drop(record) {
  destroy(record);
  hooks.onBackground(record.connection.id, 'closed', '連線已結束');
}

function resetStage() {
  hideOverlay();
  setControls(false);
  setKeybarVisible(false);
  setChromeCollapsed(false);
  setDrawerOverlay(false);
  $('terminal-placeholder').hidden = false;
  $('session-chip').hidden = true;
  $('back-to-menu').hidden = true;
  $('send-cad').hidden = true;
  $('status-meta').textContent = '';
  $('overlay-endpoint').textContent = '';
  $('clipboard-text').value = '';
  setStatus('未連線', 'idle');
  setDrawerOpen(true);
}

// Take a fresh still picture of a session that is running in the background.
export function refreshSnapshot(id) {
  const record = sessions.get(id);
  if (record?.state === 'connected') hooks.onSnapshot(id, () => record.session.snapshot());
}

// Take the current session off screen without disconnecting it.
function detach() {
  const record = current;
  if (!record) return;
  if (!alive(record)) {
    destroy(record);
  } else {
    // The still picture for the library; it can only be taken before the pane is hidden.
    refreshSnapshot(record.connection.id);
    record.session?.release();
    record.pane.dataset.hidden = 'true';
  }
  current = null;
}

function show(record) {
  const { connection } = record;
  current = record;
  record.shownAt = ++attempts;
  delete record.pane.dataset.hidden;
  if (history.state?.cracamole !== 'session') {
    history.replaceState({ cracamole: 'menu' }, '');
    history.pushState({ cracamole: 'session', id: connection.id }, '', '#session');
  }
  setDrawerOverlay(true);
  setDrawerOpen(false);
  hideOverlay();
  $('terminal-placeholder').hidden = true;
  $('session-chip').hidden = false;
  $('session-chip').title = connection.name + '｜' + protocolLabel(connection.protocol) + ' · ' + endpoint(connection);
  $('back-to-menu').hidden = false;
  const meta = protocolLabel(connection.protocol) + ' · ' + endpoint(connection);
  $('terminal-name').textContent = connection.name;
  $('pill-name').textContent = connection.name;
  $('status-meta').textContent = meta;
  $('overlay-endpoint').textContent = meta;
  $('send-cad').hidden = connection.protocol !== 'rdp';
  $('clipboard-text').value = record.clipboard;
  renderKeybar(record.modifiers);
  setControls(false);
  onSessionState(record, record.state);
}

export async function openSession(connection, { webrtc, recovery } = {}) {
  const existing = sessions.get(connection.id);
  if (current && current === existing && current.state === 'connected') {
    setDrawerOpen(false);
    current.session.focus();
    return;
  }
  const reuse = existing && existing !== current && alive(existing) ? existing : null;
  const evict = surplus(keepLimit - 1, existing);
  if (evict.some(record => record.state === 'connected')) {
    if (confirmationPending) return;
    confirmationPending = true;
    const names = evict.map(record => '「' + record.connection.name + '」').join('、');
    const warning = uploadWarning(evict);
    const before = current;
    let confirmed;
    try {
      confirmed = await confirmAction(retaining()
        ? { title: '已達保持連線上限', message: '開啟「' + connection.name + '」會中斷最久未使用的' + names + '。' + warning, confirmLabel: '中斷並開啟' }
        : { title: '切換連線？', message: '切換至「' + connection.name + '」會中斷' + names + '。' + warning, confirmLabel: '中斷並切換' });
    } finally {
      confirmationPending = false;
    }
    if (!confirmed || current !== before) return;
  }
  for (const record of evict) {
    if (record === current) current = null;
    drop(record);
  }
  if (reuse) {
    if (current !== reuse) detach();
    show(reuse);
    return;
  }
  detach();
  if (sessions.has(connection.id)) destroy(sessions.get(connection.id));
  await start(connection, { webrtc, recovery });
}

async function start(connection, { webrtc, recovery = 0 } = {}) {
  const pane = el('div', { class: 'terminal-pane', tabindex: '-1' });
  $('terminal').append(pane);
  const record = {
    connection, session: null, pane, attempt: ++attempts, identity: null, state: 'connecting',
    clipboard: '', modifiers: { ctrl: false, alt: false }, shownAt: 0,
    health: null,
    recovery, // automatic attempts left, this one included; 0: opened by a person
  };
  sessions.set(connection.id, record);
  show(record);
  if (!await checkKey(record)) return;
  try {
    await loadGuacamole();
  } catch {
    if (sessions.get(connection.id) !== record) return;
    if (current !== record) {
      drop(record);
      return;
    }
    record.state = 'closed';
    setControls(false);
    setStatus('載入失敗', 'error');
    showOverlay({
      title: '無法載入連線元件',
      detail: '請檢查網路或重新整理頁面，然後再試一次。',
      tone: 'error',
      canRetry: true,
    });
    return;
  }
  if (sessions.get(connection.id) !== record) return;
  // The server-side switch (CRACAMOLE_WEBRTC) is a hard gate; the per-session
  // request can only narrow it. The fallback reopen passes `false`.
  const webrtcEnabled = resolveWebrtcEnabled(webrtc, appState.get('webrtcEnabled'));
  record.session = createSession({
    connection,
    mount: pane,
    webrtc: webrtcEnabled,
    onRetryWithoutWebrtc: () => retryWithoutWebrtc(record),
    onState: (state, info) => onSessionState(record, state, info),
    onClipboard: text => {
      record.clipboard = text;
      if (current === record) $('clipboard-text').value = text;
    },
    onClipboardError: message => toast(message),
    onHealth: level => {
      record.health = level;
      if (current === record) showHealth(level);
    },
    onModifiers: modifiers => {
      record.modifiers = modifiers;
      if (current === record) renderKeybar(modifiers);
    },
    onEscape: () => {
      if (isChromeCollapsed()) noteChromeExpanded();
      setChromeCollapsed(false);
      $('toggle-library').focus();
    },
  });
  if (current !== record) return;
  if (window.matchMedia('(pointer: coarse)').matches) setKeybarVisible(true);
}

// 瀏覽器讀不到 WebSocket 升級失敗的內容，因此開隧道前先確認引用的金鑰還在。
// 回傳 false 表示不得開啟（已顯示原因，或這個工作階段已被取代）。
async function checkKey(record) {
  const { id } = record.connection;
  // 伺服器依保存的設定開隧道，所以核對最新的那一份，而不是開啟時手上的物件。
  const latest = (appState.get('connections') || []).find(item => item.id === id);
  if (latest) record.connection = latest;
  const keyId = record.connection.params[KEY_PARAM];
  if (!keyId) return true;
  const keys = await refreshKeys();
  const problem = keyProblem(keys, keyId);
  if (sessions.get(id) !== record) return false;
  if (!problem) return true;
  if (current !== record) {
    drop(record);
    toast('「' + record.connection.name + '」：' + problem.status);
    return false;
  }
  record.state = 'closed';
  setControls(false);
  setStatus(problem.status, 'error');
  showOverlay({
    title: problem.title, detail: problem.detail, tone: 'error', canRetry: true, canEdit: true,
  });
  // 剛從睡眠醒來時網路可能還沒恢復；讀不到清單不代表金鑰有問題。
  if (!keys && record.recovery > 1) recover(record, record.recovery - 1);
  return false;
}

// WebRTC negotiation failed: reopen the same connection on the classic display
// path. The reopen carries webrtc:false, so the fallback cannot loop.
function retryWithoutWebrtc(record) {
  if (sessions.get(record.connection.id) !== record) return;
  const wasCurrent = current === record;
  if (current === record) current = null;
  destroy(record);
  if (wasCurrent) openSession(record.connection, { webrtc: false, recovery: record.recovery });
}

// Same host, fresh connection: the way out of a session that is up but no longer usable.
function reconnect({ recovery = 0 } = {}) {
  if (!current) return;
  const record = current;
  current = null;
  destroy(record);
  openSession(record.connection, { recovery });
}

// Reopen a session that ended because the page was suspended, as soon as someone is looking: a
// hidden tab would only be suspended again. `left` counts the attempts still allowed. The overlay
// stays usable meanwhile; whatever the person chooses there wins.
function recover(record, left) {
  const go = () => {
    if (current !== record || record.state !== 'closed') return;
    if (document.hidden) {
      document.addEventListener('visibilitychange', go, { once: true });
      return;
    }
    reconnect({ recovery: left });
  };
  setTimeout(go, RECOVERY_DELAYS[RECOVERY_DELAYS.length - left]);
}

export function closeSession({ fromHistory = false } = {}) {
  if (!current) return;
  const record = current;
  current = null;
  destroy(record);
  leave(fromHistory);
}

// Asks before going back to the library ends the session on screen.
async function confirmLeave(target) {
  if (confirmationPending) return false;
  confirmationPending = true;
  try {
    return await confirmAction({
      title: '返回連線庫？',
      message: '返回連線庫會中斷「' + target.connection.name + '」。' + uploadWarning([target]),
      confirmLabel: '中斷並返回',
    }) && current === target;
  } finally {
    confirmationPending = false;
  }
}

// Back to the library; with retention enabled the session keeps running in the background.
async function leaveSession({ fromHistory = false } = {}) {
  if (retaining() && current && alive(current)) {
    detach();
    leave(fromHistory);
    return;
  }
  // The back button asks only when uploads would be lost; history navigation asks in popstate.
  if (current && uploadWarning([current]) && !await confirmLeave(current)) return;
  closeSession({ fromHistory });
}

function leave(fromHistory) {
  if (!fromHistory && location.hash === '#session') {
    history.replaceState({ cracamole: 'menu' }, '', location.pathname + location.search);
  }
  resetStage();
}

// Drop one connection wherever it is (deleted), or every session (logout).
export function discardSession(id) {
  if (current?.connection.id === id) closeSession();
  else if (sessions.has(id)) drop(sessions.get(id));
}

export function closeAllSessions() {
  clearUploadNotices(); // the ones about to be cancelled are still announced
  for (const record of [...sessions.values()]) if (record !== current) drop(record);
  closeSession();
}

function initKeepLimit() {
  const options = [...$('keep-sessions').querySelectorAll('[data-keep]')];
  const render = () => {
    for (const option of options) {
      option.setAttribute('aria-checked', String(Number(option.dataset.keep) === keepLimit));
    }
  };
  let stored = KEEP_DEFAULT;
  try {
    stored = Number(localStorage.getItem(KEEP_KEY));
  } catch { /* storage may be blocked */ }
  keepLimit = KEEP_CHOICES.includes(stored) ? stored : KEEP_DEFAULT;
  render();
  for (const option of options) {
    option.addEventListener('click', async () => {
      const next = Number(option.dataset.keep);
      // The session on screen always counts as one of the kept ones.
      const excess = () => surplus(current ? next - 1 : next > 1 ? next : 0, current);
      const warning = uploadWarning(excess());
      if (warning) {
        if (confirmationPending) return;
        confirmationPending = true;
        const names = excess().map(record => '「' + record.connection.name + '」').join('、');
        let confirmed;
        try {
          confirmed = await confirmAction({
            title: '調低保持連線上限？',
            message: '調低上限會中斷' + names + '。' + warning,
            confirmLabel: '中斷並調整',
          });
        } finally {
          confirmationPending = false;
        }
        if (!confirmed) return;
      }
      keepLimit = next;
      render();
      try {
        localStorage.setItem(KEEP_KEY, String(keepLimit));
      } catch { /* keep for this page only */ }
      for (const record of excess()) drop(record);
    });
  }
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
  setStatus('未連線', 'idle');
  initKeepLimit();
  // The container stays the Tab stop; hand its focus to the visible session.
  $('terminal').addEventListener('focus', () => current?.session?.focus());
  if (!history.state?.cracamole) history.replaceState({ cracamole: 'menu' }, '');
  window.addEventListener('popstate', async () => {
    if (!current) {
      setDrawerOpen(true);
      return;
    }
    if (current.state !== 'connected' || retaining()) {
      leaveSession({ fromHistory: true });
      return;
    }
    const target = current;
    history.pushState({ cracamole: 'session', id: target.connection.id }, '', '#session');
    if (await confirmLeave(target)) closeSession();
  });
  $('overlay-trust').addEventListener('click', () => {
    const target = current;
    saveIdentity(target, () => current === target, hooks.onTrusted);
  });
  $('overlay-retry').addEventListener('click', () => current && openSession(current.connection));
  $('overlay-edit').addEventListener('click', () => current && hooks.onEdit(current.connection));
  $('overlay-close').addEventListener('click', () => closeSession());
  $('disconnect').addEventListener('click', () => closeSession());
  $('back-to-menu').addEventListener('click', () => leaveSession());
  $('pill-back').addEventListener('click', () => leaveSession());
  initStats(() => current);
  initHealth(() => reconnect());
  initSysinfo(() => current);
  initFiles(() => current, { onSummary: (id, text) => hooks.onUploads(id, text) });
  $('toggle-keybar').addEventListener('click', () => setKeybarVisible($('keybar').hidden));
  $('send-cad').addEventListener('click', () => current?.session?.sendCombo(CTRL_ALT_DEL));
  $('toggle-clipboard').addEventListener('click', () => {
    if ($('clipboard-panel').hidden) openClipboard();
    else hideClipboard();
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
    let text;
    try {
      text = await navigator.clipboard.readText();
    } catch {
      // HTTP (no navigator.clipboard) or permission denied: let the user paste into the panel.
      if (current === target && target.state === 'connected') openClipboard();
      return;
    }
    if (current === target && target.state === 'connected' && target.session.paste(text)) {
      hideClipboard();
      target.session.focus();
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
    if (![...sessions.values()].some(record => record.state === 'connected')) return;
    event.preventDefault();
    event.returnValue = '';
  });
  window.addEventListener('pagehide', () => {
    for (const record of sessions.values()) {
      releaseFiles(record);
      record.session?.dispose();
    }
  });
}
