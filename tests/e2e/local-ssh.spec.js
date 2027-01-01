// Windows 本機跨介面回歸：Rust SSH fixture 與 Rust Web 服務由外層測試啟動。
const { test, expect } = require('@playwright/test');
const { generateKeyPairSync } = require('node:crypto');
const { login, ready, visibleInk, cardAction, menuClick } = require('./helpers');

test.skip(!process.env.CRACAMOLE_LOCAL_SSH_PORT, '需由 Rust 本機 SSH 測試啟動 fixture');

test('local SSH renders composited terminal and closes normally', async ({ page, request }) => {
  await ready(request);
  await page.addInitScript(() => {
    localStorage.setItem('cracamole.keepSessions', '1'); // this test covers「切換即中斷」
    const NativeWebSocket = window.WebSocket;
    window.__testCloseCodes = [];
    window.__testClipboardDenied = false;
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: {
      readText: async () => {
        if (window.__testClipboardDenied) throw new Error('fixture denied');
        return 'fixture-quick-paste';
      },
    } });
    window.WebSocket = class extends NativeWebSocket {
      constructor(...args) {
        super(...args);
        this.addEventListener('close', event => window.__testCloseCodes.push(event.code));
      }
    };
  });
  await login(page);
  const logsButton = page.locator('#toolbar-more'); // focus returns here
  await menuClick(page, '#open-logs');
  const logsDialog = page.getByRole('dialog', { name: '系統日誌' });
  await expect(logsDialog.getByRole('button', { name: '關閉', exact: true }).first()).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(logsButton).toBeFocused();
  await page.getByRole('button', { name: '新增連線', exact: true }).click();
  const draftEditor = page.getByRole('dialog', { name: '新增連線' });
  await draftEditor.getByLabel('主機名稱或 IP').fill('127.0.0.1');
  await draftEditor.getByLabel('連接埠').fill(process.env.CRACAMOLE_LOCAL_SSH_PORT);
  await draftEditor.getByLabel('密碼', { exact: true }).fill('never-send-to-probe');
  const probeRequest = page.waitForRequest(req => req.method() === 'POST' && req.url().endsWith('/api/identity-probe'));
  await draftEditor.getByRole('button', { name: '探測主機身分' }).click();
  expect((await probeRequest).postDataJSON()).toEqual({ protocol: 'ssh', hostname: '127.0.0.1', port: process.env.CRACAMOLE_LOCAL_SSH_PORT });
  await expect(draftEditor.getByRole('status')).toContainText('尚未比對已保存信任');
  await draftEditor.getByRole('button', { name: '已核對，填入信任設定' }).click();
  let identityConfirm = page.getByRole('dialog', { name: '確認主機身分' });
  await identityConfirm.getByRole('button', { name: '取消' }).click();
  await expect(draftEditor.locator('[name="host-key"]')).toHaveValue('');
  await draftEditor.getByRole('button', { name: '已核對，填入信任設定' }).click();
  identityConfirm = page.getByRole('dialog', { name: '確認主機身分' });
  await identityConfirm.getByRole('button', { name: '已核對，填入設定' }).click();
  await expect(draftEditor.locator('[name="host-key"]')).toHaveValue(process.env.CRACAMOLE_LOCAL_SSH_KEY);
  await draftEditor.getByRole('button', { name: '取消' }).click();
  const response = await page.request.post('api/connections', {
    headers: { Origin: new URL(page.url()).origin },
    data: {
      name: 'Local SSH regression', protocol: 'ssh',
      params: { hostname: '127.0.0.1', port: process.env.CRACAMOLE_LOCAL_SSH_PORT,
        username: 'alice', password: 'secret', 'host-key': process.env.CRACAMOLE_LOCAL_SSH_KEY },
    },
  });
  expect(response.status()).toBe(201);
  const firstId = (await response.json()).id;
  const other = await page.request.post('api/connections', {
    headers: { Origin: new URL(page.url()).origin },
    data: {
      name: '另一台測試主機', protocol: 'ssh',
      params: { hostname: '127.0.0.1', port: process.env.CRACAMOLE_LOCAL_SSH_PORT,
        username: 'alice', password: 'secret', 'host-key': process.env.CRACAMOLE_LOCAL_SSH_KEY,
        'read-only': 'true' },
    },
  });
  expect(other.status()).toBe(201);
  const secondId = (await other.json()).id;
  await page.reload();
  await page.getByRole('button', { name: '連線 Local SSH regression', exact: true }).focus();
  await cardAction(page, 'Local SSH regression', '編輯 Local SSH regression');
  const editor = page.getByRole('dialog', { name: '編輯連線' });
  const probe = editor.getByRole('button', { name: '探測主機身分' });
  await probe.click();
  await expect(editor.getByRole('status')).toContainText('與已保存的信任相符');
  await editor.getByLabel('主機名稱或 IP').fill('localhost');
  await expect(probe).toBeEnabled();
  await expect(editor.getByRole('status')).toBeHidden();
  await editor.getByRole('button', { name: '取消' }).click();
  await page.getByRole('button', { name: '連線 Local SSH regression', exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await expect(page.locator('.conn-group__title').filter({ hasText: '未分類（無群組）（2）' })).toContainText('1 已連線');
  await expect.poll(() => visibleInk(page), { timeout: 20000 }).toBeGreaterThan(100);
  await page.getByRole('button', { name: '開啟連線庫' }).click();
  await page.getByRole('button', { name: '連線 另一台測試主機' }).click();
  const switchDialog = page.getByRole('dialog', { name: '切換連線？' });
  await expect(switchDialog.getByRole('button', { name: '取消' })).toBeFocused();
  await switchDialog.getByRole('button', { name: '取消' }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem('cracamole-recent')))).toEqual([firstId]);
  const back = page.goBack();
  const backDialog = page.getByRole('dialog', { name: '返回連線庫？' });
  await expect(backDialog).toBeVisible();
  await backDialog.getByRole('button', { name: '取消' }).click();
  await back;
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  const prevented = await page.evaluate(() => {
    const event = new Event('beforeunload', { cancelable: true });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  });
  expect(prevented).toBe(true);
  const prompt = page.waitForEvent('dialog');
  // 取消 beforeunload 後不會發生導覽；Playwright 的 reload 會等待至逾時。
  const reload = page.reload({ timeout: 1500 }).catch(error => {
    if (error.name !== 'TimeoutError' && !error.message.includes('ERR_ABORTED') &&
        !error.message.includes('navigation cancelled by beforeunload dialog')) throw error;
  });
  const unloadDialog = await prompt;
  expect(unloadDialog.type()).toBe('beforeunload');
  await unloadDialog.dismiss();
  await reload;
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await page.getByRole('button', { name: '連線 Local SSH regression' }).click();
  await page.getByRole('button', { name: '貼上本機剪貼簿' }).click();
  await page.getByRole('button', { name: '剪貼簿', exact: true }).click();
  await page.getByLabel('剪貼簿內容').fill('fixture-panel-paste');
  await page.getByLabel('剪貼簿內容').press('Control+Enter');
  await expect(page.getByLabel('剪貼簿內容')).toBeHidden();
  await expect(page.getByRole('textbox', { name: '遠端文字輸入' })).toBeFocused();
  await page.evaluate(() => { window.__testClipboardDenied = true; });
  await page.getByRole('button', { name: '貼上本機剪貼簿' }).click();
  // 讀取被拒絕（或非 secure context）時直接展開面板供手動貼上。
  await expect(page.getByLabel('剪貼簿內容')).toBeFocused();
  await page.getByLabel('剪貼簿內容').press('Escape');
  await page.locator('#terminal').click({ position: { x: 30, y: 30 } });
  // 桌面焦點須停在可編輯元素，Windows 才能切換輸入法；組字完成的文字要送到遠端。
  const desktopInput = page.getByRole('textbox', { name: '遠端文字輸入' });
  await expect(desktopInput).toBeFocused();
  await page.mouse.move(200, 200);
  await expect(desktopInput).toBeFocused();
  if (test.info().project.name === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    await page.evaluate(() => {
      window.__testSent = [];
      const send = WebSocket.prototype.send;
      WebSocket.prototype.send = function (data) { window.__testSent.push(String(data)); return send.call(this, data); };
    });
    await cdp.send('Input.imeSetComposition', { text: 'ㄓ', selectionStart: 1, selectionEnd: 1 });
    await cdp.send('Input.insertText', { text: '中' });
    const keysym = String(0x01000000 + '中'.codePointAt(0));
    await expect.poll(() => page.evaluate(expected =>
      window.__testSent.join('').split(expected).length - 1, `3.key,${keysym.length}.${keysym},1.1;`)).toBe(1);
  }
  await page.keyboard.type('browser-test');
  await page.keyboard.press('Control+k');
  await expect(page.getByRole('searchbox', { name: '搜尋連線' })).toBeFocused();
  await page.getByRole('button', { name: '收合連線庫' }).click();
  await page.locator('#terminal').click({ position: { x: 30, y: 30 } });
  await page.locator('.terminal-pane').dispatchEvent('pointerdown', { pointerType: 'touch' });
  const mobile = page.getByRole('textbox', { name: '遠端文字輸入' });
  await expect(mobile).toBeFocused();
  await mobile.evaluate(element => {
    element.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    element.value = '行動輸入🙂';
    element.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true }));
    element.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '行動輸入🙂' }));
    element.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertCompositionText' }));
    element.dispatchEvent(new InputEvent('beforeinput', { bubbles: true, cancelable: true, inputType: 'deleteContentBackward' }));
  });
  await page.keyboard.press('Control+k');
  await expect(page.getByRole('searchbox', { name: '搜尋連線' })).toBeFocused();
  await page.getByRole('button', { name: '收合連線庫' }).click();
  await page.waitForTimeout(500);
  await page.getByRole('button', { name: '開啟連線庫' }).click();
  await page.getByRole('button', { name: '連線 另一台測試主機' }).click();
  await page.getByRole('dialog', { name: '切換連線？' })
    .getByRole('button', { name: '中斷並切換' }).click();
  await expect(page.locator('#terminal-name')).toHaveText('另一台測試主機');
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await expect(page.getByRole('button', { name: '貼上本機剪貼簿' })).toBeDisabled();
  await page.getByRole('button', { name: '剪貼簿', exact: true }).click();
  await expect(page.getByRole('button', { name: '貼上到終端機' })).toBeDisabled();
  await page.getByLabel('剪貼簿內容').press('Escape');
  await expect(page.getByLabel('剪貼簿內容')).toBeHidden();
  await page.getByRole('button', { name: '最近連線 Local SSH regression' }).click();
  await page.getByRole('dialog', { name: '切換連線？' })
    .getByRole('button', { name: '取消' }).click();
  await expect(page.locator('#terminal-name')).toHaveText('另一台測試主機');
  const backAgain = page.goBack();
  await page.getByRole('dialog', { name: '返回連線庫？' })
    .getByRole('button', { name: '中斷並返回' }).click();
  await backAgain;
  await expect(page.locator('#terminal-status')).toHaveText('未連線');
  await expect.poll(() => page.evaluate(() => window.__testCloseCodes)).toEqual([1000, 1000]);
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem('cracamole-recent'))))
    .toEqual([firstId, secondId]);
  await page.reload();
  await expect(page.getByRole('button', { name: '最近連線 另一台測試主機' })).toBeVisible();
  const names = await page.getByRole('button', { name: /^連線 (Local SSH regression|另一台測試主機)$/ }).allTextContents();
  expect(names).toEqual(['另一台測試主機', 'Local SSH regression']);

  const { publicKey } = generateKeyPairSync('ed25519');
  const raw = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
  const wrongKey = 'ssh-ed25519 ' + Buffer.concat([
    Buffer.from('0000000b7373682d6564323535313900000020', 'hex'), raw,
  ]).toString('base64');
  for (const [name, hostKey] of [['待核對測試', ''], ['身分不符測試', wrongKey]]) {
    const created = await page.request.post('api/connections', {
      headers: { Origin: new URL(page.url()).origin },
      data: { name, protocol: 'ssh', params: {
        hostname: '127.0.0.1', port: process.env.CRACAMOLE_LOCAL_SSH_PORT,
        username: 'alice', password: 'secret', ...(hostKey ? { 'host-key': hostKey } : {}),
      } },
    });
    expect(created.status()).toBe(201);
  }
  await page.reload();
  for (const [name, status, heading] of [
    ['待核對測試', '待核對身分', '尚未信任 SSH 主機金鑰'],
    ['身分不符測試', '身分不符', '主機金鑰已變更或遭撤銷'],
  ]) {
    await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
    await expect(page.locator('#overlay-title')).toHaveText(heading);
    await expect(page.locator('#terminal-status')).toHaveText(status);
    await page.getByRole('button', { name: '回到連線庫' }).click();
    const row = page.getByRole('article').filter({
      has: page.getByRole('button', { name: `連線 ${name}`, exact: true }),
    });
    await expect(row).toContainText(status);
    if (status === '身分不符') {
      await expect(row).toContainText('已保存指紋');
      await expect(row).not.toContainText('已信任');
    }
  }
});

test('retained sessions stay connected while switching hosts', async ({ page, request }) => {
  await ready(request);
  await page.addInitScript(() => {
    const NativeWebSocket = window.WebSocket;
    window.__testSockets = [];
    window.WebSocket = class extends NativeWebSocket {
      constructor(...args) {
        super(...args);
        window.__testSockets.push(this);
      }
    };
  });
  const openSockets = () => page.evaluate(() => window.__testSockets.filter(socket => socket.readyState === 1).length);
  const openHost = async name => {
    await page.getByRole('button', { name: '開啟連線庫' }).click();
    await page.getByRole('button', { name: `連線 ${name}`, exact: true }).click();
    await expect(page.locator('#terminal-name')).toHaveText(name);
    await expect(page.locator('#terminal-status')).toHaveText('已連線');
  };
  await login(page);
  await page.locator('#toolbar-more').click();
  await page.locator('#keep-3').click();
  await page.getByRole('button', { name: '連線 Local SSH regression', exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await openHost('另一台測試主機');
  await openHost('Local SSH regression');
  // 沒有確認對話框、沒有重新建立連線。
  expect(await page.evaluate(() => window.__testSockets.length)).toBe(2);
  expect(await openSockets()).toBe(2);
  await expect(page.locator('.terminal-pane')).toHaveCount(2);
  await expect(page.locator('.terminal-pane:not([data-hidden])')).toHaveCount(1);
  await expect.poll(() => visibleInk(page), { timeout: 20000 }).toBeGreaterThan(100);
  // 工具列上的操作按鈕只顯示圖示，名稱留給螢幕報讀器與提示；連線庫保留文字。
  const toolbar = page.locator('#statusbar');
  for (const [id, name] of [['quick-paste', '貼上本機剪貼簿'], ['toggle-fullscreen', '全螢幕'], ['disconnect', '中斷連線']]) {
    await expect(toolbar.getByRole('button', { name, exact: true })).toBeVisible();
    await expect(page.locator(`#${id}`)).toHaveAttribute('title', name);
    expect((await page.locator(`#${id} .statusbar__label`).boundingBox()).width).toBeLessThanOrEqual(1);
    await expect(page.locator(`#${id} .statusbar__icon`)).toBeVisible();
  }
  expect((await page.locator('#toggle-library .statusbar__label').boundingBox()).width).toBeGreaterThan(10);
  // 狀態列不得蓋住遠端畫面；收合後空間讓給遠端，展開後恢復原尺寸。
  const paneBox = () => page.locator('.terminal-pane:not([data-hidden])').boundingBox();
  const before = await paneBox();
  const bar = await page.locator('#statusbar').boundingBox();
  expect(before.y + before.height).toBeLessThanOrEqual(bar.y);
  await menuClick(page, '#collapse-chrome');
  await expect(page.locator('#statusbar')).toBeHidden();
  expect((await paneBox()).height).toBe(before.height + bar.height);
  await page.locator('#expand-chrome').click();
  await expect(page.locator('#statusbar')).toBeVisible();
  expect(await paneBox()).toEqual(before);
  // 連線資訊面板：浮在畫面上，不改變遠端畫面尺寸，並有即時數字。
  await menuClick(page, '#toggle-stats');
  const stats = page.getByRole('region', { name: '連線資訊' });
  await expect(stats).toBeVisible();
  expect(await paneBox()).toEqual(before);
  await expect(stats.getByText('延遲（目前）')).toBeVisible();
  await expect(stats.locator('.stats__row', { hasText: '延遲（目前）' }).locator('dd')).toHaveText(/\d+(\.\d)? ms/, { timeout: 10000 });
  await expect(stats.locator('.stats__row', { hasText: '連線品質' }).locator('dd')).toHaveText(/良好|普通|不佳/);
  await expect(stats.locator('.stats__row', { hasText: '協定' }).locator('dd')).toHaveText('SSH');
  await page.getByRole('button', { name: '關閉連線資訊' }).click();
  await expect(stats).toBeHidden();
  // 輔助鍵列：浮在畫面底部、位於狀態列上方，開關都不改變遠端畫面尺寸。
  const keybar = page.getByRole('toolbar', { name: '輔助按鍵' });
  await menuClick(page, '#toggle-keybar');
  await expect(keybar).toBeVisible();
  expect(await paneBox()).toEqual(before);
  const keys = await keybar.boundingBox();
  expect(keys.y + keys.height).toBeLessThanOrEqual(bar.y + 1);
  await menuClick(page, '#toggle-clipboard');
  const clip = await page.locator('#clipboard-panel').boundingBox();
  expect(clip.y + clip.height).toBeLessThanOrEqual(keys.y + 1);
  expect(await paneBox()).toEqual(before);
  await menuClick(page, '#toggle-clipboard');
  await menuClick(page, '#toggle-keybar');
  await expect(keybar).toBeHidden();
  expect(await paneBox()).toEqual(before);
  // 全螢幕：連線中自動收起工具列；手動展開後在這次全螢幕內不再收起，離開全螢幕恢復工具列。
  const statusbar = page.locator('#statusbar');
  const isFullscreen = () => page.evaluate(() => Boolean(document.fullscreenElement));
  await page.locator('#toggle-fullscreen').click();
  await expect.poll(isFullscreen).toBe(true);
  await expect(statusbar).toBeHidden();
  // 視窗大小依瀏覽器的全螢幕實作而定；收起後遠端畫面要延伸到最底部。
  await expect.poll(async () => {
    const box = await paneBox();
    return Math.round(box.y + box.height) - await page.evaluate(() => innerHeight);
  }).toBe(0);
  await page.locator('#expand-chrome').click();
  await expect(statusbar).toBeVisible();
  await page.waitForTimeout(300);
  await expect(statusbar).toBeVisible();
  await page.evaluate(() => document.exitFullscreen());
  await expect.poll(isFullscreen).toBe(false);
  await expect(statusbar).toBeVisible();
  await page.locator('#toggle-fullscreen').click();
  await expect.poll(isFullscreen).toBe(true);
  await expect(statusbar).toBeHidden();
  await page.evaluate(() => document.exitFullscreen());
  await expect.poll(isFullscreen).toBe(false);
  await expect(statusbar).toBeVisible();
  await expect.poll(paneBox).toEqual(before);
  // 返回選單也保留；「中斷連線」只關閉目前這一條。
  await menuClick(page, '#back-to-menu');
  await expect(page.locator('#terminal-status')).toHaveText('未連線');
  expect(await openSockets()).toBe(2);
  await page.getByRole('button', { name: '連線 另一台測試主機', exact: true }).click();
  await expect(page.locator('#terminal-status')).toHaveText('已連線');
  await page.getByRole('button', { name: '中斷連線' }).click();
  await expect.poll(openSockets).toBe(1);
  await expect(page.locator('.terminal-pane')).toHaveCount(1);
  // 調回「切換即中斷」會關閉背景連線。
  await page.locator('#toolbar-more').click();
  await page.locator('#keep-1').click();
  await expect.poll(openSockets).toBe(0);
});
