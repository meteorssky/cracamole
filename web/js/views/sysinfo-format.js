// Pure text formatting for the host information panel. null is shown as a dash, never as zero.

export const MISSING = '—';
const UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];

export function formatBytes(value) {
  if (value === null) return MISSING;
  let amount = value;
  let unit = 0;
  while (amount >= 1024 && unit < UNITS.length - 1) {
    amount /= 1024;
    unit += 1;
  }
  return (unit === 0 ? amount.toFixed(0) : amount.toFixed(1)) + ' ' + UNITS[unit];
}

export const formatRate = value => (value === null ? MISSING : formatBytes(value) + '/s');

export const formatPercent = value => (value === null ? MISSING : value.toFixed(1) + '%');

export const formatLoad = load => (load === null ? MISSING : load.map(v => v.toFixed(2)).join(' / '));

export function formatUptime(seconds) {
  if (seconds === null) return MISSING;
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (days) return `${days} 天 ${hours} 小時 ${minutes} 分`;
  if (hours) return `${hours} 小時 ${minutes} 分`;
  return `${minutes} 分`;
}

// Used share in percent, or null when there is nothing to divide by.
export function usedShare(used, whole) {
  return whole > 0 ? Math.min(100, (used / whole) * 100) : null;
}

export const REASON_TEXT = {
  unsupported: '遠端主機不是 Linux，或沒有可讀取的 /proc。可在「編輯連線」取消勾選「顯示主機資訊」。',
  refused: '伺服器拒絕另開通道或執行查詢。請檢查 sshd 的通道上限與金鑰的強制指令設定，'
    + '再關閉並重新開啟面板重試。',
  timeout: '查詢逾時，主機可能忙碌或網路不穩。關閉並重新開啟面板即可重試。',
  failed: '無法取得主機資訊。關閉並重新開啟面板即可重試。',
};
