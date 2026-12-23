// 多工作階段分頁。不需要後端：以路由攔截提供 web/ 靜態檔與 API，
// WebSocket 端只模擬 Guacamole 協定的握手與斷線，前端（含 vendor 函式庫）是真的。
const { test, expect } = require('@playwright/test');
const AxeBuilder = require('@axe-core/playwright').default;
const fs = require('node:fs');
const path = require('node:path');

const ORIGIN = 'http://cracamole.test';
const WEB = path.resolve(__dirname, '../../web');
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.png': 'image/png' };

const instruction = (...parts) => parts.map(part => `${String(part).length}.${part}`).join(',') + ';';

// hold：這些 id 的握手先不完成，由測試呼叫 remote.connect()。
async function mockApp(page, hold = []) {
  const connections = [
    { id: 'alpha', name: '甲主機', protocol: 'ssh' },
    { id: 'beta', name: '乙主機', protocol: 'rdp' },
    { id: 'gamma', name: '丙主機', protocol: 'telnet' },
  ].map(item => ({ ...item, params: { hostname: item.id + '.test' }, configured_secrets: [] }));
  const remotes = {}; // id -> 每次建立 WebSocket 的紀錄

  await page.route(ORIGIN + '/**', async route => {
    const url = new URL(route.request().url());
    if (url.pathname.startsWith('/api/')) {
      if (url.pathname === '/api/protocols') {
        return route.fulfill({ json: ['ssh', 'rdp', 'telnet'].map(name => ({
          name, label: name === 'telnet' ? 'Telnet' : name.toUpperCase(), default_port: 22, params: [], identity: null,
        })) });
      }
      if (url.pathname === '/api/connections') return route.fulfill({ json: connections });
      const id = url.pathname.split('/')[3];
      if (route.request().method() === 'DELETE' && id) {
        connections.splice(connections.findIndex(item => item.id === id), 1);
        return route.fulfill({ status: 204 });
      }
      return route.fulfill({ json: {} });
    }
    const relative = url.pathname === '/' ? 'index.html' : url.pathname.replace('/assets/', '');
    const file = path.join(WEB, relative);
    if (!fs.existsSync(file)) return route.fulfill({ status: 404 });
    return route.fulfill({ body: fs.readFileSync(file), contentType: TYPES[path.extname(file)] });
  });

  await page.routeWebSocket(/\/api\/connections\/[^/]+\/tunnel/, socket => {
    const url = new URL(socket.url());
    const id = url.pathname.split('/')[3];
    const remote = {
      sent: [],
      closed: false,
      width: Number(new URLSearchParams(url.search.slice(1)).get('width')),
      connect: () => socket.send(instruction('sync', 1)),
      drop: () => socket.close({ code: 1000 }),
      sizes: () => [...remote.sent.join('').matchAll(/4\.size,\d+\.(\d+),\d+\.(\d+);/g)]
        .map(match => [Number(match[1]), Number(match[2])]),
      keys: () => remote.sent.join('').split('3.key,').length - 1,
    };
    (remotes[id] ||= []).push(remote);
    let timer;
    socket.onMessage(message => remote.sent.push(String(message)));
    socket.onClose(() => { remote.closed = true; clearInterval(timer); });
    socket.send(instruction('', 'uuid-' + id));
    timer = setInterval(() => {
      try { socket.send(instruction('nop')); } catch { clearInterval(timer); }
    }, 500);
    if (!hold.includes(id)) remote.connect();
  });

  await page.goto(ORIGIN + '/');
  await expect(page.locator('#workspace')).toBeVisible();
  return remotes;
}

const openLibrary = async page => {
  const library = page.locator('#library');
  if (!(await library.isVisible())) await page.locator('#toggle-library').click();
};
const connect = async (page, name) => {
  await openLibrary(page);
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
};
const tab = (page, name) => page.getByRole('tab', { name: new RegExp('^' + name) });
const closeButton = (page, name) => page.getByRole('button', { name: `關閉 ${name}`, exact: true });
const card = (page, name) => page.getByRole('article').filter({
  has: page.getByRole('button', { name: `連線 ${name}`, exact: true }),
});
const status = page => page.locator('#terminal-status');
// 抽屜浮在分頁列上方，操作分頁前先收起。
const closeLibrary = page => page.getByRole('button', { name: '收合選單' }).click();

test.beforeEach(async ({ page }) => {
  page.on('pageerror', error => { throw error; });
});

test('tabs: several hosts stay connected and switching restores each view', async ({ page }) => {
  const remotes = await mockApp(page);
  await expect(page.locator('#session-tabs')).toBeHidden();
  await connect(page, '甲主機');
  await expect(status(page)).toHaveText('已連線');
  await expect(page.locator('#send-cad')).toBeHidden();
  await page.getByRole('button', { name: '剪貼簿', exact: true }).click();
  await page.locator('#clipboard-text').fill('甲的內容');

  await connect(page, '乙主機');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(status(page)).toHaveText('已連線');
  await expect(page.getByRole('tab')).toHaveCount(2);
  await expect(tab(page, '乙主機')).toHaveAttribute('aria-selected', 'true');
  await expect(page.locator('#send-cad')).toBeVisible();
  await expect(page.locator('#clipboard-text')).toHaveValue('');
  expect(remotes.alpha[0].closed).toBe(false);
  await openLibrary(page);
  await expect(page.locator('.conn-group__title').first()).toContainText('2 已連線');
  await expect(card(page, '乙主機')).toHaveAttribute('data-active', 'true');
  await expect(card(page, '甲主機')).toContainText('已連線');
  await closeLibrary(page);

  // 隱藏中的畫面不送尺寸；重新顯示時送目前的尺寸。
  await page.setViewportSize({ width: 1000, height: 700 });
  await expect.poll(() => remotes.beta[0].sizes().at(-1)?.[0]).toBe(1000);
  expect(remotes.alpha[0].sizes().every(([width, height]) => width > 1 && height > 1)).toBe(true);
  await tab(page, '甲主機').click();
  await expect.poll(() => remotes.alpha[0].sizes().at(-1)?.[0]).toBe(1000);
  await expect(page.locator('#terminal-name')).toHaveText('甲主機');
  await page.getByRole('button', { name: '剪貼簿', exact: true }).click();
  await expect(page.locator('#clipboard-text')).toHaveValue('甲的內容');

  // 鍵盤輸入只到目前的分頁。
  await page.locator('#terminal').click({ position: { x: 40, y: 40 } });
  const before = [remotes.alpha[0].keys(), remotes.beta[0].keys()];
  await page.keyboard.type('ab');
  await expect.poll(() => remotes.alpha[0].keys()).toBe(before[0] + 4);
  expect(remotes.beta[0].keys()).toBe(before[1]);

  // 方向鍵移動、Enter 啟用。
  await tab(page, '甲主機').focus();
  await page.keyboard.press('ArrowRight');
  await expect(tab(page, '乙主機')).toBeFocused();
  await expect(tab(page, '甲主機')).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('Enter');
  await expect(tab(page, '乙主機')).toHaveAttribute('aria-selected', 'true');
  await expect(page.getByRole('textbox', { name: '遠端文字輸入' })).toBeFocused();

  // 再點同一台只切換，不重新連線。
  await connect(page, '甲主機');
  await expect(tab(page, '甲主機')).toHaveAttribute('aria-selected', 'true');
  expect(remotes.alpha).toHaveLength(1);
});

test('tabs: background events never take over the foreground', async ({ page }) => {
  const remotes = await mockApp(page, ['alpha']);
  await connect(page, '甲主機');
  await expect(page.locator('#overlay')).toContainText('正在連線到 甲主機');
  await expect.poll(() => remotes.alpha?.length).toBe(1);
  await connect(page, '乙主機');
  await expect(status(page)).toHaveText('已連線');
  const input = page.locator('.terminal-pane:not([hidden]) textarea');
  await expect(input).toBeFocused();

  remotes.alpha[0].connect();
  await expect(tab(page, '甲主機').locator('.dot')).toHaveAttribute('data-state', 'connected');
  await expect(input).toBeFocused();
  await expect(tab(page, '乙主機')).toHaveAttribute('aria-selected', 'true');

  await remotes.alpha[0].drop();
  await expect(tab(page, '甲主機').locator('.dot')).toHaveAttribute('data-state', 'closed');
  await expect(page.locator('#overlay')).toBeHidden();
  await expect(status(page)).toHaveText('已連線');
  await expect(input).toBeFocused();

  await tab(page, '甲主機').click();
  await expect(page.locator('#overlay-title')).toHaveText('連線已結束');
  await expect(status(page)).toHaveText('連線已結束');
  await tab(page, '乙主機').click();
  await expect(page.locator('#overlay')).toBeHidden();

  // 已結束的分頁再點一次主機：原位重建。
  await connect(page, '甲主機');
  await expect.poll(() => remotes.alpha.length).toBe(2);
  await expect(page.getByRole('tab')).toHaveCount(2);
  await expect(page.getByRole('tab').first()).toHaveAccessibleName(/^甲主機/);
});

test('tabs: closing, returning to the library and deleting', async ({ page }) => {
  const remotes = await mockApp(page);
  for (const name of ['甲主機', '乙主機', '丙主機']) {
    await connect(page, name);
    await expect(status(page)).toHaveText('已連線');
  }

  // 返回選單與上一頁都不中斷。
  await page.getByRole('button', { name: '← 返回選單', exact: true }).click();
  await expect(page.locator('#library')).toBeVisible();
  await page.getByRole('button', { name: '收合選單' }).click();
  await page.goBack();
  await expect(page.locator('#library')).toBeVisible();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(new URL(page.url()).hash).toBe('#session');
  await expect(page.getByRole('tab')).toHaveCount(3);
  await page.getByRole('button', { name: '收合選單' }).click();

  // 最大畫面時分頁列隱藏。
  await page.getByRole('button', { name: '最大畫面' }).click();
  await expect(page.locator('#session-tabs')).toBeHidden();
  await page.getByRole('button', { name: '展開選單' }).click();
  await expect(page.locator('#session-tabs')).toBeVisible();

  // 關背景分頁（已連線要確認）不換目前分頁。
  await closeButton(page, '甲主機').click();
  const dialog = page.getByRole('dialog', { name: '中斷「甲主機」？' });
  await dialog.getByRole('button', { name: '取消' }).click();
  await expect(page.getByRole('tab')).toHaveCount(3);
  await closeButton(page, '甲主機').click();
  await dialog.getByRole('button', { name: '中斷連線' }).click();
  await expect(page.getByRole('tab')).toHaveCount(2);
  await expect(tab(page, '丙主機')).toHaveAttribute('aria-selected', 'true');
  await expect.poll(() => remotes.alpha[0].closed).toBe(true);

  // 中斷連線只關目前這條，切到鄰近分頁。
  await page.locator('#disconnect').click();
  await expect(page.getByRole('tab')).toHaveCount(1);
  await expect(tab(page, '乙主機')).toHaveAttribute('aria-selected', 'true');
  await openLibrary(page);
  await expect(card(page, '丙主機')).toContainText('未連線');
  await expect(card(page, '乙主機')).toContainText('已連線');

  // 刪除主機會關掉它的分頁並回到閒置畫面。
  await card(page, '乙主機').getByRole('button', { name: `刪除 乙主機` }).focus();
  await page.keyboard.press('Enter');
  await page.getByRole('button', { name: '刪除這台主機' }).click();
  await expect(page.locator('#session-tabs')).toBeHidden();
  await expect(page.locator('#terminal-placeholder')).toBeVisible();
  await expect(status(page)).toHaveText('未連線');
  await expect.poll(() => remotes.beta[0].closed).toBe(true);
});

test('tabs: an ended session closes without asking, and unload warns while anything is connected', async ({ page }) => {
  const remotes = await mockApp(page);
  const warns = () => page.evaluate(() => {
    const event = new Event('beforeunload', { cancelable: true });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  });
  await connect(page, '甲主機');
  await connect(page, '乙主機');
  await expect(status(page)).toHaveText('已連線');
  await remotes.beta[0].drop();
  await expect(status(page)).toHaveText('連線已結束');
  expect(await warns()).toBe(true); // 甲仍在背景連線
  await page.locator('#overlay-close').click();
  await expect(page.getByRole('tab')).toHaveCount(1);
  await expect(page.locator('#library')).toBeVisible();
  await expect(card(page, '乙主機')).toContainText('未連線');
  await closeLibrary(page);
  await remotes.alpha[0].drop();
  await expect(status(page)).toHaveText('連線已結束');
  expect(await warns()).toBe(false);
  await closeButton(page, '甲主機').click();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.locator('#session-tabs')).toBeHidden();
});

test('tabs: the tab bar is accessible in both themes and scrolls on narrow screens', async ({ page }, info) => {
  await mockApp(page);
  for (const name of ['甲主機', '乙主機', '丙主機']) {
    await connect(page, name);
    await expect(status(page)).toHaveText('已連線');
  }
  // 按鈕背景有過場，切換主題後立刻掃描會讀到中間色。
  await page.addStyleTag({ content: '*, *::before, *::after { transition: none !important; }' });
  for (const theme of ['dark', 'light']) {
    await page.evaluate(value => document.documentElement.setAttribute('data-theme', value), theme);
    const results = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
    expect(results.violations.filter(v => ['serious', 'critical'].includes(v.impact))
      .map(v => `${v.id}: ${v.nodes.map(node => node.target.join(' ')).join(' | ')}`)).toEqual([]);
    await page.screenshot({ path: info.outputPath(`tabs-${theme}.png`) });
  }
  await page.setViewportSize({ width: 320, height: 640 });
  const bar = await page.locator('#session-tabs').evaluate(element => ({
    scroll: element.scrollWidth, client: element.clientWidth,
    page: document.documentElement.scrollWidth - window.innerWidth,
  }));
  expect(bar.scroll).toBeGreaterThan(bar.client);
  expect(bar.page).toBeLessThanOrEqual(0);
});
