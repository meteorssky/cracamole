// Key vault: management dialog, editor choice and the pre-connect check, against the real API.
// Uses the test-only private keys of proto-ssh.
const { test, expect } = require('@playwright/test');
const AxeBuilder = require('@axe-core/playwright').default;
const fs = require('node:fs');
const path = require('node:path');
const { ready, login, cardAction, menuClick } = require('./helpers');

const fixture = name => fs.readFileSync(
  path.join(__dirname, '../../crates/proto-ssh/tests/fixtures', name), 'utf8');
const PASSPHRASE = 'fixture-passphrase-9f3a';
const unique = label => label + Date.now() + Math.floor(Math.random() * 1000);

test.beforeEach(async ({ request }) => ready(request));

const origin = page => ({ Origin: new URL(page.url()).origin });

async function createKey(page, name, file = 'ed25519') {
  const response = await page.request.post('api/keys', {
    headers: origin(page), data: { name, private_key: fixture(file) },
  });
  expect(response.status()).toBe(201);
  return response.json();
}

async function createConnection(page, name, params) {
  const response = await page.request.post('api/connections', {
    headers: origin(page),
    data: { name, protocol: 'ssh', params: { hostname: '127.0.0.1', port: '1', ...params } },
  });
  expect(response.status()).toBe(201);
  return response.json();
}

async function noSeriousViolations(page, selector) {
  const result = await new AxeBuilder({ page }).include(selector)
    .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
  expect(result.violations.filter(v => ['serious', 'critical'].includes(v.impact))).toEqual([]);
}

test('keys can be added, rejected with field errors, renamed and replaced', async ({ page }) => {
  await login(page);
  await menuClick(page, '#open-keys');
  const dialog = page.getByRole('dialog', { name: '金鑰庫' });
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: '新增金鑰' }).click();
  const key = dialog.getByLabel('私鑰', { exact: true });
  const passphrase = dialog.getByLabel('密語', { exact: true });
  const name = unique('金鑰甲');
  const save = dialog.getByRole('button', { name: '新增金鑰' });

  await dialog.getByLabel('金鑰名稱').fill(name);
  await key.fill('not a private key');
  await save.click();
  await expect(key).toHaveAttribute('aria-invalid', 'true');
  await expect(dialog.getByText('無法讀取私鑰')).toBeVisible();
  await expect(key).toHaveValue('');

  await key.fill(fixture('ed25519_encrypted'));
  await passphrase.fill('wrong-passphrase');
  await save.click();
  await expect(passphrase).toHaveAttribute('aria-invalid', 'true');
  await expect(dialog.getByText('密語不正確')).toBeVisible();
  await expect(key).toHaveValue('');
  await expect(passphrase).toHaveValue('');
  await expect(dialog.getByText('私鑰與密語欄位已清空')).toBeVisible();

  await key.fill(fixture('ed25519_encrypted'));
  await passphrase.fill(PASSPHRASE);
  await save.click();
  const row = dialog.getByRole('listitem').filter({ hasText: name });
  await expect(row).toContainText('ssh-ed25519');
  await expect(row).toContainText('有密語');
  await expect(row).toContainText('未被使用');
  await expect(row).toContainText(/SHA256:\S{8}…\S{6}/);

  // Same name again.
  await dialog.getByRole('button', { name: '新增金鑰' }).click();
  await dialog.getByLabel('金鑰名稱').fill(name.toUpperCase());
  await key.fill(fixture('rsa'));
  await save.click();
  await expect(dialog.getByText('已有同名的金鑰')).toBeVisible();
  await expect(dialog.getByLabel('金鑰名稱')).toHaveAttribute('aria-invalid', 'true');
  await dialog.getByRole('button', { name: '返回清單' }).click();

  // Rename without sending any secret.
  const renamed = name + '改';
  await dialog.getByRole('button', { name: '編輯金鑰 ' + name }).click();
  await expect(dialog.getByLabel('新的私鑰（留空不更換）')).toHaveValue('');
  await dialog.getByLabel('金鑰名稱').fill(renamed);
  const rename = page.waitForRequest(r => r.method() === 'PUT' && r.url().includes('/api/keys/'));
  await dialog.getByRole('button', { name: '儲存變更' }).click();
  expect((await rename).postDataJSON()).toEqual({ name: renamed });
  await expect(dialog.getByRole('button', { name: '編輯金鑰 ' + renamed })).toBeFocused();

  // Replace the content, loading it from a file.
  await dialog.getByRole('button', { name: '編輯金鑰 ' + renamed }).click();
  await dialog.getByLabel('載入檔案').setInputFiles({
    name: 'other.pem', mimeType: 'text/plain', buffer: Buffer.from(fixture('rsa')),
  });
  await expect(dialog.getByLabel('新的私鑰（留空不更換）')).toHaveValue(/PRIVATE KEY/);
  await expect(dialog.getByLabel('金鑰名稱')).toHaveValue(renamed);
  await dialog.getByRole('button', { name: '儲存變更' }).click();
  const replaced = dialog.getByRole('listitem').filter({ hasText: renamed });
  await expect(replaced).toContainText('ssh-rsa');
  await expect(replaced).toContainText('無密語');
  await noSeriousViolations(page, '#keys-dialog');

  const stored = await page.evaluate(() =>
    JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage }) + location.href);
  expect(stored).not.toMatch(/PRIVATE KEY|fixture-passphrase/);
});

test('loading a file prefills the name, and closing clears the secret fields', async ({ page }) => {
  await login(page);
  await menuClick(page, '#open-keys');
  const dialog = page.getByRole('dialog', { name: '金鑰庫' });
  await dialog.getByRole('button', { name: '新增金鑰' }).click();
  await dialog.getByLabel('載入檔案').setInputFiles({
    name: 'prod-deploy.pem', mimeType: 'text/plain', buffer: Buffer.from(fixture('ed25519')),
  });
  await expect(dialog.getByLabel('金鑰名稱')).toHaveValue('prod-deploy');
  await dialog.getByLabel('密語', { exact: true }).fill(PASSPHRASE);
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await expect(page.locator('#key-private')).toHaveValue('');
  await expect(page.locator('#key-passphrase')).toHaveValue('');
});

test('a key in use cannot be deleted and the hosts are listed', async ({ page }) => {
  await login(page);
  const name = unique('使用中金鑰');
  const key = await createKey(page, name);
  const hosts = [unique('主機甲'), unique('主機乙')];
  for (const host of hosts) await createConnection(page, host, { 'key-id': key.id });
  await page.reload();
  const card = page.locator('#connections-list').getByRole('article').filter({ hasText: hosts[0] });
  await expect(card).toContainText('使用金鑰：' + name);
  await menuClick(page, '#open-keys');
  const dialog = page.getByRole('dialog', { name: '金鑰庫' });
  await expect(dialog.getByRole('listitem').filter({ hasText: name })).toContainText('2 台主機使用中');
  await dialog.getByRole('button', { name: '刪除金鑰 ' + name }).click();
  await page.getByRole('button', { name: '刪除這把金鑰' }).click();
  const alert = dialog.getByRole('alert');
  await expect(alert).toContainText('仍有 2 台主機使用');
  for (const host of hosts) await expect(alert).toContainText(host);
  await expect(dialog.getByRole('button', { name: '編輯金鑰 ' + name })).toBeVisible();
  await noSeriousViolations(page, '#keys-dialog');

  // An unused key is deleted after confirmation.
  const unused = unique('閒置金鑰');
  await createKey(page, unused, 'rsa');
  await dialog.getByRole('button', { name: '關閉金鑰庫' }).click();
  await menuClick(page, '#open-keys');
  await dialog.getByRole('button', { name: '刪除金鑰 ' + unused }).click();
  await page.getByRole('button', { name: '刪除這把金鑰' }).click();
  await expect(dialog.getByRole('button', { name: '刪除金鑰 ' + unused })).toHaveCount(0);
});

test('editor keeps every method\'s input and sends exactly one kind of credential', async ({ page, browserName }) => {
  await login(page);
  const keyName = unique('編輯器金鑰');
  const host = unique('切換主機');
  await page.reload();
  await page.getByRole('button', { name: '新增連線', exact: true }).click();
  const editor = page.locator('#connection-editor');
  await editor.getByRole('radio', { name: 'SSH', exact: true }).focus();
  await page.keyboard.press('Space');
  await editor.getByLabel('連線名稱').fill(host);
  await editor.getByLabel('主機名稱或 IP').fill('127.0.0.1');
  const auth = name => editor.getByRole('radio', { name }).focus().then(() =>
    page.keyboard.press('Space'));
  await auth('密碼驗證');
  await editor.getByLabel('密碼', { exact: true }).fill('typed-password');
  await auth('私鑰驗證');
  await editor.getByLabel('私鑰（可選）').fill('typed-private-key');
  await editor.getByLabel('私鑰密語').fill('typed-passphrase');
  await auth('金鑰庫驗證');
  await expect(editor.getByLabel('密碼', { exact: true })).toBeHidden();
  await expect(editor.getByLabel('私鑰（可選）')).toBeHidden();
  // Nothing selected yet: saving is blocked on the field.
  await editor.getByRole('button', { name: '儲存', exact: true }).click();
  await expect(editor.getByLabel('金鑰', { exact: true })).toHaveAttribute('aria-invalid', 'true');

  // Adding from the editor selects the new key and returns focus.
  const manage = editor.locator('#manage-keys');
  await manage.click();
  const dialog = page.getByRole('dialog', { name: '金鑰庫' });
  const add = dialog.getByRole('button', { name: '新增金鑰' });
  if (await dialog.getByLabel('私鑰', { exact: true }).isHidden()) await add.click();
  await dialog.getByLabel('金鑰名稱').fill(keyName);
  await dialog.getByLabel('私鑰', { exact: true }).fill(fixture('ed25519'));
  await add.click();
  await expect(dialog.getByRole('button', { name: '編輯金鑰 ' + keyName })).toBeVisible();
  await dialog.getByRole('button', { name: '關閉金鑰庫' }).click();
  await expect(manage).toBeFocused();
  const select = editor.getByLabel('金鑰', { exact: true });
  await expect(select.locator('option:checked')).toContainText(keyName);
  await expect(select.locator('option:checked')).toContainText(/SHA256:\S{8}…\S{6}/);
  // Firefox on Windows crashes while the connection editor is scanned or filled right after a
  // scan (also with the assets from before the key vault); the scan runs in the other engines.
  if (browserName !== 'firefox') await noSeriousViolations(page, '#connection-editor');

  await auth('密碼驗證');
  await expect(editor.getByLabel('密碼', { exact: true })).toHaveValue('typed-password');
  await auth('私鑰驗證');
  await expect(editor.getByLabel('私鑰（可選）')).toHaveValue('typed-private-key');
  await expect(editor.getByLabel('私鑰密語')).toHaveValue('typed-passphrase');
  await auth('金鑰庫驗證');
  await expect(select.locator('option:checked')).toContainText(keyName);

  const created = page.waitForRequest(r => r.method() === 'POST' && r.url().endsWith('/api/connections'));
  await editor.getByRole('button', { name: '儲存', exact: true }).click();
  const params = (await created).postDataJSON().params;
  expect(params['key-id']).toBeTruthy();
  for (const secret of ['password', 'private-key', 'passphrase']) {
    expect(Object.keys(params)).not.toContain(secret);
  }
  await expect(editor).toBeHidden();

  // Editing preselects the vault; switching to a password drops the reference.
  await cardAction(page, host, '編輯 ' + host);
  await expect(editor.getByRole('radio', { name: '金鑰庫驗證' })).toBeChecked();
  await expect(select.locator('option:checked')).toContainText(keyName);
  await auth('密碼驗證');
  await editor.getByLabel('密碼', { exact: true }).fill('new-password');
  const toPassword = page.waitForRequest(r => r.method() === 'PUT' && r.url().includes('/api/connections/'));
  await editor.getByRole('button', { name: '儲存', exact: true }).click();
  const updated = (await toPassword).postDataJSON().params;
  expect(updated).toMatchObject({ password: 'new-password' });
  expect(Object.keys(updated)).not.toContain('key-id');
  await expect(editor).toBeHidden();

  // Back to the vault, then change protocol: no key-id outside SSH.
  await cardAction(page, host, '編輯 ' + host);
  await auth('金鑰庫驗證');
  await select.selectOption(params['key-id']);
  await editor.getByRole('button', { name: '儲存', exact: true }).click();
  await expect(editor).toBeHidden();
  await cardAction(page, host, '編輯 ' + host);
  await editor.getByRole('radio', { name: 'Telnet', exact: true }).focus();
  await page.keyboard.press('Space');
  await expect(editor.getByRole('radio', { name: '金鑰庫驗證' })).toBeHidden();
  await expect(select).toBeHidden();
  const toTelnet = page.waitForRequest(r => r.method() === 'PUT' && r.url().includes('/api/connections/'));
  await editor.getByRole('button', { name: '儲存', exact: true }).click();
  expect(Object.keys((await toTelnet).postDataJSON().params)).not.toContain('key-id');
  await expect(editor).toBeHidden();
});

test('a missing key blocks the connection and must be reselected', async ({ page }) => {
  await login(page);
  const key = await createKey(page, unique('失效金鑰'));
  const host = unique('失效主機');
  await createConnection(page, host, { 'key-id': key.id });
  // The server refuses to delete a referenced key, so simulate a hand-edited key file.
  await page.route('**/api/keys', route => route.fulfill({ json: [] }));
  let sockets = 0;
  page.on('websocket', () => { sockets += 1; });
  await page.reload();
  const card = page.locator('#connections-list').getByRole('article').filter({ hasText: host });
  await expect(card).toContainText('金鑰已不存在');
  await page.getByRole('button', { name: '連線 ' + host, exact: true }).click();
  const overlay = page.locator('#overlay');
  await expect(overlay.getByRole('heading', { name: '金鑰已不存在' })).toBeVisible();
  await overlay.getByRole('button', { name: '重新連線' }).click();
  await expect(overlay.getByRole('heading', { name: '金鑰已不存在' })).toBeVisible();
  expect(sockets).toBe(0);

  await overlay.getByRole('button', { name: '編輯連線' }).click();
  const editor = page.locator('#connection-editor');
  await expect(editor.getByText('金鑰已不存在，請重新選擇。')).toBeVisible();
  let writes = 0;
  page.on('request', r => { if (r.method() === 'PUT') writes += 1; });
  await editor.getByRole('button', { name: '儲存', exact: true }).click();
  await expect(editor).toBeVisible();
  await expect(editor.getByLabel('金鑰', { exact: true })).toHaveAttribute('aria-invalid', 'true');
  expect(writes).toBe(0);
});

test('an unreadable key list also blocks the tunnel', async ({ page }) => {
  await login(page);
  const key = await createKey(page, unique('讀取失敗金鑰'));
  const host = unique('讀取失敗主機');
  await createConnection(page, host, { 'key-id': key.id });
  await page.route('**/api/keys', route => route.fulfill({ status: 500, json: { error: '失敗' } }));
  let sockets = 0;
  page.on('websocket', () => { sockets += 1; });
  await page.reload();
  await page.getByRole('button', { name: '連線 ' + host, exact: true }).click();
  await expect(page.locator('#overlay').getByRole('heading', {
    name: '無法確認這條連線使用的金鑰',
  })).toBeVisible();
  expect(sockets).toBe(0);
});
