// "主機資訊" panel. It samples only the session on screen, and only while the panel is open.
// Every remote string goes through textContent (see util/dom.js).
import { $, el } from '../util/dom.js';
import { sysinfoEnabled } from '../session/sysinfo.js';
import {
  MISSING, REASON_TEXT, formatBytes, formatLoad, formatPercent, formatRate, formatUptime, usedShare,
} from './sysinfo-format.js';

let source = () => null; // () => { connection, session, state } | null
let open = false;
let sampled = null; // the session that was told to sample
let data = null; // last message from `sampled`

function meter(label, share, description) {
  const fill = el('span', { class: 'sysinfo__fill' });
  fill.style.inlineSize = share + '%';
  return el('div', {
    class: 'sysinfo__meter', role: 'meter', 'aria-label': label, 'aria-valuemin': '0',
    'aria-valuemax': '100', 'aria-valuenow': share.toFixed(1), 'aria-valuetext': description,
  }, fill);
}

// One labelled value; `share` (0–100 or null) adds a bar under the text.
function entry(label, value, share = null) {
  return el('div', { class: 'sysinfo__row' },
    el('dt', {}, label),
    el('dd', { class: 'sysinfo__value' }, value),
    share === null ? null : el('dd', { class: 'sysinfo__bar' }, meter(label + '使用率', share, value)));
}

function usage(label, memory) {
  if (memory === null) return entry(label, MISSING);
  if (memory.totalBytes === 0) return entry(label, '未設定');
  const share = usedShare(memory.usedBytes, memory.totalBytes);
  const value = `${formatBytes(memory.usedBytes)} / ${formatBytes(memory.totalBytes)}`
    + `（${formatPercent(share)}）`;
  return entry(label, value, share);
}

function section(title, rows) {
  const body = rows === null || rows.length === 0
    ? el('p', { class: 'sysinfo__empty' }, rows === null ? MISSING : '無')
    : el('dl', { class: 'sysinfo__list' }, rows);
  return el('section', {}, el('h3', { class: 'sysinfo__title' }, title), body);
}

function snapshotNodes(info) {
  const value = item => item ?? MISSING;
  const cpu = info.cpuPercent;
  const system = el('dl', { class: 'sysinfo__list' },
    entry('主機名稱', value(info.hostname)),
    entry('系統', value(info.os)),
    entry('核心', value(info.kernel)),
    entry('架構', value(info.arch)),
    entry('開機時間', formatUptime(info.uptimeSeconds)),
    entry('CPU ', formatPercent(cpu), cpu),
    entry('CPU 核心數', value(info.cpuCount)),
    entry('負載（1 / 5 / 15 分）', formatLoad(info.load)),
    usage('記憶體', info.memory),
    usage('Swap ', info.swap));
  const network = info.network?.map(item => entry(item.name,
    `下行 ${formatRate(item.rxBytesPerSecond)}　上行 ${formatRate(item.txBytesPerSecond)}`));
  const filesystems = info.filesystems?.map(item => {
    // Same ratio as `df`: blocks reserved for root count as neither used nor available.
    const share = usedShare(item.usedBytes, item.usedBytes + item.availableBytes);
    return entry(item.mount,
      `${formatBytes(item.usedBytes)} / ${formatBytes(item.totalBytes)}`
      + `（${formatPercent(share)}），可用 ${formatBytes(item.availableBytes)}`, share);
  });
  return [system, section('網路', network ?? null), section('檔案系統', filesystems ?? null)];
}

function render() {
  const record = source();
  let message = '';
  if (record?.state === 'closed') message = '工作階段已結束。重新連線後會繼續顯示。';
  else if (!data) message = '載入中…';
  else if (data.state === 'unavailable') message = REASON_TEXT[data.reason];
  // Only rewrite the live region on change, so it is announced once.
  if ($('sysinfo-status').textContent !== message) $('sysinfo-status').textContent = message;
  $('sysinfo-status').hidden = !message;
  $('sysinfo-content').replaceChildren(...(message ? [] : snapshotNodes(data)));
}

// Makes sampling match what is on screen; data never outlives the session it came from.
export function refreshSysinfo() {
  const record = source();
  const eligible = Boolean(record) && sysinfoEnabled(record.connection);
  if (!eligible) open = false;
  const target = open && record.state === 'connected' && !document.hidden ? record.session : null;
  if (target !== sampled) {
    sampled?.sysinfo.stop();
    sampled = target;
    data = null;
    target?.sysinfo.start(message => {
      data = message;
      render();
    });
  }
  const toggle = $('toggle-sysinfo');
  toggle.hidden = !eligible;
  toggle.disabled = !eligible || record.state !== 'connected';
  toggle.setAttribute('aria-checked', String(open));
  $('sysinfo-panel').hidden = !open;
  if (open) render();
}

function setOpen(next) {
  open = next;
  refreshSysinfo();
}

// The menu item is hidden with its menu, so focus goes back to the button that opened the menu.
function dismiss() {
  setOpen(false);
  const more = $('toolbar-more');
  if (more.offsetParent) more.focus();
  else $('terminal').focus();
}

export function initSysinfo(getActive) {
  source = getActive;
  $('toggle-sysinfo').addEventListener('click', () => {
    if (open) {
      setOpen(false);
      return;
    }
    // Both panels use the same corner: only one is open at a time.
    if (!$('stats-panel').hidden) $('close-stats').click();
    setOpen(true);
    $('close-sysinfo').focus();
  });
  $('toggle-stats').addEventListener('click', () => setOpen(false));
  $('close-sysinfo').addEventListener('click', dismiss);
  $('sysinfo-panel').addEventListener('keydown', event => {
    if (event.key !== 'Escape') return;
    event.preventDefault();
    event.stopPropagation();
    dismiss();
  });
  document.addEventListener('visibilitychange', refreshSysinfo);
}
