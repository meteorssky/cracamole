// 金鑰中繼資料的唯一載入點。結果放在 state 的 `keys`：
// 陣列＝已載入，null＝載入失敗，undefined＝尚未載入。
import { api } from './api.js';
import { state } from './state.js';

let generation = 0;

export async function refreshKeys() {
  const mine = ++generation;
  let keys;
  try {
    keys = await api('/keys');
  } catch {
    keys = null; // 由各畫面顯示「無法載入金鑰清單」
  }
  // 較舊的回應不得蓋掉較新的；登出後也不再寫入。
  if (mine === generation && state.get('loggedIn')) state.set('keys', keys);
  return keys;
}

export function clearKeys() {
  generation++;
  state.set('keys', undefined);
}
