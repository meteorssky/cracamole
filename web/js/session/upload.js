// Chunked upload (POST only, because some proxies drop PUT/DELETE and limit large bodies) and the
// upload queue. The transport and the timer are injected, so this runs without a browser.
import { BLOCKED_MESSAGE, errorMessage, isServerError } from './files.js';

export const MIN_CHUNK = 64 * 1024;
export const MAX_RETRIES = 3;
export const MAX_ACTIVE = 2;

const RETRYABLE = new Set([0, 502, 504]);
const UNCONFIRMED = '無法確認檔案是否已上傳完成。請重新整理清單確認。';
const GONE = '上傳已失效或工作階段已結束。';

const backoff = attempt => 500 * 2 ** (attempt - 1);

function delay(ms, signal) {
  return new Promise(resolve => {
    const timer = setTimeout(resolve, ms);
    signal?.addEventListener('abort', () => {
      clearTimeout(timer);
      resolve();
    }, { once: true });
  });
}

/** Who answered: this service (its JSON error), something else, or nobody. */
const sourceOf = result => {
  if (result.status === 0) return 'none';
  return isServerError(result.body) ? 'service' : 'other';
};

/**
 * Upload one file. Resolves to { outcome: 'done' | 'conflict' | 'cancelled' | 'failed', message }.
 * Every transport call resolves to { status, body }; status 0 is a network error or a timeout.
 * Anything but 'done' aborts the upload on the server.
 *
 * onReport(kind, stage, status, source, transfer, a, b) tells the server log about what it may
 * not see itself (see crates/cracamole-web/src/diag.rs). Only fixed words and numbers.
 */
export async function runUpload({
  transport, file, path, overwrite = false, signal,
  onProgress = () => {}, onFinishing = () => {}, onReport = () => {}, sleep = delay,
}) {
  let id = null;
  let transfer = 0;
  let confirmed = 0;
  let exhausted = false;
  // The request the outcome so far comes from.
  let stage = 'create';
  let answer = { status: 0, body: null };
  const note = (name, result) => {
    stage = name;
    answer = result;
    return result;
  };
  const report = (kind, a, b) => onReport(kind, stage, answer.status, sourceOf(answer), transfer, a, b);
  const cancelled = () => Boolean(signal?.aborted);
  const end = (outcome, message = '') => {
    if (outcome === 'failed') report(exhausted ? 'upload-exhausted' : 'upload-failed', confirmed, file.size);
    if (id !== null && outcome !== 'done') transport.abort(id, outcome !== 'cancelled');
    return { outcome, message };
  };
  const fail = message => end('failed', message);
  const giveUp = message => {
    exhausted = true;
    return fail(message);
  };
  const failStatus = result => fail(result.status === 404 ? GONE : errorMessage(result.status, result.body));
  const received = result => {
    const value = result.body?.received;
    return Number.isSafeInteger(value) && value >= 0 && value <= file.size ? value : null;
  };

  let created;
  for (let attempt = 1; ; attempt += 1) {
    if (cancelled()) return end('cancelled');
    created = note('create', await transport.create(path, file.size, overwrite));
    if (!RETRYABLE.has(created.status) || attempt > MAX_RETRIES) break;
    await sleep(backoff(attempt), signal);
  }
  const chunk = created.body?.chunk_size;
  if (created.status === 201 && typeof created.body?.upload_id === 'string'
      && Number.isSafeInteger(chunk) && chunk > 0) {
    id = created.body.upload_id;
    if (Number.isSafeInteger(created.body.transfer)) transfer = created.body.transfer;
  }
  if (cancelled()) return end('cancelled');
  if (id === null) {
    if (created.status === 409 && isServerError(created.body)) {
      // A directory can never be overwritten, so there is nothing to ask.
      return created.body.directory === true ? fail(created.body.error) : end('conflict', created.body.error);
    }
    // The create request is tiny: a foreign 403/413 page means something in between answered.
    if ([201, 403, 413].includes(created.status) && !isServerError(created.body)) return fail(BLOCKED_MESSAGE);
    exhausted = RETRYABLE.has(created.status);
    return fail(errorMessage(created.status, created.body));
  }

  let chunkSize = chunk;
  let attempts = 0; // failures of the current chunk
  let finishes = 0;
  for (;;) {
    while (confirmed < file.size) {
      if (cancelled()) return end('cancelled');
      const offset = confirmed;
      let data;
      try {
        data = await file.slice(offset, offset + chunkSize).arrayBuffer(); // one chunk in memory
      } catch {
        note('read', { status: 0, body: null });
        return fail('無法讀取本機檔案。檔案可能已被移動或修改。');
      }
      if (cancelled()) return end('cancelled');
      if (data.byteLength === 0) {
        note('read', { status: 0, body: null });
        return fail('本機檔案已變更，請重新選擇後再上傳。');
      }
      const result = await transport.chunk(id, offset, data, {
        signal,
        onProgress: sent => onProgress(Math.min(file.size, offset + sent)),
      });
      if (cancelled()) return end('cancelled');
      const { status } = note('chunk', result);
      if (status === 413 || (status === 403 && !isServerError(result.body))) {
        if (data.byteLength <= MIN_CHUNK) return fail(BLOCKED_MESSAGE);
        chunkSize = Math.max(MIN_CHUNK, Math.floor(data.byteLength / 2));
        report('upload-shrunk', data.byteLength, chunkSize);
        onProgress(confirmed);
        continue;
      }
      if (status === 200 || status === 409) {
        const value = received(result);
        if (value === null) return status === 200 ? fail(BLOCKED_MESSAGE) : failStatus(result);
        if (value > offset) attempts = 0;
        else if (++attempts > MAX_RETRIES) return giveUp('伺服器未能接收資料，請稍後再試一次。');
        confirmed = value;
        onProgress(confirmed);
        continue;
      }
      if (!RETRYABLE.has(status)) return failStatus(result);
      attempts += 1;
      if (attempts > MAX_RETRIES) {
        exhausted = true;
        return failStatus(result);
      }
      onProgress(confirmed);
      await sleep(backoff(attempts), signal);
      if (cancelled()) return end('cancelled');
      const state = await transport.status(id);
      if (!RETRYABLE.has(state.status)) note('status', state);
      const value = state.status === 200 ? received(state) : null;
      if (value !== null) {
        if (value > confirmed) attempts = 0;
        confirmed = value;
        onProgress(confirmed);
      } else if (!RETRYABLE.has(state.status)) {
        return failStatus(state);
      }
    }

    if (cancelled()) return end('cancelled');
    onFinishing();
    const done = note('complete', await transport.complete(id));
    if (done.status === 201) return end('done');
    if (cancelled()) return end('cancelled');
    finishes += 1;
    if (done.status === 409) {
      const value = received(done);
      if (value === null) {
        return isServerError(done.body) ? end('conflict', done.body.error) : fail(BLOCKED_MESSAGE);
      }
      if (finishes > MAX_RETRIES) return giveUp('伺服器收到的資料不完整，請重新上傳。');
      confirmed = value;
    } else if (RETRYABLE.has(done.status)) {
      if (finishes > MAX_RETRIES) return giveUp(UNCONFIRMED);
      await sleep(backoff(finishes), signal);
      const state = await transport.status(id);
      if (!RETRYABLE.has(state.status)) note('status', state);
      // Gone after a lost reply: the server may well have finished it.
      if (state.status === 404) return fail(UNCONFIRMED);
      if (state.status === 200) confirmed = received(state) ?? confirmed;
      else if (!RETRYABLE.has(state.status)) return failStatus(state);
    } else {
      // A 404 here can follow a finished upload whose reply was lost.
      return done.status === 404 && finishes > 1 ? fail(UNCONFIRMED) : failStatus(done);
    }
  }
}

const ACTIVE = ['uploading', 'finishing'];
export const isActive = item => ACTIVE.includes(item.state);
export const isPending = item => item.state === 'queued' || isActive(item);
/** Lost if the session ends now: not uploaded yet, including those waiting for a decision. */
export const isUnfinished = item => isPending(item) || item.state === 'conflict';

/** What the connection library says about one session's uploads; '' when there is nothing to say. */
export function uploadSummary(items) {
  const count = test => items.filter(test).length;
  return [
    ['上傳中', count(isPending)],
    ['待確認', count(item => item.state === 'conflict')],
    ['上傳失敗', count(item => item.state === 'failed')],
  ].filter(([, total]) => total > 0).map(([label, total]) => label + ' ' + total).join('・');
}

/**
 * At most `limit` uploads run; the rest wait. States:
 * queued → uploading → finishing → done | failed | conflict; queued/active/conflict → cancelled.
 * conflict → overwrite() → queued.
 */
export function createUploadQueue({ run, onChange = () => {}, onDone = () => {}, limit = MAX_ACTIVE }) {
  let items = [];
  let serial = 0;
  let disposed = false;

  const changed = () => {
    if (!disposed) onChange();
  };

  function pump() {
    if (disposed) return;
    let free = limit - items.filter(isActive).length;
    for (const item of items) {
      if (free <= 0) break;
      if (item.state !== 'queued') continue;
      free -= 1;
      start(item);
    }
  }

  async function start(item) {
    const controller = new AbortController();
    item.controller = controller;
    item.state = 'uploading';
    item.sent = 0;
    const live = () => !disposed && item.controller === controller && !controller.signal.aborted;
    let result;
    try {
      result = await run(item, controller.signal, {
        onProgress: sent => {
          if (!live()) return;
          item.state = 'uploading';
          item.sent = sent;
          changed();
        },
        onFinishing: () => {
          if (!live()) return;
          item.state = 'finishing';
          changed();
        },
      });
    } catch {
      result = { outcome: 'failed', message: '上傳失敗，請再試一次。' };
    }
    if (!live()) return; // cancelled or replaced: a late result changes nothing
    item.state = result.outcome;
    item.message = result.message || '';
    if (item.state === 'done') {
      item.sent = item.size;
      onDone(item);
    }
    changed();
    pump();
  }

  const find = id => items.find(item => item.id === id);

  return {
    get items() {
      return items;
    },
    add(file, path) {
      items.push({
        id: ++serial, file, path, name: file.name, size: file.size,
        overwrite: false, state: 'queued', sent: 0, message: '',
      });
      pump();
      changed();
    },
    cancel(id) {
      const item = find(id);
      if (!item || !(isPending(item) || item.state === 'conflict')) return;
      item.controller?.abort();
      item.state = 'cancelled';
      pump();
      changed();
    },
    overwrite(id) {
      const item = find(id);
      if (item?.state !== 'conflict') return;
      item.overwrite = true;
      item.state = 'queued';
      pump();
      changed();
    },
    clearFinished() {
      items = items.filter(item => isPending(item) || item.state === 'conflict');
      changed();
    },
    dispose() {
      disposed = true;
      for (const item of items) item.controller?.abort();
      items = [];
    },
  };
}

// ---- XMLHttpRequest transport (XHR for upload progress) ----

const CONTROL_TIMEOUT_MS = 30000;
const CHUNK_TIMEOUT_MS = 120000;

export function createTransport(sid, { onUnauthorized = () => {}, XHR = globalThis.XMLHttpRequest } = {}) {
  const base = '/api/sessions/' + encodeURIComponent(sid) + '/files/uploads';
  const post = (path, { body = null, headers = {}, signal, onProgress, timeout = CONTROL_TIMEOUT_MS } = {}) =>
    new Promise(resolve => {
      const xhr = new XHR();
      const abort = () => xhr.abort();
      const done = (status, payload) => {
        signal?.removeEventListener('abort', abort);
        if (status === 401) onUnauthorized();
        resolve({ status, body: payload });
      };
      xhr.open('POST', base + path);
      xhr.timeout = timeout;
      for (const [name, value] of Object.entries(headers)) xhr.setRequestHeader(name, value);
      if (onProgress && xhr.upload) xhr.upload.onprogress = event => onProgress(event.loaded);
      xhr.onload = () => {
        let payload = null;
        try {
          payload = JSON.parse(xhr.responseText);
        } catch { /* a proxy page or an empty 204 */ }
        done(xhr.status, payload);
      };
      xhr.onerror = xhr.ontimeout = xhr.onabort = () => done(0, null);
      signal?.addEventListener('abort', abort, { once: true });
      xhr.send(body);
    });
  const upload = id => '/' + encodeURIComponent(id);

  return {
    create: (path, size, overwrite) => post('', {
      body: JSON.stringify({ path, size, overwrite }),
      headers: { 'Content-Type': 'application/json' },
    }),
    chunk: (id, offset, data, { signal, onProgress }) => post(upload(id) + '/chunk', {
      body: data,
      headers: { 'Content-Type': 'application/octet-stream', 'X-Cracamole-Offset': String(offset) },
      signal, onProgress, timeout: CHUNK_TIMEOUT_MS,
    }),
    status: id => post(upload(id) + '/status'),
    complete: id => post(upload(id) + '/complete', { timeout: CHUNK_TIMEOUT_MS }),
    abort: (id, failed = false) => post(upload(id) + '/abort' + (failed ? '?after=failure' : '')),
  };
}
