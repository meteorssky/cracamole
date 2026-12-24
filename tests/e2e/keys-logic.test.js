// Key vault decisions: no DOM (run: node --test keys-logic.test.js).
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = file => import(pathToFileURL(path.join(__dirname, '../../web/js', file)).href);
const keys = [
  { id: 'a', name: 'deploy', fingerprint: 'SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG' },
  { id: 'b', name: 'deploy', fingerprint: 'SHA256:ZZZZZZZZijklmnopqrstuvwxyz0123456789ABCD999' },
];
const connection = id => ({ protocol: 'ssh', params: id ? { 'key-id': id } : {} });
const secrets = { password: 'pw', 'private-key': 'PEM', passphrase: 'pp' };
const SECRET_NAMES = ['password', 'private-key', 'passphrase'];

test('auth choice defaults to the vault for a referencing connection and is remembered', async () => {
  const { defaultAuth, rememberEditor, readEditorMemory, otherAuthSaved } =
    await load('util/protocols.js');
  assert.strictEqual(defaultAuth([], 'password', 'a'), 'vault');
  assert.strictEqual(defaultAuth(['private-key'], 'vault'), 'key');
  assert.strictEqual(defaultAuth(null, 'vault'), 'vault');
  assert.strictEqual(defaultAuth(null, 'bogus'), 'password');
  let stored = null;
  const storage = { getItem: () => stored, setItem: (_, value) => { stored = value; } };
  rememberEditor({ protocol: 'ssh', username: 'u', auth: 'vault' }, storage);
  assert.strictEqual(readEditorMemory(storage).auth, 'vault');
  assert.ok(!stored.includes('key-id'));
  assert.strictEqual(otherAuthSaved(['password'], 'vault'), true);
  assert.strictEqual(otherAuthSaved([], 'vault'), false);
});

test('vault payload carries key-id and completely omits every secret parameter', async () => {
  const { applyCredentials } = await load('util/keys.js');
  for (const clearSecrets of [false, true]) {
    // Stale values (even empty strings) must disappear, not just be blank.
    const params = applyCredentials(
      { hostname: 'h', password: '', 'private-key': '', passphrase: '' },
      { protocol: 'ssh', auth: 'vault', keyId: 'a', secrets, clearSecrets });
    assert.deepStrictEqual(params, { hostname: 'h', 'key-id': 'a' });
    for (const name of SECRET_NAMES) assert.strictEqual(Object.hasOwn(params, name), false);
  }
});

test('leaving the vault removes key-id', async () => {
  const { applyCredentials } = await load('util/keys.js');
  for (const auth of ['password', 'key']) {
    const params = applyCredentials({ 'key-id': 'a' },
      { protocol: 'ssh', auth, keyId: 'a', secrets: { password: 'pw' }, clearSecrets: false });
    assert.deepStrictEqual(params, { password: 'pw' });
  }
});

test('other protocols never send key-id even when the vault radio is still selected', async () => {
  const { applyCredentials } = await load('util/keys.js');
  for (const protocol of ['rdp', 'vnc', 'telnet']) {
    const params = applyCredentials({ 'key-id': 'a' }, {
      protocol, auth: 'vault', keyId: 'a', secrets: { password: 'pw' }, clearSecrets: false,
    });
    assert.deepStrictEqual(params, { password: 'pw' });
  }
});

test('a missing key is detected only when the list really loaded', async () => {
  const { isKeyMissing, keySelectionProblem, keyProblem } = await load('util/keys.js');
  assert.strictEqual(isKeyMissing(keys, 'gone'), true);
  assert.strictEqual(isKeyMissing(keys, 'a'), false);
  assert.strictEqual(isKeyMissing(null, 'gone'), false);
  assert.strictEqual(isKeyMissing(undefined, 'gone'), false);
  const vault = { protocol: 'ssh', auth: 'vault', keys };
  assert.deepStrictEqual(keySelectionProblem({ ...vault, keyId: '', savedId: 'gone' }),
    ['key-id', '金鑰已不存在，請重新選擇。']);
  assert.deepStrictEqual(keySelectionProblem({ ...vault, keyId: '', savedId: '' }),
    ['key-id', '請選擇要使用的金鑰。']);
  assert.strictEqual(keySelectionProblem({ ...vault, keyId: 'b', savedId: 'gone' }), null);
  assert.strictEqual(keySelectionProblem({ ...vault, auth: 'password', keyId: '' }), null);
  assert.strictEqual(keySelectionProblem({ ...vault, protocol: 'rdp', keyId: '' }), null);
  assert.strictEqual(keyProblem(keys, ''), null);
  assert.strictEqual(keyProblem(keys, 'a'), null);
  assert.strictEqual(keyProblem([], 'a').status, '金鑰已不存在');
  assert.strictEqual(keyProblem(null, 'a').status, '無法確認金鑰');
});

test('reference text covers loaded, missing, loading and failed states', async () => {
  const { keyReferenceText } = await load('util/keys.js');
  assert.strictEqual(keyReferenceText(connection(), keys), null);
  assert.strictEqual(keyReferenceText(connection('a'), keys), '使用金鑰：deploy');
  assert.strictEqual(keyReferenceText(connection('gone'), keys), '使用金鑰庫（金鑰已不存在）');
  assert.strictEqual(keyReferenceText(connection('a'), null), '使用金鑰庫（無法載入金鑰清單）');
  assert.strictEqual(keyReferenceText(connection('a'), undefined), '使用金鑰庫');
});

test('short fingerprints keep same-named keys distinguishable', async () => {
  const { shortFingerprint, keyOptionLabel } = await load('util/keys.js');
  assert.strictEqual(shortFingerprint(keys[0].fingerprint), 'SHA256:abcdefgh…BCDEFG');
  assert.strictEqual(shortFingerprint('SHA256:short'), 'SHA256:short');
  assert.strictEqual(shortFingerprint(undefined), '');
  assert.notStrictEqual(keyOptionLabel(keys[0]), keyOptionLabel(keys[1]));
});

test('delete conflict lists the referencing hosts', async () => {
  const { deleteConflict, usageText } = await load('util/keys.js');
  const result = deleteConflict('deploy', [{ id: '1', name: '甲' }, { id: '2', name: '群 / 乙' }]);
  assert.match(result.message, /^仍有 2 台主機使用「deploy」/);
  assert.deepStrictEqual(result.names, ['甲', '群 / 乙']);
  assert.strictEqual(usageText(0), '未被使用');
  assert.strictEqual(usageText(3), '3 台主機使用中');
});

test('server field errors map to inputs, unknown ones to the form', async () => {
  const { keyFieldInput } = await load('util/keys.js');
  assert.strictEqual(keyFieldInput('private_key'), 'key-private');
  assert.strictEqual(keyFieldInput('passphrase'), 'key-passphrase');
  assert.strictEqual(keyFieldInput('name'), 'key-name');
  for (const field of [null, undefined, 'key-id', 'toString']) {
    assert.strictEqual(keyFieldInput(field), null);
  }
});

test('request bodies send only what changes and never an empty secret', async () => {
  const { keyRequestBody, keyFormProblem } = await load('util/keys.js');
  const blank = { name: ' deploy ', privateKey: ' \n', passphrase: '' };
  assert.strictEqual(keyRequestBody(blank, { name: 'deploy' }), null);
  assert.deepStrictEqual(keyRequestBody(blank, { name: 'old' }), { name: 'deploy' });
  assert.deepStrictEqual(keyRequestBody({ ...blank, privateKey: 'PEM' }, { name: 'deploy' }),
    { private_key: 'PEM' });
  assert.deepStrictEqual(
    keyRequestBody({ name: 'n', privateKey: 'PEM', passphrase: 'pp' }, null),
    { name: 'n', private_key: 'PEM', passphrase: 'pp' });
  assert.strictEqual(keyFormProblem({ ...blank, name: ' ' }, null)[0], 'name');
  assert.strictEqual(keyFormProblem(blank, null)[0], 'private_key');
  assert.strictEqual(keyFormProblem({ ...blank, passphrase: 'pp' }, { name: 'x' })[0], 'passphrase');
  assert.strictEqual(keyFormProblem(blank, { name: 'x' }), null);
  // Validation messages never echo what was typed.
  const problem = keyFormProblem({ name: 'n', privateKey: '', passphrase: 'SECRET' }, { name: 'n' });
  assert.ok(!problem.join().includes('SECRET'));
});

test('file names prefill the key name within the server limit', async () => {
  const { nameFromFile } = await load('util/keys.js');
  assert.strictEqual(nameFromFile('C:\\keys\\prod.pem'), 'prod');
  assert.strictEqual(nameFromFile('id_ed25519'), 'id_ed25519');
  assert.ok(new TextEncoder().encode(nameFromFile('鑰'.repeat(100) + '.key')).length <= 128);
});

test('vault code writes no secret to storage, logs or DOM attributes', () => {
  const root = path.join(__dirname, '../../web/js');
  for (const file of ['util/keys.js', 'keystore.js', 'views/keys.js', 'views/key-form.js',
    'views/editor-keys.js']) {
    const source = fs.readFileSync(path.join(root, file), 'utf8');
    assert.doesNotMatch(source,
      /console\.|localStorage|sessionStorage|innerHTML|history\.|location\./, file);
    assert.doesNotMatch(source, /setAttribute\([^)]*(private|passphrase)|dataset\.\w*(secret|pass)/i,
      file);
  }
});
