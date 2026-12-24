// 連線編輯器的「金鑰庫」欄位。只處理金鑰代號與中繼資料，不接觸任何機密。
import { refreshKeys } from '../keystore.js';
import { state } from '../state.js';
import { $, el } from '../util/dom.js';
import { findKey, isKeyMissing, keyOptionLabel } from '../util/keys.js';

let savedId = ''; // 開啟編輯器時連線引用的代號
let chosen = '';

export const savedKeyId = () => savedId;
export const selectedKeyId = () => $('f-key-id').value;

function setError(message) {
  $('error-key-id').textContent = message;
  $('error-key-id').hidden = !message;
  if (message) $('f-key-id').setAttribute('aria-invalid', 'true');
  else $('f-key-id').removeAttribute('aria-invalid');
}

function render() {
  const keys = state.get('keys');
  const loaded = Array.isArray(keys);
  const option = (value, text) => el('option', { value }, text);
  let options;
  if (!loaded) {
    // 清單未知時保留原引用，避免不相干的修改把它弄丟；儲存時伺服器仍會核對。
    const note = keys === null ? '無法載入金鑰清單' : '正在載入金鑰清單…';
    options = [option(chosen, chosen ? '目前使用的金鑰（' + note + '）' : note)];
  } else if (keys.length === 0) {
    options = [option('', '金鑰庫是空的')];
  } else {
    options = [option('', '請選擇金鑰'),
      ...keys.map(key => option(key.id, keyOptionLabel(key)))];
  }
  const select = $('f-key-id');
  select.replaceChildren(...options);
  select.value = loaded && !findKey(keys, chosen) ? '' : chosen;
  const empty = loaded && keys.length === 0;
  $('manage-keys').textContent = empty ? '新增金鑰' : '管理金鑰';
  setError(isKeyMissing(keys, chosen) ? '金鑰已不存在，請重新選擇。' : '');
}

export function resetKeyField(keyId = '') {
  savedId = keyId;
  chosen = keyId;
  render();
  refreshKeys();
}

/** 在金鑰庫對話框新增後，直接選用新金鑰。 */
export function selectKey(id) {
  chosen = id;
  render();
}

export function initEditorKeys({ manage }) {
  $('f-key-id').addEventListener('change', event => {
    chosen = event.target.value;
    setError('');
  });
  $('manage-keys').addEventListener('click', event => {
    event.currentTarget.focus(); // Safari 點按鈕不給焦點，對話框關閉後才能還回這裡
    const keys = state.get('keys');
    manage({ add: Array.isArray(keys) && keys.length === 0 });
  });
  state.on('keys', () => {
    if ($('connection-editor').open) render();
  });
}
