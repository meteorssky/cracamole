// SSH file panel. Self-contained like sysinfo.spec.js: the test serves web/ itself and mocks the
// API and tunnel, so it needs neither cracamole-web nor an SSH host.
const { test, expect } = require('@playwright/test');
const AxeBuilder = require('@axe-core/playwright').default;
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');

const WEB = path.resolve(__dirname, '../../web');
const ORIGIN = 'http://cracamole.test';
const TYPES = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html', '.png': 'image/png' };
const HOSTILE = '<img src=x onerror="window.__pwned=1">';
const KIB = 1024;

const connection = (id, name, params = {}) => ({
  id, name, protocol: 'ssh', params: { hostname: id + '.test', username: 'tester', ...params }, configured_secrets: [],
});
const CONNECTIONS = [
  connection('alpha', '主機甲', { 'enable-sftp': 'true' }),
  connection('beta', '主機乙', { 'enable-sftp': 'true' }),
  connection('plain', '未啟用'),
  connection('other', '其他主機'),
  connection('extra', '第四台'),
];
const PROTOCOLS = [{
  name: 'ssh', label: 'SSH', default_port: 22, identity: 'host-key',
  args: ['hostname', 'port', 'username', 'password', 'host-key', 'enable-sftp', 'sftp-root-directory',
    'sftp-disable-download', 'sftp-disable-upload'],
}];

const entry = (name, kind = 'file', extra = {}) =>
  ({ name, kind, size: kind === 'file' ? 2048 : null, modified: 1767225600, operable: true, ...extra });
const TREE = {
  '/home/tester': [
    entry('zeta.txt'), entry('docs', 'directory'), entry(HOSTILE), entry('bad\uFFFD', 'file', { operable: false }),
  ],
  '/home/tester/docs': [entry('inner.txt')],
  '/home': [entry('tester', 'directory')],
};

const instruction = (...elements) => elements.map(value => [...value].length + '.' + value).join(',') + ';';

/**
 * `hooks.chunk({ upload, offset, body, route })` may answer a chunk itself (return true);
 * `hooks.list(sid, path)` may delay or replace a listing.
 */
async function serve(page, hooks = {}, origin = ORIGIN) {
  const server = { calls: [], uploads: new Map(), existing: new Set(), lists: [], tunnels: [] };
  const sid = id => '$sid-' + id;
  await page.route(origin + '/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const fixed = {
      '/api/session': { authenticated: true, webrtc: false },
      '/api/protocols': PROTOCOLS,
      '/api/connections': CONNECTIONS,
      '/api/logout': {},
    }[url.pathname];
    if (fixed) return route.fulfill({ json: fixed });

    const match = /^\/api\/sessions\/([^/]+)\/files\/(.+)$/.exec(url.pathname);
    if (match) {
      const [, encoded, operation] = match;
      expect(request.method()).toBe('POST');
      const session = decodeURIComponent(encoded);
      if (operation === 'list') {
        const wanted = request.postDataJSON().path ?? '/home/tester';
        server.lists.push({ session, path: wanted });
        const reply = await hooks.list?.(session, wanted);
        return route.fulfill(reply || { json: {
          path: wanted, entries: TREE[wanted] || [], truncated: wanted === '/home', can_upload: true, can_download: true,
        } });
      }
      if (operation === 'ticket') {
        server.calls.push(['ticket', request.postDataJSON().path]);
        return route.fulfill({ json: { ticket: 'tk-1', name: 'zeta.txt', size: 5 } });
      }
      if (operation === 'uploads') {
        const body = request.postDataJSON();
        server.calls.push(['create', body.path, body.overwrite, session]);
        if (!body.overwrite && server.existing.has(body.path)) {
          return route.fulfill({ status: 409, json: { error: '同名檔案已存在。' } });
        }
        const id = 'u' + (server.uploads.size + 1);
        server.uploads.set(id, { id, path: body.path, size: body.size, received: 0, data: [] });
        return route.fulfill({ status: 201, json: { upload_id: id, chunk_size: 256 * KIB } });
      }
      const [, id, action] = operation.split('/');
      const upload = server.uploads.get(id);
      server.calls.push([action, id]);
      if (action === 'abort') return route.fulfill({ status: 204, body: '' });
      if (action === 'status') return route.fulfill({ json: { received: upload.received } });
      if (action === 'complete') return route.fulfill({ status: 201, json: { size: upload.size } });
      const offset = Number(request.headers()['x-cracamole-offset']);
      const data = request.postDataBuffer();
      expect(request.headers()['content-type']).toBe('application/octet-stream');
      if (await hooks.chunk?.({ upload, offset, body: data, route })) return undefined;
      upload.data.push(data);
      upload.received = offset + data.length;
      return route.fulfill({ json: { received: upload.received } });
    }
    if (url.pathname.startsWith('/api/downloads/')) return route.continue();
    const file = url.pathname === '/' ? 'index.html' : url.pathname.replace(/^\/assets\//, '');
    const full = path.join(WEB, file);
    if (!full.startsWith(WEB) || !fs.existsSync(full)) return route.fulfill({ status: 404, body: '' });
    return route.fulfill({
      body: fs.readFileSync(full),
      headers: { 'content-type': (TYPES[path.extname(full)] || 'text/plain') + '; charset=utf-8' },
    });
  });
  await page.routeWebSocket(/\/api\/connections\/.+\/tunnel/, socket => {
    const id = new URL(socket.url()).pathname.split('/')[3];
    const tunnel = {
      input: [],
      end: () => socket.close({ code: 1000 }),
      lose: () => socket.close({ code: 3000, reason: '519' }), // what a broken network looks like
    };
    server.tunnels.push(tunnel);
    socket.onMessage(message => {
      if (message.startsWith('0.,4.ping,')) socket.send(message);
      else if (message.startsWith('3.key,')) tunnel.input.push(message);
    });
    socket.send(instruction('', sid(id)));
    socket.send(instruction('size', '0', '640', '480'));
    socket.send(instruction('sync', '1'));
  });
  await page.goto(origin + '/');
  await expect(page.locator('#workspace')).toBeVisible();
  return server;
}

const panel = page => page.getByRole('region', { name: '檔案', exact: true });
const menuItem = page => page.getByRole('menuitemcheckbox', { name: '檔案', exact: true });
const more = page => page.getByRole('button', { name: '更多', exact: true });
const list = page => panel(page).getByRole('list', { name: '遠端項目' });
const uploads = page => panel(page).getByRole('region', { name: '上傳' });
const file = (name, size) => ({ name, mimeType: 'application/octet-stream', buffer: Buffer.alloc(size, 7) });
const choose = (page, ...files) => page.locator('#files-input').setInputFiles(files);
const actions = (server, name) => server.calls.filter(call => call[0] === name);

async function connect(page, name) {
  const toggle = page.getByRole('button', { name: '開啟連線庫' });
  if (await toggle.isVisible()) await toggle.click();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
}

async function openPanel(page, name = '主機甲') {
  await connect(page, name);
  await more(page).click();
  await menuItem(page).click();
  await expect(list(page).getByRole('listitem').first()).toBeVisible();
}

test('no entry when file transfer is not enabled', async ({ page }) => {
  const server = await serve(page);
  await connect(page, '未啟用');
  await more(page).click();
  await expect(page.getByRole('menuitemcheckbox', { name: '連線資訊' })).toBeVisible();
  await expect(menuItem(page)).toHaveCount(0);
  await expect(panel(page)).toBeHidden();
  expect(server.lists).toEqual([]);
});

test('browsing: order, breadcrumbs, up, refresh, truncation, hostile and inoperable names', async ({ page }) => {
  const server = await serve(page);
  await openPanel(page);
  expect(server.lists).toEqual([{ session: '$sid-alpha', path: '/home/tester' }]);
  const names = list(page).locator('.files__name');
  await expect(names.first()).toHaveText('docs/');
  await expect(list(page)).toContainText(HOSTILE);
  await expect(panel(page).locator('img')).toHaveCount(0);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  const inoperable = list(page).getByRole('listitem').filter({ hasText: 'bad\uFFFD' });
  await expect(inoperable).toContainText('無法操作');
  await expect(inoperable.getByRole('button')).toHaveCount(0);

  await list(page).getByRole('button', { name: 'docs/' }).click();
  await expect(list(page)).toContainText('inner.txt');
  const crumbs = panel(page).getByRole('navigation', { name: '路徑' });
  await expect(crumbs.getByRole('button', { name: 'docs' })).toHaveAttribute('aria-current', 'location');
  await panel(page).getByRole('button', { name: '上一層' }).click();
  await expect(list(page)).toContainText('zeta.txt');
  await crumbs.getByRole('button', { name: 'home', exact: true }).click();
  await expect(panel(page)).toContainText('清單已截斷');
  const refresh = panel(page).getByRole('button', { name: '重新整理' });
  await refresh.click();
  await expect.poll(() => server.lists.at(-1).path).toBe('/home');
  await expect(refresh).toBeFocused();
  expect(server.lists).toHaveLength(5);
});

test('upload in chunks with progress; only two run at once; cancel aborts', async ({ page }) => {
  const held = [];
  const server = await serve(page, {
    chunk: ({ upload, offset, route }) => {
      if (offset === 0) return false;
      held.push({ upload, offset, route });
      return true;
    },
  });
  await openPanel(page);
  await choose(page, file('one.bin', 600 * KIB), file('two.bin', 600 * KIB), file('three.bin', KIB));
  await expect.poll(() => held.length).toBe(2);
  const row = name => uploads(page).getByRole('listitem').filter({ hasText: name });
  await expect(row('one.bin')).toContainText('上傳中');
  await expect(row('one.bin')).toContainText('256.0 KB / 600.0 KB');
  await expect(row('three.bin')).toContainText('等待中');
  await expect(uploads(page).getByRole('progressbar', { name: '上傳進度 one.bin' })).toBeVisible();
  expect(actions(server, 'create')).toHaveLength(2);

  await row('one.bin').getByRole('button', { name: '取消 one.bin' }).click();
  await expect(row('one.bin')).toContainText('已取消');
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1']]);
  await expect(row('three.bin')).toContainText('已完成');
  expect(server.uploads.get('u3').received).toBe(KIB);
  expect(actions(server, 'complete')).toEqual([['complete', 'u3']]);
  // a finished upload into the directory on screen refreshes it
  await expect.poll(() => server.lists.length).toBe(2);
  await panel(page).getByRole('button', { name: '清除已結束的項目' }).click();
  await expect(row('three.bin')).toHaveCount(0);
  await expect(row('two.bin')).toHaveCount(1);
});

test('an empty file completes without chunks', async ({ page }) => {
  const server = await serve(page);
  await openPanel(page);
  await choose(page, file('empty.bin', 0));
  await expect(uploads(page)).toContainText('已完成');
  expect(server.calls.map(call => call[0])).toEqual(['create', 'complete']);
});

test('409 asks first; overwrite resends with overwrite=true', async ({ page }) => {
  const server = await serve(page);
  server.existing.add('/home/tester/zeta.txt');
  await openPanel(page);
  await choose(page, file('zeta.txt', KIB));
  await expect(uploads(page)).toContainText('要覆寫遠端的同名檔案嗎？');
  expect(actions(server, 'create')).toEqual([['create', '/home/tester/zeta.txt', false, '$sid-alpha']]);
  await uploads(page).getByRole('button', { name: '覆寫 zeta.txt' }).click();
  await expect(uploads(page)).toContainText('已完成');
  expect(actions(server, 'create')[1][2]).toBe(true);
  await choose(page, file('zeta.txt', KIB));
  await uploads(page).getByRole('button', { name: '略過 zeta.txt' }).click();
  await expect(uploads(page)).toContainText('已取消');
  expect(actions(server, 'create')).toHaveLength(3);
});

test('a proxy page shrinks the chunk; a block at 64 KiB stops with a message', async ({ page }) => {
  const sizes = [];
  let limit = 100 * KIB;
  await serve(page, {
    chunk: async ({ body, route }) => {
      sizes.push(body.length / KIB);
      if (body.length <= limit) return false;
      await route.fulfill({ status: 403, contentType: 'text/html', body: '<h1>Blocked by gateway</h1>' });
      return true;
    },
  });
  await openPanel(page);
  await choose(page, file('big.bin', 300 * KIB));
  await expect(uploads(page)).toContainText('已完成');
  expect(sizes.slice(0, 4)).toEqual([256, 128, 64, 64]);
  limit = 0;
  sizes.length = 0;
  await choose(page, file('stuck.bin', 300 * KIB));
  await expect(uploads(page)).toContainText('上傳可能被公司網路或代理伺服器阻擋');
  await expect(uploads(page)).not.toContainText('Blocked by gateway');
  expect(sizes).toEqual([256, 128, 64]);
});

test('a lost reply is resumed through status; repeated failures stop', async ({ page }) => {
  let lost = true;
  let down = false;
  const offsets = [];
  const server = await serve(page, {
    chunk: async ({ upload, offset, body, route }) => {
      offsets.push(offset / KIB);
      if (down) {
        await route.fulfill({ status: 502, contentType: 'text/html', body: 'bad gateway' });
        return true;
      }
      if (offset !== 0 || !lost) return false;
      lost = false;
      upload.received = offset + body.length;
      await route.abort('connectionreset');
      return true;
    },
  });
  await openPanel(page);
  await choose(page, file('resume.bin', 300 * KIB));
  await expect(uploads(page)).toContainText('已完成');
  expect(offsets).toEqual([0, 256]);
  expect(actions(server, 'status')).toHaveLength(1);
  down = true;
  offsets.length = 0;
  await choose(page, file('down.bin', KIB));
  await expect(uploads(page)).toContainText('上傳失敗');
  expect(offsets).toEqual([0, 0, 0, 0]);
  expect(actions(server, 'abort')).toEqual([['abort', 'u2']]);
});

test('download takes a ticket and lets the browser save the file', async ({ page }) => {
  // WebKit sends downloads past page.route, so this one needs a server that really answers.
  const host = http.createServer((request, response) => {
    response.writeHead(200, {
      'content-type': 'application/octet-stream', 'content-disposition': 'attachment; filename="zeta.txt"',
    });
    response.end('hello');
  });
  await new Promise(resolve => host.listen(0, '127.0.0.1', resolve));
  try {
    const origin = 'http://127.0.0.1:' + host.address().port;
    const server = await serve(page, {}, origin);
    await openPanel(page);
    const started = page.waitForEvent('download');
    await panel(page).getByRole('button', { name: '下載 zeta.txt' }).click();
    const download = await started;
    expect(download.url()).toBe(origin + '/api/downloads/tk-1');
    expect(fs.readFileSync(await download.path(), 'utf8')).toBe('hello');
    expect(actions(server, 'ticket')).toEqual([['ticket', '/home/tester/zeta.txt']]);
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
  } finally {
    host.close();
  }
});

// Chunks named in `hold` are not answered until release(name).
function holdChunks(hold) {
  const held = new Map(); // file name -> { upload, offset, body, route }
  const chunk = async request => {
    const name = request.upload.path.split('/').pop();
    if (!hold.includes(name)) return false;
    held.set(name, request);
    return true;
  };
  const release = async (name, reply) => {
    const { upload, offset, body, route } = held.get(name);
    hold.splice(hold.indexOf(name), 1);
    if (reply) return route.fulfill(reply);
    upload.received = offset + body.length;
    return route.fulfill({ json: { received: upload.received } });
  };
  return { chunk, held, release };
}

const row = (page, name) => uploads(page).getByRole('listitem').filter({ hasText: name });
const card = (page, name) => page.getByRole('article').filter({
  has: page.getByRole('button', { name: `連線 ${name}`, exact: true }),
});
const notice = page => page.locator('#toast');
const dialog = page => page.getByRole('dialog');
const unloadPrevented = page => page.evaluate(() => {
  const event = new Event('beforeunload', { cancelable: true });
  window.dispatchEvent(event);
  return event.defaultPrevented;
});

async function toLibrary(page) {
  await more(page).click();
  await page.getByRole('menuitem', { name: '← 返回選單' }).click();
}

async function keep(page, label) {
  await more(page).click();
  await page.getByRole('menuitemradio', { name: label }).click();
}

// Switch to a session already open, from the library.
async function switchTo(page, name) {
  const toggle = page.getByRole('button', { name: '開啟連線庫' });
  if (await toggle.isVisible()) await toggle.click();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
}

test('switching sessions keeps each upload, directory and sid; late replies stay with their session', async ({ page }) => {
  const hold = holdChunks(['one.bin', 'wait.bin', 'two.bin']);
  let release;
  let slow = false;
  const server = await serve(page, {
    chunk: hold.chunk,
    list: (session, wanted) => {
      if (!slow || session !== '$sid-alpha') return undefined;
      return new Promise(resolve => {
        release = () => resolve({ json: {
          path: wanted, entries: [entry('late-alpha')], truncated: false, can_upload: true, can_download: true,
        } });
      });
    },
  });
  await openPanel(page);
  await list(page).getByRole('button', { name: 'docs/' }).click();
  await expect(list(page)).toContainText('inner.txt');
  await choose(page, file('one.bin', 600 * KIB), file('wait.bin', KIB), file('queued.bin', KIB));
  await expect.poll(() => hold.held.size).toBe(2);
  await expect(row(page, 'queued.bin')).toContainText('等待中');
  slow = true;
  await panel(page).getByRole('button', { name: '重新整理' }).click();
  await expect.poll(() => Boolean(release)).toBe(true);

  await connect(page, '主機乙');
  await expect.poll(() => server.lists.at(-1).session).toBe('$sid-beta');
  await expect(uploads(page)).toBeHidden();
  await expect(page.locator('#files-announce')).toHaveText('');
  release();
  slow = false;
  await expect(list(page)).toContainText('zeta.txt');
  await expect(panel(page)).not.toContainText('late-alpha');
  // the late reply went to the session that asked for it
  await switchTo(page, '主機甲');
  await expect(list(page)).toContainText('late-alpha');
  await switchTo(page, '主機乙');
  await expect(list(page)).toContainText('zeta.txt');
  await choose(page, file('two.bin', 600 * KIB));
  await expect.poll(() => hold.held.has('two.bin')).toBe(true);
  await expect(uploads(page).getByRole('listitem')).toHaveCount(1);
  expect(actions(server, 'create').map(call => [call[1], call[3]])).toEqual(expect.arrayContaining([
    ['/home/tester/docs/one.bin', '$sid-alpha'], ['/home/tester/two.bin', '$sid-beta'],
  ]));
  for (const call of actions(server, 'create')) {
    expect(call[3]).toBe(call[1].endsWith('two.bin') ? '$sid-beta' : '$sid-alpha');
  }

  // the hidden session finishes, queued file included, without touching this panel
  await hold.release('one.bin');
  await hold.release('wait.bin');
  await expect.poll(() => actions(server, 'complete').length).toBe(3);
  await expect(notice(page)).toContainText('「主機甲」');
  await expect(uploads(page).getByRole('listitem')).toHaveCount(1);
  await expect(row(page, 'two.bin')).toContainText('上傳中');
  await expect(page.locator('#files-announce')).toHaveText('');

  await switchTo(page, '主機甲');
  await expect(list(page)).toContainText('inner.txt'); // its own listing, refreshed
  await expect(panel(page)).not.toContainText('zeta.txt');
  await expect(panel(page).getByRole('navigation', { name: '路徑' }).getByRole('button', { name: 'docs' }))
    .toHaveAttribute('aria-current', 'location');
  await expect(uploads(page).getByRole('listitem')).toHaveCount(3);
  await expect(uploads(page)).not.toContainText('two.bin');
  for (const name of ['one.bin', 'wait.bin', 'queued.bin']) await expect(row(page, name)).toContainText('已完成');
  expect(actions(server, 'abort')).toEqual([]);

  await switchTo(page, '主機乙');
  await expect(row(page, 'two.bin')).toContainText('0 B / 600.0 KB');
  await hold.release('two.bin');
  await expect(row(page, 'two.bin')).toContainText('已完成');
});

test('in the library an upload goes on, shows on the host, warns before unload and reports when done', async ({ page }) => {
  const hold = holdChunks(['one.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  await openPanel(page);
  await choose(page, file('one.bin', 600 * KIB), file('two.bin', KIB));
  await expect.poll(() => hold.held.has('one.bin')).toBe(true);
  await expect.poll(() => actions(server, 'complete').length).toBe(1);
  await toLibrary(page);
  await expect(panel(page)).toBeHidden();
  await expect(card(page, '主機甲')).toContainText('上傳中 1');
  const open = page.getByRole('button', { name: '連線 主機甲', exact: true });
  await expect(open).toHaveAccessibleDescription('上傳中 1');
  await expect(page.getByRole('region', { name: /已開啟/ })).toContainText('上傳中 1');
  expect(await unloadPrevented(page)).toBe(true);

  await hold.release('one.bin');
  await expect(notice(page)).toHaveText('「主機甲」：one.bin 上傳完成。');
  await expect(card(page, '主機甲')).not.toContainText('上傳中');
  expect(actions(server, 'abort')).toEqual([]);

  await switchTo(page, '主機甲');
  await expect(panel(page)).toBeVisible(); // it was open when the session was left
  await expect(row(page, 'one.bin')).toContainText('已完成');
});

test('background conflicts and failures wait for a person; nothing is overwritten', async ({ page }) => {
  const hold = holdChunks(['first.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  server.existing.add('/home/tester/zeta.txt');
  await openPanel(page);
  await choose(page, file('first.bin', KIB));
  await expect.poll(() => hold.held.has('first.bin')).toBe(true);
  // a conflict frees its slot for the files after it
  await choose(page, file('zeta.txt', KIB), file('after.bin', KIB));
  await expect(row(page, 'after.bin')).toContainText('已完成');
  await toLibrary(page);
  await expect(card(page, '主機甲')).toContainText('上傳中 1・待確認 1');
  await hold.release('first.bin', { status: 400, json: { error: '寫入失敗。' } });
  await expect(notice(page)).toContainText('「主機甲」：first.bin 上傳失敗。請開啟該連線的「檔案」面板處理。');
  await expect(card(page, '主機甲')).toContainText('待確認 1・上傳失敗 1');
  expect(actions(server, 'create').map(call => call[2])).toEqual([false, false, false]);

  await switchTo(page, '主機甲');
  await expect(row(page, 'first.bin')).toContainText('寫入失敗。');
  await uploads(page).getByRole('button', { name: '覆寫 zeta.txt' }).click();
  await expect(row(page, 'zeta.txt')).toContainText('已完成');
  await toLibrary(page);
  await expect(card(page, '主機甲')).toContainText('上傳失敗 1');
  await switchTo(page, '主機甲');
  await panel(page).getByRole('button', { name: '清除已結束的項目' }).click();
  await toLibrary(page);
  await expect(card(page, '主機甲')).not.toContainText('上傳');
});

test('a conflict found in the background is announced; several completions share one toast', async ({ page }) => {
  const hold = holdChunks(['a.bin', 'b.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  server.existing.add('/home/tester/zeta.txt');
  await openPanel(page);
  await choose(page, file('a.bin', KIB), file('b.bin', KIB), file('zeta.txt', KIB));
  await expect.poll(() => hold.held.size).toBe(2);
  await toLibrary(page);
  await Promise.all([hold.release('a.bin'), hold.release('b.bin')]);
  await expect(notice(page)).toContainText('2 個檔案上傳完成');
  await expect(notice(page)).toContainText('zeta.txt 同名檔案待確認');
  await expect(card(page, '主機甲')).toContainText('待確認 1');
  expect(actions(server, 'create').map(call => call[2])).toEqual([false, false, false]);
});

test('confirmations that would cancel uploads give the count; cancelling them keeps uploading', async ({ page }) => {
  const hold = holdChunks(['one.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  await openPanel(page);
  await choose(page, file('one.bin', KIB), file('two.bin', KIB));
  await expect.poll(() => hold.held.has('one.bin')).toBe(true);
  await expect.poll(() => actions(server, 'complete').length).toBe(1);
  const count = '有 1 個上傳尚未完成，會一併取消。';
  const untouched = async () => {
    await expect(dialog(page)).toBeHidden();
    expect(actions(server, 'abort')).toEqual([]);
  };
  const cancel = () => dialog(page).getByRole('button', { name: '取消' }).click();

  // eviction at the limit
  await connect(page, '主機乙');
  await connect(page, '未啟用');
  await page.getByRole('button', { name: '開啟連線庫' }).click();
  await page.getByRole('button', { name: '連線 其他主機', exact: true }).click();
  await expect(dialog(page)).toContainText('「主機甲」');
  await expect(dialog(page)).toContainText(count);
  await cancel();
  await untouched();

  // lowering the limit
  await keep(page, '切換即中斷');
  await expect(dialog(page)).toContainText(count);
  await cancel();
  await untouched();
  await more(page).click();
  await expect(page.getByRole('menuitemradio', { name: '保持最多 3 條' })).toHaveAttribute('aria-checked', 'true');
  await page.keyboard.press('Escape');
  expect(await page.evaluate(() => localStorage.getItem('cracamole.keepSessions'))).not.toBe('1');

  // confirming goes through: cancelled, with a toast naming the connection
  await keep(page, '切換即中斷');
  await dialog(page).getByRole('button', { name: '中斷並調整' }).click();
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1']]);
  await expect(notice(page)).toContainText('「主機甲」：有 1 個上傳尚未完成');
});

test('switch-disconnects mode asks with the count before switching or going back', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('cracamole.keepSessions', '1'));
  const hold = holdChunks(['one.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  await openPanel(page);
  await choose(page, file('one.bin', KIB));
  await expect.poll(() => hold.held.has('one.bin')).toBe(true);
  const count = '有 1 個上傳尚未完成，會一併取消。';
  for (const leave of [
    async () => {
      await page.getByRole('button', { name: '開啟連線庫' }).click();
      await page.getByRole('button', { name: '連線 主機乙', exact: true }).click();
    },
    () => toLibrary(page),
    () => page.evaluate(() => history.back()),
  ]) {
    await leave();
    await expect(dialog(page)).toContainText(count);
    await dialog(page).getByRole('button', { name: '取消' }).click();
    await expect(dialog(page)).toBeHidden();
    await expect(row(page, 'one.bin')).toContainText('上傳中');
    expect(actions(server, 'abort')).toEqual([]);
    const scrim = page.getByRole('button', { name: '關閉連線庫' });
    if (await scrim.isVisible()) await scrim.click();
  }
  await toLibrary(page);
  await dialog(page).getByRole('button', { name: '中斷並返回' }).click();
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1']]);
  await expect(card(page, '主機甲')).not.toContainText('上傳中');
});

test('disconnect, reconnect and logout cancel uploads and release them', async ({ page }) => {
  const hold = holdChunks(['one.bin', 'two.bin', 'three.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  await openPanel(page);
  await choose(page, file('one.bin', KIB));
  await expect.poll(() => hold.held.has('one.bin')).toBe(true);
  await page.getByRole('button', { name: '中斷連線' }).click();
  await expect(dialog(page)).toBeHidden(); // no extra confirmation
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1']]);
  await expect(notice(page)).toContainText('「主機甲」：有 1 個上傳尚未完成');
  await expect(notice(page)).not.toContainText('切換');

  await openPanel(page);
  await expect(panel(page).locator('#files-status')).toContainText('「主機甲」有 1 個上傳尚未完成');
  await expect(uploads(page)).toBeHidden();
  await choose(page, file('two.bin', KIB));
  await expect.poll(() => hold.held.has('two.bin')).toBe(true);
  // the tunnel of a hidden session drops: same end, one toast that names it
  await connect(page, '主機乙');
  server.tunnels.at(-2).end();
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1'], ['abort', 'u2']]);
  await expect(notice(page)).toContainText('「主機甲」：有 1 個上傳尚未完成');

  await choose(page, file('three.bin', KIB));
  await expect.poll(() => hold.held.has('three.bin')).toBe(true);
  await toLibrary(page);
  await more(page).click();
  await page.getByRole('menuitem', { name: '登出' }).click();
  await expect(page.locator('#login-view')).toBeVisible();
  await expect.poll(() => actions(server, 'abort').length).toBe(3);
  await expect(page.locator('#files-upload-list > li')).toHaveCount(0);
  await expect(page.locator('.card__uploads')).toHaveCount(0);
  expect(await unloadPrevented(page)).toBe(false);
});

test('an automatic reconnect after a suspended page cancels, and starts with nothing', async ({ page }) => {
  const hold = holdChunks(['one.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  await openPanel(page);
  await choose(page, file('one.bin', KIB), file('done.bin', KIB));
  await expect(row(page, 'done.bin')).toContainText('已完成');
  await page.evaluate(() => {
    document.dispatchEvent(new Event('freeze'));
    document.dispatchEvent(new Event('resume'));
  });
  server.tunnels[0].lose();
  await expect.poll(() => server.tunnels.length).toBe(2);
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1']]);
  await expect(panel(page).locator('#files-status')).toContainText('「主機甲」有 1 個上傳尚未完成');
  await expect(list(page)).toContainText('zeta.txt');
  await expect(uploads(page)).toBeHidden();
  await expect(page.locator('#files-upload-list > li')).toHaveCount(0);
});

test('a 401 from a background upload goes to the login screen', async ({ page }) => {
  const hold = holdChunks(['one.bin']);
  const server = await serve(page, { chunk: hold.chunk });
  await openPanel(page);
  await choose(page, file('one.bin', KIB));
  await expect.poll(() => hold.held.has('one.bin')).toBe(true);
  await connect(page, '主機乙');
  await hold.release('one.bin', { status: 401, json: { error: '請先登入。' } });
  await expect(page.locator('#login-view')).toBeVisible();
  await expect(page.locator('.card__uploads')).toHaveCount(0);
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1']]);
});

test('a closed tunnel aborts and clears; 401 returns to the login screen', async ({ page }) => {
  let expired = false;
  const server = await serve(page, {
    chunk: () => true,
    list: () => (expired ? { status: 401, json: { error: '請先登入。' } } : undefined),
  });
  await openPanel(page);
  await choose(page, file('one.bin', KIB));
  await expect.poll(() => actions(server, 'chunk').length).toBe(1);
  server.tunnels[0].end();
  await expect(panel(page)).toContainText('工作階段已結束');
  await expect(list(page).getByRole('listitem')).toHaveCount(0);
  await expect.poll(() => actions(server, 'abort')).toEqual([['abort', 'u1']]);
  await page.getByRole('button', { name: '重新連線' }).click();
  await expect(list(page)).toContainText('zeta.txt');
  expired = true;
  await panel(page).getByRole('button', { name: '重新整理' }).click();
  await expect(page.locator('#login-view')).toBeVisible();
});

test('keyboard: Escape closes and returns focus; keys in the panel do not reach the terminal', async ({ page }) => {
  const server = await serve(page);
  await openPanel(page);
  await expect(page.getByRole('button', { name: '關閉檔案面板' })).toBeFocused();
  await list(page).getByRole('button', { name: 'docs/' }).focus();
  await page.keyboard.press('Enter');
  await expect(list(page)).toContainText('inner.txt');
  // the focused button disappeared with the old listing; focus stays in the panel
  await expect(page.getByRole('button', { name: '關閉檔案面板' })).toBeFocused();
  expect(server.tunnels[0].input).toEqual([]);
  await page.keyboard.press('Escape');
  await expect(panel(page)).toBeHidden();
  await expect(more(page)).toBeFocused();
  await more(page).click();
  await page.getByRole('menuitemcheckbox', { name: '連線資訊' }).click();
  await more(page).click();
  await menuItem(page).click();
  await expect(page.getByRole('region', { name: '連線資訊' })).toBeHidden();
  await expect(panel(page)).toBeVisible();
});

test('drop uploads files', async ({ page }) => {
  const server = await serve(page);
  await openPanel(page);
  const transfer = await page.evaluateHandle(() => {
    const data = new DataTransfer();
    data.items.add(new File(['abc'], 'dropped.txt'));
    return data;
  });
  await panel(page).dispatchEvent('drop', { dataTransfer: transfer });
  await expect(uploads(page)).toContainText('dropped.txt');
  await expect(uploads(page)).toContainText('已完成');
  expect(actions(server, 'create')[0][1]).toBe('/home/tester/dropped.txt');
});

test('the editor offers the four settings for SSH, off by default, and saves them', async ({ page }) => {
  await serve(page);
  const saved = [];
  await page.route(ORIGIN + '/api/connections/*', async route => {
    saved.push(route.request().postDataJSON());
    await route.fulfill({ json: CONNECTIONS[2] });
  });
  await page.getByRole('button', { name: '未啟用 的更多動作', exact: true }).click();
  await page.getByRole('menuitem', { name: '編輯 未啟用', exact: true }).click();
  await page.getByText('SSH 檔案傳輸').click();
  const enable = page.getByRole('checkbox', { name: '啟用檔案傳輸' });
  await expect(enable).not.toBeChecked();
  await expect(page.getByLabel('起始目錄')).toHaveAccessibleDescription(/不是安全隔離.*遠端帳號/);
  await enable.check();
  await page.getByLabel('起始目錄').fill('/srv/data');
  await page.getByRole('checkbox', { name: '禁止上傳' }).check();
  await page.getByRole('button', { name: '儲存', exact: true }).click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].params).toMatchObject({
    'enable-sftp': 'true', 'sftp-root-directory': '/srv/data', 'sftp-disable-upload': 'true',
  });
  expect(saved[0].params).not.toHaveProperty('sftp-disable-download');
});

for (const scheme of ['dark', 'light']) {
  for (const [label, viewport] of [['desktop', { width: 1280, height: 900 }], ['360', { width: 360, height: 640 }]]) {
    test(`layout and axe: ${label} ${scheme}`, async ({ page }, info) => {
      await page.setViewportSize(viewport);
      await page.emulateMedia({ colorScheme: scheme });
      const server = await serve(page, { chunk: ({ offset }) => offset > 0 });
      server.existing.add('/home/tester/zeta.txt');
      await openPanel(page);
      await choose(page, file('a-rather-long-file-name-' + 'x'.repeat(60) + '.tar.gz', 600 * KIB), file('zeta.txt', KIB));
      await expect(uploads(page)).toContainText('要覆寫遠端的同名檔案嗎？');
      const box = await panel(page).boundingBox();
      const bar = await page.locator('#statusbar').boundingBox();
      expect(box.x).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width).toBeLessThanOrEqual(viewport.width);
      expect(box.y + box.height).toBeLessThanOrEqual(bar.y);
      for (const target of [page.locator('#files-panel'), page.locator('html')]) {
        expect(await target.evaluate(node => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(0);
      }
      const results = await new AxeBuilder({ page }).include('#files-panel')
        .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
      expect(results.violations.map(violation => violation.id)).toEqual([]);
      await page.screenshot({ path: info.outputPath(`files-${label}-${scheme}.png`) });
    });
  }
}

for (const scheme of ['dark', 'light']) {
  for (const [label, viewport] of [['desktop', { width: 1280, height: 900 }], ['360', { width: 360, height: 640 }]]) {
    test(`library upload status, layout and axe: ${label} ${scheme}`, async ({ page }, info) => {
      await page.setViewportSize(viewport);
      await page.emulateMedia({ colorScheme: scheme });
      const hold = holdChunks(['one.bin']);
      const server = await serve(page, { chunk: hold.chunk });
      server.existing.add('/home/tester/zeta.txt');
      await openPanel(page);
      await choose(page, file('zeta.txt', KIB), file('one.bin', KIB));
      await expect.poll(() => hold.held.has('one.bin')).toBe(true);
      await toLibrary(page);
      const host = card(page, '主機甲');
      await expect(host).toContainText('上傳中 1・待確認 1');
      const note = await host.locator('.card__uploads').boundingBox();
      const box = await host.boundingBox();
      expect(note.x + note.width).toBeLessThanOrEqual(box.x + box.width);
      // the status never squeezes a host name away
      for (const name of await page.getByText('主機甲', { exact: true }).all()) {
        if (await name.isVisible()) expect((await name.boundingBox()).width).toBeGreaterThan(40);
      }
      expect(await page.locator('html').evaluate(node => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(0);
      const results = await new AxeBuilder({ page }).include('#library')
        .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
      expect(results.violations.map(violation => violation.id)).toEqual([]);
      await page.screenshot({ path: info.outputPath(`library-uploads-${label}-${scheme}.png`) });
      await hold.release('one.bin');
      await expect(notice(page)).toContainText('one.bin 上傳完成');
      const toast = await notice(page).boundingBox();
      expect(toast.x).toBeGreaterThanOrEqual(0);
      expect(toast.x + toast.width).toBeLessThanOrEqual(viewport.width);
      await page.screenshot({ path: info.outputPath(`upload-toast-${label}-${scheme}.png`) });
    });
  }
}
