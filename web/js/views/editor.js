import { api, ApiError } from '../api.js';
import { state } from '../state.js';
import { $ } from '../util/dom.js';
import { openDialog } from '../ui/dialog.js';
import { initEditorIdentity, refreshEditorIdentity } from './editor-identity.js';
import {
  initEditorKeys, resetKeyField, savedKeyId, selectedKeyId, selectKey,
} from './editor-keys.js';
import { applyCredentials, KEY_PARAM, keySelectionProblem, SECRET_PARAMS } from '../util/keys.js';
import {
  allProtocols, defaultAuth, defaultPort, effectiveName, otherAuthSaved, planAddress,
  portForProtocol, protocolArgs, quickAddress, readEditorMemory, rememberEditor, rememberedUser,
} from '../util/protocols.js';
import {
  collapseAllOptions,
  fillOptions,
  readOptions,
  renderOptions,
  updateOptionSummaries,
  validateOptions,
} from './options.js';

const FIELD_ERROR_IDS = {
  name: 'error-name',
  group: 'error-group',
  protocol: 'error-protocol',
  port: 'error-port',
  hostname: 'error-hostname',
  'server-cert-sha256': 'error-server-cert-sha256',
  [KEY_PARAM]: 'error-key-id',
};

// Parameters owned by the protocol-specific form groups (or fixed values). A value is written
// only when the chosen protocol declares that parameter.
const FORM_PARAMS = [
  ['domain', f => f.elements.domain.value.trim()],
  ['security', f => f.elements.security.value],
  ['ignore-cert', f => (f.elements['ignore-cert'].checked ? 'true' : 'false')],
  ['server-cert-sha256', f => f.elements['server-cert-sha256'].value.trim()],
  ['host-key', f => f.elements['host-key'].value.trim()],
  ['login-success-regex', f => f.elements['login-success-regex'].value],
  ['login-failure-regex', f => f.elements['login-failure-regex'].value],
  ['terminal-type', () => 'xterm'],
  ['func-keys-and-keypad', () => 'vt100'],
];

let editing = null;
let cloneSource = null;
let connectAfterSave = false;
let appliedProtocol = null;
let onSaved = async () => {};
let saving = false;
let memory = readEditorMemory();
// Whether the port / user name in the form were typed by the user (or come from a saved
// connection) rather than filled in automatically.
let portTyped = false;
let userTyped = false;
let configuredSecrets = [];

const form = () => $('connection-form');

function splitGroup(name) {
  const index = name.indexOf('/');
  const group = index > 0 ? name.slice(0, index).trim() : '';
  const member = index > 0 ? name.slice(index + 1).trim() : '';
  return group && member ? { group, name: member } : { group: '', name };
}

function fullName(f) {
  const group = f.elements.group.value.trim();
  const name = effectiveName(f.elements.name.value, f.elements.hostname.value, group);
  return group ? `${group} / ${name}` : name;
}

function updateNamePreview() {
  const f = form();
  const name = effectiveName('', f.elements.hostname.value, f.elements.group.value.trim());
  const preview = $('name-preview');
  preview.textContent = name ? '將使用：' + name : '';
  preview.hidden = Boolean(f.elements.name.value.trim()) || !name;
}

/** Narrow layouts fold the trust and advanced column; wide ones always show it (CSS). */
function setExtraOpen(open) {
  $('editor-extra').setAttribute('data-open', String(open));
  $('editor-extra-toggle').setAttribute('aria-expanded', String(open));
}

function applyAuth() {
  const f = form();
  const ssh = f.elements.protocol.value === 'ssh';
  const auth = ssh ? f.elements.auth.value : 'password';
  $('editor-account').setAttribute('data-auth', String(ssh));
  $('password-field').hidden = auth !== 'password';
  $('key-fields').hidden = auth !== 'key';
  $('vault-field').hidden = auth !== 'vault';
  // 使用金鑰庫時後端會捨棄已存的內嵌機密，不需要另外勾選清除。
  $('clear-secrets-row').hidden = auth === 'vault' || configuredSecrets.length === 0;
  $('hint-other-auth').textContent = auth === 'vault'
    ? '儲存後會移除這條連線已保存的密碼與私鑰' : '另一種驗證方式已保存';
  $('hint-other-auth').hidden = !(ssh && otherAuthSaved(configuredSecrets, auth));
}

function fillDefaultPort() {
  const f = form();
  const protocol = f.elements.protocol.value;
  f.elements.port.value = portForProtocol(f.elements.port.value, portTyped, defaultPort(protocol));
}

function updateGroupSuggestions() {
  const groups = new Set();
  for (const connection of state.get('connections') || []) {
    const index = connection.name.indexOf('/');
    const group = index > 0 ? connection.name.slice(0, index).trim() : '';
    if (group && Array.from(group).length <= 116 && !/[\u0000-\u001f\u007f]/u.test(group)) groups.add(group);
  }
  $('editor-group-options').replaceChildren(...[...groups]
    .sort((a, b) => a.localeCompare(b, 'zh-Hant'))
    .map(group => {
      const option = document.createElement('option');
      option.value = group;
      return option;
    }));
}

function applyProtocol() {
  const f = form();
  const protocol = f.elements.protocol.value;
  if (appliedProtocol !== null && appliedProtocol !== protocol) {
    for (const key of SECRET_PARAMS) f.elements[key].value = '';
    f.elements['clear-secrets'].checked = false;
    fillSecretHints(editing?.protocol === protocol ? editing : null);
    if (!userTyped) f.elements.username.value = rememberedUser(memory, protocol);
  }
  appliedProtocol = protocol;
  for (const group of f.querySelectorAll('[data-protocols]')) {
    group.hidden = !group.dataset.protocols.split(' ').includes(protocol);
  }
  $('f-port').placeholder = defaultPort(protocol);
  fillDefaultPort();
  applyAuth();
  updateOptionSummaries(f, protocol);
}

function clearErrors() {
  for (const id of Object.values(FIELD_ERROR_IDS)) {
    const node = $(id);
    node.hidden = true;
    node.textContent = '';
  }
  for (const input of form().querySelectorAll('[aria-invalid]')) input.removeAttribute('aria-invalid');
  $('editor-error').hidden = true;
}

function showError(field, message) {
  const id = FIELD_ERROR_IDS[field] || (field && document.getElementById('error-' + field) ? 'error-' + field : null);
  if (!id) {
    $('editor-error').textContent = message;
    $('editor-error').hidden = false;
    return;
  }
  const node = $(id);
  node.textContent = message;
  node.hidden = false;
  const input = field === 'protocol'
    ? form().querySelector('input[name="protocol"]:checked') || form().querySelector('input[name="protocol"]')
    : form().elements[field];
  if (!input) return;
  input.setAttribute('aria-invalid', 'true');
  if (input.closest?.('#editor-extra-body')) setExtraOpen(true);
  input.closest('details')?.setAttribute('open', ''); // never leave an error inside a collapsed section
  input.focus();
}

// Same rules as the server, so people get feedback without a round trip.
function validate(f) {
  const name = f.elements.name.value.trim();
  const group = f.elements.group.value.trim();
  if (group.includes('/') || /[\u0000-\u001f\u007f]/u.test(group)) {
    return ['group', '群組名稱不可包含斜線或控制字元。'];
  }
  if (!f.elements.hostname.value.trim()) return ['hostname', '請填寫主機名稱或 IP（最長 255 字元）。'];
  if (!effectiveName(name, f.elements.hostname.value, group)) {
    return ['name', '請輸入 1 到 120 個字元的連線名稱。'];
  }
  if (Array.from(fullName(f)).length > 120) return ['name', '連線名稱加上群組不可超過 120 個字元。'];
  const keyProblem = keySelectionProblem({
    protocol: f.elements.protocol.value,
    auth: f.elements.auth.value,
    keyId: selectedKeyId(),
    savedId: savedKeyId(),
    keys: state.get('keys'),
  });
  if (keyProblem) return keyProblem;
  const port = f.elements.port.value.trim();
  if (port && !(/^[0-9]+$/.test(port) && Number(port) >= 1 && Number(port) <= 65535)) {
    return ['port', '連接埠須為 1 到 65535 的數字，或留空使用預設值。'];
  }
  return validateOptions(f, f.elements.protocol.value);
}

function buildParams(f, protocol) {
  const params = { ...(editing?.params || cloneSource?.params || {}) };
  for (const key of ['hostname', 'port', 'username']) params[key] = f.elements[key].value.trim();
  // A saved connection without a port shows the default; keep it unset so the server still sees
  // the same destination and retains the saved secrets.
  const source = editing || cloneSource;
  if (source && !source.params?.port && !portTyped) params.port = '';
  applyCredentials(params, {
    protocol,
    auth: f.elements.auth.value,
    keyId: selectedKeyId(),
    secrets: Object.fromEntries(SECRET_PARAMS.map(name => [name, f.elements[name].value])),
    clearSecrets: f.elements['clear-secrets'].checked,
  });
  const accepted = protocolArgs(protocol);
  for (const [name, read] of FORM_PARAMS) {
    if (accepted.has(name)) params[name] = read(f);
  }
  if (cloneSource && (
    protocol !== cloneSource.protocol ||
    params.hostname.toLowerCase() !== (cloneSource.params.hostname || '').trim().toLowerCase() ||
    (params.port || defaultPort(protocol)) !==
      ((cloneSource.params.port || '').trim() || defaultPort(cloneSource.protocol))
  )) {
    delete params['host-key'];
    delete params['server-cert-sha256'];
  }
  // The server rejects parameters a protocol does not declare, so never carry over leftovers
  // from another protocol the connection used before.
  for (const key of Object.keys(params)) {
    // `key-id` 是儲存層參數，不在協定宣告內；applyCredentials 只在 SSH 寫入它。
    if (key !== KEY_PARAM && !accepted.has(key)) delete params[key];
  }
  return params;
}

function fillSecretHints(connection) {
  const configured = connection?.configured_secrets || [];
  const hints = { password: 'hint-password', 'private-key': 'hint-private-key' };
  for (const secret of SECRET_PARAMS) {
    form().elements[secret].placeholder = configured.includes(secret) ? '已設定；留空保留' : '';
  }
  const passwordHint = $(hints.password);
  passwordHint.textContent = configured.includes('password') ? '已設定密碼。留空會保留目前的密碼；若變更主機、連接埠或憑證驗證設定，須重新輸入。' : '';
  passwordHint.hidden = !configured.includes('password');
  const keyHint = $(hints['private-key']);
  keyHint.textContent = configured.includes('private-key') ? '已設定私鑰。留空會保留目前的私鑰；若變更主機或連接埠，須重新輸入。' : '';
  keyHint.hidden = !configured.includes('private-key');
  $('clear-secrets-row').hidden = configured.length === 0;
  configuredSecrets = configured;
}

export function openEditor(connection = null, protocol = null) {
  cloneSource = null;
  editing = connection;
  appliedProtocol = null;
  memory = readEditorMemory();
  const f = form();
  f.reset();
  updateGroupSuggestions();
  clearErrors();
  $('editor-title').textContent = connection ? '編輯連線' : '新增連線';
  $('duplicate-connection').hidden = !connection;
  if (connection) {
    const parts = splitGroup(connection.name);
    f.elements.name.value = parts.name;
    f.elements.group.value = parts.group;
    f.elements.protocol.value = connection.protocol;
  } else {
    // An unknown remembered protocol would leave no radio checked.
    const wanted = protocol || memory.protocol;
    if (protocol || allProtocols().some(p => p.name === wanted)) f.elements.protocol.value = wanted;
  }
  const params = connection?.params || {};
  for (const name of ['hostname', 'port', 'username', 'host-key', 'login-success-regex', 'login-failure-regex', 'domain', 'server-cert-sha256']) {
    f.elements[name].value = params[name] || '';
  }
  if (!connection) f.elements.username.value = rememberedUser(memory, f.elements.protocol.value);
  portTyped = Boolean(params.port) && params.port !== defaultPort(f.elements.protocol.value);
  userTyped = Boolean(connection);
  fillOptions(f, params, Boolean(connection));
  f.elements.security.value = params.security || 'nla';
  f.elements['ignore-cert'].checked = params['ignore-cert'] === 'true';
  fillSecretHints(connection);
  f.elements.auth.value = defaultAuth(
    connection ? connection.configured_secrets || [] : null, memory.auth, params[KEY_PARAM]);
  resetKeyField(params[KEY_PARAM] || '');
  applyProtocol();
  updateNamePreview();
  setExtraOpen(Boolean(params['host-key'] || params['server-cert-sha256']));
  refreshEditorIdentity();
  openDialog($('connection-editor'),
    f.elements.hostname.value ? f.elements.name : f.elements.hostname);
}

export function openQuickEditor(target) {
  openEditor(null, target.protocol);
  const f = form();
  f.elements.hostname.value = target.hostname;
  if (target.port) {
    f.elements.port.value = target.port;
    portTyped = true;
  }
  if (target.username) {
    f.elements.username.value = target.username;
    userTyped = true;
  }
  f.elements.domain.value = target.domain || '';
  f.elements.name.value = (target.username ? target.username + '@' : '')
    .concat(target.hostname).slice(0, 120);
  updateNamePreview();
  refreshEditorIdentity();
  f.elements.password.focus();
}

export function openGroupEditor(group) {
  openEditor();
  form().elements.group.value = group;
  updateNamePreview();
  form().elements.hostname.focus();
}

function duplicateName(name) {
  const match = name.match(/^(.*?)(\d+)$/u);
  if (!match) return (name + ' - 複製').slice(0, 120);
  const next = (BigInt(match[2]) + 1n).toString().padStart(match[2].length, '0');
  return (match[1] + next).slice(0, 120);
}

export function duplicateConnection(connection) {
  const publicParams = Object.fromEntries(
    Object.entries(connection.params || {}).filter(([key]) => !SECRET_PARAMS.includes(key)),
  );
  const source = { ...connection, params: publicParams, configured_secrets: [] };
  openEditor(source);
  editing = null;
  cloneSource = source;
  refreshEditorIdentity();
  $('editor-title').textContent = '複製連線';
  $('duplicate-connection').hidden = true;
  form().elements.name.value = splitGroup(duplicateName(connection.name)).name;
  fillSecretHints(null);
  form().elements.auth.value = defaultAuth(
    connection.configured_secrets || [], 'password', connection.params?.[KEY_PARAM]);
  applyAuth();
  updateNamePreview();
  form().elements.hostname.focus();
  form().elements.hostname.select();
}

export function openImportedEditor(connection) {
  const source = { ...connection, configured_secrets: [] };
  openEditor(source);
  editing = null;
  cloneSource = source;
  refreshEditorIdentity();
  $('editor-title').textContent = '檢查並新增匯入連線';
  $('duplicate-connection').hidden = true;
  fillSecretHints(null);
  applyAuth();
}

// Split `user@host:port` and friends into their fields. Returns false when there is nothing to split.
function splitAddress(text) {
  const f = form();
  const plan = planAddress(quickAddress(text, f.elements.protocol.value), { userTyped, memory });
  if (!plan) return false;
  if (plan.protocol) {
    f.elements.protocol.value = plan.protocol;
    applyProtocol();
  }
  f.elements.hostname.value = plan.hostname;
  if (plan.username !== null) {
    f.elements.username.value = plan.username;
    if (plan.username) userTyped = true;
  }
  if (plan.domain !== null) f.elements.domain.value = plan.domain;
  if (plan.port !== null) {
    portTyped = plan.port !== '';
    f.elements.port.value = plan.port;
    fillDefaultPort();
  }
  clearErrors();
  f.elements.hostname.dispatchEvent(new Event('input', { bubbles: true }));
  return true;
}

export { selectKey };

export function initEditor({ saved, manageKeys }) {
  onSaved = saved;
  initEditorKeys({ manage: manageKeys });
  initEditorIdentity(() => editing, () => setExtraOpen(true));
  const optionsBox = $('protocol-options');
  renderOptions(optionsBox);
  const dialog = $('connection-editor');
  const syncSummaries = () => updateOptionSummaries(form(), form().elements.protocol.value);
  optionsBox.addEventListener('input', syncSummaries);
  optionsBox.addEventListener('change', syncSummaries);
  optionsBox.addEventListener('toggle', syncSummaries, true);
  $('collapse-options').addEventListener('click', () => {
    collapseAllOptions(form(), form().elements.protocol.value);
  });
  $('close-editor').addEventListener('click', () => dialog.close());
  $('cancel-editor').addEventListener('click', () => dialog.close());
  $('duplicate-connection').addEventListener('click', () => {
    if (!editing) return;
    const source = editing;
    dialog.addEventListener('close', () => duplicateConnection(source), { once: true });
    dialog.close();
  });
  const saveAndConnect = () => {
    connectAfterSave = true;
    form().requestSubmit();
  };
  $('save-and-connect').addEventListener('click', saveAndConnect);
  $('editor-extra-toggle').addEventListener('click', () => {
    setExtraOpen($('editor-extra').getAttribute('data-open') !== 'true');
  });
  form().addEventListener('input', event => {
    const { name, value } = event.target;
    if (name === 'port') portTyped = value !== '';
    if (name === 'username') userTyped = true;
    updateNamePreview();
  });
  form().elements.port.addEventListener('change', fillDefaultPort);
  form().elements.hostname.addEventListener('change', event => splitAddress(event.target.value));
  form().elements.hostname.addEventListener('keydown', event => {
    if (event.key !== 'Enter' || event.isComposing) return;
    event.preventDefault();
    splitAddress(event.target.value);
    saveAndConnect();
  });
  dialog.addEventListener('close', () => {
    // The event is queued: when the editor was reopened meanwhile, keep the new contents.
    if (dialog.open) return;
    editing = null;
    cloneSource = null;
    connectAfterSave = false;
    appliedProtocol = null;
    form().reset();
  });
  form().addEventListener('change', event => {
    if (event.target.name === 'protocol') applyProtocol();
    if (event.target.name === 'auth') applyAuth();
  });
  form().elements.hostname.addEventListener('paste', event => {
    const text = event.clipboardData?.getData('text/plain') || '';
    if (/^(?:[a-z][a-z0-9+.-]*:\/\/)?[^@/\s]*(?::|%3a)[^@/\s]*@/i.test(text.trim())) {
      event.preventDefault();
      showError('hostname', '連線位址不可包含密碼，請在密碼欄位輸入。');
      return;
    }
    if (splitAddress(text)) event.preventDefault();
  });
  form().addEventListener('submit', async event => {
    event.preventDefault();
    const f = event.target;
    const shouldConnect = connectAfterSave;
    connectAfterSave = false;
    if (saving) return;
    clearErrors();
    const problem = validate(f);
    if (problem) {
      showError(...problem);
      return;
    }
    const protocol = f.elements.protocol.value;
    const button = $('save-connection');
    const connectBtn = $('save-and-connect');
    saving = true;
    button.disabled = true;
    connectBtn.disabled = true;
    button.setAttribute('aria-busy', 'true');
    try {
      const params = buildParams(f, protocol);
      readOptions(f, protocol, params);
      const body = { name: fullName(f), protocol, params };
      const savedConn = await api('/connections' + (editing ? '/' + editing.id : ''), {
        method: editing ? 'PUT' : 'POST',
        body,
      });
      rememberEditor({ protocol, username: params.username || '', auth: f.elements.auth.value });
      dialog.close();
      await onSaved(savedConn, { connect: shouldConnect });
    } catch (failure) {
      if (failure instanceof ApiError) showError(failure.field, failure.message);
      else showError(null, '儲存失敗，請再試一次。');
    } finally {
      saving = false;
      button.disabled = false;
      connectBtn.disabled = false;
      button.removeAttribute('aria-busy');
    }
  });
}
