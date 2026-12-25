// "檔案" panel for SSH sessions. It draws the file state of the session on screen; that state, with
// its uploads, outlives a switch and ends with the session (file-state.js). Remote names are only
// ever text nodes.
import { api } from '../api.js';
import { $, el } from '../util/dom.js';
import {
  breadcrumbs, filesEnabled, formatModified, joinPath, parentPath,
} from '../session/files.js';
import {
  endpoint, forgetOpenPanels, initFileState, load, messageOf, takeInterrupted, viewOf,
} from './file-state.js';
import { keepFocus, renderUploads as drawUploads } from './files-uploads.js';
import { formatBytes, MISSING } from './sysinfo-format.js';

let source = () => null; // () => stage record { connection, session, state } | null
let open = false;
let view = null; // file state of the session on screen

const announce = text => { $('files-announce').textContent = text; };
const renderUploads = () => drawUploads(view, announce);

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
      'data-key': 'dir:' + entry.name, onClick: () => load(view, joinPath(view.listing.path, entry.name)),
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
        onClick: () => load(view, crumb.path),
      }, crumb.name))));
    $('files-list').replaceChildren(...(listing ? listing.entries.map(entryRow) : []));
    $('files-truncated').hidden = !listing?.truncated;
  });
  renderStatus();
}

// ---- lifecycle ----

// Takes the panel away from its session; the session keeps its state.
function unbind() {
  if (!view) return;
  view.rows.clear();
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
  const next = eligible && record.state === 'connected' && record.session?.fileSessionId
    ? viewOf(record) : null;
  const changed = next !== view;
  if (changed && view) view.panelOpen = open;
  if (!eligible) open = false;
  if (changed) {
    unbind();
    view = next;
    if (view?.panelOpen) open = true; // shown when this session was left, so show it again
  }
  const toggle = $('toggle-files');
  toggle.hidden = !eligible;
  toggle.disabled = !view;
  toggle.setAttribute('aria-checked', String(open));
  $('files-panel').hidden = !open;
  if (changed) {
    renderListing();
    renderUploads();
  }
  if (open && view) {
    const message = takeInterrupted(record.connection.id);
    if (message) view.notice = message;
  }
  if (!changed || view?.notice) renderStatus();
  if (open && view && !view.listing && !view.loading && !view.error) load(view, null);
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

export function initFiles(getActive, { onSummary }) {
  source = getActive;
  initFileState({
    onSummary,
    isShown: target => target === view,
    onListing: renderListing,
    onUploads: renderUploads,
    onDone: (target, item) => announce('「' + item.name + '」上傳完成。'),
    onRelease: target => {
      if (target !== view) return;
      unbind();
      renderListing();
      renderUploads();
    },
  });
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
    $(id).addEventListener('click', () => {
      if (open) setOpen(false);
      forgetOpenPanels();
    });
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
    if (up !== null && up !== undefined) load(view, up);
  });
  $('files-refresh').addEventListener('click', () => {
    if (!view) return;
    view.notice = '';
    load(view, view.listing?.path ?? null);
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
