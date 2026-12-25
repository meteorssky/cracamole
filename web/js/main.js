import { api, ApiError, setUnauthorizedHandler } from './api.js';
import { state } from './state.js';
import { $, el } from './util/dom.js';
import { allProtocols, loadProtocols } from './util/protocols.js';
import { initTheme } from './util/theme.js';
import { confirmAction, openDialog } from './ui/dialog.js';
import { toast } from './ui/toast.js';
import { clearKeys, refreshKeys } from './keystore.js';
import { initDrawer, setDrawerOpen } from './views/drawer.js';
import { closeKeys, initKeys, openKeys } from './views/keys.js';
import { duplicateConnection, openEditor, openGroupEditor, openQuickEditor, initEditor, selectKey } from './views/editor.js';
import { clearPortable, initPortable, openPortableExport } from './views/portable.js';
import { initLibrary, renameGroupState, renderLibrary, setActive, setConnections, setSessionStatus, setSnapshot, setUploads } from './views/library.js';
import { hideLogin, initLogin, showLogin } from './views/login.js';
import { initLogs, openLogs } from './views/logs.js';
import { closeAllSessions, discardSession, initStage, openSession, refreshSnapshot, showEmptyGuidance } from './views/stage.js';

async function refreshConnections() {
  const list = await api('/connections');
  state.set('connections', list);
  setConnections(list);
  showEmptyGuidance(list.length > 0);
}

// Protocol choices come from the server, so a new protocol needs no front-end change here.
function renderProtocolChoices() {
  const protocols = allProtocols();
  $('f-protocol').replaceChildren(...protocols.map((p, index) => el('label',
    { class: 'protocol-segment' },
    el('input', { class: 'protocol-segment__input', type: 'radio', name: 'protocol',
      value: p.name, checked: index === 0, 'aria-describedby': 'error-protocol' }),
    el('span', { class: 'protocol-segment__label' }, p.label),
  )));
  $('empty-actions').replaceChildren(
    ...protocols.map((p, index) =>
      el(
        'button',
        {
          class: index === 0 ? 'btn btn--primary' : 'btn',
          type: 'button',
          onClick: () => openEditor(null, p.name),
        },
        '新增 ' + p.label + ' 主機',
      ),
    ),
  );
}

async function enterWorkspace() {
  state.set('loggedIn', true);
  // The editor's protocol choices come from this list; load it before the workspace (and its
  // 新增連線 button) appears, so a quick click never opens an editor without protocols.
  let protocolsError = null;
  try {
    await loadProtocols();
    renderProtocolChoices();
  } catch (error) {
    protocolsError = error;
  }
  // A 401 here already went back to the login screen (the unauthorized handler).
  if (!state.get('loggedIn')) return;
  hideLogin();
  $('workspace').hidden = false;
  setDrawerOpen(true);
  // The server-side WebRTC switch (CRACAMOLE_WEBRTC) arrives with the
  // session check: GET /api/session answers {authenticated, webrtc}. This
  // runs on both workspace entries (boot probe and fresh login) so every
  // path resolves the flag. A failed fetch falls back to off — the classic
  // display path always works, so the sessions keep functioning and the
  // real failure (if any) surfaces through the calls below.
  try {
    const session = await api('/session');
    state.set('webrtcEnabled', session?.webrtc !== false);
  } catch {
    state.set('webrtcEnabled', false);
  }
  if (protocolsError) {
    toast(protocolsError instanceof ApiError ? protocolsError.message : '無法載入協定清單，請重新整理頁面。');
  }
  refreshKeys(); // 卡片上的金鑰名稱；失敗不擋住工作區
  await refreshConnections();
}

function leaveWorkspace(notice) {
  state.set('loggedIn', false);
  clearPortable();
  closeKeys();
  clearKeys();
  if ($('rename-group-dialog').open) $('rename-group-dialog').close();
  closeAllSessions();
  setConnections([]);
  showLogin(notice);
}

async function deleteConnection(connection) {
  const confirmed = await confirmAction({
    title: '刪除「' + connection.name + '」？',
    message: '這會移除這台主機的連線設定與已保存的密碼，無法復原。',
    confirmLabel: '刪除這台主機',
  });
  if (!confirmed) return;
  try {
    await api('/connections/' + connection.id, { method: 'DELETE' });
    discardSession(connection.id);
    await refreshConnections();
    toast('已刪除「' + connection.name + '」');
  } catch (error) {
    toast(error instanceof ApiError ? error.message : '刪除失敗，請再試一次。');
  }
}

let renameGroupSource = null;
let renameGroupBusy = false;

function openRenameGroup(name) {
  renameGroupSource = name;
  $('rename-group-name').value = name;
  $('rename-group-error').hidden = true;
  openDialog($('rename-group-dialog'), $('rename-group-name'));
  $('rename-group-name').select();
}

function initGroupRename() {
  const dialog = $('rename-group-dialog');
  const form = $('rename-group-form');
  const input = $('rename-group-name');
  const errorNode = $('rename-group-error');
  $('rename-group-cancel').addEventListener('click', () => dialog.close());
  $('rename-group-ungroup').addEventListener('click', () => {
    input.value = '';
    form.requestSubmit();
  });
  dialog.addEventListener('cancel', event => { if (renameGroupBusy) event.preventDefault(); });
  form.addEventListener('submit', async event => {
    event.preventDefault();
    const oldName = renameGroupSource;
    const newName = input.value.trim();
    if (!oldName || renameGroupBusy) return;
    if (newName.includes('/') || /[\u0000-\u001f\u007f]/u.test(newName)) {
      errorNode.textContent = '請輸入不含斜線或控制字元的群組名稱。';
      errorNode.hidden = false;
      input.focus();
      return;
    }
    renameGroupBusy = true;
    $('rename-group-save').disabled = true;
    $('rename-group-cancel').disabled = true;
    $('rename-group-ungroup').disabled = true;
    try {
      const result = await api('/connections/rename-group', { method: 'POST', body: { old: oldName, new: newName } });
      if (!state.get('loggedIn')) return;
      renameGroupState(oldName, newName);
      dialog.close();
      await refreshConnections();
      toast(newName ? '已重新命名 ' + result.count + ' 筆連線的群組。' : '已將 ' + result.count + ' 筆連線移至未分類。');
    } catch (error) {
      if (dialog.open) {
        errorNode.textContent = error instanceof ApiError ? error.message : '重新命名失敗，請再試一次。';
        errorNode.hidden = false;
      }
    } finally {
      renameGroupBusy = false;
      $('rename-group-save').disabled = false;
      $('rename-group-cancel').disabled = false;
      $('rename-group-ungroup').disabled = false;
    }
  });
}
function showInsecureWarning() {
  const local = ['localhost', '127.0.0.1', '[::1]'].includes(location.hostname);
  $('insecure-banner').hidden = location.protocol !== 'http:' || local;
}

async function boot() {
  initTheme();
  showInsecureWarning();
  setUnauthorizedHandler(() => {
    if (state.get('loggedIn')) leaveWorkspace('工作階段已到期或已登出，請重新登入。');
  });
  initDrawer();
  initLogin({ onLoggedIn: enterWorkspace });
  initKeys({
    created: id => {
      if ($('connection-editor').open) selectKey(id);
    },
    // 金鑰增刪改後，卡片上的名稱由 state 事件更新；這裡只需重讀連線。
    changed: () => refreshConnections().catch(error => {
      toast(error instanceof ApiError ? error.message : '無法重新載入連線。');
    }),
  });
  state.on('keys', () => renderLibrary());
  $('open-keys').addEventListener('click', () => openKeys());
  initEditor({
    manageKeys: openKeys,
    saved: async (savedConn, options = {}) => {
      await refreshConnections();
      refreshKeys(); // 使用數已改變
      if (options.connect && savedConn) openSession(savedConn);
    },
  });
  initPortable({ onImported: refreshConnections });
  initGroupRename();
  initLibrary({
    onAdd: () => openEditor(),
    onAddGroup: group => openGroupEditor(group),
    onRenameGroup: openRenameGroup,
    onOpen: connection => openSession(connection),
    onPeek: refreshSnapshot,
    onEdit: connection => openEditor(connection),
    onDuplicate: duplicateConnection,
    onExport: connection => openPortableExport(connection.id),
    onQuickConnect: openQuickEditor,
    onDelete: deleteConnection,
  });
  initStage({
    onEdit: connection => openEditor(connection),
    onActive: (id, dot, text, retained) => setActive(id, dot, text, retained),
    onBackground: setSessionStatus,
    onSnapshot: setSnapshot,
    onUploads: setUploads,
    onTrusted: async connection => {
      await refreshConnections();
      openSession(connection);
    },
  });
  initLogs();
  $('open-logs')?.addEventListener('click', openLogs);
  $('logout').addEventListener('click', async () => {
    try {
      await api('/logout', { method: 'POST' });
      leaveWorkspace('');
    } catch (error) {
      toast(error instanceof ApiError ? error.message : '登出失敗，請再試一次。');
    }
  });
  try {
    await api('/session');
    await enterWorkspace();
  } catch {
    showLogin('');
  }
}

boot();
