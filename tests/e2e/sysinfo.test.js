// Host information: message validation, formatting, sampling on/off and the connection option
// (run: node --test sysinfo.test.js).
const test = require('node:test');
const assert = require('node:assert');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = file => import(pathToFileURL(path.join(__dirname, '../../web/js', file)).href);

const OK = {
  state: 'ok', hostname: 'web-01', os: 'Debian 13', kernel: '6.12.0', arch: 'x86_64',
  uptimeSeconds: 90061, load: [0.5, 0.25, 0], cpuCount: 4, cpuPercent: null,
  memory: { totalBytes: 2048, usedBytes: 1024, availableBytes: 1024 },
  swap: { totalBytes: 0, usedBytes: 0 }, network: null,
  filesystems: [{ mount: '/', totalBytes: 100, usedBytes: 40, availableBytes: 50 }],
};

test('only SSH connections with the option set to "true" ask for sampling', async () => {
  const { sysinfoEnabled } = await load('session/sysinfo.js');
  const on = { protocol: 'ssh', params: { 'enable-system-info': 'true' } };
  assert.strictEqual(sysinfoEnabled(on), true);
  for (const other of [{ ...on, protocol: 'telnet' }, { protocol: 'ssh', params: {} },
    { protocol: 'ssh', params: { 'enable-system-info': '1' } }, null]) {
    assert.strictEqual(sysinfoEnabled(other), false);
  }
});

test('a snapshot is accepted and null stays null', async () => {
  const { parseSysinfo } = await load('session/sysinfo.js');
  assert.deepStrictEqual(parseSysinfo(JSON.stringify(OK)), OK);
  const empty = parseSysinfo('{"state":"ok"}');
  assert.strictEqual(empty.state, 'ok');
  for (const [key, value] of Object.entries(empty)) if (key !== 'state') assert.strictEqual(value, null, key);
});

test('malformed messages are rejected without throwing', async () => {
  const { parseSysinfo } = await load('session/sysinfo.js');
  const bad = [undefined, '', '{', 'null', '[]', '"ok"', '{"state":"other"}'];
  for (const change of [
    { hostname: 1 }, { uptimeSeconds: 1.5 }, { load: [1, 2] }, { load: [1, 2, 3, 4] }, { cpuCount: -1 },
    { cpuPercent: 101 }, { cpuPercent: '5' }, { memory: { totalBytes: 1 } }, { swap: 0 }, { network: {} },
    { network: [null] }, { filesystems: [{ mount: '/', totalBytes: null, usedBytes: 0, availableBytes: 0 }] },
  ]) bad.push(JSON.stringify({ ...OK, ...change }));
  for (const payload of bad) assert.strictEqual(parseSysinfo(payload), null, String(payload));
});

test('lists are capped and unknown reasons become "failed"', async () => {
  const { parseSysinfo } = await load('session/sysinfo.js');
  const nic = { name: 'eth0', rxBytesPerSecond: 0, txBytesPerSecond: 1.5 };
  const parsed = parseSysinfo(JSON.stringify({
    ...OK, network: Array(30).fill(nic), filesystems: Array(30).fill(OK.filesystems[0]),
  }));
  assert.deepStrictEqual([parsed.network.length, parsed.filesystems.length], [16, 20]);
  for (const reason of ['unsupported', 'refused', 'timeout', 'failed']) {
    assert.deepStrictEqual(parseSysinfo(JSON.stringify({ state: 'unavailable', reason })),
      { state: 'unavailable', reason });
  }
  assert.strictEqual(parseSysinfo('{"state":"unavailable","reason":"x"}').reason, 'failed');
});

function fakeTunnel() {
  const sent = [];
  const forwarded = [];
  return {
    sent, forwarded,
    oninstruction: opcode => forwarded.push(opcode),
    sendMessage: (...elements) => sent.push(elements.join(',')),
  };
}

test('start and stop send 1 and 0 once, and nothing is delivered while stopped', async () => {
  const { attachSysinfo } = await load('session/sysinfo.js');
  const tunnel = fakeTunnel();
  const sysinfo = attachSysinfo(tunnel);
  const got = [];
  sysinfo.stop(); // never started: nothing to send
  tunnel.oninstruction('sysinfo', [JSON.stringify(OK)]);
  sysinfo.start(data => got.push(data));
  sysinfo.start(() => assert.fail('already sampling'));
  tunnel.oninstruction('sync', ['1']);
  tunnel.oninstruction('sysinfo', [JSON.stringify(OK)]);
  tunnel.oninstruction('sysinfo', ['{']);
  tunnel.oninstruction('sysinfo', []);
  sysinfo.stop();
  sysinfo.stop();
  tunnel.oninstruction('sysinfo', [JSON.stringify(OK)]);
  assert.deepStrictEqual(tunnel.sent, ['sysinfo,1', 'sysinfo,0']);
  assert.deepStrictEqual(tunnel.forwarded, ['sync']);
  assert.deepStrictEqual(got.map(data => data.state), ['ok', 'unavailable', 'unavailable']);
});

test('formatting shows a dash for null, never zero', async () => {
  const f = await load('views/sysinfo-format.js');
  for (const format of [f.formatBytes, f.formatRate, f.formatPercent, f.formatLoad, f.formatUptime]) {
    assert.strictEqual(format(null), '—');
  }
  assert.strictEqual(f.formatBytes(0), '0 B');
  assert.strictEqual(f.formatBytes(1536), '1.5 KB');
  assert.strictEqual(f.formatRate(3 * 1024 * 1024), '3.0 MB/s');
  assert.strictEqual(f.formatPercent(0), '0.0%');
  assert.strictEqual(f.formatLoad([0.5, 1, 2]), '0.50 / 1.00 / 2.00');
  assert.strictEqual(f.formatUptime(90061), '1 天 1 小時 1 分');
  assert.strictEqual(f.formatUptime(59), '0 分');
  assert.strictEqual(f.usedShare(1, 0), null);
  assert.strictEqual(f.usedShare(1, 4), 25);
  assert.deepStrictEqual(Object.keys(f.REASON_TEXT), ['unsupported', 'refused', 'timeout', 'failed']);
});

test('the checkbox saves "true" or nothing, and loads back', async () => {
  const { OPTION_SECTIONS, fillOptions, readOptions } = await load('views/options.js');
  const controls = {};
  for (const section of OPTION_SECTIONS) {
    for (const field of section.fields) controls[field.name] = { type: field.type, value: '', checked: false };
  }
  const form = { elements: controls, querySelector: () => null };
  const box = controls['enable-system-info'];
  const save = protocol => {
    const params = { 'enable-system-info': 'stale' };
    readOptions(form, protocol, params);
    return params['enable-system-info'];
  };
  assert.strictEqual(save('ssh'), undefined);
  box.checked = true;
  assert.strictEqual(save('ssh'), 'true');
  assert.strictEqual(save('telnet'), undefined);
  // character-encoding is a real <select>; only the checkbox matters here
  controls['character-encoding'] = { type: 'select', value: '', options: [], querySelector: () => null };
  for (const [params, checked] of [[{}, false], [{ 'enable-system-info': 'true' }, true]]) {
    fillOptions(form, params, false);
    assert.strictEqual(box.checked, checked);
  }
});
