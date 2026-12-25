// SFTP 檔案交換的真實端對端：實際的 cracamole-web、SSH fixture 與 OpenSSH sftp-server。
// 由 crates/cracamole-web/tests/browser_files.rs 啟動；缺少它提供的環境變數時整檔略過。
const { test, expect } = require('@playwright/test');
const { execFile } = require('node:child_process');
const { createHash, randomFillSync } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { promisify } = require('node:util');
const { login, ready, visibleInk, menuClick } = require('./helpers');

const env = process.env;
test.skip(!env.CRACAMOLE_FILES_SSH_PORT, '需由 Rust browser_files 測試啟動 fixture');

const MIB = 1024 * 1024;
const REMOTE = env.CRACAMOLE_FILES_REMOTE_DIR;
const BIG = Number(env.CRACAMOLE_FILES_BIG_BYTES || 0);
const HOST = 'SFTP 主機';
const SECOND = 'SFTP 第二台';
const PLAIN = '未啟用檔案';

let local; // 本機暫存目錄，跑完刪除

test.beforeAll(() => { local = fs.mkdtempSync(path.join(os.tmpdir(), 'cracamole-files-e2e-')); });
test.afterAll(() => { fs.rmSync(local, { recursive: true, force: true }); });

function makeFile(name, size) {
  const file = path.join(local, name);
  const fd = fs.openSync(file, 'w');
  const block = Buffer.alloc(8 * MIB);
  for (let left = size; left > 0; left -= block.length) {
    randomFillSync(block);
    fs.writeSync(fd, block, 0, Math.min(left, block.length));
  }
  fs.closeSync(fd);
  return file;
}

async function sha256(file) {
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(file, { highWaterMark: 4 * MIB })) hash.update(chunk);
  return hash.digest('hex');
}

const leftovers = () => fs.readdirSync(REMOTE).filter(name => name.startsWith('.cracamole-'));

async function setup(page, request) {
  await ready(request);
  await login(page, { fresh: true });
  const headers = { Origin: new URL(page.url()).origin };
  const existing = await (await page.request.get('api/connections')).json();
  for (const [name, extra] of [[HOST, { 'enable-sftp': 'true' }], [PLAIN, {}], [SECOND, { 'enable-sftp': 'true' }]]) {
    if (existing.some(connection => connection.name === name)) continue;
    const created = await page.request.post('api/connections', {
      headers,
      data: {
        name, protocol: 'ssh', params: {
          hostname: '127.0.0.1', port: env.CRACAMOLE_FILES_SSH_PORT, username: 'alice', password: 'secret',
          'host-key': env.CRACAMOLE_FILES_SSH_KEY, ...extra,
        },
      },
    });
    expect(created.status()).toBe(201);
  }
  await page.reload();
}

async function connect(page, name) {
  await page.getByRole('button', { name: '連線 ' + name, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
}

const panel = page => page.locator('#files-panel');
const uploadRow = (page, name) => panel(page).locator('.files__upload', { hasText: name });

// 回傳這次清單請求使用的 sid。
async function openPanel(page) {
  const listed = page.waitForRequest(req => req.url().endsWith('/files/list'));
  await menuClick(page, '#toggle-files');
  const sid = decodeURIComponent(/sessions\/([^/]+)\/files/.exec((await listed).url())[1]);
  await expect(panel(page).locator('#files-upload')).toBeVisible();
  return sid;
}

// 只看終端機左上角：檔案面板浮在右側，它的變化不能算作遠端回應。
async function echoes(page) {
  const box = await page.locator('#terminal').boundingBox();
  const clip = { x: box.x, y: box.y, width: Math.min(420, box.width / 2), height: 160 };
  await page.locator('#terminal').click({ position: { x: 30, y: 30 } });
  const before = await visibleInk(page, clip);
  const started = Date.now();
  await page.keyboard.type('MMMMMMMMMMMM');
  await expect.poll(() => visibleInk(page, clip), { timeout: 10000, intervals: [50] }).toBeGreaterThan(before + 150);
  return Date.now() - started;
}

const slowChunks = (page, ms) => page.route('**/files/uploads/*/chunk', async route => {
  await new Promise(resolve => setTimeout(resolve, ms));
  await route.continue().catch(() => {}); // 上傳可能已取消
});

// 開始一個緩慢的上傳，直到遠端出現暫存檔。
async function startSlowUpload(page) {
  await slowChunks(page, 400);
  const file = makeFile('e2e-upload-abandoned.bin', 24 * MIB);
  const sent = page.waitForResponse(res => res.url().endsWith('/chunk') && res.status() === 200);
  await page.locator('#files-input').setInputFiles(file);
  await sent;
  await expect.poll(() => leftovers().filter(name => name.endsWith('.part')).length).toBe(1);
}

async function expectCleanRemote() {
  await expect.poll(leftovers, { timeout: 15000 }).toEqual([]);
  expect(fs.existsSync(path.join(REMOTE, 'e2e-upload-abandoned.bin'))).toBe(false);
}

async function download(page, name) {
  const started = page.waitForEvent('download', { timeout: 0 });
  await panel(page).getByRole('button', { name: '下載 ' + name, exact: true }).click();
  return started;
}

test('list, upload, download and terminal input during a transfer @daily', async ({ page, request }) => {
  const remote = makeFile('seed', 3 * MIB + 17);
  fs.copyFileSync(remote, path.join(REMOTE, 'e2e-download.bin'));
  fs.mkdirSync(path.join(REMOTE, 'e2e-upload-folder'));
  await setup(page, request);

  // 未啟用的連線沒有入口，API 也不提供。
  const listed = [];
  page.on('request', req => { if (req.url().includes('/files/')) listed.push(req.url()); });
  let tunnelId = '';
  page.on('websocket', socket => socket.on('framereceived', ({ payload }) => {
    const match = /^0\.,\d+\.(\$[^;]+);/.exec(String(payload));
    if (match) tunnelId = match[1];
  }));
  await connect(page, PLAIN);
  await page.locator('#toolbar-more').click();
  await expect(page.locator('#toggle-stats')).toBeVisible();
  await expect(page.locator('#toggle-files')).toBeHidden();
  await page.keyboard.press('Escape');
  await expect.poll(() => tunnelId).not.toBe('');
  const refused = await page.request.post('api/sessions/' + encodeURIComponent(tunnelId) + '/files/list', {
    headers: { Origin: new URL(page.url()).origin }, data: { path: null },
  });
  expect(refused.status()).toBe(503);
  expect(listed).toEqual([]);
  await page.locator('#disconnect').click();

  await connect(page, HOST);
  await openPanel(page);
  await expect(panel(page).locator('.files__entry', { hasText: 'e2e-download.bin' })).toBeVisible();
  await expect(panel(page).getByRole('button', { name: 'e2e-upload-folder/' })).toBeVisible();

  const got = await download(page, 'e2e-download.bin');
  expect(await sha256(await got.path())).toBe(await sha256(remote));

  // 上傳放慢，傳輸中終端機仍可輸入並看到回應。
  await slowChunks(page, 400);
  const upload = makeFile('e2e-upload.bin', 12 * MIB + 5);
  await page.locator('#files-input').setInputFiles(upload);
  await expect(uploadRow(page, 'e2e-upload.bin')).toContainText('上傳中');
  const elapsed = await echoes(page);
  await expect(uploadRow(page, 'e2e-upload.bin')).toContainText('上傳中');
  console.log(`echo during upload: ${elapsed} ms`);
  await expect(uploadRow(page, 'e2e-upload.bin')).toContainText('已完成', { timeout: 60000 });
  expect(await sha256(path.join(REMOTE, 'e2e-upload.bin'))).toBe(await sha256(upload));
  await expect(panel(page).locator('.files__entry', { hasText: 'e2e-upload.bin' })).toBeVisible();
  await page.unroute('**/files/uploads/*/chunk');

  // 同名檔案先詢問；同名資料夾直接失敗，不詢問覆寫。
  await page.locator('#files-input').setInputFiles(upload);
  await expect(panel(page).getByRole('button', { name: '覆寫 e2e-upload.bin' })).toBeVisible();
  await panel(page).getByRole('button', { name: '略過 e2e-upload.bin' }).click();
  await page.locator('#files-input').setInputFiles({
    name: 'e2e-upload-folder', mimeType: 'application/octet-stream', buffer: Buffer.from('x'),
  });
  await expect(uploadRow(page, 'e2e-upload-folder')).toContainText('同名的資料夾已存在，無法覆寫');
  await expect(panel(page).getByRole('button', { name: '覆寫 e2e-upload-folder' })).toBeHidden();
  expect(leftovers()).toEqual([]);
});

test('closing the session mid-upload leaves no temporary file; a new session uses a new id @daily', async ({ page, request }) => {
  await setup(page, request);
  await connect(page, HOST);
  const first = await openPanel(page);
  await startSlowUpload(page);
  await page.locator('#disconnect').click();
  await expect(page.locator('#toast')).toContainText('1 個上傳尚未完成');
  await expectCleanRemote();
  await page.unroute('**/files/uploads/*/chunk');

  await connect(page, HOST);
  const second = await openPanel(page);
  expect(second).not.toBe(first);
  // 面板說明上一個工作階段的上傳已取消，且沒有殘留的上傳列。
  await expect(panel(page).locator('#files-status'))
    .toContainText('「' + HOST + '」有 1 個上傳尚未完成，已因工作階段中斷、結束或重新連線而取消');
  await expect(panel(page).locator('.files__upload')).toHaveCount(0);
  const stale = await page.request.post('api/sessions/' + encodeURIComponent(first) + '/files/list', {
    headers: { Origin: new URL(page.url()).origin }, data: { path: null },
  });
  expect(stale.status()).toBe(404);
});

test('logging out mid-upload leaves no temporary file @daily', async ({ page, request }) => {
  await setup(page, request);
  await connect(page, HOST);
  await openPanel(page);
  await startSlowUpload(page);
  await menuClick(page, '#logout');
  await expect(page.locator('#login-view')).toBeVisible();
  await expectCleanRemote();
});

test('an upload goes on while another connection is used, and is complete on return @daily', async ({ page, request }) => {
  await setup(page, request);
  await connect(page, HOST);
  const first = await openPanel(page);
  await slowChunks(page, 400);
  const upload = makeFile('e2e-upload-background.bin', 12 * MIB + 9);
  await page.locator('#files-input').setInputFiles(upload);
  await expect(uploadRow(page, 'e2e-upload-background.bin')).toContainText('上傳中');
  await expect.poll(() => leftovers().filter(name => name.endsWith('.part')).length).toBe(1);

  await page.locator('#toggle-library').click();
  await connect(page, PLAIN);
  await expect(panel(page)).toBeHidden();
  console.log(`echo while uploading in the background: ${await echoes(page)} ms`);
  expect(fs.existsSync(path.join(REMOTE, 'e2e-upload-background.bin'))).toBe(false); // still going
  await expect(page.locator('#toast'))
    .toContainText('「' + HOST + '」：e2e-upload-background.bin 上傳完成', { timeout: 60000 });
  expect(await sha256(path.join(REMOTE, 'e2e-upload-background.bin'))).toBe(await sha256(upload));
  expect(leftovers()).toEqual([]);

  await page.locator('#toggle-library').click();
  await page.getByRole('button', { name: '連線 ' + HOST, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await expect(panel(page)).toBeVisible();
  await expect(uploadRow(page, 'e2e-upload-background.bin')).toContainText('已完成');
  await expect(panel(page).locator('.files__entry', { hasText: 'e2e-upload-background.bin' })).toBeVisible();
  const listed = page.waitForRequest(req => req.url().endsWith('/files/list'));
  await panel(page).getByRole('button', { name: '重新整理' }).click();
  expect((await listed).url()).toContain(encodeURIComponent(first)); // the same session, not a new one
});

test('an upload refused by a proxy is reported to the server log @daily', async ({ page, request }) => {
  await setup(page, request);
  await connect(page, HOST);
  await openPanel(page);
  // 中間設備自己的錯誤頁：請求到不了本服務。
  await page.route('**/files/uploads/*/chunk', route => route.fulfill({
    status: 413, contentType: 'text/html', body: '<html><body>413 Request Entity Too Large</body></html>',
  }));
  const upload = makeFile('e2e-upload-proxy.bin', 3 * MIB);
  await page.locator('#files-input').setInputFiles(upload);
  await expect(uploadRow(page, 'e2e-upload-proxy.bin')).toContainText('公司網路或代理伺服器阻擋');
  await expectCleanRemote();
  await expect.poll(async () => {
    const entries = await (await page.request.get('api/logs')).json();
    return JSON.stringify(entries);
  }).toContain('browser upload report: upload-failed stage=chunk status=413 source=other');
});

const execute = promisify(execFile);

// cracamole-web 行程的記憶體（bytes）。
async function memory() {
  const pid = Number(env.CRACAMOLE_FILES_WEB_PID);
  if (process.platform === 'win32') {
    const { stdout } = await execute('powershell.exe', ['-NoProfile', '-Command',
      `$p = Get-Process -Id ${pid}; "$($p.WorkingSet64) $($p.PrivateMemorySize64) $($p.PeakWorkingSet64)"`]);
    const [resident, committed, peak] = stdout.trim().split(' ').map(Number);
    return { resident, committed, peak };
  }
  const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
  const kib = key => Number(new RegExp(key + ':\\s+(\\d+)').exec(status)[1]) * 1024;
  return { resident: kib('VmRSS'), committed: kib('VmData'), peak: kib('VmHWM') };
}

async function sampled(work) {
  const highest = { resident: 0, committed: 0, peak: 0, samples: 0 };
  let running = true;
  const sampler = (async () => {
    while (running) {
      const now = await memory();
      for (const key of ['resident', 'committed', 'peak']) highest[key] = Math.max(highest[key], now[key]);
      highest.samples += 1;
      await new Promise(resolve => setTimeout(resolve, 500));
    }
  })();
  const started = Date.now();
  try {
    await work();
  } finally {
    running = false;
    await sampler;
  }
  highest.seconds = (Date.now() - started) / 1000;
  return highest;
}

const inMiB = sample => `resident ${(sample.resident / MIB).toFixed(1)} MiB, committed `
  + `${(sample.committed / MIB).toFixed(1)} MiB, peak ${(sample.peak / MIB).toFixed(1)} MiB`;

test('1 GiB upload and download with bounded server memory @big', async ({ page, request }) => {
  test.skip(!BIG, '僅由 gib_ 測試啟用');
  test.setTimeout(1400000);
  await setup(page, request);
  await connect(page, HOST);
  await openPanel(page);
  const file = makeFile('e2e-upload-big.bin', BIG);
  const expected = await sha256(file);
  const before = await memory();
  console.log('before: ' + inMiB(before));

  const uploading = await sampled(async () => {
    await page.locator('#files-input').setInputFiles(file);
    await expect(uploadRow(page, 'e2e-upload-big.bin')).toContainText('上傳中');
    console.log(`echo during upload: ${await echoes(page)} ms`);
    await expect(uploadRow(page, 'e2e-upload-big.bin')).toContainText('已完成', { timeout: 900000 });
  });
  console.log(`upload ${uploading.seconds}s (${uploading.samples} samples): ${inMiB(uploading)}`);
  expect(await sha256(path.join(REMOTE, 'e2e-upload-big.bin'))).toBe(expected);
  expect(leftovers()).toEqual([]);
  fs.rmSync(file); // 遠端那份留作下載來源

  const downloading = await sampled(async () => {
    const got = await download(page, 'e2e-upload-big.bin');
    console.log(`echo during download: ${await echoes(page)} ms`);
    const saved = await got.path();
    expect(fs.statSync(saved).size).toBe(BIG);
    expect(await sha256(saved)).toBe(expected);
    await got.delete();
  });
  console.log(`download ${downloading.seconds}s (${downloading.samples} samples): ${inMiB(downloading)}`);
  console.log(`sha256 ${expected}`);
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  for (const during of [uploading, downloading]) {
    expect(during.resident - before.resident).toBeLessThan(200 * MIB);
    expect(during.committed - before.committed).toBeLessThan(200 * MIB);
  }
});
