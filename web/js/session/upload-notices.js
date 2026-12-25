// Toasts about uploads of sessions that are not on screen, and about uploads that ended with their
// session. Events close together, and those arriving while the toast is still up, share one
// message. No DOM; the timers are injected for tests.

export const NOTICE_DELAY_MS = 800;
export const NOTICE_HOLD_MS = 4000; // a little longer than the toast stays

const NAME_LIMIT = 40;
const KINDS = [['done', '上傳完成'], ['failed', '上傳失敗'], ['conflict', '同名檔案待確認']];

function clip(name) {
  const points = [...name];
  return points.length > NAME_LIMIT ? points.slice(0, NAME_LIMIT).join('') + '…' : name;
}

export const cancelledText = count =>
  `有 ${count} 個上傳尚未完成，已因工作階段中斷、結束或重新連線而取消`;
export const CHECK_AGAIN = '請重新整理清單確認，需要時重新上傳。';

function compose(batch) {
  let handle = false;
  let check = false;
  const sentences = [...batch.values()].map(({ name, files, cancelled }) => {
    const phrases = KINDS.flatMap(([kind, label]) => {
      const names = [...files.values()].filter(file => file.kind === kind).map(file => clip(file.name));
      if (!names.length) return [];
      if (kind !== 'done') handle = true;
      return [names.length === 1 ? `${names[0]} ${label}` : `${names.length} 個檔案${label}（${names[0]} 等）`];
    });
    if (cancelled) {
      check = true;
      phrases.push(cancelledText(cancelled));
    }
    return `「${name}」：${phrases.join('、')}。`;
  });
  return sentences.join('') + (handle ? '請開啟該連線的「檔案」面板處理。' : '') + (check ? CHECK_AGAIN : '');
}

export function createUploadNotices({
  show, setTimer = (run, ms) => setTimeout(run, ms), clearTimer = timer => clearTimeout(timer),
}) {
  const batch = new Map(); // connection id -> { name, files: item id -> { kind, name }, cancelled }
  let pending = null;
  let held = null;

  function entry(id, name) {
    clearTimer(held);
    let found = batch.get(id);
    if (!found) {
      found = { name, files: new Map(), cancelled: 0 };
      batch.set(id, found);
    }
    return found;
  }

  function flush() {
    clearTimer(pending);
    pending = null;
    show(compose(batch));
    clearTimer(held);
    held = setTimer(() => batch.clear(), NOTICE_HOLD_MS);
  }

  return {
    /** `kind` is done, failed or conflict; a later state of the same item replaces the earlier. */
    add(id, name, item, kind) {
      entry(id, name).files.set(item.id, { kind, name: item.name });
      if (pending === null) pending = setTimer(flush, NOTICE_DELAY_MS);
    },
    /** Shown at once: the session, and maybe the whole workspace, is going away. */
    cancelled(id, name, count) {
      entry(id, name).cancelled = count; // the latest session of this connection
      flush();
    },
    clear() {
      clearTimer(pending);
      clearTimer(held);
      pending = null;
      batch.clear();
    },
  };
}
