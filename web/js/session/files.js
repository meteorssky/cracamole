// SSH file panel: pure helpers for paths, listings and errors. No DOM; remote strings stay data.

export const ENABLE_PARAM = 'enable-sftp';

export function filesEnabled(connection) {
  return connection?.protocol === 'ssh' && connection.params?.[ENABLE_PARAM] === 'true';
}

// ---- remote POSIX paths, as the server returns them ----

export function joinPath(directory, name) {
  if (!directory) return name;
  return directory.endsWith('/') ? directory + name : directory + '/' + name;
}

/** The directory above, or null when there is none. */
export function parentPath(path) {
  const trimmed = path.replace(/\/+$/, '');
  if (!trimmed) return null;
  const cut = trimmed.lastIndexOf('/');
  if (cut < 0) return null;
  return cut === 0 ? '/' : trimmed.slice(0, cut);
}

/** [{ name, path }] from the outermost directory to `path` itself. */
export function breadcrumbs(path) {
  const absolute = path.startsWith('/');
  const crumbs = absolute ? [{ name: '/', path: '/' }] : [];
  let current = absolute ? '/' : '';
  for (const part of path.split('/')) {
    if (!part) continue;
    current = joinPath(current, part);
    crumbs.push({ name: part, path: current });
  }
  return crumbs;
}

// ---- listing ----

const collator = new Intl.Collator('zh-Hant', { numeric: true });

/** Directories first, then by name. Returns a new array. */
export function sortEntries(entries) {
  return [...entries].sort((a, b) =>
    (a.kind === 'directory' ? 0 : 1) - (b.kind === 'directory' ? 0 : 1) || collator.compare(a.name, b.name));
}

const KINDS = ['file', 'directory', 'other'];
const amount = value => (Number.isFinite(value) && value >= 0 ? value : null);

/** A clean listing, or null when the reply is not one. Anything doubtful is not operable. */
export function parseListing(body) {
  if (!body || typeof body.path !== 'string' || !Array.isArray(body.entries)) return null;
  const entries = [];
  for (const entry of body.entries) {
    if (!entry || typeof entry.name !== 'string') return null;
    entries.push({
      name: entry.name,
      kind: KINDS.includes(entry.kind) ? entry.kind : 'other',
      size: amount(entry.size),
      modified: amount(entry.modified),
      operable: entry.operable === true,
    });
  }
  return {
    path: body.path,
    entries: sortEntries(entries),
    truncated: body.truncated === true,
    canUpload: body.can_upload === true,
    canDownload: body.can_download === true,
  };
}

export function formatModified(seconds) {
  if (seconds === null) return '';
  const date = new Date(seconds * 1000);
  if (Number.isNaN(date.getTime())) return '';
  const two = value => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} `
    + `${two(date.getHours())}:${two(date.getMinutes())}`;
}

// ---- errors ----

export const BLOCKED_MESSAGE = '上傳可能被公司網路或代理伺服器阻擋。請洽網路管理員，或改用其他網路後再試一次。';

const BY_STATUS = {
  0: '網路中斷，無法完成傳輸。請檢查網路後再試一次。',
  400: '路徑無效。',
  401: '工作階段已到期或已登出，請重新登入。',
  403: '沒有權限執行這個操作。',
  404: '找不到項目，或工作階段已結束。',
  409: '同名檔案已存在。',
  413: '檔案超過單檔上限。',
  429: '同時進行的傳輸太多，請稍後再試一次。',
  502: '遠端操作失敗，請稍後再試一次。',
  503: '此連線未啟用檔案傳輸，或遠端不支援。',
  504: '遠端回應逾時，請稍後再試一次。',
};

/** Our own JSON errors carry a message; anything else (a proxy page) gets one by status. */
export const isServerError = body => typeof body?.error === 'string' && body.error.length > 0;

export function errorMessage(status, body) {
  if (isServerError(body)) return body.error;
  return BY_STATUS[status] || '操作失敗，請稍後再試一次。';
}
