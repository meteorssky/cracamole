// Host information panel. Self-contained: the files under web/ are served by the test itself and
// the API and tunnel are mocked, so it needs neither cracamole-web nor an SSH host.
const { test, expect } = require('@playwright/test');
const AxeBuilder = require('@axe-core/playwright').default;
const fs = require('node:fs');
const path = require('node:path');

const WEB = path.resolve(__dirname, '../../web');
const ORIGIN = 'http://cracamole.test';
const TYPES = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html', '.png': 'image/png' };
const HOSTILE = '<img src=x onerror="window.__pwned=1">';
const GIB = 1024 ** 3;

const connection = (id, name, protocol, params = {}) => ({
  id, name, protocol, params: { hostname: id + '.test', username: 'tester', ...params }, configured_secrets: [],
});
const ENABLED = { 'enable-system-info': 'true' };
const CONNECTIONS = [
  connection('alpha', '主機甲', 'ssh', ENABLED),
  connection('beta', '主機乙', 'ssh', ENABLED),
  connection('plain', '未啟用', 'ssh'),
];
const PROTOCOLS = [{
  name: 'ssh', label: 'SSH', default_port: 22, identity: 'host-key',
  args: ['hostname', 'port', 'username', 'password', 'host-key', 'enable-system-info'],
}];

const snapshot = hostname => ({
  state: 'ok', hostname, os: 'Debian GNU/Linux 13', kernel: '6.12.0', arch: 'x86_64',
  uptimeSeconds: 90061, load: [0.5, 0.25, 0.1], cpuCount: 4, cpuPercent: null,
  memory: { totalBytes: 8 * GIB, usedBytes: 2 * GIB, availableBytes: 6 * GIB },
  swap: null, network: null,
  filesystems: [{ mount: '/', totalBytes: 100 * GIB, usedBytes: 40 * GIB, availableBytes: 55 * GIB }],
});

const instruction = (...elements) => elements.map(value => [...value].length + '.' + value).join(',') + ';';

// Returns one record per tunnel: { id, url, sent: ['1', '0'], push(message), end() }.
async function serve(page) {
  const tunnels = [];
  await page.route(ORIGIN + '/**', async route => {
    const url = new URL(route.request().url());
    const api = {
      '/api/session': { authenticated: true, webrtc: false },
      '/api/protocols': PROTOCOLS,
      '/api/connections': CONNECTIONS,
    }[url.pathname];
    if (api) return route.fulfill({ json: api });
    const file = url.pathname === '/' ? 'index.html' : url.pathname.replace(/^\/assets\//, '');
    const full = path.join(WEB, file);
    if (!full.startsWith(WEB) || !fs.existsSync(full)) return route.fulfill({ status: 404, body: '' });
    return route.fulfill({
      body: fs.readFileSync(full),
      headers: { 'content-type': (TYPES[path.extname(full)] || 'text/plain') + '; charset=utf-8' },
    });
  });
  await page.routeWebSocket(/\/api\/connections\/.+\/tunnel/, socket => {
    const url = new URL(socket.url());
    const tunnel = {
      id: url.pathname.split('/')[3],
      url,
      sent: [],
      push: message => socket.send(instruction('sysinfo',
        typeof message === 'string' ? message : JSON.stringify(message))),
      end: () => socket.close({ code: 1000 }),
    };
    tunnels.push(tunnel);
    socket.onMessage(message => {
      const sysinfo = /^7\.sysinfo,1\.([01]);$/.exec(message);
      if (sysinfo) tunnel.sent.push(sysinfo[1]);
      if (message.startsWith('0.,4.ping,')) socket.send(message);
    });
    socket.send(instruction('', 'uuid-' + tunnel.id));
    socket.send(instruction('size', '0', '640', '480'));
    socket.send(instruction('sync', '1'));
  });
  await page.goto(ORIGIN + '/');
  await expect(page.locator('#workspace')).toBeVisible();
  return tunnels;
}

const panel = page => page.getByRole('region', { name: '主機資訊' });
const menuItem = page => page.getByRole('menuitemcheckbox', { name: '主機資訊' });
const more = page => page.getByRole('button', { name: '更多', exact: true });

async function openLibrary(page) {
  const toggle = page.getByRole('button', { name: '開啟連線庫' });
  if (await toggle.isVisible()) await toggle.click();
}

async function connect(page, name) {
  await openLibrary(page);
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
}

async function togglePanel(page) {
  await more(page).click();
  await menuItem(page).click();
}

async function keepSessions(page) {
  await page.addInitScript(() => localStorage.setItem('cracamole.keepSessions', '3'));
}

test('a connection without the option has no entry and no sysinfo in the URL', async ({ page }) => {
  const tunnels = await serve(page);
  await connect(page, '未啟用');
  await more(page).click();
  await expect(page.getByRole('menuitemcheckbox', { name: '連線資訊' })).toBeVisible();
  await expect(menuItem(page)).toHaveCount(0);
  expect(tunnels[0].url.searchParams.has('sysinfo')).toBe(false);
});

test('opening sends 1, closing sends 0, and null is a dash', async ({ page }) => {
  const tunnels = await serve(page);
  await connect(page, '主機甲');
  const [tunnel] = tunnels;
  expect(tunnel.url.searchParams.get('sysinfo')).toBe('1');
  expect(tunnel.sent).toEqual([]);
  await togglePanel(page);
  await expect(panel(page)).toContainText('載入中…');
  await expect.poll(() => tunnel.sent).toEqual(['1']);
  tunnel.push(snapshot('web-01'));
  await expect(panel(page)).toContainText('web-01');
  await expect(panel(page)).toContainText('1 天 1 小時 1 分');
  const value = label => panel(page).locator('.sysinfo__row')
    .filter({ has: page.getByText(label, { exact: true }) }).locator('.sysinfo__value');
  await expect(value('CPU')).toHaveText('—');
  await expect(value('Swap')).toHaveText('—');
  await expect(panel(page).getByRole('meter', { name: '記憶體使用率' })).toHaveAttribute('aria-valuenow', '25.0');
  await expect(panel(page).getByRole('meter', { name: 'CPU 使用率' })).toHaveCount(0);
  tunnel.push({ ...snapshot('web-01'), cpuPercent: 12.5,
    network: [{ name: 'eth0', rxBytesPerSecond: 2048, txBytesPerSecond: 0 }] });
  await expect(panel(page).getByRole('meter', { name: 'CPU 使用率' })).toHaveAttribute('aria-valuenow', '12.5');
  await expect(value('eth0')).toContainText('下行 2.0 KB/s');
  await page.getByRole('button', { name: '關閉主機資訊' }).click();
  await expect(panel(page)).toBeHidden();
  await expect.poll(() => tunnel.sent).toEqual(['1', '0']);
  await togglePanel(page);
  await expect(panel(page)).toContainText('載入中…');
  await expect.poll(() => tunnel.sent).toEqual(['1', '0', '1']);
});

test('unavailable reasons and malformed data keep the session alive', async ({ page }) => {
  const tunnels = await serve(page);
  await connect(page, '主機甲');
  await togglePanel(page);
  const [tunnel] = tunnels;
  for (const [reason, text] of [['unsupported', '不是 Linux'], ['refused', '伺服器拒絕'],
    ['timeout', '查詢逾時'], ['failed', '無法取得主機資訊']]) {
    tunnel.push({ state: 'unavailable', reason });
    await expect(panel(page).getByRole('status')).toContainText(text);
  }
  tunnel.push(snapshot('web-01'));
  await expect(panel(page)).toContainText('web-01');
  tunnel.push('{not json');
  await expect(panel(page).getByRole('status')).toContainText('無法取得主機資訊');
  await expect(panel(page)).not.toContainText('web-01');
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
});

test('remote strings are shown as text only', async ({ page }) => {
  const tunnels = await serve(page);
  await connect(page, '主機甲');
  await togglePanel(page);
  tunnels[0].push({ ...snapshot(HOSTILE), os: HOSTILE,
    network: [{ name: HOSTILE, rxBytesPerSecond: 1, txBytesPerSecond: 1 }],
    filesystems: [{ mount: HOSTILE, totalBytes: 2, usedBytes: 1, availableBytes: 1 }] });
  await expect(panel(page)).toContainText(HOSTILE);
  await expect(panel(page).locator('img')).toHaveCount(0);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
});

test('only the session on screen samples and old data never shows', async ({ page }) => {
  await keepSessions(page);
  const tunnels = await serve(page);
  await connect(page, '主機甲');
  await togglePanel(page);
  tunnels[0].push(snapshot('host-alpha'));
  await expect(panel(page)).toContainText('host-alpha');
  await connect(page, '主機乙');
  await expect.poll(() => tunnels[0].sent).toEqual(['1', '0']);
  await expect.poll(() => tunnels[1].sent).toEqual(['1']);
  await expect(panel(page)).toContainText('載入中…');
  tunnels[0].push(snapshot('late-alpha'));
  tunnels[1].push(snapshot('host-beta'));
  await expect(panel(page)).toContainText('host-beta');
  await expect(panel(page)).not.toContainText('alpha');
  await openLibrary(page);
  await page.getByRole('button', { name: '連線 主機甲', exact: true }).click();
  await expect.poll(() => tunnels[1].sent).toEqual(['1', '0']);
  await expect.poll(() => tunnels[0].sent).toEqual(['1', '0', '1']);
  await expect(panel(page)).not.toContainText('host-beta');
  // a session without the option closes the panel
  await connect(page, '未啟用');
  await expect(panel(page)).toBeHidden();
  await expect.poll(() => tunnels[0].sent).toEqual(['1', '0', '1', '0']);
});

test('reconnecting with the panel open samples again; leaving closes it', async ({ page }) => {
  const tunnels = await serve(page);
  await connect(page, '主機甲');
  await togglePanel(page);
  tunnels[0].push(snapshot('web-01'));
  await expect(panel(page)).toContainText('web-01');
  tunnels[0].end();
  await expect(panel(page)).toContainText('工作階段已結束');
  await expect(panel(page)).not.toContainText('web-01');
  await page.getByRole('button', { name: '重新連線' }).click();
  await expect.poll(() => tunnels[1]?.sent).toEqual(['1']);
  await expect(panel(page)).toContainText('載入中…');
  await page.getByRole('button', { name: '中斷連線' }).click();
  await expect(panel(page)).toBeHidden();
  await expect.poll(() => tunnels[1].sent).toEqual(['1', '0']);
});

test('Escape closes and restores focus; the two panels are exclusive', async ({ page }) => {
  const tunnels = await serve(page);
  await connect(page, '主機甲');
  await togglePanel(page);
  await expect(page.getByRole('button', { name: '關閉主機資訊' })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(panel(page)).toBeHidden();
  await expect(more(page)).toBeFocused();
  await expect.poll(() => tunnels[0].sent).toEqual(['1', '0']);

  const stats = page.getByRole('region', { name: '連線資訊' });
  await togglePanel(page);
  await more(page).click();
  await page.getByRole('menuitemcheckbox', { name: '連線資訊' }).click();
  await expect(stats).toBeVisible();
  await expect(panel(page)).toBeHidden();
  await expect.poll(() => tunnels[0].sent).toEqual(['1', '0', '1', '0']);
  await togglePanel(page);
  await expect(panel(page)).toBeVisible();
  await expect(stats).toBeHidden();
});

for (const scheme of ['dark', 'light']) {
  for (const [label, viewport] of [['desktop', { width: 1280, height: 900 }], ['360', { width: 360, height: 640 }]]) {
    test(`layout and axe: ${label} ${scheme}`, async ({ page }, info) => {
      await page.setViewportSize(viewport);
      await page.emulateMedia({ colorScheme: scheme });
      const tunnels = await serve(page);
      await connect(page, '主機甲');
      await togglePanel(page);
      tunnels[0].push({ ...snapshot('web-01.example.internal'), cpuPercent: 37.5,
        os: 'Debian GNU/Linux 13 (trixie) with a rather long pretty name',
        swap: { totalBytes: 2 * GIB, usedBytes: GIB / 2 },
        network: [{ name: 'enp0s31f6', rxBytesPerSecond: 1234567, txBytesPerSecond: 4321 }],
        filesystems: [...snapshot('x').filesystems, { mount: '/var/lib/a-very-long-mount-point-name/' + 'x'.repeat(60),
          totalBytes: 500 * GIB, usedBytes: 450 * GIB, availableBytes: 25 * GIB }] });
      await expect(panel(page)).toContainText('web-01');
      const box = await panel(page).boundingBox();
      const bar = await page.locator('#statusbar').boundingBox();
      expect(box.x).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width).toBeLessThanOrEqual(viewport.width);
      expect(box.y + box.height).toBeLessThanOrEqual(bar.y);
      for (const target of [page.locator('#sysinfo-panel'), page.locator('html')]) {
        expect(await target.evaluate(node => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(0);
      }
      const results = await new AxeBuilder({ page }).include('#sysinfo-panel')
        .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
      expect(results.violations.map(violation => violation.id)).toEqual([]);
      await page.screenshot({ path: info.outputPath(`sysinfo-${label}-${scheme}.png`) });
    });
  }
}

test('helper keys and the collapsed toolbar pill stay uncovered', async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 560 });
  const tunnels = await serve(page);
  await connect(page, '主機甲');
  await more(page).click();
  await page.getByRole('menuitemcheckbox', { name: '輔助鍵' }).click();
  await togglePanel(page);
  tunnels[0].push({ ...snapshot('web-01'), filesystems: Array(20).fill(snapshot('x').filesystems[0]) });
  await expect(panel(page)).toContainText('web-01');
  const bottom = box => box.y + box.height;
  const keys = await page.getByRole('toolbar', { name: '輔助按鍵' }).boundingBox();
  expect(bottom(await panel(page).boundingBox())).toBeLessThanOrEqual(keys.y);
  await more(page).click();
  await page.getByRole('menuitem', { name: '最大畫面' }).click();
  const pill = await page.getByRole('button', { name: '展開選單' }).boundingBox();
  expect((await panel(page).boundingBox()).y).toBeGreaterThanOrEqual(bottom(pill));
});

test('the connection option is off by default and survives editing', async ({ page }) => {
  await serve(page);
  const saved = [];
  await page.route(ORIGIN + '/api/connections/*', async route => {
    saved.push(route.request().postDataJSON());
    await route.fulfill({ json: CONNECTIONS[0] });
  });
  const edit = async name => {
    await openLibrary(page);
    await page.getByRole('button', { name: `${name} 的更多動作`, exact: true }).click();
    await page.getByRole('menuitem', { name: `編輯 ${name}`, exact: true }).click();
    await page.getByText('SSH 連線選項').click();
  };
  const box = page.getByRole('checkbox', { name: '顯示主機資訊（僅 Linux）' });
  const save = page.getByRole('button', { name: '儲存', exact: true });
  await edit('未啟用');
  // a section opened because it has values would be closed by the click above
  if (!await box.isVisible()) await page.getByText('SSH 連線選項').click();
  await expect(box).not.toBeChecked();
  await expect(box).toHaveAccessibleDescription(/唯讀查詢.*強制指令/);
  await save.click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].params).not.toHaveProperty('enable-system-info');
  await edit('主機甲');
  if (!await box.isVisible()) await page.getByText('SSH 連線選項').click();
  await expect(box).toBeChecked();
  await save.click();
  await expect.poll(() => saved.length).toBe(2);
  expect(saved[1].params['enable-system-info']).toBe('true');
});
