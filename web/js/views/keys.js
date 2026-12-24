// 金鑰庫對話框：清單、刪除，以及切換到新增／編輯表單。
import { api, ApiError } from '../api.js';
import { refreshKeys } from '../keystore.js';
import { state } from '../state.js';
import { confirmAction, openDialog } from '../ui/dialog.js';
import { toast } from '../ui/toast.js';
import { $, el } from '../util/dom.js';
import { deleteConflict, shortFingerprint, usageText } from '../util/keys.js';
import { initKeyForm, isKeyFormBusy, openKeyForm, resetKeyForm } from './key-form.js';

let hooks = { created: () => {}, changed: () => {} };

function showList(focusId = null) {
  resetKeyForm();
  $('key-form').hidden = true;
  $('keys-list-view').hidden = false;
  renderList();
  const row = focusId && [...$('keys-list').children].find(item => item.dataset.keyId === focusId);
  (row ? row.querySelector('[data-action="edit"]') : $('add-key')).focus();
}

function showForm(key = null) {
  clearAlert();
  openKeyForm(key);
  $('keys-list-view').hidden = true;
  $('key-form').hidden = false;
  (key ? $('key-name') : $('key-private')).focus();
}

function clearAlert() {
  $('keys-alert').hidden = true;
  $('keys-alert-text').textContent = '';
  $('keys-alert-names').replaceChildren();
}

function showAlert(message, names = []) {
  $('keys-alert-text').textContent = message;
  $('keys-alert-names').replaceChildren(...names.map(name => el('li', {}, name)));
  $('keys-alert').hidden = false;
  $('keys-alert').scrollIntoView({ block: 'nearest' });
}

async function copyFingerprint(key, full) {
  try {
    await navigator.clipboard.writeText(key.fingerprint);
    toast('已複製指紋');
  } catch {
    // HTTP 或權限被拒：展開完整指紋讓使用者手動複製。
    full.hidden = false;
    toast('瀏覽器不允許自動複製，請手動複製下方的完整指紋。');
  }
}

async function removeKey(key) {
  clearAlert();
  const confirmed = await confirmAction({
    title: '刪除金鑰「' + key.name + '」？',
    message: '伺服器保存的私鑰與密語會一併刪除，無法復原。',
    confirmLabel: '刪除這把金鑰',
  });
  if (!confirmed) return;
  try {
    await api('/keys/' + encodeURIComponent(key.id), { method: 'DELETE' });
    toast('已刪除金鑰「' + key.name + '」');
  } catch (error) {
    if (error instanceof ApiError && error.status === 409 && error.usedBy) {
      const conflict = deleteConflict(key.name, error.usedBy);
      showAlert(conflict.message, conflict.names);
    } else {
      showAlert(error instanceof ApiError ? error.message : '刪除失敗，請再試一次。');
    }
  }
  await refreshKeys();
  hooks.changed();
  if ($('keys-dialog').open && !$('keys-list-view').hidden
    && !$('keys-list').contains(document.activeElement)) $('add-key').focus();
}

function keyRow(key) {
  const full = el('code', { class: 'key-row__full', hidden: true }, key.fingerprint);
  const button = (action, text, label, run) => el('button', {
    class: 'btn btn--quiet btn--small', type: 'button', 'data-action': action,
    'aria-label': label,
    onclick: event => {
      event.currentTarget.focus(); // 取消確認後焦點回到這顆按鈕（Safari 點擊不給焦點）
      run();
    },
  }, text);
  return el('li', { class: 'key-row', 'data-key-id': key.id },
    el('div', { class: 'key-row__title' },
      el('strong', { class: 'key-row__name' }, key.name),
      el('span', { class: 'badge' }, key.algorithm),
      el('span', { class: 'badge' }, key.has_passphrase ? '有密語' : '無密語')),
    el('p', { class: 'key-row__meta' },
      el('code', {}, shortFingerprint(key.fingerprint)),
      el('span', {}, usageText(key.used_by))),
    full,
    el('div', { class: 'key-row__actions' },
      button('copy', '複製指紋', '複製指紋：' + key.name,
        () => copyFingerprint(key, full)),
      button('edit', '編輯', '編輯金鑰 ' + key.name, () => showForm(key)),
      button('delete', '刪除', '刪除金鑰 ' + key.name, () => removeKey(key))));
}

function renderList() {
  const keys = state.get('keys');
  $('keys-status').textContent = keys === undefined ? '正在載入金鑰清單…'
    : keys === null ? '無法載入金鑰清單。請檢查網路後按「重新載入」。' : '';
  $('keys-status').hidden = Array.isArray(keys);
  $('keys-reload').hidden = keys !== null;
  $('keys-empty').hidden = !Array.isArray(keys) || keys.length > 0;
  $('keys-list').replaceChildren(...(keys || []).map(keyRow));
}

export function openKeys({ add = false } = {}) {
  const dialog = $('keys-dialog');
  if (dialog.open) return;
  clearAlert();
  openDialog(dialog, $('add-key'));
  showList();
  if (add) showForm();
  refreshKeys();
}

export function closeKeys() {
  const dialog = $('keys-dialog');
  resetKeyForm();
  if (dialog.open) dialog.close();
  clearAlert();
  $('keys-list').replaceChildren();
}

export function initKeys(callbacks) {
  hooks = callbacks;
  const dialog = $('keys-dialog');
  initKeyForm({
    cancel: () => showList(),
    done: async (saved, created = false) => {
      await refreshKeys();
      if (!dialog.open) return;
      showList(saved?.id);
      if (created) hooks.created(saved.id);
      hooks.changed();
    },
  });
  $('add-key').addEventListener('click', () => showForm());
  $('keys-reload').addEventListener('click', () => refreshKeys());
  $('close-keys').addEventListener('click', () => dialog.close());
  dialog.addEventListener('cancel', event => {
    if (isKeyFormBusy()) event.preventDefault();
  });
  dialog.addEventListener('close', () => {
    if (!dialog.open) resetKeyForm(); // 關閉即清空私鑰與密語
  });
  state.on('keys', () => {
    if (!dialog.open || $('keys-list-view').hidden) return;
    const focused = document.activeElement;
    const id = $('keys-list').contains(focused)
      ? focused.closest('[data-key-id]')?.dataset.keyId : null;
    const action = id ? focused.dataset.action : null;
    renderList();
    if (!id) return;
    const row = [...$('keys-list').children].find(item => item.dataset.keyId === id);
    (row?.querySelector('[data-action="' + action + '"]') || $('add-key')).focus();
  });
}
