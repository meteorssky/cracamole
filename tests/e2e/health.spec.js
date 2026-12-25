// Connection warnings in a real browser. The server side of the tunnel is simulated, so a stall
// or a dead network can be produced on demand; no remote host is needed.
const { test, expect } = require('@playwright/test');
const AxeBuilder = require('@axe-core/playwright').default;
const { ready, login, menuClick } = require('./helpers');

test.beforeAll(async ({ request }) => ready(request));

// Opens a simulated session. Flip `link.sync` / `link.echo` to break it.
async function openSimulated(page, name, protocol = 'ssh') {
  const link = { sync: true, echo: true, opened: 0 };
  const timers = [];
  const painters = [];
  link.paint = colour => painters.forEach(paint => paint(colour));
  // Fill the simulated screen with one colour.
  const fill = (socket, [red, green, blue]) => {
    const part = value => `${String(value).length}.${value}`;
    socket.send('4.rect,1.0,1.0,1.0,3.640,3.480;' +
      `5.cfill,2.14,1.0,${part(red)},${part(green)},${part(blue)},3.255;`);
  };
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
    fill(socket, [255, 0, 0]);
    sync();
    timers.push(setInterval(() => link.sync && sync(), 1000));
    // A frame shows only at its sync, which the real server sends right after it.
    painters.push(colour => { fill(socket, colour); sync(); });
  });
  await login(page);
  const response = await page.request.post('api/connections', {
    headers: { Origin: new URL(page.url()).origin },
    data: { name, protocol, params: { hostname: 'example.invalid' } },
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

// Colour in the middle of the thumbnail of an open connection.
const thumbnailPixel = canvas => canvas.evaluate(node =>
  [...node.getContext('2d').getImageData(node.width >> 1, node.height >> 1, 1, 1).data]);

test('ui: the open list shows a still picture that is dropped with the session', async ({ page }, info) => {
  const link = await openSimulated(page, '縮圖測試');
  const opened = page.getByRole('region', { name: '繼續使用' });
  const canvas = opened.locator('canvas');
  try {
    await menuClick(page, '#back-to-menu');
    await expect(canvas).toHaveCount(1);
    expect(await thumbnailPixel(canvas)).toEqual([255, 0, 0, 255]);
    expect(await canvas.evaluate(node => [node.width, node.height])).toEqual([480, 360]);
    // Large enough to read, not a list icon.
    expect((await canvas.boundingBox()).width).toBeGreaterThan(500);
    await expect(opened.getByText(/^\d{2}:\d{2}$/)).toBeVisible();
    for (const [theme, width] of [['dark', 1280], ['light', 1280], ['light', 800], ['light', 390], ['dark', 320]]) {
      await page.setViewportSize({ width, height: 900 });
      // On a phone the drawer covers the stage.
      if (width < 761 && await page.locator('#library').isVisible()) await page.locator('#close-library').click();
      await page.evaluate(value => document.documentElement.setAttribute('data-theme', value), theme);
      await page.evaluate(() => Promise.all(document.getAnimations().map(animation => animation.finished)));
      const { violations } = await new AxeBuilder({ page }).include('#open-connections').include('#open-previews').analyze();
      expect(violations.map(violation => violation.id), theme).toEqual([]);
      expect(await opened.evaluate(node => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(0);
      await info.attach(`${theme}-${width}`, { body: await page.screenshot({ path: info.outputPath(`${theme}-${width}.png`) }), contentType: 'image/png' });
    }
    // Beside a floating drawer the picture must still take the click.
    await page.setViewportSize({ width: 800, height: 900 });
    await page.locator('#toggle-library').click();
    const [drawer, picture] = [await page.locator('#library').boundingBox(), await canvas.boundingBox()];
    expect(picture.x).toBeGreaterThanOrEqual(drawer.x + drawer.width);
    await canvas.click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await page.setViewportSize({ width: 1280, height: 900 });
    await menuClick(page, '#back-to-menu');
    // Turning the option off drops the picture, and the choice survives a reload.
    const toggle = page.getByRole('button', { name: '畫面縮圖' });
    await page.locator('#library-more').click();
    await toggle.click();
    await expect(opened).toBeHidden();
    await expect(canvas).toHaveCount(0);
    await page.reload();
    await page.locator('#library-more').click();
    await expect(toggle).toHaveAttribute('aria-pressed', 'false');
    await toggle.click();
    // Ending the session drops the picture; the next one starts without it.
    await page.getByRole('button', { name: '連線 縮圖測試', exact: true }).click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await menuClick(page, '#back-to-menu');
    await opened.getByRole('button', { name: /縮圖測試/ }).click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await page.locator('#disconnect').click();
    await expect(opened).toBeHidden();
    await page.evaluate(async id => {
      const library = await import(new URL('./views/library.js', document.querySelector('script[type="module"]').src));
      library.setSessionStatus(id, 'connected', '已連線');
    }, await page.locator('.card', { hasText: '縮圖測試' }).getAttribute('data-connection-id'));
    await expect(opened.getByText('尚無畫面')).toBeVisible();
    await expect(canvas).toHaveCount(0);
  } finally {
    await link.close();
  }
});

test('ui: hovering a host on the toolbar shows its current screen', async ({ page }, info) => {
  const link = await openSimulated(page, '懸停甲');
  const headers = { Origin: new URL(page.url()).origin };
  const response = await page.request.post('api/connections', {
    headers, data: { name: '懸停乙', protocol: 'ssh', params: { hostname: 'example.invalid' } },
  });
  const { id } = await response.json();
  const peek = page.locator('#peek');
  const host = name => page.locator('#recent-connections button', { hasText: name }); // button or menuitem
  try {
    await page.reload();
    await page.getByRole('button', { name: '連線 懸停甲', exact: true }).click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await menuClick(page, '#back-to-menu');
    await page.getByRole('button', { name: '連線 懸停乙', exact: true }).click();
    await expect(page.locator('#terminal-name')).toHaveText('懸停乙');
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    // The hidden session went on drawing after it was left.
    link.paint([0, 0, 255]);
    await page.waitForTimeout(300);
    await host('懸停甲').hover();
    await expect(peek).toBeVisible();
    await expect(peek).toContainText('懸停甲');
    expect(await thumbnailPixel(peek.locator('canvas'))).toEqual([0, 0, 255, 255]);
    const [box, bar] = [await peek.boundingBox(), await page.locator('#statusbar').boundingBox()];
    expect(box.y + box.height).toBeLessThanOrEqual(bar.y + bar.height);
    expect(box.width).toBeGreaterThan(350);
    await info.attach('peek', { body: await page.screenshot({ path: info.outputPath('peek.png') }), contentType: 'image/png' });
    await page.mouse.move(600, 300);
    await expect(peek).toBeHidden();
    // In the menu (narrow bar) it opens beside the menu; on a phone there is no room for it.
    for (const [width, visible] of [[900, true], [390, false]]) {
      await page.setViewportSize({ width, height: 900 });
      await page.locator('#toolbar-more').click();
      await host('懸停甲').hover();
      await expect(peek).toBeVisible({ visible });
      if (visible) {
        const [picture, menu] = [await peek.boundingBox(), await page.locator('#toolbar-menu').boundingBox()];
        expect(picture.x + picture.width).toBeLessThanOrEqual(menu.x);
      }
      await page.keyboard.press('Escape');
      await expect(peek).toBeHidden();
    }
    // Switching removes it.
    await page.setViewportSize({ width: 1280, height: 900 });
    await host('懸停甲').hover();
    await expect(peek).toBeVisible();
    await host('懸停甲').click();
    await expect(page.locator('#terminal-name')).toHaveText('懸停甲');
    // The other host is now under the resting pointer: nothing opens until the pointer moves.
    await expect(host('懸停乙')).toBeVisible();
    await page.waitForTimeout(500);
    await expect(peek).toBeHidden();
    const next = await host('懸停乙').boundingBox();
    await page.mouse.move(next.x + 12, next.y + 12);
    await expect(peek).toContainText('懸停乙');
  } finally {
    await page.request.delete(`api/connections/${id}`, { headers });
    await link.close();
  }
});

test('ui: the home page summarises the library and reopens recent hosts', async ({ page }, info) => {
  const link = await openSimulated(page, '首頁甲');
  const headers = { Origin: new URL(page.url()).origin };
  const ids = [];
  try {
    for (const [name, protocol] of [['首頁乙', 'rdp'], ['首頁丙', 'telnet']]) {
      const response = await page.request.post('api/connections', {
        headers, data: { name, protocol, params: { hostname: 'example.invalid' } },
      });
      ids.push((await response.json()).id);
    }
    await page.reload();
    const total = await page.evaluate(async () => (await (await fetch('api/connections')).json()).length);
    const fact = label => page.locator('.home__fact').filter({ has: page.getByText(label, { exact: true }) }).locator('dd');
    const recent = page.getByRole('region', { name: '最近使用' });
    await expect(fact('主機')).toHaveText(String(total));
    await expect(fact('已開啟')).toHaveText('0');
    await expect(fact('RDP')).toHaveText(/[1-9]/);
    await expect(recent.getByRole('button', { name: /^開啟 首頁甲/ })).toContainText(/今天 \d{2}:\d{2}/);
    await expect(recent.getByRole('button', { name: /首頁乙/ })).toHaveCount(0);
    await recent.getByRole('button', { name: /^開啟 首頁甲/ }).click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await menuClick(page, '#back-to-menu');
    // Open hosts move from the recent list to the pictures.
    await expect(fact('已開啟')).toHaveText('1');
    await expect(recent.getByRole('button', { name: /首頁甲/ })).toHaveCount(0);
    await page.evaluate(id => import(new URL('./views/library.js', document.querySelector('script[type="module"]').src))
      .then(library => { library.setActive(id, 'connecting', '正在連線…'); library.setActive(id, 'closed', '連線已結束'); library.setActive(null); }), ids[0]);
    await expect(recent.getByRole('button', { name: /首頁乙/ })).toBeVisible();
    for (const [theme, width] of [['dark', 1280], ['light', 1280], ['light', 390]]) {
      await page.setViewportSize({ width, height: 900 });
      if (width < 761 && await page.locator('#library').isVisible()) await page.locator('#close-library').click();
      await page.evaluate(value => document.documentElement.setAttribute('data-theme', value), theme);
      await page.evaluate(() => Promise.all(document.getAnimations().map(animation => animation.finished)));
      const { violations } = await new AxeBuilder({ page }).include('#terminal-placeholder').analyze();
      expect(violations.map(violation => violation.id), theme).toEqual([]);
      const home = page.locator('#terminal-placeholder');
      expect(await home.evaluate(node => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(0);
      await info.attach(`home-${theme}-${width}`, { body: await page.screenshot({ path: info.outputPath(`home-${theme}-${width}.png`) }), contentType: 'image/png' });
    }
  } finally {
    for (const id of ids) await page.request.delete(`api/connections/${id}`, { headers });
    await link.close();
  }
});

test('ui: the still picture comes from the video when WebRTC draws the screen', async ({ page, browserName }) => {
  test.skip(browserName === 'webkit' && process.platform === 'win32', 'Playwright WebKit on Windows has no WebRTC');
  await page.route('**/api/session', route => route.fulfill({ json: { authenticated: true, webrtc: true } }));
  await page.route(/\/webrtc$/, route => route.fulfill({ json: { sdp: 'fixture' } }));
  await page.addInitScript(() => {
    // A peer that connects at once and delivers a solid blue stream.
    window.RTCPeerConnection = class extends EventTarget {
      iceGatheringState = 'complete';
      connectionState = 'new';
      addTransceiver() { return {}; }
      async createOffer() { return { type: 'offer', sdp: 'fixture' }; }
      async setLocalDescription(offer) { this.localDescription = offer; }
      async setRemoteDescription() {
        const source = document.createElement('canvas');
        source.width = 640;
        source.height = 360;
        const context = source.getContext('2d');
        const timer = setInterval(() => {
          context.fillStyle = '#0000ff';
          context.fillRect(0, 0, 640, 360);
        }, 50);
        this.close = () => clearInterval(timer);
        this.connectionState = 'connected';
        this.ontrack({ streams: [source.captureStream()] });
      }
      close() {}
    };
  });
  const link = await openSimulated(page, '影片縮圖', 'rdp');
  try {
    await expect(page.locator('.display-host')).toBeHidden();
    await menuClick(page, '#back-to-menu');
    const canvas = page.getByRole('region', { name: '繼續使用' }).locator('canvas');
    await expect(canvas).toHaveCount(1);
    const [red, green, blue] = await thumbnailPixel(canvas);
    expect(blue).toBeGreaterThan(200);
    expect(red + green).toBeLessThan(60);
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
