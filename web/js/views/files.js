// "檔案" panel for SSH sessions. It belongs to the session on screen: switching or ending that
// session cancels its uploads and forgets everything. Remote names are only ever text nodes.
import { api, ApiError, notifyUnauthorized } from '../api.js';
import { $, el } from '../util/dom.js';
import { toast } from '../ui/toast.js';
import {
  breadcrumbs, filesEnabled, formatModified, joinPath, parentPath, parseListing,
} from '../session/files.js';
import { createTransport, createUploadQueue, isActive, isPending, runUpload } from '../session/upload.js';
import { formatBytes, MISSING } from './sysinfo-format.js';

let source = () => null; // () => stage record { connection, session, state } | null
let open = false;
let view = null; // state of the bound session; a new object per session, so late replies miss it
const interrupted = new Map(); // connection id -> what to say when its panel is shown again

function createView(session, connectionId) {
  const next = {
    session,
    connectionId,
    sid: session.fileSessionId,
    listing: null,
    loading: false,
    wanted: null, // the path last asked for
    error: '',
    notice: '',
    request: 0,
    rows: new Map(), // upload id -> row
  };
  const transport = createTransport(next.sid, { onUnauthorized: () => notifyUnauthorized() });
  next.queue = createUploadQueue({
    run: (item, signal, hooks) => runUpload({
      transport, signal, ...hooks, file: item.file, path: item.path, overwrite: item.overwrite,
    }),
    onChange: () => {
      if (view === next) renderUploads();
    },
    onDone: item => {
      if (view !== next) return;
      announce('「' + item.name + '」上傳完成。');
      // Refresh the directory the user is in or heading to, never pull them back.
      const shown = next.loading ? next.wanted : next.listing?.path;
      if (shown && parentPath(item.path) === shown) load(shown);
    },
  });
  return next;
}

const endpoint = (target, name) => '/sessions/' + encodeURIComponent(target.sid) + '/files/' + name;
const messageOf = error => (error instanceof ApiError ? error.message : '操作失敗，請再試一次。');
const announce = text => { $('files-announce').textContent = text; };

async function load(path) {
  const target = view;
  if (!target) return;
  const request = ++target.request;
  target.loading = true;
  target.wanted = path;
  target.error = '';
  renderListing();
  let listing = null;
  let error = '';
  try {
    listing = parseListing(await api(endpoint(target, 'list'), { method: 'POST', body: { path } }));
    if (!listing) error = '伺服器的回應無法辨識，請重新整理。';
  } catch (failure) {
    error = messageOf(failure);
  }
  if (view !== target || request !== target.request) return; // another session or a newer request
  target.loading = false;
  target.error = error;
  if (listing) target.listing = listing;
  renderListing();
}

async function download(entry) {
  const target = view;
  if (!target?.listing) return;
  target.notice = '';
  target.error = '';
  renderStatus();
  let ticket;
  try {
    ticket = await api(endpoint(target, 'ticket'), {
      method: 'POST', body: { path: joinPath(target.listing.path, entry.name) },
    });
  } catch (failure) {
    if (view !== target) return;
    target.error = messageOf(failure);
    renderStatus();
    return;
  }
  if (view !== target || typeof ticket?.ticket !== 'string') return;
  // A plain navigation-style download: the browser streams it to disk.
  const link = el('a', { href: '/api/downloads/' + encodeURIComponent(ticket.ticket), download: '', hidden: true });
  document.body.append(link);
  link.click();
  link.remove();
  announce('已開始下載「' + entry.name + '」，進度請看瀏覽器的下載清單。');
}

function addFiles(files) {
  const listing = view?.listing;
  if (!listing) return;
  if (!listing.canUpload) {
    view.notice = '這條連線不允許上傳。';
    renderStatus();
    return;
  }
  for (const file of files) view.queue.add(file, joinPath(listing.path, file.name));
}

function onDrop(event) {
  event.preventDefault();
  event.stopPropagation();
  delete $('files-panel').dataset.drag;
  if (!view) return;
  view.notice = '';
  const files = [];
  let folders = 0;
  const items = [...(event.dataTransfer.items || [])].filter(item => item.kind === 'file');
  if (items.length) {
    for (const item of items) {
      if (item.webkitGetAsEntry?.()?.isDirectory) folders += 1;
      else {
        const file = item.getAsFile();
        if (file) files.push(file);
      }
    }
  } else files.push(...event.dataTransfer.files);
  if (folders) view.notice = '不支援上傳資料夾，請改為選擇資料夾內的檔案。';
  renderStatus();
  if (files.length) addFiles(files);
}

// ---- rendering ----

const usable = node => !node.disabled && !node.closest('[hidden]');

// Re-rendering can remove, hide or disable the focused button; focus then stays in the panel.
function keepFocus(container, render) {
  const active = document.activeElement;
  const inside = container.contains(active);
  const key = inside ? active.dataset.key : null;
  render();
  if (!inside || (container.contains(document.activeElement) && usable(document.activeElement))) return;
  const same = key && [...container.querySelectorAll('[data-key]')].find(node => node.dataset.key === key);
  (same && usable(same) ? same : $('close-files')).focus();
}

function renderStatus() {
  const record = source();
  let message = view?.error || view?.notice || '';
  if (record?.state === 'closed') message = '工作階段已結束。重新連線後可再使用檔案功能。';
  else if (!view) message = '正在等待連線…';
  else if (!message && view.loading) message = '載入中…';
  else if (!message && view.listing?.entries.length === 0) message = '這個資料夾是空的。';
  // Only rewrite the live region on change, so it is announced once.
  const status = $('files-status');
  if (status.textContent !== message) status.textContent = message;
  status.hidden = !message;
  status.dataset.tone = view?.error ? 'error' : 'info';
}

function entryRow(entry) {
  const directory = entry.kind === 'directory';
  const name = directory && entry.operable
    ? el('button', {
      class: 'btn btn--quiet btn--small files__name files__name--dir', type: 'button',
      'data-key': 'dir:' + entry.name, onClick: () => load(joinPath(view.listing.path, entry.name)),
    }, entry.name + '/')
    : el('span', { class: 'files__name' }, directory ? entry.name + '/' : entry.name);
  const details = [];
  if (entry.kind === 'file') details.push(entry.size === null ? MISSING : formatBytes(entry.size));
  if (entry.kind === 'other') details.push('特殊檔案');
  if (entry.modified !== null) details.push(formatModified(entry.modified));
  if (!entry.operable) details.push('無法操作');
  const canDownload = entry.kind === 'file' && entry.operable && view.listing.canDownload;
  return el('li', { class: 'files__entry', 'data-operable': String(entry.operable) },
    el('div', { class: 'files__info' }, name, el('span', { class: 'files__meta' }, details.join('・'))),
    canDownload ? el('button', {
      class: 'btn btn--small', type: 'button', 'data-key': 'get:' + entry.name,
      'aria-label': '下載 ' + entry.name, onClick: () => download(entry),
    }, '下載') : null);
}

function renderListing() {
  const listing = view?.listing;
  const up = listing ? parentPath(listing.path) : null;
  keepFocus($('files-browser'), () => {
    $('files-up').disabled = up === null;
    $('files-refresh').disabled = !view;
    $('files-upload').hidden = !listing?.canUpload;
    $('files-drop-hint').hidden = !listing?.canUpload;
    $('files-crumbs').replaceChildren(...(listing ? breadcrumbs(listing.path) : []).map((crumb, index, all) =>
      el('li', {}, el('button', {
        class: 'btn btn--quiet btn--small', type: 'button', 'data-key': 'crumb:' + crumb.path,
        'aria-current': index === all.length - 1 ? 'location' : null,
        onClick: () => load(crumb.path),
      }, crumb.name))));
    $('files-list').replaceChildren(...(listing ? listing.entries.map(entryRow) : []));
    $('files-truncated').hidden = !listing?.truncated;
  });
  renderStatus();
}

const STATE_TEXT = {
  queued: '等待中', uploading: '上傳中', finishing: '正在完成', done: '已完成',
  conflict: '同名檔案已存在', failed: '上傳失敗', cancelled: '已取消',
};

function uploadRow(item, queue) {
  const button = (label, action, className = 'btn btn--small') => el('button', {
    class: className, type: 'button', 'data-key': 'upload:' + item.id + ':' + label,
    'aria-label': label + ' ' + item.name, onClick: action,
  }, label);
  const row = {
    state: null,
    bar: el('progress', { class: 'files__progress', 'aria-label': '上傳進度 ' + item.name }),
    text: el('span', { class: 'files__meta' }),
    message: el('p', { class: 'files__message' }),
    cancel: button('取消', () => queue.cancel(item.id)),
    overwrite: button('覆寫', () => queue.overwrite(item.id), 'btn btn--small btn--danger'),
    skip: button('略過', () => queue.cancel(item.id)),
  };
  row.node = el('li', { class: 'files__upload' },
    el('span', { class: 'files__name' }, item.name), row.bar, row.text, row.message,
    el('div', { class: 'files__actions' }, row.cancel, row.overwrite, row.skip));
  return row;
}

// Rows are kept and updated in place, so progress never takes focus away from a button.
function updateRow(row, item) {
  row.bar.max = item.size || 1;
  row.bar.value = item.state === 'done' ? row.bar.max : item.sent;
  row.bar.hidden = !isPending(item);
  const percent = item.size ? Math.floor((item.sent / item.size) * 100) : 0;
  row.text.textContent = STATE_TEXT[item.state] + (isActive(item)
    ? `・${percent}%（${formatBytes(item.sent)} / ${formatBytes(item.size)}）`
    : `・${formatBytes(item.size)}`);
  const message = item.state === 'conflict' ? '要覆寫遠端的同名檔案嗎？' : item.state === 'failed' ? item.message : '';
  if (row.message.textContent !== message) row.message.textContent = message;
  row.message.hidden = !message;
  row.cancel.hidden = !(item.state === 'queued' || item.state === 'uploading');
  row.overwrite.hidden = item.state !== 'conflict';
  row.skip.hidden = item.state !== 'conflict';
  if (row.state !== item.state) {
    if (row.state !== null && (item.state === 'conflict' || item.state === 'failed')) {
      announce('「' + item.name + '」' + STATE_TEXT[item.state] + '。' + (item.state === 'failed' ? item.message : ''));
    }
    row.state = item.state;
  }
}

function renderUploads() {
  const items = view?.queue.items || [];
  keepFocus($('files-uploads'), () => {
    const list = $('files-upload-list');
    for (const [id, row] of view?.rows || []) {
      if (!items.some(item => item.id === id)) {
        row.node.remove();
        view.rows.delete(id);
      }
    }
    for (const item of items) {
      let row = view.rows.get(item.id);
      if (!row) {
        row = uploadRow(item, view.queue);
        view.rows.set(item.id, row);
        list.append(row.node);
      }
      updateRow(row, item);
    }
    $('files-clear').hidden = !items.some(item => !isPending(item) && item.state !== 'conflict');
    $('files-uploads').hidden = items.length === 0;
  });
}

// ---- lifecycle ----

// Uploads end with their view; say so, or the files would just disappear from the list.
function reportInterrupted() {
  const count = view.queue.items.filter(isPending).length;
  if (!count) return;
  const message = `有 ${count} 個上傳尚未完成，已因工作階段切換、中斷或重新連線而取消。`
    + '請重新整理清單確認，需要時重新上傳。';
  interrupted.set(view.connectionId, message);
  toast(message);
}

function unbind() {
  if (!view) return;
  reportInterrupted();
  view.queue.dispose(); // aborts the requests; each upload then tells the server
  view = null;
  $('files-upload-list').replaceChildren();
  $('files-announce').textContent = '';
  $('files-input').value = '';
  delete $('files-panel').dataset.drag;
}

// Follows the session on screen, like the host information panel.
export function refreshFiles() {
  const record = source();
  const eligible = Boolean(record) && filesEnabled(record.connection);
  if (!eligible) open = false;
  const session = eligible && record.state === 'connected' && record.session?.fileSessionId
    ? record.session : null;
  const changed = session !== (view?.session ?? null);
  if (changed) {
    unbind();
    if (session) view = createView(session, record.connection.id);
  }
  const toggle = $('toggle-files');
  toggle.hidden = !eligible;
  toggle.disabled = !session;
  toggle.setAttribute('aria-checked', String(open));
  $('files-panel').hidden = !open;
  if (changed) {
    renderListing();
    renderUploads();
  }
  if (open && view && interrupted.has(view.connectionId)) {
    view.notice = interrupted.get(view.connectionId);
    interrupted.delete(view.connectionId);
  }
  if (!changed || view?.notice) renderStatus();
  if (open && view && !view.listing && !view.loading && !view.error) load(null);
}

function setOpen(next) {
  open = next;
  refreshFiles();
}

function dismiss() {
  setOpen(false);
  const toggle = $('toggle-files');
  // On a wide bar the toggle is on the row; inside the menu it is hidden with the menu.
  const target = toggle.offsetParent ? toggle : $('toolbar-more');
  if (target.offsetParent) target.focus();
  else $('terminal').focus();
}

const hasFiles = event => Boolean(event.dataTransfer) && [...event.dataTransfer.types].includes('Files');

export function initFiles(getActive) {
  source = getActive;
  const panel = $('files-panel');
  $('toggle-files').addEventListener('click', () => {
    if (open) {
      setOpen(false);
      return;
    }
    // The floating panels share a corner: only one is open at a time.
    if (!$('stats-panel').hidden) $('close-stats').click();
    if (!$('sysinfo-panel').hidden) $('close-sysinfo').click();
    if (view) {
      view.error = '';
      view.notice = '';
    }
    setOpen(true);
    $('close-files').focus();
  });
  for (const id of ['toggle-stats', 'toggle-sysinfo']) {
    $(id).addEventListener('click', () => open && setOpen(false));
  }
  $('close-files').addEventListener('click', dismiss);
  panel.addEventListener('keydown', event => {
    if (event.key !== 'Escape') return;
    event.preventDefault();
    event.stopPropagation();
    dismiss();
  });
  $('files-up').addEventListener('click', () => {
    const up = view?.listing && parentPath(view.listing.path);
    if (up !== null && up !== undefined) load(up);
  });
  $('files-refresh').addEventListener('click', () => {
    if (!view) return;
    view.notice = '';
    load(view.listing?.path ?? null);
  });
  $('files-upload').addEventListener('click', () => $('files-input').click());
  $('files-input').addEventListener('change', event => {
    if (view) view.notice = '';
    addFiles(event.target.files);
    event.target.value = '';
  });
  $('files-clear').addEventListener('click', () => view?.queue.clearFinished());
  panel.addEventListener('dragover', event => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    event.stopPropagation();
    const allowed = Boolean(view?.listing?.canUpload);
    event.dataTransfer.dropEffect = allowed ? 'copy' : 'none';
    if (allowed) panel.dataset.drag = 'true';
  });
  panel.addEventListener('dragleave', event => {
    if (!panel.contains(event.relatedTarget)) delete panel.dataset.drag;
  });
  panel.addEventListener('drop', onDrop);
  // A file dropped beside the open panel must not make the browser leave the sessions.
  for (const type of ['dragover', 'drop']) {
    window.addEventListener(type, event => {
      if (!open || !hasFiles(event)) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = 'none';
    });
  }
}
