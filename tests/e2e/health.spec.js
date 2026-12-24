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
