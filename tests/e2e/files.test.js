// SSH file panel logic: paths, sorting, sizes, chunked upload, queue and error mapping
// (run: node --test files.test.js).
const test = require('node:test');
const assert = require('node:assert');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = file => import(pathToFileURL(path.join(__dirname, '../../web/js', file)).href);
const KIB = 1024;

test('only SSH connections with enable-sftp=true offer files', async () => {
  const { filesEnabled } = await load('session/files.js');
  const on = { protocol: 'ssh', params: { 'enable-sftp': 'true' } };
  assert.strictEqual(filesEnabled(on), true);
  for (const other of [{ ...on, protocol: 'rdp' }, { protocol: 'ssh', params: {} }, null]) {
    assert.strictEqual(filesEnabled(other), false);
  }
});

test('paths: join, parent and breadcrumbs', async () => {
  const { joinPath, parentPath, breadcrumbs } = await load('session/files.js');
  assert.strictEqual(joinPath('/', 'a'), '/a');
  assert.strictEqual(joinPath('/home/t', '中 文.txt'), '/home/t/中 文.txt');
  assert.strictEqual(parentPath('/'), null);
  assert.strictEqual(parentPath('/a'), '/');
  assert.strictEqual(parentPath('/a/b/'), '/a');
  assert.strictEqual(parentPath('a'), null);
  assert.deepStrictEqual(breadcrumbs('/a/b'),
    [{ name: '/', path: '/' }, { name: 'a', path: '/a' }, { name: 'b', path: '/a/b' }]);
  assert.deepStrictEqual(breadcrumbs('a/b'), [{ name: 'a', path: 'a' }, { name: 'b', path: 'a/b' }]);
});

test('listing: directories first, numeric names, doubtful entries are not operable', async () => {
  const { parseListing } = await load('session/files.js');
  const listing = parseListing({
    path: '/x', truncated: true, can_upload: true, can_download: false,
    entries: [
      { name: 'f10', kind: 'file', size: 1, modified: null, operable: true },
      { name: 'f2', kind: 'file', size: -1, modified: 5 },
      { name: 'zdir', kind: 'directory', size: null, modified: null, operable: true },
      { name: 'dev', kind: 'socket', operable: true },
    ],
  });
  assert.deepStrictEqual(listing.entries.map(entry => entry.name), ['zdir', 'dev', 'f2', 'f10']);
  assert.deepStrictEqual(listing.entries[2], { name: 'f2', kind: 'file', size: null, modified: 5, operable: false });
  assert.strictEqual(listing.entries[1].kind, 'other');
  assert.deepStrictEqual([listing.truncated, listing.canUpload, listing.canDownload], [true, true, false]);
  for (const bad of [null, {}, { path: '/', entries: [{ name: 1 }] }]) assert.strictEqual(parseListing(bad), null);
});

test('sizes and errors', async () => {
  const { formatBytes } = await load('views/sysinfo-format.js');
  const { errorMessage } = await load('session/files.js');
  assert.strictEqual(formatBytes(0), '0 B');
  assert.strictEqual(formatBytes(1536), '1.5 KB');
  assert.strictEqual(formatBytes(2 * 1024 ** 3), '2.0 GB');
  assert.strictEqual(errorMessage(403, { error: '禁止' }), '禁止');
  for (const status of [0, 400, 401, 403, 404, 409, 413, 429, 502, 503, 504, 418]) {
    assert.ok(errorMessage(status, null).length > 0, String(status));
  }
});

// A server that follows the upload contract. `script.<name>` may return a reply to override it.
function fakeServer({ chunkSize = 256 * KIB, script = {} } = {}) {
  const server = { received: 0, size: null, calls: [], chunks: [] };
  const reply = (status, body = null) => Promise.resolve({ status, body });
  const hook = (name, ...args) => {
    server.calls.push(name);
    return script[name]?.(server, ...args);
  };
  server.transport = {
    create: (path, size, overwrite) => {
      const override = hook('create', path, size, overwrite);
      if (override) return Promise.resolve(override);
      server.size = size;
      server.received = 0;
      return reply(201, { upload_id: 'u1', chunk_size: chunkSize });
    },
    chunk: (id, offset, data) => {
      server.chunks.push([offset, data.byteLength]);
      const override = hook('chunk', offset, data);
      if (override) return Promise.resolve(override);
      if (offset > server.received) return reply(409, { error: 'x', received: server.received });
      if (offset === server.received) server.received += data.byteLength;
      return reply(200, { received: server.received });
    },
    status: () => Promise.resolve(hook('status') || { status: 200, body: { received: server.received } }),
    complete: () => Promise.resolve(hook('complete') || { status: 201, body: { size: server.size } }),
    abort: () => {
      server.calls.push('abort');
      return reply(204);
    },
  };
  return server;
}

const file = size => new File([new Uint8Array(size)], 'a.bin');
const upload = async (server, size, extra = {}) => {
  const { runUpload } = await load('session/upload.js');
  return runUpload({ transport: server.transport, file: file(size), path: '/a.bin', sleep: async () => {}, ...extra });
};
const count = (server, name) => server.calls.filter(call => call === name).length;

test('upload: sequential chunks then complete; an empty file completes directly', async () => {
  const server = fakeServer();
  const progress = [];
  const result = await upload(server, 600 * KIB, { onProgress: sent => progress.push(sent) });
  assert.strictEqual(result.outcome, 'done');
  assert.deepStrictEqual(server.chunks, [[0, 256 * KIB], [256 * KIB, 256 * KIB], [512 * KIB, 88 * KIB]]);
  assert.strictEqual(progress.at(-1), 600 * KIB);
  assert.strictEqual(count(server, 'abort'), 0);
  const empty = fakeServer();
  assert.strictEqual((await upload(empty, 0)).outcome, 'done');
  assert.deepStrictEqual(empty.calls, ['create', 'complete']);
});

test('upload: 413 and a proxy 403 page halve the chunk down to 64 KiB, then give up', async () => {
  for (const blocked of [{ status: 413, body: null }, { status: 403, body: null }]) {
    const server = fakeServer({ script: { chunk: (_, offset, data) => data.byteLength > 64 * KIB && blocked } });
    assert.strictEqual((await upload(server, 200 * KIB)).outcome, 'done');
    assert.deepStrictEqual(server.chunks.slice(0, 3), [[0, 200 * KIB], [0, 100 * KIB], [0, 64 * KIB]]);
    const always = fakeServer({ script: { chunk: () => blocked } });
    const result = await upload(always, 600 * KIB);
    assert.strictEqual(result.outcome, 'failed');
    assert.match(result.message, /代理伺服器阻擋/);
    assert.deepStrictEqual(always.chunks.map(([, length]) => length / KIB), [256, 128, 64]);
    assert.strictEqual(count(always, 'abort'), 1);
  }
});

test('upload: our own JSON 403 is a permission error and does not shrink', async () => {
  const server = fakeServer({ script: { chunk: () => ({ status: 403, body: { error: '沒有權限。' } }) } });
  assert.deepStrictEqual(await upload(server, 600 * KIB), { outcome: 'failed', message: '沒有權限。' });
  assert.strictEqual(server.chunks.length, 1);
});

test('upload: a lost reply is resumed from the status offset', async () => {
  let lost = true;
  const server = fakeServer({
    script: {
      chunk: (state, offset, data) => {
        if (offset !== 256 * KIB || !lost) return null;
        lost = false;
        state.received += data.byteLength; // stored, but the answer never arrives
        return { status: 0, body: null };
      },
    },
  });
  assert.strictEqual((await upload(server, 600 * KIB)).outcome, 'done');
  assert.deepStrictEqual(server.chunks.map(([offset]) => offset / KIB), [0, 256, 512]);
  assert.strictEqual(count(server, 'status'), 1);
});

test('upload: retries are limited, and 401/404 are not retried', async () => {
  const down = fakeServer({ script: { chunk: () => ({ status: 502, body: null }) } });
  assert.strictEqual((await upload(down, KIB)).outcome, 'failed');
  assert.strictEqual(down.chunks.length, 4); // the first try and three retries
  assert.strictEqual(count(down, 'abort'), 1);
  for (const status of [401, 404]) {
    const server = fakeServer({ script: { chunk: () => ({ status, body: null }) } });
    assert.strictEqual((await upload(server, KIB)).outcome, 'failed');
    assert.strictEqual(server.chunks.length, 1);
    assert.strictEqual(count(server, 'status'), 0);
  }
  const stuck = fakeServer({ script: { chunk: () => ({ status: 409, body: { error: 'x', received: 0 } }) } });
  assert.strictEqual((await upload(stuck, KIB)).outcome, 'failed');
  assert.strictEqual(stuck.chunks.length, 4);
});

test('upload: conflicts, the size limit and an HTML page on create are told apart', async () => {
  const exists = fakeServer({ script: { create: () => ({ status: 409, body: { error: '已存在' } }) } });
  assert.strictEqual((await upload(exists, KIB)).outcome, 'conflict');
  const late = fakeServer({ script: { complete: () => ({ status: 409, body: { error: '已存在' } }) } });
  assert.strictEqual((await upload(late, KIB)).outcome, 'conflict');
  assert.strictEqual(count(late, 'abort'), 1);
  const folder = fakeServer({ script: { create: () => ({ status: 409, body: { error: '是資料夾', directory: true } }) } });
  assert.deepStrictEqual(await upload(folder, KIB), { outcome: 'failed', message: '是資料夾' });
  const big = fakeServer({ script: { create: () => ({ status: 413, body: { error: '檔案超過單檔上限。' } }) } });
  assert.strictEqual((await upload(big, KIB)).message, '檔案超過單檔上限。');
  const proxy = fakeServer({ script: { create: () => ({ status: 403, body: null }) } });
  assert.match((await upload(proxy, KIB)).message, /代理伺服器阻擋/);
});

test('upload: a short complete resends the rest; a lost complete reply is not claimed as done', async () => {
  let short = true;
  const server = fakeServer({
    script: {
      complete: state => {
        if (!short) return null;
        short = false;
        state.received = 0;
        return { status: 409, body: { error: 'x', received: 0 } };
      },
    },
  });
  assert.strictEqual((await upload(server, KIB)).outcome, 'done');
  assert.strictEqual(server.chunks.length, 2);
  const lost = fakeServer({
    script: { complete: () => ({ status: 0, body: null }), status: () => ({ status: 404, body: null }) },
  });
  const result = await upload(lost, KIB);
  assert.strictEqual(result.outcome, 'failed');
  assert.match(result.message, /無法確認/);
});

test('upload: cancelling stops sending and aborts on the server', async () => {
  const controller = new AbortController();
  const server = fakeServer({ script: { chunk: () => { controller.abort(); return null; } } });
  const result = await upload(server, 600 * KIB, { signal: controller.signal });
  assert.strictEqual(result.outcome, 'cancelled');
  assert.strictEqual(server.chunks.length, 1);
  assert.strictEqual(count(server, 'abort'), 1);
});

test('queue: two at a time, cancel frees a slot, conflict can be overwritten, late results are ignored', async () => {
  const { createUploadQueue } = await load('session/upload.js');
  const running = new Map();
  const done = [];
  const queue = createUploadQueue({
    run: (item, signal) => new Promise(resolve => running.set(item.name, { resolve, signal, item })),
    onDone: item => done.push(item.name),
  });
  const named = name => new File(['x'], name);
  for (const name of ['a', 'b', 'c', 'd']) queue.add(named(name), '/' + name);
  const states = () => queue.items.map(item => item.state);
  const settle = () => new Promise(resolve => setImmediate(resolve));
  assert.deepStrictEqual(states(), ['uploading', 'uploading', 'queued', 'queued']);
  queue.cancel(queue.items[0].id);
  assert.strictEqual(running.get('a').signal.aborted, true);
  assert.deepStrictEqual(states(), ['cancelled', 'uploading', 'uploading', 'queued']);
  running.get('a').resolve({ outcome: 'done' }); // too late
  running.get('b').resolve({ outcome: 'conflict' });
  await settle();
  assert.deepStrictEqual(states(), ['cancelled', 'conflict', 'uploading', 'uploading']);
  assert.deepStrictEqual(done, []);
  queue.overwrite(queue.items[1].id);
  assert.strictEqual(queue.items[1].state, 'queued');
  running.get('c').resolve({ outcome: 'done' });
  await settle();
  assert.strictEqual(running.get('b').item.overwrite, true);
  assert.deepStrictEqual(states(), ['cancelled', 'uploading', 'done', 'uploading']);
  queue.clearFinished();
  assert.deepStrictEqual(queue.items.map(item => item.name), ['b', 'd']);
  queue.dispose();
  assert.strictEqual(running.get('b').signal.aborted, true);
  assert.strictEqual(running.get('d').signal.aborted, true);
  assert.deepStrictEqual(queue.items, []);
});

test('queue: a file waiting for an overwrite decision does not hold up the others', async () => {
  const { createUploadQueue, isUnfinished, uploadSummary } = await load('session/upload.js');
  const overwrites = [];
  const queue = createUploadQueue({
    run: async item => {
      overwrites.push(item.overwrite);
      return { outcome: item.name.startsWith('same') ? 'conflict' : item.name === 'bad' ? 'failed' : 'done' };
    },
  });
  for (const name of ['same1', 'same2', 'c', 'bad', 'e']) queue.add(new File(['x'], name), '/' + name);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepStrictEqual(queue.items.map(item => item.state), ['conflict', 'conflict', 'done', 'failed', 'done']);
  assert.deepStrictEqual(overwrites, [false, false, false, false, false]);
  assert.deepStrictEqual(queue.items.map(isUnfinished), [true, true, false, false, false]);
  assert.strictEqual(uploadSummary(queue.items), '待確認 2・上傳失敗 1');
  assert.strictEqual(uploadSummary([{ state: 'queued' }, { state: 'finishing' }, { state: 'done' }]), '上傳中 2');
  assert.strictEqual(uploadSummary([{ state: 'done' }, { state: 'cancelled' }]), '');
});

test('notices: events close together share one toast, per connection, until it is gone', async () => {
  const { createUploadNotices, NOTICE_DELAY_MS, NOTICE_HOLD_MS } = await load('session/upload-notices.js');
  const shown = [];
  let timers = [];
  let serial = 0;
  const notices = createUploadNotices({
    show: text => shown.push(text),
    setTimer: (run, ms) => {
      timers.push({ id: ++serial, run, ms });
      return serial;
    },
    clearTimer: id => { timers = timers.filter(timer => timer.id !== id); },
  });
  const fire = ms => {
    const due = timers.filter(timer => timer.ms === ms);
    timers = timers.filter(timer => timer.ms !== ms);
    for (const timer of due) timer.run();
  };
  const file = (id, name) => ({ id, name });

  notices.add('a', '主機甲', file(1, 'one'), 'done');
  notices.add('a', '主機甲', file(2, 'two'), 'done');
  assert.deepStrictEqual(shown, []);
  fire(NOTICE_DELAY_MS);
  assert.deepStrictEqual(shown, ['「主機甲」：2 個檔案上傳完成（one 等）。']);
  // still on screen: what follows is added to it, not put over it
  notices.add('b', '主機乙', file(1, 'x'.repeat(60)), 'conflict');
  notices.add('a', '主機甲', file(3, 'three'), 'failed');
  fire(NOTICE_DELAY_MS);
  assert.strictEqual(shown.at(-1), '「主機甲」：2 個檔案上傳完成（one 等）、three 上傳失敗。'
    + `「主機乙」：${'x'.repeat(40)}… 同名檔案待確認。請開啟該連線的「檔案」面板處理。`);
  // after it is gone, only what is new
  fire(NOTICE_HOLD_MS);
  notices.cancelled('a', '主機甲', 2); // shown at once
  assert.strictEqual(shown.at(-1), '「主機甲」：有 2 個上傳尚未完成，已因工作階段中斷、結束或重新連線而取消。'
    + '請重新整理清單確認，需要時重新上傳。');
  assert.ok(!shown.at(-1).includes('切換'));
  notices.add('a', '主機甲', file(4, 'late'), 'done');
  notices.clear();
  fire(NOTICE_DELAY_MS);
  assert.strictEqual(shown.length, 3);
});

test('editor: file transfer is off by default, SSH only, and keeps the contract parameter names', async () => {
  const { OPTION_SECTIONS, readOptions } = await load('views/options.js');
  const section = OPTION_SECTIONS.find(item => item.id === 'ssh-files');
  assert.deepStrictEqual(section.protocols, ['ssh']);
  assert.deepStrictEqual(section.fields.map(field => field.name),
    ['enable-sftp', 'sftp-root-directory', 'sftp-disable-upload', 'sftp-disable-download']);
  assert.match(section.fields[1].hint, /不是安全隔離/);
  const elements = {};
  for (const item of OPTION_SECTIONS) {
    for (const field of item.fields) elements[field.name] = { type: field.type, value: '', checked: false };
  }
  const params = {};
  readOptions({ elements }, 'ssh', params);
  assert.deepStrictEqual(params, {});
});

test('upload: reports carry fixed words and numbers, and tell a give-up from a cancel', async () => {
  const run = async (script, extra = {}) => {
    const server = fakeServer({ script });
    const reports = [];
    const aborts = [];
    server.transport.abort = (_, failed) => aborts.push(failed);
    await upload(server, 128 * KIB, { onReport: (...report) => reports.push(report), ...extra });
    return { reports, aborts };
  };
  const proxy = await run({ chunk: () => ({ status: 413, body: null }) });
  assert.deepStrictEqual(proxy.reports, [
    ['upload-shrunk', 'chunk', 413, 'other', 0, 128 * KIB, 64 * KIB],
    ['upload-failed', 'chunk', 413, 'other', 0, 0, 128 * KIB],
  ]);
  assert.deepStrictEqual(proxy.aborts, [true]);
  const own = await run({ chunk: () => ({ status: 403, body: { error: '沒有權限。' } }) });
  assert.deepStrictEqual(own.reports, [['upload-failed', 'chunk', 403, 'service', 0, 0, 128 * KIB]]);
  const down = await run({ chunk: () => ({ status: 0, body: null }), status: () => ({ status: 0, body: null }) });
  assert.deepStrictEqual(down.reports, [['upload-exhausted', 'chunk', 0, 'none', 0, 0, 128 * KIB]]);
  const controller = new AbortController();
  const cancelled = await run(
    { chunk: () => { controller.abort(); return null; } }, { signal: controller.signal });
  assert.deepStrictEqual(cancelled, { reports: [], aborts: [false] });
});
