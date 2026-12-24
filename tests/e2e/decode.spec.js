// One image that fails to decode must not freeze the picture: later frames are still drawn and the
// server is asked to send the screen again. The server side of the tunnel is simulated.
const { test, expect } = require('@playwright/test');
const { ready, login, visibleInk } = require('./helpers');

test.beforeAll(async ({ request }) => ready(request));

// The cracamole binary channel frame: stream, x, y (LE), mimetype tag, data length, data.
function binaryFrame(x, y, png) {
  const header = Buffer.alloc(17);
  header.writeInt32LE(x, 4);
  header.writeInt32LE(y, 8);
  header.writeUInt32LE(png.length, 13);
  return Buffer.concat([header, png]);
}

test('ui: a failed image decode does not freeze the picture and asks for a refresh', async ({ page }) => {
  await page.addInitScript(() => {
    const native = window.createImageBitmap;
    window.failDecodes = 0;
    window.createImageBitmap = function (...args) {
      if (window.failDecodes > 0) {
        window.failDecodes -= 1;
        return Promise.reject(new DOMException('simulated', 'InvalidStateError'));
      }
      return native.apply(this, args);
    };
  });
  const received = [];
  let server = null;
  let timestamp = 1;
  const sync = () => {
    const text = String(++timestamp);
    server.send(`4.sync,${text.length}.${text};`);
    return `4.sync,${text.length}.${text};`;
  };
  await page.routeWebSocket(/\/tunnel\?/, socket => {
    server = socket;
    socket.onMessage(message => {
      received.push(String(message));
      if (String(message).startsWith('0.,4.ping,')) socket.send(message);
    });
    socket.send('0.,4.mock;');
    socket.send('4.size,1.0,3.640,3.480;');
    sync();
  });

  await login(page);
  const origin = new URL(page.url()).origin;
  const name = '解碼失敗測試';
  const response = await page.request.post('api/connections', {
    headers: { Origin: origin },
    data: { name, protocol: 'ssh', params: { hostname: 'example.invalid' } },
  });
  expect(response.status()).toBe(201);
  try {
    await page.reload();
    await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');

    const encoded = await page.evaluate(() => {
      const canvas = document.createElement('canvas');
      canvas.width = 200;
      canvas.height = 100;
      const context = canvas.getContext('2d');
      context.fillStyle = '#00ff00';
      context.fillRect(0, 0, 200, 100);
      return canvas.toDataURL('image/png').split(',')[1];
    });
    const png = Buffer.from(encoded, 'base64');
    const picture = page.locator('#terminal .display-host');

    await page.evaluate(() => { window.failDecodes = 1; });
    server.send(binaryFrame(0, 0, png));
    const lost = sync();
    // The frame with the lost image is still answered, and the server hears about it.
    await expect.poll(() => received).toContain(lost);
    await expect.poll(() => received).toContain('7.refresh;');
    expect(received.filter(m => m.startsWith('4.diag,13.decode-failed,'))).toHaveLength(1);

    server.send(binaryFrame(0, 100, png));
    const later = sync();
    await expect.poll(() => received).toContain(later);
    await expect.poll(async () => visibleInk(page, await picture.boundingBox())).toBeGreaterThan(10000);
    expect(received.filter(m => m === '7.refresh;')).toHaveLength(1);
  } finally {
    const { id } = await response.json();
    await page.request.delete(`api/connections/${id}`, { headers: { Origin: origin } });
  }
});
