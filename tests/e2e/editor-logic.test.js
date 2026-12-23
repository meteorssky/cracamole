// Pure decisions of the connection editor (run: node --test editor-logic.test.js).
const test = require('node:test');
const assert = require('node:assert');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = file => import(pathToFileURL(path.join(__dirname, '../../web/js', file)).href);

const CATALOGUE = [
  { name: 'ssh', default_port: 22 },
  { name: 'telnet', default_port: 23 },
  { name: 'rdp', default_port: 3389 },
  { name: 'vnc', default_port: 5900 },
];

async function protocols() {
  const p = await load('util/protocols.js');
  globalThis.fetch = async () => ({ ok: true, status: 200, json: async () => CATALOGUE });
  await p.loadProtocols();
  return p;
}

function fakeStorage(initial = null) {
  const data = new Map(initial === null ? [] : [['cracamole.editor.v1', initial]]);
  return {
    data,
    getItem: key => data.get(key) ?? null,
    setItem: (key, value) => data.set(key, value),
  };
}

test('port follows the protocol unless the user typed one', async () => {
  const { portForProtocol } = await protocols();
  assert.strictEqual(portForProtocol('22', false, '3389'), '3389');
  assert.strictEqual(portForProtocol('2222', true, '3389'), '2222');
  assert.strictEqual(portForProtocol('', true, '5900'), '5900');
  assert.strictEqual(portForProtocol('  ', false, '23'), '23');
});

test('editor memory keeps only protocol, user names and auth method', async () => {
  const p = await protocols();
  const storage = fakeStorage();
  assert.ok(p.rememberEditor(
    { protocol: 'ssh', username: 'root', auth: 'key', password: 'secret', 'host-key': 'k' }, storage));
  assert.ok(p.rememberEditor({ protocol: 'rdp', username: 'admin', auth: 'password' }, storage));
  const raw = storage.data.get('cracamole.editor.v1');
  assert.deepStrictEqual(JSON.parse(raw),
    { protocol: 'rdp', users: { ssh: 'root', rdp: 'admin' }, auth: 'key' });
  const memory = p.readEditorMemory(storage);
  assert.strictEqual(p.rememberedUser(memory, 'ssh'), 'root');
  assert.strictEqual(p.rememberedUser(memory, 'vnc'), '');
  assert.strictEqual(p.rememberedUser(memory, 'constructor'), '');
});

test('editor memory survives damaged, disabled and full storage', async () => {
  const p = await protocols();
  const empty = { protocol: '', users: {}, auth: 'password' };
  for (const raw of ['{', 'null', '"text"', '[]', '42']) {
    const memory = p.readEditorMemory(fakeStorage(raw));
    assert.deepStrictEqual(memory, empty, raw);
  }
  assert.deepStrictEqual(
    p.readEditorMemory(fakeStorage('{"protocol":5,"users":{"ssh":7,"rdp":"a"},"auth":"x"}')),
    { protocol: '', users: { rdp: 'a' }, auth: 'password' });
  const disabled = {
    getItem() { throw new Error('SecurityError'); },
    setItem() { throw new Error('QuotaExceededError'); },
  };
  assert.deepStrictEqual(p.readEditorMemory(disabled), empty);
  assert.deepStrictEqual(p.readEditorMemory(null), empty);
  assert.strictEqual(p.rememberEditor({ protocol: 'ssh', username: 'a' }, disabled), false);
  assert.strictEqual(p.rememberEditor({ protocol: 'ssh', username: 'a' }, null), false);
});

test('a blank connection name becomes the host name within the limit', async () => {
  const { effectiveName } = await protocols();
  assert.strictEqual(effectiveName('', ' web.example '), 'web.example');
  assert.strictEqual(effectiveName(' 主機 ', 'web.example'), '主機');
  assert.strictEqual(effectiveName('', ''), '');
  assert.strictEqual(Array.from(effectiveName('', 'h'.repeat(255))).length, 120);
  assert.strictEqual(effectiveName('', 'h'.repeat(255), '群組').length, 115);
});

test('pasted addresses are split, including IPv6 and ssh -p', async () => {
  const p = await protocols();
  const plan = (text, options, protocol = 'ssh') =>
    p.planAddress(p.quickAddress(text, protocol), options);
  assert.deepStrictEqual(plan('root@10.0.50.252:2222'),
    { protocol: null, username: 'root', domain: '', hostname: '10.0.50.252', port: '2222' });
  assert.deepStrictEqual(plan('[::1]:22'),
    { protocol: null, username: null, domain: null, hostname: '::1', port: '22' });
  assert.deepStrictEqual(plan('ssh -p 2222 user@host'),
    { protocol: 'ssh', username: 'user', domain: '', hostname: 'host', port: '2222' });
  assert.deepStrictEqual(plan('ssh://user@host:2222'),
    { protocol: 'ssh', username: 'user', domain: '', hostname: 'host', port: '2222' });
  assert.strictEqual(plan('rdp://CORP\\alice@server', {}, 'ssh').domain, 'CORP');
});

test('text that cannot be parsed is left alone', async () => {
  const p = await protocols();
  for (const text of ['server.example', '::1', 'fe80::1', 'a b', 'ssh root@host', 'http://host',
    'user:password@host', 'host:70000', '']) {
    assert.strictEqual(p.planAddress(p.quickAddress(text, 'ssh')), null, text);
  }
});

test('a typed user name is only replaced by an address that names one', async () => {
  const p = await protocols();
  const memory = { protocol: 'rdp', users: { rdp: 'last-rdp' }, auth: 'password' };
  const plan = (text, userTyped) =>
    p.planAddress(p.quickAddress(text, 'ssh'), { userTyped, memory });
  assert.strictEqual(plan('rdp://server', true).username, null);
  assert.strictEqual(plan('rdp://server', true).domain, null);
  assert.strictEqual(plan('rdp://server', false).username, 'last-rdp');
  assert.strictEqual(plan('rdp://server', false).port, '');
  assert.strictEqual(plan('server:2200', false).username, null);
  assert.strictEqual(plan('other@server', true).username, 'other');
});

test('auth method defaults to what is saved, else the last choice for new connections', async () => {
  const { defaultAuth, otherAuthSaved } = await protocols();
  assert.strictEqual(defaultAuth(['password', 'private-key']), 'key');
  assert.strictEqual(defaultAuth(['password'], 'key'), 'password');
  assert.strictEqual(defaultAuth([], 'key'), 'password');
  assert.strictEqual(defaultAuth(null, 'key'), 'key');
  assert.strictEqual(defaultAuth(null), 'password');
  assert.strictEqual(otherAuthSaved(['password'], 'key'), true);
  assert.strictEqual(otherAuthSaved(['private-key'], 'password'), true);
  assert.strictEqual(otherAuthSaved(['passphrase'], 'password'), true);
  assert.strictEqual(otherAuthSaved(['password'], 'password'), false);
  assert.strictEqual(otherAuthSaved([], 'key'), false);
});

test('customized settings count only values that differ from the default', async () => {
  const { countCustomized } = await load('views/options.js');
  const fields = [
    { name: 'size', type: 'number' },
    { name: 'scheme', type: 'select' },
    { name: 'wallpaper', type: 'checkbox' },
    { name: 'command', type: 'text' },
  ];
  const count = values => countCustomized(fields, name => values[name]);
  assert.strictEqual(count({}), 0);
  assert.strictEqual(count({ size: '', scheme: '', wallpaper: false, command: '   ' }), 0);
  assert.strictEqual(count({ size: '16', scheme: 'green-black', wallpaper: true }), 3);
});
