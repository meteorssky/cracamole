// One small observable store. Views read and write through it instead of touching each other.
const data = { loggedIn: false, connections: [], activeId: null };
const listeners = new Map();

export const state = {
  get(key) {
    return data[key];
  },
  set(key, value) {
    data[key] = value;
    for (const listener of listeners.get(key) || []) listener(value);
  },
  on(key, listener) {
    if (!listeners.has(key)) listeners.set(key, new Set());
    listeners.get(key).add(listener);
  },
};

// 以下為工作階段分頁的純決策函式，不碰 DOM（tests/e2e/tabs.test.js）。
// 新增 web/ 檔案須同步改 Rust 的內嵌清單，所以放在這裡。

// 再次開啟同一台主機時：沒有分頁就建立、仍在連線中就切換、已斷線或失敗就重建。
export function reopenAction(sessionState) {
  if (sessionState === undefined) return 'create';
  return sessionState === 'connecting' || sessionState === 'connected' ? 'switch' : 'recreate';
}

// 關閉分頁後該顯示誰：關背景分頁不換；關目前分頁先取右鄰，沒有則取左鄰。
export function currentAfterClose(ids, closedId, currentId) {
  if (closedId !== currentId) return currentId;
  const index = ids.indexOf(closedId);
  return ids[index + 1] ?? ids[index - 1] ?? null;
}

// 分頁列鍵盤移動：左右循環，Home／End 到頭尾；其他按鍵回傳 null。
export function tabForKey(ids, id, key) {
  const index = ids.indexOf(id);
  if (index < 0) return null;
  if (key === 'Home') return ids[0];
  if (key === 'End') return ids[ids.length - 1];
  const step = key === 'ArrowRight' ? 1 : key === 'ArrowLeft' ? -1 : 0;
  return step ? ids[(index + step + ids.length) % ids.length] : null;
}
