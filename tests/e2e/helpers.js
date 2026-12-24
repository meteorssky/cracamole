// Shared by the Playwright specs: fixture access (docker compose / ssh) and common UI actions.
const { expect } = require('@playwright/test');
const { execFileSync } = require('node:child_process');
const path = require('node:path');

const PASSWORD = 'fixture-admin-password-2026';
const SSH_OPTIONS = ['-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5'];

// POSIX single-quote escaping for one shell word.
function shellQuote(value) {
  return "'" + String(value).split("'").join("'\\''") + "'";
}

function run(command, args) {
  return execFileSync(command, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 30000 });
}

// The docker CLI on the fixture host, over ssh when that host is remote.
function docker(args) {
  const remote = process.env.CRACAMOLE_E2E_SSH;
  return remote
    ? run('ssh', [...SSH_OPTIONS, remote, ['docker', ...args].map(shellQuote).join(' ')])
    : run('docker', args);
}

function compose(args) {
  const remote = process.env.CRACAMOLE_E2E_SSH;
  const directory = process.env.CRACAMOLE_E2E_REMOTE_DIR;
  if (remote && !directory) throw new Error('CRACAMOLE_E2E_REMOTE_DIR is required');
  const file = remote ? `${directory}/docker/compose.e2e.yml` : path.resolve(__dirname, '../../docker/compose.e2e.yml');
  return docker(['compose', '-p', 'cracamole-e2e', '-f', file, ...args]);
}

// Contents of a file inside a fixture container ('' when it does not exist yet).
function remoteFile(file, service = 'backend') {
  const container = service === 'rdp'
    ? process.env.CRACAMOLE_E2E_RDP_CONTAINER
    : process.env.CRACAMOLE_E2E_BACKEND_CONTAINER;
  try {
    if (container) {
      return run('ssh', [...SSH_OPTIONS, process.env.CRACAMOLE_E2E_SSH, `docker exec ${container} cat ${shellQuote(file)}`]);
    }
    return compose(['exec', '-T', service, 'cat', file]);
  } catch {
    return '';
  }
}

// Run a shell command as the RDP session user inside the xrdp fixture.
function rdpExec(script) {
  const container = process.env.CRACAMOLE_E2E_RDP_CONTAINER;
  const inner = ['exec', '-u', 'tester', '-e', 'DISPLAY=:10', container || 'rdp', 'sh', '-c', script];
  if (container) {
    return run('ssh', [...SSH_OPTIONS, process.env.CRACAMOLE_E2E_SSH, ['docker', ...inner].map(shellQuote).join(' ')]);
  }
  return compose([...inner.slice(0, 5), 'rdp', 'sh', '-c', script]);
}

async function ready(request) {
  await expect
    .poll(
      async () => {
        try {
          return (await request.get('health', { timeout: 3000 })).status();
        } catch {
          return 0;
        }
      },
      { timeout: 90000 },
    )
    .toBe(200);
}

// The server allows 10 login attempts per IP per minute, so tests share one signed-in session.
// Pass { fresh: true } when the test signs out (which ends the shared session) or tests the login itself.
let sharedCookies = null;

async function loginWithForm(page) {
  await page.goto('./');
  const loginForm = page.locator('#login-form');
  await loginForm.getByLabel('管理員帳號').fill('admin');
  await loginForm.getByLabel('密碼', { exact: true }).fill(PASSWORD);
  // Tests that sign out log in again; a run of them can pass the limit. The window is a fixed
  // 60 s from the first attempt, so wait it out once instead of failing the test.
  for (let attempt = 0; ; attempt += 1) {
    const response = page.waitForResponse(r => r.url().endsWith('/api/login') && r.request().method() === 'POST');
    await page.getByRole('button', { name: '登入', exact: true }).click();
    if ((await response).status() !== 429 || attempt >= 1) break;
    await page.waitForTimeout(61000);
  }
  await expect(page.locator('#workspace')).toBeVisible();
}

async function login(page, { fresh = false } = {}) {
  if (!fresh && sharedCookies) {
    await page.context().addCookies(sharedCookies);
    await page.goto('./');
    const workspace = page.locator('#workspace');
    const loginView = page.locator('#login-view');
    await expect.poll(async () => (await workspace.isVisible()) || (await loginView.isVisible())).toBe(true);
    if (await workspace.isVisible()) return;
    await page.context().clearCookies(); // the shared session ended (for example the server restarted)
  }
  await loginWithForm(page);
  if (!fresh) sharedCookies = await page.context().cookies();
}

// Number of "inked" (bright) pixels in the terminal, or in `clip` (a page-coordinate rectangle).
// Stop the default area just above the status bar so its top border never counts as remote output.
async function terminalClip(page) {
  const box = await page.locator('#terminal').boundingBox();
  const bar = page.locator('#statusbar');
  const barBox = (await bar.isVisible()) ? await bar.boundingBox() : null;
  // A few pixels of margin: the bar's top border (and subpixel rounding) would otherwise add a full
  // bright row, which alone passes the usual "something was drawn" thresholds.
  const bottom = barBox ? Math.min(box.y + box.height, Math.floor(barBox.y) - 4) : box.y + box.height;
  return { x: box.x, y: box.y, width: box.width, height: Math.max(1, bottom - box.y) };
}

async function visibleInk(page, clip) {
  const screenshot = await page.screenshot({ clip: clip || await terminalClip(page) });
  return page.evaluate(async encoded => {
    const image = new Image();
    image.src = 'data:image/png;base64,' + encoded;
    await image.decode();
    const canvas = document.createElement('canvas');
    canvas.width = image.width;
    canvas.height = image.height;
    const context = canvas.getContext('2d');
    context.drawImage(image, 0, 0);
    const pixels = context.getImageData(0, 0, canvas.width, canvas.height).data;
    let ink = 0;
    for (let i = 0; i < pixels.length; i += 4) {
      if (pixels[i + 3] && pixels[i] + pixels[i + 1] + pixels[i + 2] > 100) ink++;
    }
    return ink;
  }, screenshot.toString('base64'));
}

// options: { ignoreCert: false } leaves RDP certificate checking on; { certPin } pre-sets a trusted fingerprint.
const protocolLabel = protocol => ({ ssh: 'SSH', telnet: 'Telnet', rdp: 'RDP', vnc: 'VNC' })[protocol];
async function selectProtocol(form, protocol) {
  const radio = form.getByRole('radio', { name: protocolLabel(protocol), exact: true });
  await radio.focus();
  await radio.press('Space');
}

async function addConnection(page, name, protocol, host = 'backend', port = '', password = 'tester-pw', options = {}) {
  await page.getByRole('button', { name: '新增連線', exact: true }).click();
  const form = page.locator('#connection-form');
  await form.getByLabel('連線名稱').fill(name);
  await selectProtocol(form, protocol);
  await form.getByLabel('主機名稱或 IP').fill(host);
  if (port) await form.getByLabel('連接埠').fill(String(port));
  await form.getByLabel('帳號', { exact: true }).fill('tester');
  await form.getByLabel('密碼', { exact: true }).fill(password);
  // Narrow layouts fold the trust and advanced column, which holds the fields filled below.
  const extra = form.locator('#editor-extra-toggle');
  if (await extra.isVisible() && await extra.getAttribute('aria-expanded') !== 'true') await extra.click();
  if (protocol === 'rdp') {
    // The xrdp fixture has no NLA, so the default security mode (nla) cannot reach it.
    // TLS requires a verified certificate: pin the fixture's own fingerprint unless the
    // caller wants to exercise the unverified-certificate flow (ignoreCert: false).
    await form.getByLabel('安全性').selectOption('tls');
    const pin = options.certPin || (options.ignoreCert !== false
      ? rdpExec('openssl x509 -in /etc/xrdp/cert.pem -noout -fingerprint -sha256').split('=')[1].trim()
      : '');
    if (pin) await form.getByLabel('已信任的伺服器憑證指紋（SHA-256）').fill(pin);
  }
  if (protocol === 'ssh' && options.hostKey) {
    await form.getByLabel('主機金鑰（known_hosts）').fill(options.hostKey);
  }
  if (protocol === 'telnet') {
    await form.getByLabel('登入成功提示').fill(':~[$] ');
    await form.getByLabel('登入失敗提示').fill('Login incorrect');
  }
  await form.getByRole('button', { name: '儲存', exact: true }).click();
  await expect(page.locator('#connection-editor')).not.toBeVisible();
  await expect(page.getByRole('button', { name: `連線 ${name}`, exact: true })).toBeVisible();
}

// Card actions live in the card's "⋯" menu; `label` is the menu item's accessible name.
async function cardAction(page, name, label, { card = page } = {}) {
  const trigger = card.getByRole('button', { name: `${name} 的更多動作`, exact: true });
  const item = page.getByRole('menuitem', { name: label, exact: true });
  // Right after a save the list is drawn again, which replaces the card and closes its menu, so an
  // interrupted attempt starts over. Nothing is repeated once the menu item has been clicked.
  await expect(async () => {
    if (!await item.isVisible()) {
      // Scrolling the list closes the menu, and the scroll event arrives a frame late: let it pass first.
      await trigger.scrollIntoViewIfNeeded({ timeout: 5000 });
      await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
      await trigger.click({ timeout: 5000 });
    }
    await item.click({ timeout: 2000 });
  }).toPass({ timeout: 30000 });
}

// Toolbar actions that live in the "more" menu.
async function menuClick(page, selector) {
  await page.locator('#toolbar-more').click();
  await page.locator(selector).click();
}

module.exports = { menuClick, cardAction, PASSWORD, docker, compose, remoteFile, rdpExec, ready, login, visibleInk, addConnection, shellQuote, selectProtocol, protocolLabel };
