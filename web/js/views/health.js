// Warning over the stage while the visible session's connection is in trouble (session/health.js).
import { $ } from '../util/dom.js';

const MESSAGES = {
  network: {
    title: '網路不穩',
    detail: '瀏覽器與 cracamole 之間延遲過高或沒有回應，操作可能延後生效。請檢查網路。',
  },
  stalled: {
    title: '遠端畫面停滯',
    detail: '網路正常，但畫面超過 8 秒沒有更新，看到的可能不是最新內容。若未恢復，請重新連線。',
  },
};

// `level` is what createSession's onHealth reports; null hides the warning.
export function showHealth(level) {
  const message = MESSAGES[level];
  $('health-box').hidden = !message;
  // Emptied when hidden, so the live region announces the next warning in full.
  $('health-title').textContent = message?.title ?? '';
  $('health-detail').textContent = message?.detail ?? '';
}

export function initHealth(onReconnect) {
  $('health-reconnect').addEventListener('click', onReconnect);
}
