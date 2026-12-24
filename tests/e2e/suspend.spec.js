// A session lost to a suspended page is reopened by itself; one that ended for another reason is
// not. The server side of the tunnel and the page's freeze/resume events are simulated.
const { test, expect } = require('@playwright/test');
const { ready, login } = require('./helpers');

test.beforeAll(async ({ request }) => ready(request));

// What the page sees when the tunnel is lost. Scripts may not send the codes a browser reports by
// itself (1001, 1006), so the Guacamole status those map to is given as the reason.
const LOST = { code: 3000, reason: '519' };

async function openSimulated(page, name) {
  const link = { opened: 0, refuse: 0, socket: null };
  await page.routeWebSocket(/\/tunnel\?/, socket => {
    link.opened += 1;
    if (link.refuse > 0) {
      link.refuse -= 1;
      socket.close(LOST);
      return;
    }
    link.socket = socket;
    socket.onMessage(message => {
      if (String(message).startsWith('0.,4.ping,')) socket.send(message);
    });
    socket.send('0.,4.mock;4.size,1.0,3.640,3.480;4.sync,1.2;');
  });
  // Visibility under the test's control.
  await page.addInitScript(() => {
    window.pageHidden = false;
    Object.defineProperty(document, 'hidden', { get: () => window.pageHidden });
  });
  await login(page);
  const headers = { Origin: new URL(page.url()).origin };
  const response = await page.request.post('api/connections', {
    headers, data: { name, protocol: 'ssh', params: { hostname: 'example.invalid' } },
  });
  expect(response.status()).toBe(201);
  const { id } = await response.json();
  link.close = () => page.request.delete(`api/connections/${id}`, { headers });
  await page.reload();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  expect(link.opened).toBe(1);
  return link;
}

const suspend = page => page.evaluate(() => {
  document.dispatchEvent(new Event('freeze'));
  document.dispatchEvent(new Event('resume'));
});
const setHidden = (page, hidden) => page.evaluate(value => {
  window.pageHidden = value;
  document.dispatchEvent(new Event('visibilitychange'));
}, hidden);

test('ui: a session lost to a suspended page reconnects once the page is visible', async ({ page }) => {
  const link = await openSimulated(page, '分頁暫停測試');
  try {
    await setHidden(page, true);
    await suspend(page);
    await link.socket.close(LOST);
    await expect(page.locator('#overlay-title')).toHaveText('連線因分頁暫停而中斷');
    await page.waitForTimeout(500);
    expect(link.opened, 'a hidden page would only be suspended again').toBe(1);

    link.refuse = 1; // the network is not back at the first attempt
    await setHidden(page, false);
    await expect(page.locator('#terminal-status')).toHaveText('已連線', { timeout: 10000 });
    await expect(page.locator('#toast')).toContainText('已自動重新連線');
    await expect(page.locator('#overlay')).toBeHidden();
    expect(link.opened).toBe(3);
  } finally {
    await link.close();
  }
});

test('ui: automatic reconnection gives up after three attempts', async ({ page }) => {
  const link = await openSimulated(page, '重連上限測試');
  try {
    link.refuse = 99;
    await suspend(page);
    await link.socket.close(LOST);
    await expect.poll(() => link.opened, { timeout: 20000 }).toBe(4);
    await page.waitForTimeout(9000);
    expect(link.opened).toBe(4);
    await expect(page.locator('#overlay-retry')).toBeVisible();
  } finally {
    await link.close();
  }
});

test('ui: a remote logout or an ordinary failure is not reconnected', async ({ page }) => {
  const link = await openSimulated(page, '不自動重連測試');
  try {
    await link.socket.close(LOST);
    await expect(page.locator('#overlay-retry')).toBeVisible();
    await page.waitForTimeout(1000);
    expect(link.opened).toBe(1);

    await page.locator('#overlay-retry').click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await suspend(page);
    link.socket.send('10.disconnect;');
    await expect(page.locator('#overlay-title')).toHaveText('連線已結束');
    await page.waitForTimeout(1000);
    expect(link.opened).toBe(2);
  } finally {
    await link.close();
  }
});
