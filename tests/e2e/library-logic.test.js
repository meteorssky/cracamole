// Sidebar filtering and the "open" list, without a DOM (run: node --test library-logic.test.js).
const test = require('node:test');
const assert = require('node:assert');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = () => import(pathToFileURL(path.join(__dirname, '../../web/js/views/library.js')).href);
const connection = (id, protocol, name = id) =>
  ({ id, protocol, name, params: { hostname: id + '.test', username: 'alice' } });
const list = [
  connection('a', 'ssh', '正式 / web'),
  connection('b', 'rdp', '正式 / win'),
  connection('c', 'ssh', 'lab'),
  connection('d', 'vnc', 'mac'),
  connection('e', 'telnet', 'switch'),
];
const statuses = new Map([
  ['a', { dot: 'connected', text: '已連線' }],
  ['b', { dot: 'connected', text: '已連線' }],
  ['c', { dot: 'connecting', text: '正在連線…' }],
  ['d', { dot: 'closed', text: '連線已結束' }],
]);
const state = { statuses, pinned: new Set(['a', 'd']), recent: new Map([['b', 1], ['c', 2]]) };

async function ids(options) {
  const { isVisible } = await load();
  return list.filter(item => isVisible(item, { ...state, ...options })).map(item => item.id);
}

test('no filter shows everything', async () => {
  assert.deepStrictEqual(await ids({}), ['a', 'b', 'c', 'd', 'e']);
});

test('each status filter on its own', async () => {
  assert.deepStrictEqual(await ids({ status: 'pinned' }), ['a', 'd']);
  assert.deepStrictEqual(await ids({ status: 'recent' }), ['b', 'c']);
  assert.deepStrictEqual(await ids({ status: 'connected' }), ['a', 'b']);
});

test('each protocol filter on its own', async () => {
  assert.deepStrictEqual(await ids({ protocol: 'ssh' }), ['a', 'c']);
  assert.deepStrictEqual(await ids({ protocol: 'rdp' }), ['b']);
  assert.deepStrictEqual(await ids({ protocol: 'vnc' }), ['d']);
  assert.deepStrictEqual(await ids({ protocol: 'telnet' }), ['e']);
});

test('status and protocol filters intersect', async () => {
  assert.deepStrictEqual(await ids({ status: 'connected', protocol: 'ssh' }), ['a']);
  assert.deepStrictEqual(await ids({ status: 'pinned', protocol: 'rdp' }), []);
});

test('search intersects with both filters', async () => {
  assert.deepStrictEqual(await ids({ query: '正式' }), ['a', 'b']);
  assert.deepStrictEqual(await ids({ query: '正式', protocol: 'rdp' }), ['b']);
  assert.deepStrictEqual(await ids({ query: '未分類', status: 'recent' }), ['c']);
  assert.deepStrictEqual(await ids({ query: 'c.test', status: 'connected' }), []);
});

test('an exact destination match relaxes the text search only', async () => {
  const exactIds = new Set(['c']);
  assert.deepStrictEqual(await ids({ query: 'ssh://nomatch', exactIds }), ['c']);
  assert.deepStrictEqual(await ids({ query: 'ssh://nomatch', exactIds, protocol: 'rdp' }), []);
  assert.deepStrictEqual(await ids({ query: 'ssh://nomatch', exactIds, status: 'pinned' }), []);
});

test('open list holds connected and connecting hosts only, in list order', async () => {
  const { openConnections } = await load();
  assert.deepStrictEqual(openConnections(list, statuses).map(item => [item.connection.id, item.status.dot]),
    [['a', 'connected'], ['b', 'connected'], ['c', 'connecting']]);
  assert.deepStrictEqual(openConnections(list, new Map()), []);
  assert.deepStrictEqual(openConnections([], statuses), []);
});
