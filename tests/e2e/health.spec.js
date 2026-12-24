// Connection warnings in a real browser. The server side of the tunnel is simulated, so a stall
// or a dead network can be produced on demand; no remote host is needed.
const { test, expect } = require('@playwright/test');
const AxeBuilder = require('@axe-core/playwright').default;
const { ready, login, menuClick } = require('./helpers');

test.beforeAll(async ({ request }) => ready(request));

// Opens a simulated session. Flip `link.sync` / `link.echo` to break it.
async function openSimulated(page, name) {
  const link = { sync: true, echo: true, opened: 0 };
  const timers = [];
  await page.routeWebSocket(/\/tunnel\?/, socket => {
    link.opened += 1;
    const query = new URL(socket.url()).searchParams;
    link.size = { width: Number(query.get('width')), height: Number(query.get('height')) };
    let timestamp = 1;
    const sync = () => {
      const text = String(++timestamp);
      socket.send(`4.sync,${text.length}.${text};`);
    };
    socket.onMessage(message => {
      if (link.echo && String(message).startsWith('0.,4.ping,')) socket.send(message);
      const size = /^4\.size,\d+\.(\d+),\d+\.(\d+);/.exec(String(message));
      if (size) link.size = { width: Number(size[1]), height: Number(size[2]) };
    });
    socket.send('0.,4.mock;');
    socket.send('4.size,1.0,3.640,3.480;');
    sync();
    timers.push(setInterval(() => link.sync && sync(), 1000));
  });
  await login(page);
  const response = await page.request.post('api/connections', {
    headers: { Origin: new URL(page.url()).origin },
    data: { name, protocol: 'ssh', params: { hostname: 'example.invalid' } },
  });
  expect(response.status()).toBe(201);
  link.close = async () => {
    timers.forEach(clearInterval);
    const { id } = await response.json();
    await page.request.delete(`api/connections/${id}`, { headers: { Origin: new URL(page.url()).origin } });
  };
  await page.reload();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  return link;
}

test('ui: a stalled picture is reported, clears by itself, and can be reconnected', async ({ page }, info) => {
  const link = await openSimulated(page, '停滯測試');
  try {
    const warning = page.getByRole('status', { name: '連線警告' });
    const size = await page.locator('#terminal').boundingBox();
    // Healthy for longer than the stall limit: nothing may appear.
    await page.waitForTimeout(9000);
    await expect(warning).toHaveText('', { useInnerText: true });

    link.sync = false; // pings are still answered, as in a server-side stall
    await expect(warning).toContainText('遠端畫面停滯', { timeout: 11000 });
    expect(await page.locator('#terminal').boundingBox(), 'the remote display must not be resized').toEqual(size);
    await menuClick(page, '#toggle-stats');
    await expect(page.getByRole('region', { name: '連線資訊' })).toContainText('畫面停滯');
    for (const theme of ['dark', 'light']) {
      await page.evaluate(value => document.documentElement.setAttribute('data-theme', value), theme);
      // Measure contrast after the button's colour transition, not halfway through it.
      await page.locator('#health-box').evaluate(box => Promise.all(
        box.getAnimations({ subtree: true }).map(animation => animation.finished)));
      const { violations } = await new AxeBuilder({ page }).include('#health-box').analyze();
      expect(violations.map(violation => violation.id), theme).toEqual([]);
    }

    link.sync = true;
    await expect(warning).toHaveText('', { useInnerText: true, timeout: 13000 });

    link.sync = false;
    await expect(warning).toContainText('遠端畫面停滯', { timeout: 11000 });
    await info.attach('stalled', { body: await page.screenshot(), contentType: 'image/png' });
    // The connection info panel is still open here and must not cover the button.
    await warning.getByRole('button', { name: '重新連線' }).click({ timeout: 5000 });
    link.sync = true;
    await expect.poll(() => link.opened).toBe(2);
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await expect(warning).toHaveText('', { useInnerText: true });
  } finally {
    await link.close();
  }
});

test('ui: the status bar never covers the remote screen', async ({ page }) => {
  const link = await openSimulated(page, '狀態列測試');
  try {
    const banner = page.locator('#insecure-banner');
    const check = async () => {
      const box = await page.locator('.terminal-pane').boundingBox();
      const bar = await page.locator('#statusbar').boundingBox();
      expect(box.y + box.height).toBeLessThanOrEqual(bar.y);
      // The remote gets whole pixels; the layout may be fractional.
      expect(link.size, 'the remote is asked for the visible area').toEqual({ width: 1280, height: Math.round(box.height) });
    };
    await check();
    // The plain-HTTP warning takes space at the top; the bottom must stay visible.
    await banner.evaluate(node => { node.hidden = false; });
    await expect.poll(() => link.size.height).toBeLessThan(864);
    await check();
    await banner.evaluate(node => { node.hidden = true; });
    await menuClick(page, '#collapse-chrome');
    await expect.poll(() => link.size).toEqual({ width: 1280, height: 900 });
    await page.getByRole('button', { name: '展開選單', exact: true }).click();
    await expect.poll(() => link.size.height).toBe(864);
    await check();
  } finally {
    await link.close();
  }
});

test('ui: recent hosts and tools sit on the toolbar when it is wide enough', async ({ page }, info) => {
  await page.setViewportSize({ width: 1920, height: 900 });
  const link = await openSimulated(page, '快速切換甲');
  const headers = { Origin: new URL(page.url()).origin };
  const ids = [];
  try {
    for (const name of ['快速切換乙', '一個名稱非常非常非常非常非常非常長的正式環境跳板主機']) {
      const response = await page.request.post('api/connections', {
        headers, data: { name, protocol: 'rdp', params: { hostname: 'example.invalid' } },
      });
      ids.push((await response.json()).id);
    }
    await page.reload();
    await page.locator('#toolbar-more').click();
    await page.locator('#keep-3').click();
    for (const name of ['快速切換甲', '一個名稱非常非常非常非常非常非常長的正式環境跳板主機', '快速切換乙']) {
      if (!(await page.locator('#library').isVisible())) await page.locator('#toggle-library').click();
      await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
      await expect(page.locator('#terminal-name')).toHaveText(name);
      await expect(page.locator('#terminal-status')).toHaveText('已連線');
    }
    const bar = page.locator('#statusbar');
    // One click switches, and the connection that was kept is not reopened.
    const opened = link.opened;
    await bar.getByRole('button', { name: '最近連線 快速切換甲（已連線）' }).click();
    await expect(page.locator('#terminal-name')).toHaveText('快速切換甲');
    expect(link.opened).toBe(opened);
    await bar.getByRole('button', { name: '最近連線 快速切換乙（已連線）' }).click();
    await expect(page.locator('#terminal-name')).toHaveText('快速切換乙');
    const stats = bar.getByRole('switch', { name: '連線資訊' });
    await stats.click();
    await expect(stats).toBeChecked();
    await expect(page.getByRole('region', { name: '連線資訊' })).toBeVisible();
    await stats.click();
    await expect(bar.getByRole('button', { name: 'Ctrl+Alt+Del' })).toBeVisible();
    const results = await new AxeBuilder({ page }).include('#recent-connections').include('#menu-connection').analyze();
    expect(results.violations.map(violation => `${violation.id}: ${violation.nodes.map(node => node.html).join(' | ')}`)).toEqual([]);
    for (const width of [1920, 1500, 1499, 1000, 999, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await expect.poll(() => page.locator('#toolbar-menu #recent-connections').count()).toBe(width < 1000 ? 1 : 0);
      await expect.poll(() => page.locator('#toolbar-menu #menu-connection').count()).toBe(width < 1500 ? 1 : 0);
      await info.attach(`bar-${width}`, { body: await bar.screenshot({ path: info.outputPath(`bar-${width}.png`) }), contentType: 'image/png' });
      expect(await bar.evaluate(node => node.scrollWidth - node.clientWidth), `overflow at ${width}`).toBeLessThanOrEqual(0);
    }
    await page.locator('#toolbar-more').click();
    await expect(page.getByRole('menuitem', { name: '最近連線 快速切換甲（已連線）' })).toBeVisible();
    await expect(page.getByRole('menuitemcheckbox', { name: '連線資訊' })).toBeVisible();
  } finally {
    for (const id of ids) await page.request.delete(`api/connections/${id}`, { headers });
    await link.close();
  }
});

test('ui: by default going back to the library keeps the session connected', async ({ page }) => {
  const link = await openSimulated(page, '返回保留');
  const status = page.locator('#terminal-status');
  const leave = [() => menuClick(page, '#back-to-menu'), () => page.goBack()];
  try {
    const opened = link.opened;
    for (const back of leave) {
      await back();
      await expect(page.getByRole('dialog')).toHaveCount(0);
      await expect(status).toHaveText('未連線');
      await expect(page.locator('.terminal-pane[data-hidden]')).toHaveCount(1);
      await page.getByRole('button', { name: '連線 返回保留', exact: true }).click();
      await expect(status).toHaveText('已連線');
    }
    expect(link.opened, 'the kept session must be reused, not reopened').toBe(opened);
    // 「切換即中斷」 still ends the session on the way back.
    await menuClick(page, '#keep-1');
    await menuClick(page, '#back-to-menu');
    await expect(page.locator('.terminal-pane')).toHaveCount(0);
  } finally {
    await link.close();
  }
});

test('ui: a silent network is reported as such and the warning ends with the session', async ({ page }, info) => {
  const link = await openSimulated(page, '網路測試');
  try {
    const warning = page.getByRole('status', { name: '連線警告' });
    link.sync = false;
    link.echo = false;
    await expect(warning).toContainText('網路不穩', { timeout: 9000 });
    await page.setViewportSize({ width: 390, height: 844 });
    await info.attach('phone', { body: await page.screenshot(), contentType: 'image/png' });
    const box = await warning.getByRole('button', { name: '重新連線' }).boundingBox();
    expect(box.x + box.width, 'reachable on a phone').toBeLessThanOrEqual(390);
    // Neither the floating controls nor the warning may cover the other's buttons.
    await page.setViewportSize({ width: 1280, height: 900 });
    await menuClick(page, '#collapse-chrome');
    await warning.getByRole('button', { name: '重新連線' }).click({ trial: true });
    await page.getByRole('button', { name: '展開選單', exact: true }).click();
    // Layout only: the host information panel needs a real SSH host to fill it.
    const toggleSysinfo = hidden => page.locator('#sysinfo-panel').evaluate((el, value) => { el.hidden = value; }, hidden);
    await toggleSysinfo(false);
    await warning.getByRole('button', { name: '重新連線' }).click({ trial: true });
    await toggleSysinfo(true);

    link.sync = true;
    link.echo = true;
    await expect(warning).toHaveText('', { useInnerText: true, timeout: 9000 });

    link.sync = false;
    link.echo = false;
    await expect(warning).toContainText('網路不穩', { timeout: 9000 });
    await page.getByRole('button', { name: '中斷連線' }).click();
    await expect(warning).toHaveText('', { useInnerText: true });
  } finally {
    await link.close();
  }
});
