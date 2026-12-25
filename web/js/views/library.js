import { $, el } from '../util/dom.js';
import { state } from '../state.js';
import { defaultPort, endpoint, protocolLabel, quickAddress } from '../util/protocols.js';
import { keyReferenceText } from '../util/keys.js';
import { closeCardMenu, openCardMenu, openCardMenuId, setDrawerOpen } from './drawer.js';
import { renderHome } from './home.js';
import { attachPeek, hidePeek } from './peek.js';

let connections = [];
let active = { id: null, dot: 'idle', text: '' };
const recentUsed = new Map();
let lastUsed = {}; // connection id -> epoch ms
const LAST_USED_KEY = 'cracamole.lastUsed';
const statuses = new Map();
const uploads = new Map(); // connection id -> upload counts of its session, as text
const snapshots = new Map(); // connection id -> { canvas, time }; memory only
const SNAPSHOT_KEY = 'cracamole.snapshots';
let snapshotsOn = true;
let pinned = new Set();
let collapsed = new Set();
let selectedFilter = 'all';
let sequence = 0;
let handlers = {};
const PINNED_GROUP = JSON.stringify(['pinned']);
const UNGROUPED = JSON.stringify(['ungrouped']);
const namedGroup = name => JSON.stringify(['group', name]);
const COLLAPSED_KEY = 'cracamole-collapsed-groups-v2';

function readSet(key) {
  try {
    const value = JSON.parse(localStorage.getItem(key) || '[]');
    return new Set(Array.isArray(value) ? value.filter(item => typeof item === 'string') : []);
  } catch {
    return new Set();
  }
}

function saveSet(key, values) {
  try {
    localStorage.setItem(key, JSON.stringify([...values]));
  } catch {
    // 功能仍可在目前分頁使用，瀏覽器可能禁止本機儲存。
  }
}

function rememberRecent(id) {
  recentUsed.delete(id);
  recentUsed.set(id, ++sequence);
  while (recentUsed.size > 50) recentUsed.delete(recentUsed.keys().next().value);
  saveSet('cracamole-recent', recentUsed.keys());
  lastUsed = Object.fromEntries(Object.entries({ ...lastUsed, [id]: Date.now() })
    .filter(([key]) => recentUsed.has(key)));
  try {
    localStorage.setItem(LAST_USED_KEY, JSON.stringify(lastUsed));
  } catch { /* storage may be blocked */ }
}

function readLastUsed() {
  try {
    const value = JSON.parse(localStorage.getItem(LAST_USED_KEY) || '{}');
    return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
  } catch {
    return {};
  }
}

function groupName(connection) {
  const slash = connection.name.indexOf('/');
  return slash > 0 ? connection.name.slice(0, slash).trim() || null : null;
}

function displayName(connection, inPinnedGroup) {
  if (inPinnedGroup || groupName(connection) === null) return connection.name;
  return connection.name.slice(connection.name.indexOf('/') + 1).trim() || connection.name;
}

function readCollapsed() {
  try {
    if (localStorage.getItem(COLLAPSED_KEY) !== null) return readSet(COLLAPSED_KEY);
  } catch {
    return new Set();
  }
  const migrated = new Set();
  for (const name of readSet('cracamole-collapsed-groups')) {
    migrated.add(namedGroup(name));
    if (name === '未分類') migrated.add(UNGROUPED);
    if (name === '★ 常用釘選') migrated.add(PINNED_GROUP);
  }
  saveSet(COLLAPSED_KEY, migrated);
  return migrated;
}

function exactConnections(target) {
  return connections.filter(connection =>
    connection.protocol === target.protocol &&
    (connection.params.hostname || '').toLowerCase() === target.hostname.toLowerCase() &&
    (connection.params.username || '') === target.username &&
    (target.protocol !== 'rdp' || (connection.params.domain || '') === target.domain) &&
    (connection.params.port || defaultPort(connection.protocol)) ===
      (target.port || defaultPort(target.protocol)),
  );
}

function quickCandidate(query, visible) {
  const target = quickAddress(query);
  if (!target || (!target.explicit && visible.length) || exactConnections(target).length) return null;
  return target;
}

function matches(connection, query) {
  if (!query) return true;
  const haystack = [
    connection.name,
    groupName(connection) || '未分類',
    connection.params.hostname,
    connection.params.username || '',
    connection.protocol,
    protocolLabel(connection.protocol),
  ]
    .join(' ')
    .toLowerCase();
  return haystack.includes(query);
}

function sorted(list) {
  return [...list].sort((a, b) => {
    const ra = recentUsed.get(a.id) || 0;
    const rb = recentUsed.get(b.id) || 0;
    if (ra !== rb) return rb - ra;
    return a.name.localeCompare(b.name, 'zh-Hant');
  });
}

// 篩選判斷（不依賴 DOM）：篩選（全部／最近）∩ 搜尋。
// exactIds 是搜尋列輸入完整目的地時比對到的連線，只放寬文字搜尋，不放寬篩選。
export function isVisible(connection, {
  filter = 'all', query = '', exactIds = new Set(), recent = new Set(),
} = {}) {
  return (filter !== 'recent' || recent.has(connection.id)) &&
    (matches(connection, query) || exactIds.has(connection.id));
}

// 「已開啟」清單只由 statuses 推導，不受搜尋與篩選影響。
export function openConnections(list, statuses) {
  return list.flatMap(connection => {
    const status = statuses.get(connection.id);
    return ['connected', 'connecting'].includes(status?.dot) ? [{ connection, status }] : [];
  });
}

function matchesFilter(connection, query = '', exactIds = new Set()) {
  return isVisible(connection, { filter: selectedFilter, query, exactIds, recent: recentUsed });
}

function groupKeys() {
  return new Set(connections.filter(connection => matchesFilter(connection)).map(connection => {
    if (pinned.has(connection.id)) return PINNED_GROUP;
    const name = groupName(connection);
    return name === null ? UNGROUPED : namedGroup(name);
  }));
}

function updateGroupToggle() {
  const groups = groupKeys();
  const toggle = $('toggle-groups');
  toggle.disabled = !groups.size || Boolean($('library-search').value.trim());
  const allCollapsed = groups.size > 0 && [...groups].every(key => collapsed.has(key));
  const label = allCollapsed ? '全部展開' : '全部折疊';
  toggle.setAttribute('aria-label', label);
  toggle.title = label;
  toggle.dataset.collapsed = String(allCollapsed);
}

function renderRecent() {
  const recent = sorted(connections.filter(connection =>
    connection.id !== active.id && recentUsed.has(connection.id),
  )).slice(0, 3);
  hidePeek();
  const nav = $('recent-connections');
  const inMenu = Boolean(nav.closest('#toolbar-menu')); // drawer.js moves the group by width
  nav.hidden = recent.length === 0;
  nav.replaceChildren(...recent.map(connection => {
    const status = openConnections([connection], statuses)[0]?.status;
    const button = el('button', {
      class: 'btn btn--quiet btn--small recent-connections__button' + (inMenu ? ' statusbar__item' : ''),
      type: 'button',
      role: inMenu ? 'menuitem' : null,
      tabindex: inMenu ? '-1' : null,
      title: connection.name,
      'aria-label': '最近連線 ' + connection.name + (status ? '（' + status.text + '）' : ''),
      onclick: () => handlers.onOpen(connection),
    }, status ? el('span', { class: 'dot', 'data-state': status.dot, 'aria-hidden': 'true' }) : null,
    el('span', { class: 'recent-connections__name' }, connection.name));
    if (status) {
      attachPeek(button, connection.name, () => {
        handlers.onPeek(connection.id); // refresh it first: a hidden session keeps receiving its screen
        return snapshots.get(connection.id);
      });
    }
    return button;
  }));
}

const ICONS = {
  trusted: ['M12 3l7 3v5c0 4.5-3 8.5-7 10-4-1.5-7-5.5-7-10V6z', 'M9 12l2 2 4-4'],
  pinnedIdentity: ['M12 3l7 3v5c0 4.5-3 8.5-7 10-4-1.5-7-5.5-7-10V6z', 'M12 8v5', 'M12 16v.01'],
  readOnly: ['M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6-10-6-10-6z', 'M12 9.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 1 0 0-5'],
};

function policyIcon(name, label, kind = null) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  for (const [key, value] of Object.entries({
    width: '14', height: '14', viewBox: '0 0 24 24', 'aria-hidden': 'true', fill: 'none',
    stroke: 'currentColor', 'stroke-width': '2', 'stroke-linecap': 'round', 'stroke-linejoin': 'round',
  })) svg.setAttribute(key, value);
  for (const d of ICONS[name]) {
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', d);
    svg.append(path);
  }
  return el('span', { class: 'card__policy', title: label, 'data-kind': kind },
    svg, el('span', { class: 'visually-hidden' }, label));
}

// 閒置只留燈號（文字給螢幕閱讀器）；其他狀態一併顯示文字，不只靠顏色。
function statusDot(status) {
  return el('span', { class: 'card__status', title: status.text },
    el('span', { class: 'dot', 'data-state': status.dot, 'aria-hidden': 'true' }),
    el('span', { class: status.dot === 'idle' ? 'visually-hidden' : 'card__status-text' },
      status.text));
}

// Rebuild a list of open connections without losing keyboard focus.
function replaceOpen(list, items) {
  const focusedId = list.contains(document.activeElement) ? document.activeElement.dataset.openId : null;
  list.replaceChildren(...items);
  if (!focusedId) return;
  const button = [...list.querySelectorAll('button')].find(item => item.dataset.openId === focusedId);
  (button || $('library-search')).focus({ preventScroll: true });
}

function openProps(connection, status, extra) {
  return {
    type: 'button', 'data-open-id': connection.id,
    title: [connection.name, endpoint(connection),
      keyReferenceText(connection, state.get('keys')), status.text, uploads.get(connection.id), extra]
      .filter(Boolean).join('\n'),
    onclick: () => handlers.onOpen(connection),
  };
}

// Text, not colour; not a live region, so progress is never read out on its own.
function uploadNote(id, props = {}) {
  const text = uploads.get(id);
  return text ? el('span', { class: 'card__uploads', ...props }, text) : null;
}

function renderOpen() {
  const section = $('open-connections');
  const items = openConnections(sorted(connections), statuses);
  section.hidden = items.length === 0;
  $('open-connections-title').textContent = '已開啟（' + items.length + '）';
  const badge = connection => el('span', { class: 'badge', 'data-protocol': connection.protocol },
    protocolLabel(connection.protocol));
  const name = (className, connection) => el('span', { class: className },
    el('span', { class: 'visually-hidden' }, '切換至 '), connection.name);
  replaceOpen(section.querySelector('ul'), items.map(({ connection, status }) => el('li', {},
    el('button', {
      ...openProps(connection, status), class: 'open-list__item',
      'data-active': connection.id === active.id ? 'true' : null,
    }, name('open-list__name', connection), statusDot(status), uploadNote(connection.id),
    badge(connection)))));

  const openIds = new Set(items.map(({ connection }) => connection.id));
  renderHome({
    connections,
    recent: sorted(connections.filter(item => recentUsed.has(item.id) && !openIds.has(item.id))),
    openCount: items.length,
    lastUsed: id => lastUsed[id],
    onOpen: connection => handlers.onOpen(connection),
  });
  // The same connections as large pictures on the empty stage.
  const previews = $('open-previews');
  previews.hidden = !snapshotsOn || items.length === 0;
  replaceOpen(previews.querySelector('ul'), previews.hidden ? [] : items.map(({ connection, status }) => {
    const shot = snapshots.get(connection.id);
    return el('li', { class: 'preview' },
      el('button', {
        ...openProps(connection, status, shot ? '畫面擷取於 ' + shot.time : null), class: 'preview__open',
      },
      el('span', { class: 'preview__picture' }, shot ? shot.canvas : '尚無畫面'),
      el('span', { class: 'preview__bar' },
        name('preview__name', connection), statusDot(status), uploadNote(connection.id), badge(connection),
        shot ? el('span', { class: 'preview__time' }, shot.time) : null)));
  }));
}

function togglePin(id) {
  if (pinned.has(id)) pinned.delete(id);
  else pinned.add(id);
  saveSet('cracamole-pinned', pinned);
  renderLibrary();
}

function cardMenuItems(connection, inPinnedGroup) {
  const name = connection.name;
  const isPinned = pinned.has(connection.id);
  const group = groupName(connection);
  return [
    { action: 'edit', text: '編輯', label: '編輯 ' + name, run: () => handlers.onEdit(connection) },
    { action: 'duplicate', text: '複製', label: '複製 ' + name,
      run: () => handlers.onDuplicate(connection) },
    { action: 'pin', text: isPinned ? '取消釘選' : '釘選',
      label: (isPinned ? '取消釘選 ' : '釘選 ') + name, run: () => togglePin(connection.id) },
    inPinnedGroup && group ? { action: 'rename-group', text: '重新命名群組',
      label: '重新命名群組 ' + group, run: () => handlers.onRenameGroup(group) } : null,
    { action: 'export', text: '匯出此連線', label: '匯出 ' + name + ' 的設定',
      run: () => handlers.onExport(connection) },
    { action: 'delete', text: '刪除', label: '刪除 ' + name, run: () => handlers.onDelete(connection) },
  ].filter(Boolean);
}

function card(connection, inPinnedGroup) {
  // The open button's visible text is just the name (its accessible name "連線 <name>" contains it).
  // The badge and endpoint sit beside it; CSS stretches the button over the whole card.
  const isCurrent = connection.id === active.id;
  const status = statuses.get(connection.id) || { dot: 'idle', text: '未連線' };
  const trusted = connection.params['host-key'] || connection.params['server-cert-sha256'];
  const readOnly = connection.params['read-only'] === 'true';
  const keyText = keyReferenceText(connection, state.get('keys'));
  const trustLabel = !trusted ? null : status.text === '身分不符' ? '已保存指紋' : '已信任';
  // 開啟按鈕的 ::after 蓋住整張卡片，滑鼠停在任何位置看到的都是這段提示。
  const uploadId = uploads.has(connection.id)
    ? 'uploads-' + (inPinnedGroup ? 'pinned-' : '') + connection.id : null;
  const summary = [connection.name, '狀態：' + status.text, uploads.get(connection.id), keyText,
    [trustLabel, readOnly ? '唯讀' : null].filter(Boolean).join('・')].filter(Boolean).join('\n');
  return el(
    'article',
    { class: 'card', 'data-connection-id': connection.id, 'data-pinned-group': inPinnedGroup && groupName(connection) ? 'true' : null, 'data-active': isCurrent ? 'true' : null },
    el(
      'div',
      { class: 'card__title' },
      el('span', { class: 'badge', 'data-protocol': connection.protocol }, protocolLabel(connection.protocol)),
      el(
        'button',
        {
          class: 'card__open',
          'data-action': 'open',
          type: 'button',
          'aria-label': '連線 ' + connection.name,
          'aria-describedby': uploadId,
          title: summary,
          onclick: () => {
            handlers.onOpen(connection);
          },
        },
        displayName(connection, inPinnedGroup),
      ),
      statusDot(status),
    ),
    el('p', { class: 'card__meta' },
      el('span', { class: 'card__endpoint' }, endpoint(connection)),
      keyText ? el('span', { class: 'card__key', title: keyText }, keyText) : null,
      trusted ? (trustLabel === '已信任' ? policyIcon('trusted', trustLabel)
        : policyIcon('pinnedIdentity', trustLabel, 'warning')) : null,
      readOnly ? policyIcon('readOnly', '唯讀') : null,
      uploadNote(connection.id, { id: uploadId })),
    el('button', {
      class: 'btn btn--quiet card__more', type: 'button', 'data-action': 'menu',
      'aria-label': connection.name + ' 的更多動作', title: '更多動作',
      'aria-haspopup': 'menu', 'aria-expanded': String(openCardMenuId() === connection.id),
      onclick: event => openCardMenu(connection.id, event.currentTarget,
        cardMenuItems(connection, inPinnedGroup)),
    }, '⋯'),
  );
}

export function renderLibrary() {
  const list = $('connections-list');
  const focused = document.activeElement;
  const focusedCard = !$('library').hidden && list.contains(focused)
    ? focused.closest('[data-connection-id]') : null;
  const focusTarget = focusedCard && focused.dataset.action
    ? { id: focusedCard.dataset.connectionId, action: focused.dataset.action } : null;
  const focusedGroup = !$('library').hidden && list.contains(focused) && focused.dataset.groupAction
    ? focused.closest('[data-group-key]') : null;
  const groupFocusTarget = focusedGroup
    ? { key: focusedGroup.dataset.groupKey, action: focused.dataset.groupAction } : null;
  const searchText = $('library-search').value.trim();
  const query = searchText.toLowerCase();
  const target = quickAddress(searchText);
  const exact = target?.explicit ? exactConnections(target) : [];
  const exactIds = new Set(exact.map(connection => connection.id));
  const visible = sorted(connections).filter(connection =>
    matchesFilter(connection, query, exactIds));
  const groups = new Map();
  for (const connection of visible) {
    const name = groupName(connection);
    const key = pinned.has(connection.id) ? PINNED_GROUP : name === null ? UNGROUPED : namedGroup(name);
    const label = key === PINNED_GROUP ? '★ 常用釘選' : key === UNGROUPED ? '未分類（無群組）'
      : name === '★ 常用釘選' ? '群組：★ 常用釘選' : name;
    if (!groups.has(key)) groups.set(key, { label, name, members: [] });
    groups.get(key).members.push(connection);
  }
  const keys = [...groups.keys()].sort((a, b) => {
    if (a === PINNED_GROUP) return -1;
    if (b === PINNED_GROUP) return 1;
    return groups.get(a).label.localeCompare(groups.get(b).label, 'zh-Hant');
  });
  const elements = keys.map(key => {
    const { name, label, members } = groups.get(key);
    const connected = members.filter(member => statuses.get(member.id)?.dot === 'connected').length;
    const canAdd = key !== PINNED_GROUP && key !== UNGROUPED && name.length <= 116;
    const group = el('details', { class: 'conn-group', open: Boolean(query) || !collapsed.has(key) },
      el('summary', { class: 'conn-group__title', 'data-group-action': 'toggle' }, label + '（' + members.length + '）',
        connected ? el('span', {}, ' · ' + connected + ' 已連線') : null),
      el('div', { class: 'conn-group__items' }, ...members.map(connection =>
        card(connection, key === PINNED_GROUP))));
    group.addEventListener('toggle', () => {
      if (!group.isConnected || $('library-search').value.trim()) return;
      if (group.open) collapsed.delete(key);
      else collapsed.add(key);
      saveSet(COLLAPSED_KEY, collapsed);
      updateGroupToggle();
    });
    return el('div', { class: 'conn-group-container', 'data-group-key': key, 'data-named': canAdd ? 'true' : null }, group,
      canAdd ? el('div', { class: 'conn-group__tools' },
      el('button', { class: 'btn btn--quiet btn--small conn-group__add', type: 'button',
        'data-group-action': 'add',
        'aria-label': '新增至群組 ' + name, onclick: () => handlers.onAddGroup(name) }, '＋'),
      el('button', { class: 'btn btn--quiet btn--small conn-group__rename', type: 'button',
        'data-group-action': 'rename',
        'aria-label': '重新命名群組 ' + name, onclick: () => handlers.onRenameGroup(name) }, '✎')) : null);
  });
  list.replaceChildren(...elements);
  if (focusTarget) {
    const card = [...list.querySelectorAll('[data-connection-id]')]
      .find(item => item.dataset.connectionId === focusTarget.id);
    const button = card && [...card.querySelectorAll('button[data-action]')]
      .find(item => item.dataset.action === focusTarget.action);
    if (button && button.closest('details')?.open) button.focus({ preventScroll: true });
    else $('library-search').focus({ preventScroll: true });
  } else if (groupFocusTarget) {
    const group = [...list.querySelectorAll('[data-group-key]')]
      .find(item => item.dataset.groupKey === groupFocusTarget.key);
    const control = group && [...group.querySelectorAll('[data-group-action]')]
      .find(item => item.dataset.groupAction === groupFocusTarget.action);
    if (control) control.focus({ preventScroll: true });
    else $('library-search').focus({ preventScroll: true });
  }
  renderOpen();
  renderRecent();
  // 選單開著時重繪（狀態更新）：改掛到新的「⋯」上；該卡片不見了就關閉。
  const menuId = openCardMenuId();
  if (menuId) {
    const trigger = [...list.querySelectorAll('[data-connection-id]')]
      .find(item => item.dataset.connectionId === menuId)?.querySelector('.card__more');
    if (trigger?.closest('details').open) closeCardMenu({ anchor: trigger, keep: true });
    else closeCardMenu();
  }
  $('list-count').textContent = '連線 (' + visible.length + ')';
  $('library-empty').hidden = connections.length > 0;
  const quick = quickCandidate(searchText, visible);
  $('quick-connect').hidden = !quick;
  $('quick-connect').textContent = quick
    ? '快速設定 ' + (quick.username ? (quick.domain ? quick.domain + '\\' : '') + quick.username + '@' : '') + quick.hostname +
      (quick.port ? ':' + quick.port : '')
    : '';
  const hint = $('quick-hint');
  hint.textContent = exact.length > 1
    ? '有多筆符合的連線，請從清單選擇；必要時切換至「全部」。'
    : exact.length === 1 && !visible.some(connection => connection.id === exact[0].id)
      ? '符合的連線已被篩選，請切換至「全部」後選擇。' : '';
  hint.hidden = !hint.textContent;
  const noMatch = visible.length === 0 && connections.length > 0;
  const emptyMessage = query ? '沒有符合搜尋的連線。'
    : selectedFilter === 'recent' ? '尚無最近連線。' : '沒有符合的連線。';
  $('no-match').textContent = emptyMessage;
  $('no-match').hidden = !noMatch;
  $('clear-library-filter').hidden = !noMatch || (!query && selectedFilter === 'all');
  updateGroupToggle();
  return keys.flatMap(key => groups.get(key).members);
}

export function setConnections(list) {
  connections = list;
  const ids = new Set(list.map(connection => connection.id));
  for (const id of statuses.keys()) {
    if (!ids.has(id)) statuses.delete(id);
  }
  for (const id of uploads.keys()) {
    if (!ids.has(id)) uploads.delete(id);
  }
  renderLibrary();
}

// `take` returns the new picture (or null to keep the old one); without it the picture is dropped.
export function setSnapshot(id, take) {
  if (!take) {
    if (snapshots.delete(id)) renderOpen();
    return;
  }
  if (!snapshotsOn) return;
  let canvas = null;
  try {
    canvas = take();
  } catch { /* a missing picture must never get in the way of leaving a session */ }
  if (!canvas) return;
  const time = new Date().toLocaleTimeString('zh-TW', { hour: '2-digit', minute: '2-digit', hour12: false });
  snapshots.set(id, { canvas, time });
  renderOpen();
}

function initSnapshots() {
  const toggle = $('toggle-snapshots');
  const render = () => toggle.setAttribute('aria-pressed', String(snapshotsOn));
  try {
    snapshotsOn = localStorage.getItem(SNAPSHOT_KEY) !== 'off';
  } catch { /* storage may be blocked */ }
  render();
  toggle.addEventListener('click', () => {
    snapshotsOn = !snapshotsOn;
    if (!snapshotsOn) snapshots.clear();
    try {
      localStorage.setItem(SNAPSHOT_KEY, snapshotsOn ? 'on' : 'off');
    } catch { /* keep for this page only */ }
    render();
    renderOpen();
  });
}

let uploadRender = false;

export function setUploads(id, text) {
  if ((uploads.get(id) || '') === text) return;
  if (text) uploads.set(id, text);
  else uploads.delete(id);
  // Choosing many files changes the count once per file: redraw once for all of them.
  if (uploadRender) return;
  uploadRender = true;
  queueMicrotask(() => {
    uploadRender = false;
    renderLibrary();
  });
}

// Status of a session that is not on screen.
export function setSessionStatus(id, dot, text) {
  statuses.set(id, { dot, text });
  renderLibrary();
}

export function setActive(id, dot = 'idle', text = '', retained = new Set()) {
  if (active.id && active.id !== id && !retained.has(active.id)
    && ['connected', 'connecting'].includes(active.dot)) {
    statuses.set(active.id, { dot: 'closed', text: '連線已結束' });
  }
  if (id && dot === 'connecting') rememberRecent(id);
  if (id && text) statuses.set(id, { dot, text });
  active = { id, dot, text };
  renderLibrary();
}

export function initLibrary(callbacks) {
  handlers = callbacks;
  pinned = readSet('cracamole-pinned');
  collapsed = readCollapsed();
  initSnapshots();
  lastUsed = readLastUsed();
  for (const id of [...readSet('cracamole-recent')].slice(-50)) recentUsed.set(id, ++sequence);
  $('add-connection').addEventListener('click', () => handlers.onAdd());
  const search = $('library-search');
  $('library-filters').addEventListener('click', event => {
    const button = event.target.closest('button[data-filter]');
    if (!button) return;
    selectedFilter = button.dataset.filter;
    for (const item of $('library-filters').querySelectorAll('button[data-filter]')) {
      item.setAttribute('aria-pressed', String(item === button));
    }
    renderLibrary();
  });
  $('clear-library-filter').addEventListener('click', () => {
    selectedFilter = 'all';
    search.value = '';
    for (const item of $('library-filters').querySelectorAll('button[data-filter]')) {
      item.setAttribute('aria-pressed', String(item.dataset.filter === 'all'));
    }
    renderLibrary();
    search.focus();
  });
  $('toggle-groups').addEventListener('click', () => {
    const groups = groupKeys();
    const shouldCollapse = [...groups].some(key => !collapsed.has(key));
    for (const key of groups) {
      if (shouldCollapse) collapsed.add(key);
      else collapsed.delete(key);
    }
    saveSet(COLLAPSED_KEY, collapsed);
    renderLibrary();
  });
  search.addEventListener('input', renderLibrary);
  search.addEventListener('keydown', event => {
    if (['ArrowDown', 'ArrowUp'].includes(event.key) && !event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey) {
      const buttons = [...$('connections-list').querySelectorAll('details[open] .card__open')];
      const target = event.key === 'ArrowDown' ? buttons[0] : buttons.at(-1);
      if (target) {
        event.preventDefault();
        target.focus();
      }
      return;
    }
    if (event.key === 'Enter') {
      const visible = renderLibrary();
      const quick = quickCandidate(search.value.trim(), visible);
      const target = quickAddress(search.value.trim());
      const exact = target?.explicit ? exactConnections(target) : [];
      if (quick) {
        event.preventDefault();
        handlers.onQuickConnect(quick);
      } else if (exact.length === 1 && visible.some(connection => connection.id === exact[0].id)) {
        event.preventDefault();
        handlers.onOpen(exact[0]);
      } else if (exact.length === 0) {
        const first = $('connections-list').querySelector('details[open] .card__open');
        if (!first) return;
        event.preventDefault();
        first.click();
      }
    }
  });
  $('quick-connect').addEventListener('click', () => {
    const target = quickCandidate(search.value.trim(), renderLibrary());
    if (target) handlers.onQuickConnect(target);
  });
  $('connections-list').addEventListener('keydown', event => {
    const duplicateShortcut = event.key.toLowerCase() === 'd' &&
      (event.ctrlKey !== event.altKey) && !event.shiftKey && !event.metaKey;
    if (duplicateShortcut) {
      const card = event.target.closest('[data-connection-id]');
      const connection = card && connections.find(item => item.id === card.dataset.connectionId);
      if (connection) {
        event.preventDefault();
        handlers.onDuplicate(connection);
      }
      return;
    }
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key) ||
      event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
    const buttons = [...$('connections-list').querySelectorAll('details[open] .card__open')];
    if (event.key === 'Home' || event.key === 'End') {
      const edge = event.key === 'Home' ? buttons[0] : buttons.at(-1);
      if (edge) {
        event.preventDefault();
        edge.focus();
      }
      return;
    }
    const current = event.target.closest('[data-connection-id]')?.querySelector('.card__open');
    const index = buttons.indexOf(current);
    if (index < 0) return;
    const next = buttons[index + (event.key === 'ArrowDown' ? 1 : -1)];
    if (next) {
      event.preventDefault();
      next.focus();
    }
  });
  document.addEventListener('keydown', event => {
    const shortcut = event.key.toLowerCase() === 'k' && (event.ctrlKey || event.metaKey) && !event.altKey;
    const slash = event.key === '/' && !event.ctrlKey && !event.metaKey && !event.altKey;
    if (!shortcut && !slash) return;
    if ($('workspace').hidden || document.querySelector('dialog[open]')) return;
    const tag = document.activeElement?.tagName;
    if (slash && (['INPUT', 'TEXTAREA', 'SELECT'].includes(tag) || $('terminal').contains(document.activeElement))) return;
    event.preventDefault();
    if (shortcut) event.stopPropagation();
    setDrawerOpen(true);
    search.focus();
  }, true);
}

// 沿用已折疊群組的狀態；既有目標群組的狀態優先。
export function renameGroupState(oldName, newName) {
  const oldKey = namedGroup(oldName);
  if (!newName) {
    collapsed.delete(oldKey);
    saveSet(COLLAPSED_KEY, collapsed);
    return;
  }
  const newKey = namedGroup(newName);
  if (oldKey === newKey) return;
  if (collapsed.has(oldKey) && !connections.some(connection => groupName(connection) === newName)) collapsed.add(newKey);
  collapsed.delete(oldKey);
  saveSet(COLLAPSED_KEY, collapsed);
}
