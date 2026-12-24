// 金鑰的新增／編輯表單。私鑰與密語只存在於欄位與送出的請求本文：
// 送出、取消或關閉對話框時立即清空，不寫入任何儲存空間、屬性或日誌。
import { api, ApiError } from '../api.js';
import { $ } from '../util/dom.js';
import {
  keyFieldInput, keyFormProblem, keyRequestBody, MAX_KEY_FILE_BYTES, nameFromFile,
} from '../util/keys.js';

const FIELDS = ['name', 'private_key', 'passphrase'];
const SECRET_INPUTS = ['key-private', 'key-passphrase'];

let editing = null;
let busy = false;
let generation = 0; // 換表單或關閉後，舊的讀檔與回應不得再寫入畫面
let onDone = () => {};

export const isKeyFormBusy = () => busy;

export function clearKeySecrets() {
  for (const id of SECRET_INPUTS) $(id).value = '';
  $('key-file').value = '';
}

function clearErrors() {
  for (const field of FIELDS) {
    const id = keyFieldInput(field);
    $(id).removeAttribute('aria-invalid');
    $('error-' + id).hidden = true;
    $('error-' + id).textContent = '';
  }
  $('key-form-error').hidden = true;
}

function showError(field, message) {
  const id = keyFieldInput(field);
  const node = $(id ? 'error-' + id : 'key-form-error');
  node.textContent = message;
  node.hidden = false;
  if (!id) return;
  $(id).setAttribute('aria-invalid', 'true');
  $(id).focus();
}

function setBusy(value) {
  busy = value;
  for (const id of ['key-save', 'key-cancel', 'key-file', 'close-keys']) $(id).disabled = value;
  if (value) $('key-save').setAttribute('aria-busy', 'true');
  else $('key-save').removeAttribute('aria-busy');
}

export function resetKeyForm() {
  generation++;
  editing = null;
  $('key-form').reset();
  clearKeySecrets();
  clearErrors();
}

export function openKeyForm(key = null) {
  resetKeyForm();
  editing = key;
  $('key-form-title').textContent = key ? '編輯金鑰' : '新增金鑰';
  $('key-name').value = key ? key.name : '';
  $('key-private-label').textContent = key ? '新的私鑰（留空不更換）' : '私鑰';
  $('key-passphrase-hint').textContent = key
    ? '只有更換私鑰時才需要填寫；新私鑰未加密請留空。'
    : '私鑰未加密請留空。';
  $('key-save').textContent = key ? '儲存變更' : '新增金鑰';
}

function loadFile(file) {
  if (!file) return;
  clearErrors();
  if (file.size > MAX_KEY_FILE_BYTES) {
    $('key-file').value = '';
    showError('private_key', '檔案超過 64 KiB，不像是私鑰檔。請選擇私鑰檔。');
    return;
  }
  const mine = generation;
  const reader = new FileReader();
  reader.addEventListener('load', () => {
    if (mine !== generation) return;
    $('key-private').value = String(reader.result);
    if (!$('key-name').value.trim()) $('key-name').value = nameFromFile(file.name);
    $('key-file').value = '';
  });
  reader.addEventListener('error', () => {
    if (mine !== generation) return;
    $('key-file').value = '';
    showError('private_key', '無法讀取這個檔案。請改用貼上私鑰內容。');
  });
  reader.readAsText(file);
}

async function submit() {
  if (busy) return;
  clearErrors();
  const values = () => ({
    name: $('key-name').value,
    privateKey: $('key-private').value,
    passphrase: $('key-passphrase').value,
  });
  const problem = keyFormProblem(values(), editing);
  if (problem) {
    showError(...problem);
    return;
  }
  let body = keyRequestBody(values(), editing);
  if (!body) {
    onDone(editing);
    return;
  }
  const mine = generation;
  const target = editing;
  const sentSecret = Boolean(body.private_key);
  setBusy(true);
  // api() 在第一個 await 之前就把本文序列化，之後即可丟棄欄位與本文。
  const request = api('/keys' + (target ? '/' + encodeURIComponent(target.id) : ''), {
    method: target ? 'PUT' : 'POST',
    body,
  });
  body = null;
  clearKeySecrets();
  try {
    const saved = await request;
    if (mine === generation) onDone(saved, !target);
  } catch (error) {
    if (mine !== generation) return;
    setBusy(false); // 先解除停用，才能聚焦錯誤欄位
    const message = error instanceof ApiError ? error.message : '儲存失敗，請再試一次。';
    showError(error.field, message);
    $('key-secret-cleared').hidden = !sentSecret;
  } finally {
    setBusy(false);
  }
}

export function initKeyForm({ done, cancel }) {
  onDone = done;
  $('key-file').addEventListener('change', event => loadFile(event.target.files[0]));
  $('key-cancel').addEventListener('click', cancel);
  $('key-form').addEventListener('input', () => {
    $('key-secret-cleared').hidden = true;
  });
  $('key-form').addEventListener('submit', event => {
    event.preventDefault();
    $('key-secret-cleared').hidden = true;
    submit();
  });
}
