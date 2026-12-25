const { test, expect } = require('@playwright/test');
const AxeBuilder = require('@axe-core/playwright').default;
const { docker, compose, remoteFile, rdpExec, ready, login, visibleInk, addConnection: addSavedConnection, cardAction, menuClick } = require('./helpers');

async function addConnection(page, name, protocol, host = 'backend', port = '', password = 'tester-pw', options = {}) {
  if (protocol === 'ssh' && host === 'backend' && !options.untrusted) {
    const hostKey = remoteFile('/etc/ssh/ssh_host_ed25519_key.pub')
      .trim().split(/\s+/).slice(0, 2).join(' ');
    expect(hostKey).toContain('ssh-ed25519');
    options = { ...options, hostKey };
  }
  await addSavedConnection(page, name, protocol, host, port, password, options);
}

test.beforeAll(async ({ request }) => ready(request));

// Any browser-side script error fails the test that caused it.
test.beforeEach(async ({ page }) => {
  page.on('pageerror', error => { throw error; });
});

test('ssh: unknown host requires approval, then a changed or revoked key is blocked', async ({ page }, info) => {
  const name = `SSH trust ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'ssh', 'backend', '', 'tester-pw', { untrusted: true });
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  const trust = page.getByRole('button', { name: '信任這把主機金鑰並重新連線' });
  await expect(page.getByText('尚未信任 SSH 主機金鑰', { exact: true })).toBeVisible();
  const actual = compose(['exec', '-T', 'backend', 'ssh-keygen', '-lf', '/etc/ssh/ssh_host_ed25519_key.pub']).split(' ')[1];
  await expect(page.getByText(actual, { exact: false })).toBeVisible();
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 900 });
    for (const scheme of ['dark', 'light']) {
      const label = await page.locator('#theme-toggle').textContent();
      if (label !== (scheme === 'dark' ? '淺色主題' : '深色主題')) {
        await menuClick(page, '#theme-toggle');
      }
      const scan = await new AxeBuilder({ page })
        .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
      expect(scan.violations.filter(v => ['serious', 'critical'].includes(v.impact))).toEqual([]);
      expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth))
        .toBeLessThanOrEqual(0);
      await page.screenshot({ path: info.outputPath(`ssh-trust-${width}-${scheme}.png`) });
    }
  }
  await page.setViewportSize({ width: 1280, height: 900 });
  await trust.focus();
  await page.keyboard.press('Enter');
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await expect.poll(() => visibleInk(page)).toBeGreaterThan(100);
  const saved = (await (await page.request.get('api/connections')).json()).find(c => c.name === name);
  expect(saved.params['host-key']).toContain(remoteFile('/etc/ssh/ssh_host_ed25519_key.pub').trim().split(' ')[1]);
  await page.getByRole('button', { name: '中斷連線', exact: true }).click();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).focus();
  await cardAction(page, name, `編輯 ${name}`);
  const key = saved.params['host-key'];
  await page.getByLabel('主機金鑰（known_hosts）').fill(key + '\n@revoked * ' + key);
  await page.getByRole('button', { name: '儲存', exact: true }).click();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.getByText('主機金鑰已變更或遭撤銷', { exact: true })).toBeVisible();
  await expect(trust).toBeHidden();
  await expect(page.getByRole('button', { name: '編輯連線', exact: true })).toBeVisible();
  await page.getByRole('button', { name: '編輯連線', exact: true }).click();
  const otherKey = remoteFile('/etc/ssh/ssh_host_rsa_key.pub')
    .trim().split(/\s+/).slice(0, 2).join(' ');
  expect(otherKey).toContain('ssh-rsa');
  await page.getByLabel('主機金鑰（known_hosts）').fill(otherKey);
  await page.getByRole('button', { name: '儲存', exact: true }).click();
  await page.getByRole('button', { name: '回到連線庫', exact: true }).click();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.getByText('主機金鑰已變更或遭撤銷', { exact: true })).toBeVisible();
  await expect(trust).toBeHidden();
});

test('rdp: connect to xrdp, paint the desktop, keyboard reaches the remote session', async ({ page }) => {
  const name = `RDP ${Date.now()}`;
  await login(page, { fresh: true });
  await addConnection(page, name, 'rdp', process.env.CRACAMOLE_RDP_HOST || 'rdp', process.env.CRACAMOLE_RDP_PORT || '');
  const profile = (await (await page.request.get('api/connections')).json()).find(c => c.name === name);
  expect(profile.protocol).toBe('rdp');
  expect(profile.params.password).toBeUndefined();
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線', { timeout: 60000 });
  // The xterm window on the xrdp desktop must show up as pixels.
  await expect.poll(() => visibleInk(page), { timeout: 60000 }).toBeGreaterThan(300);
  const terminal = page.locator('#terminal');
  await terminal.click({ position: { x: 60, y: 60 } });
  const file = `/tmp/cracamole-rdp-${Date.now()}`;
  const marker = `rdp-${Date.now()}`;
  await page.waitForTimeout(1500);
  await page.keyboard.type(`printf '${marker}' > ${file}`);
  await page.keyboard.press('Enter');
  await expect.poll(() => remoteFile(file, 'rdp'), { timeout: 20000 }).toBe(marker);
  await menuClick(page, '#logout');
  await expect(page.locator('#login-view')).toBeVisible();
});

const RDP_HOST = process.env.CRACAMOLE_RDP_HOST || 'rdp';
const RDP_PORT = process.env.CRACAMOLE_RDP_PORT || '';
const hex = text => text.split(':').join('').toLowerCase();

test('rdp: an unverifiable certificate is shown for approval; trusting it connects and pins it', async ({ page }) => {
  const name = `RDP cert ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'rdp', RDP_HOST, RDP_PORT, 'tester-pw', { ignoreCert: false });
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();

  const overlay = page.locator('#overlay');
  await expect(overlay).toContainText('無法驗證伺服器憑證', { timeout: 60000 });
  const shown = (await page.locator('#overlay-cert').innerText()).match(/([0-9A-F][0-9A-F]:){31}[0-9A-F][0-9A-F]/)[0];
  // the fingerprint must be the real one: ask the server's own openssl
  const actual = rdpExec('openssl x509 -in /etc/xrdp/cert.pem -noout -fingerprint -sha256').split('=')[1].trim();
  expect(shown).toBe(actual);

  await overlay.getByRole('button', { name: '信任這張憑證並重新連線' }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線', { timeout: 60000 });
  await expect.poll(() => visibleInk(page), { timeout: 60000 }).toBeGreaterThan(300);
  const saved = (await (await page.request.get('api/connections')).json()).find(c => c.name === name);
  expect(saved.params['server-cert-sha256']).toBe(hex(shown));
  expect(saved.params['ignore-cert']).not.toBe('true');
});

test('rdp: a certificate that differs from the trusted one is refused with a warning', async ({ page }) => {
  const name = `RDP changed ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'rdp', RDP_HOST, RDP_PORT, 'tester-pw', { ignoreCert: false, certPin: 'ab'.repeat(32) });
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  const overlay = page.locator('#overlay');
  await expect(overlay).toContainText('憑證已變更', { timeout: 60000 });
  await expect(overlay).toContainText('中途攔截');
  await expect(overlay.getByRole('button', { name: '信任這張憑證並重新連線' })).toBeHidden();
  await expect(page.locator('#terminal-status')).toHaveText('身分不符');
});

test('rdp: mouse clicks reach the remote session', async ({ page }) => {
  const name = `RDP mouse ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'rdp', process.env.CRACAMOLE_RDP_HOST || 'rdp', process.env.CRACAMOLE_RDP_PORT || '');
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線', { timeout: 60000 });
  await expect.poll(() => visibleInk(page), { timeout: 60000 }).toBeGreaterThan(300);
  const terminal = page.locator('#terminal');
  await terminal.click({ position: { x: 60, y: 60 } });
  await page.waitForTimeout(1500);
  // xterm reports clicks as ESC [ M ... once mouse tracking is on; capture the 12 bytes of a click.
  const file = `/tmp/cracamole-rdp-mouse-${Date.now()}`;
  await page.keyboard.type(`stty raw -echo; printf '\\033[?1000h'; dd bs=1 count=12 of=${file} 2>/dev/null; stty sane; printf '\\033[?1000l'`);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(1000);
  await terminal.click({ position: { x: 100, y: 100 } });
  await expect.poll(() => remoteFile(file, 'rdp').length, { timeout: 20000 }).toBe(12);
  expect(remoteFile(file, 'rdp').startsWith(String.fromCharCode(27) + '[M')).toBe(true);
});

test('rdp: clipboard works in both directions', async ({ page }) => {
  const name = `RDP clip ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'rdp', process.env.CRACAMOLE_RDP_HOST || 'rdp', process.env.CRACAMOLE_RDP_PORT || '');
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線', { timeout: 60000 });
  await expect.poll(() => visibleInk(page), { timeout: 60000 }).toBeGreaterThan(300);
  await page.waitForTimeout(2000);
  // xrdp 0.9.24 handles clipboard text one UTF-16 unit per wchar_t, so characters outside the BMP
  // (emoji, 𠮷) fail in both directions there. They are covered by proto-rdp's unit tests instead.
  // browser -> remote
  const toRemote = `to-remote-中文 日本語 한국어 e\u0301-${Date.now()}`;
  await page.getByRole('button', { name: '剪貼簿', exact: true }).click();
  await page.locator('#clipboard-text').fill(toRemote);
  await page.getByRole('button', { name: '貼上到終端機' }).click();
  await expect.poll(() => { try { return rdpExec('xclip -o -selection clipboard'); } catch { return ''; } }, { timeout: 20000 }).toBe(toRemote);
  // remote -> browser
  const fromRemote = `from-remote-中文 日本語 한국어 e\u0301-${Date.now()}`;
  rdpExec(`printf '%s' '${fromRemote}' | xclip -i -selection clipboard`);
  await expect(page.locator('#clipboard-text')).toHaveValue(fromRemote, { timeout: 20000 });
});

test('rdp: browser resize changes the remote desktop size', async ({ page }) => {
  const name = `RDP resize ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'rdp', process.env.CRACAMOLE_RDP_HOST || 'rdp', process.env.CRACAMOLE_RDP_PORT || '');
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線', { timeout: 60000 });
  await expect.poll(() => visibleInk(page), { timeout: 60000 }).toBeGreaterThan(300);
  const terminal = page.locator('#terminal');
  await terminal.click({ position: { x: 60, y: 60 } });
  await page.waitForTimeout(1500);
  const prefix = `/tmp/cracamole-rdp-size-${Date.now()}`;
  const dimensions = async suffix => {
    await page.keyboard.type(`xdpyinfo | grep dimensions > ${prefix}-${suffix}`);
    await page.keyboard.press('Enter');
    await expect.poll(() => remoteFile(`${prefix}-${suffix}`, 'rdp'), { timeout: 20000 }).toMatch(/dimensions: +[0-9]+x[0-9]+ pixels/);
    const text = remoteFile(`${prefix}-${suffix}`, 'rdp');
    return /([0-9]+)x([0-9]+) pixels/.exec(text).slice(1).map(Number);
  };
  const [w1, h1] = await dimensions('before');
  await page.setViewportSize({ width: 1000, height: 700 });
  await expect.poll(async () => { await page.waitForTimeout(1000); const [w, h] = await dimensions(`after-${Date.now()}`); return w < w1 && h < h1; }, { timeout: 45000 }).toBe(true);
  // The new desktop must still render and accept input.
  await expect.poll(() => visibleInk(page), { timeout: 20000 }).toBeGreaterThan(300);
});

test('partial screen updates keep earlier content and large images decode', async ({ page }) => {
  const name = `Large ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'ssh');
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  const terminal = page.locator('#terminal');
  await terminal.click({ position: { x: 30, y: 30 } });
  // A full screen of text is several PNG blobs. Ink must be present in the top half.
  await page.keyboard.type('clear; ls -lR /usr /etc /bin | head -n 400');
  await page.keyboard.press('Enter');
  const topHalf = async () => { const box = await terminal.boundingBox(); return { x: box.x, y: box.y, width: box.width, height: box.height / 2 }; };
  const ink = async () => visibleInk(page, await topHalf());
  await expect.poll(ink, { timeout: 20000 }).toBeGreaterThan(2000);
  // Wait until the 400-line output has finished scrolling before taking the baseline.
  let before = 0;
  await expect.poll(async () => { const now = await ink(); const settled = now === before; before = now; return settled; }, { timeout: 20000, intervals: [700] }).toBe(true);
  // A one-row update (typing) must not wipe the rest of the layer (canvas "copy" bug).
  await page.keyboard.type('xyz');
  await page.waitForTimeout(1500);
  expect(await ink()).toBeGreaterThan(before * 0.9);
});

for (const protocol of ['ssh', 'telnet']) {
  test(`${protocol}: Java-free login, connection management, vim, resize, clipboard, CJK and idle`, async ({ page }, info) => {
    const name = `${protocol.toUpperCase()} ${Date.now()}`;
    await login(page, { fresh: true });
    await addConnection(page, name, protocol);
    const listing = await page.request.get('api/connections');
    const profile = (await listing.json()).find(c => c.name === name);
    expect(profile.params.password).toBeUndefined();
    expect(profile.configured_secrets).toContain('password');
    await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await expect.poll(() => visibleInk(page)).toBeGreaterThan(100);
    const terminal = page.locator('#terminal');
    await terminal.click({ position: { x: 30, y: 30 } });
    const prefix = `/tmp/cracamole-${protocol}-${Date.now()}`;
    const marker = `${protocol}-${Date.now()}`;
    await page.keyboard.type(`printf '${marker}' > ${prefix}-keyboard`);
    await page.keyboard.press('Enter');
    await expect.poll(() => remoteFile(`${prefix}-keyboard`)).toBe(marker);
    if (protocol === 'ssh') {
      await page.waitForTimeout(17000);
      await expect(page.locator('#terminal-status')).toHaveText('已連線');
      await page.keyboard.type(`printf '${marker}' > ${prefix}-idle`);
      await page.keyboard.press('Enter');
      await expect.poll(() => remoteFile(`${prefix}-idle`)).toBe(marker);
    }
    await page.keyboard.type(`vim -Nu NONE -n ${prefix}-vim; printf done > ${prefix}-vim-exit`);
    await page.keyboard.press('Enter');
    await page.waitForTimeout(1000);
    await page.keyboard.type('i' + marker);
    await page.keyboard.press('Escape');
    await page.keyboard.type(':wq');
    await page.keyboard.press('Enter');
    await expect.poll(() => remoteFile(`${prefix}-vim`)).toBe(`${marker}\n`);
    // The file is written before vim exits, and vim discards keys typed while it restores the terminal.
    await expect.poll(() => remoteFile(`${prefix}-vim-exit`)).toBe('done');
    await page.keyboard.type(`stty size > ${prefix}-size-before`);
    await page.keyboard.press('Enter');
    await expect.poll(() => remoteFile(`${prefix}-size-before`)).toMatch(/^\d+ \d+\r?\n$/);
    const oldSize = remoteFile(`${prefix}-size-before`).trim();
    await page.keyboard.type(`while [ "$(stty size)" = "${oldSize}" ]; do sleep 0.1; done; stty size > ${prefix}-size-after`);
    await page.keyboard.press('Enter');
    await page.setViewportSize({ width: 1000, height: 700 });
    await expect.poll(() => remoteFile(`${prefix}-size-after`)).toMatch(/^\d+ \d+\r?\n$/);
    expect(remoteFile(`${prefix}-size-after`).trim()).not.toBe(oldSize);
    await page.getByRole('button', { name: '剪貼簿', exact: true }).click();
    await page.locator('#clipboard-text').fill(`printf '${marker}' > ${prefix}-clipboard\n`);
    await page.getByRole('button', { name: '貼上到終端機' }).click();
    await expect.poll(() => remoteFile(`${prefix}-clipboard`)).toBe(marker);
    await page.getByRole('button', { name: '剪貼簿', exact: true }).click();
    await terminal.click({ position: { x: 30, y: 30 } });
    await page.keyboard.type(`printf '\\344\\270\\255\\346\\226\\207' | tee ${prefix}-cjk`);
    await page.keyboard.press('Enter');
    await expect.poll(() => remoteFile(`${prefix}-cjk`)).toBe('中文');
    await expect.poll(() => visibleInk(page)).toBeGreaterThan(100);
    await page.waitForTimeout(300);
    await page.screenshot({ path: info.outputPath(`${protocol}-cjk.png`) });
    await menuClick(page, '#logout');
    await expect(page.locator('#login-view')).toBeVisible();
    expect((await page.request.get('api/connections')).status()).toBe(401);
  });
}

test('Java-free connection editing, credential redaction, restart persistence and deletion', async ({ page, request }) => {
  const name = `Persist ${Date.now()}`;
  await login(page);
  await addConnection(page, name, 'ssh', 'example.invalid');
  await page.getByRole('button', { name: `連線 ${name}`, exact: true }).focus();
  await cardAction(page, name, `編輯 ${name}`);
  const form = page.locator('#connection-form');
  await expect(form.getByLabel('密碼', { exact: true })).toHaveValue('');
  await expect(form.getByText('已設定密碼。留空會保留目前的密碼')).toBeVisible();
  await form.getByLabel('連線名稱').fill(name + ' edited');
  await form.getByRole('button', { name: '儲存', exact: true }).click();
  await expect(page.getByRole('button', { name: `連線 ${name} edited`, exact: true })).toBeVisible();
  compose(['restart', 'web']);
  await ready(request);
  await login(page);
  await expect(page.getByRole('button', { name: `連線 ${name} edited`, exact: true })).toBeVisible();
  await page.getByRole('button', { name: `連線 ${name} edited`, exact: true }).focus();
  await cardAction(page, `${name} edited`, `刪除 ${name} edited`);
  await page.getByRole('button', { name: '刪除這台主機', exact: true }).click();
  await expect(page.getByRole('button', { name: `連線 ${name} edited`, exact: true })).toHaveCount(0);
});

// The docker CLI itself can stall for tens of seconds on a loaded host, so a slow or failed query
// only means "ask again"; how long the shutdown took is read from Docker's own timestamps.
function containerState(id) {
  try {
    return JSON.parse(docker(['inspect', '--format', '{{json .State}}', id]));
  } catch {
    return { Status: 'unknown' };
  }
}

// Read this right after the kill: Docker keeps only its latest 256 events, health checks included.
// The end of the range is rounded down to a whole second, so it has to lie one second ahead.
function lastKillTime(id) {
  const times = docker(['events', '--since', '10m', '--until=-1s', '--filter', `container=${id}`,
    '--filter', 'event=kill', '--format', '{{.TimeNano}}']).trim().split('\n');
  expect(times.at(-1), 'Docker recorded no kill event').toMatch(/^\d+$/);
  return Number(BigInt(times.at(-1)) / 1000000n);
}

for (const signal of ['SIGTERM', 'SIGINT']) {
  test(`Java-free ${signal} shuts down with an active browser SSH session`, async ({ page, request }) => {
    test.slow();
    await ready(request);
    await login(page);
    const name = `Shutdown ${signal} ${Date.now()}`;
    await addConnection(page, name, 'ssh');
    await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
    await page.locator('#terminal').click({ position: { x: 30, y: 30 } });
    const file = `/tmp/cracamole-shutdown-${signal}-${Date.now()}`;
    await page.keyboard.type(`printf ready > ${file}`);
    await page.keyboard.press('Enter');
    await expect.poll(() => remoteFile(file)).toBe('ready');
    const id = compose(['ps', '--quiet', 'web']).trim();
    try {
      compose(['kill', '--signal', signal, 'web']);
      const killed = lastKillTime(id);
      let state;
      await expect.poll(() => (state = containerState(id)).Status, { timeout: 90000 }).toBe('exited');
      expect(state.ExitCode).toBe(0);
      expect(Date.parse(state.FinishedAt) - killed).toBeLessThan(10000);
      await expect(page.locator('#terminal-status')).toHaveText('連線已結束');
    } finally {
      // Not `start`: that does nothing while the container is still stopping, and it would stay down.
      compose(['restart', 'web']);
      await ready(request);
    }
  });
}
