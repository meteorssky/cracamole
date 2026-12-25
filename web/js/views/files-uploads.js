// Upload rows of the file panel, drawn from the queue of the session on screen.
import { $, el } from '../util/dom.js';
import { isActive, isPending } from '../session/upload.js';
import { formatBytes } from './sysinfo-format.js';

const usable = node => !node.disabled && !node.closest('[hidden]');

// Re-rendering can remove, hide or disable the focused button; focus then stays in the panel.
export function keepFocus(container, render) {
  const active = document.activeElement;
  const inside = container.contains(active);
  const key = inside ? active.dataset.key : null;
  render();
  if (!inside || (container.contains(document.activeElement) && usable(document.activeElement))) return;
  const same = key && [...container.querySelectorAll('[data-key]')].find(node => node.dataset.key === key);
  (same && usable(same) ? same : $('close-files')).focus();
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
function updateRow(row, item, announce) {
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

/** `view` is the file state on screen, or null. */
export function renderUploads(view, announce) {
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
      updateRow(row, item, announce);
    }
    $('files-clear').hidden = !items.some(item => !isPending(item) && item.state !== 'conflict');
    $('files-uploads').hidden = items.length === 0;
  });
}
