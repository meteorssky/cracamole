// 金鑰庫的判斷與文字組成：純函式，不碰 DOM、不發請求。
// 這裡回傳的任何字串都不得含有私鑰或密語。

export const SECRET_PARAMS = ['password', 'private-key', 'passphrase'];
export const KEY_PARAM = 'key-id';
export const MAX_KEY_FILE_BYTES = 64 * 1024;
const MAX_NAME_BYTES = 128;

/** `SHA256:` 後保留前 8 與後 6 個字元；完整指紋另行複製。 */
export function shortFingerprint(fingerprint) {
  const text = String(fingerprint || '');
  const split = text.indexOf(':') + 1;
  const body = text.slice(split);
  if (body.length <= 16) return text;
  return text.slice(0, split) + body.slice(0, 8) + '…' + body.slice(-6);
}

/** 下拉選項一律帶指紋短碼，名稱相近或相同時仍能區分。 */
export function keyOptionLabel(key) {
  return key.name + ' · ' + shortFingerprint(key.fingerprint);
}

export function findKey(keys, id) {
  return Array.isArray(keys) ? keys.find(key => key.id === id) || null : null;
}

/** 只有清單確實載入且沒有這個代號時才算失效；載入失敗不算。 */
export function isKeyMissing(keys, id) {
  return Boolean(id) && Array.isArray(keys) && !findKey(keys, id);
}

/**
 * 連線使用的金鑰說明；沒有引用時回傳 null。
 * keys：陣列＝已載入，null＝載入失敗，undefined＝尚未載入。
 */
export function keyReferenceText(connection, keys) {
  const id = connection?.params?.[KEY_PARAM];
  if (!id) return null;
  if (keys === undefined) return '使用金鑰庫';
  if (keys === null) return '使用金鑰庫（無法載入金鑰清單）';
  const key = findKey(keys, id);
  return key ? '使用金鑰：' + key.name : '使用金鑰庫（金鑰已不存在）';
}

/** 開隧道前的核對；回傳 null 表示可以連線。 */
export function keyProblem(keys, id) {
  if (!id) return null;
  if (!Array.isArray(keys)) {
    return {
      status: '無法確認金鑰',
      title: '無法確認這條連線使用的金鑰',
      detail: '讀取金鑰清單失敗，因此沒有開啟連線。請檢查網路後按「重新連線」。',
    };
  }
  if (findKey(keys, id)) return null;
  return {
    status: '金鑰已不存在',
    title: '金鑰已不存在',
    detail: '這條連線使用的金鑰已不在金鑰庫，因此沒有開啟連線。請按「編輯連線」重新選擇金鑰。',
  };
}

/** 編輯器以金鑰庫驗證時的欄位檢查；回傳 [欄位, 訊息] 或 null。 */
export function keySelectionProblem({ protocol, auth, keyId, savedId, keys }) {
  if (protocol !== 'ssh' || auth !== 'vault') return null;
  if (keyId && !isKeyMissing(keys, keyId)) return null;
  return [KEY_PARAM, isKeyMissing(keys, keyId || savedId)
    ? '金鑰已不存在，請重新選擇。'
    : '請選擇要使用的金鑰。'];
}

/**
 * 依驗證方式寫入送出的連線參數。使用金鑰庫時只帶 `key-id`，三個機密欄位
 * 連空字串都不得出現（後端會拒絕）；其他情況一律移除 `key-id`。
 */
export function applyCredentials(params, { protocol, auth, keyId, secrets, clearSecrets }) {
  delete params[KEY_PARAM];
  if (protocol === 'ssh' && auth === 'vault') {
    for (const name of SECRET_PARAMS) delete params[name];
    if (keyId) params[KEY_PARAM] = keyId;
    return params;
  }
  for (const name of SECRET_PARAMS) {
    if (secrets[name] || clearSecrets) params[name] = secrets[name];
  }
  return params;
}

export function usageText(count) {
  return count > 0 ? count + ' 台主機使用中' : '未被使用';
}

export function deleteConflict(keyName, usedBy) {
  const names = (Array.isArray(usedBy) ? usedBy : []).map(item => item.name);
  return {
    message: '仍有 ' + names.length + ' 台主機使用「' + keyName
      + '」，無法刪除。請先將下列連線改用其他驗證方式或金鑰：',
    names,
  };
}

const FIELD_INPUTS = { name: 'key-name', private_key: 'key-private', passphrase: 'key-passphrase' };

/** 後端 `field` 對應的輸入欄 id；null 表示顯示在表單層級。 */
export function keyFieldInput(field) {
  return Object.hasOwn(FIELD_INPUTS, field || '') ? FIELD_INPUTS[field] : null;
}

/** 由檔名預填名稱：去掉路徑與常見副檔名，限制在後端的長度內。 */
export function nameFromFile(fileName) {
  let name = String(fileName || '').split(/[\\/]/).pop().replace(/\.(pem|key|ppk|txt)$/i, '')
    .replace(/[\u0000-\u001f\u007f]/g, '').trim();
  while (new TextEncoder().encode(name).length > MAX_NAME_BYTES) {
    name = Array.from(name).slice(0, -1).join('');
  }
  return name;
}

/** 表單送出前的檢查；`editing` 為原金鑰（新增時 null）。 */
export function keyFormProblem({ name, privateKey, passphrase }, editing) {
  if (!name.trim()) return ['name', '請輸入金鑰名稱。'];
  if (!editing && !privateKey.trim()) return ['private_key', '請貼上私鑰內容或載入私鑰檔。'];
  if (editing && passphrase && !privateKey.trim()) {
    return ['passphrase', '要更換密語，請一併提供私鑰內容。'];
  }
  return null;
}

/** POST／PUT 的本文；編輯時只帶有變更的欄位，沒有任何變更回傳 null。 */
export function keyRequestBody({ name, privateKey, passphrase }, editing) {
  const body = {};
  if (!editing || name.trim() !== editing.name) body.name = name.trim();
  if (privateKey.trim()) {
    body.private_key = privateKey;
    if (passphrase) body.passphrase = passphrase;
  }
  return Object.keys(body).length ? body : null;
}
