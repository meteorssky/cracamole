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
const recent = new Map([['b', 1], ['c', 2]]);

async function ids(options) {
  const { isVisible } = await load();
  return list.filter(item => isVisible(item, { recent, ...options })).map(item => item.id);
}

test('all shows everything, recent only recently used hosts', async () => {
  assert.deepStrictEqual(await ids({}), ['a', 'b', 'c', 'd', 'e']);
  assert.deepStrictEqual(await ids({ filter: 'recent' }), ['b', 'c']);
});

test('search finds hosts by protocol name', async () => {
  for (const [query, expected] of [['ssh', ['a', 'c']], ['rdp', ['b']], ['vnc', ['d']], ['telnet', ['e']]]) {
    assert.deepStrictEqual(await ids({ query }), expected);
  }
});

test('search intersects with the filter', async () => {
  assert.deepStrictEqual(await ids({ query: '正式' }), ['a', 'b']);
  assert.deepStrictEqual(await ids({ query: '正式', filter: 'recent' }), ['b']);
  assert.deepStrictEqual(await ids({ query: '未分類', filter: 'recent' }), ['c']);
});

test('an exact destination match relaxes the text search only', async () => {
  const exactIds = new Set(['a']);
  assert.deepStrictEqual(await ids({ query: 'ssh://nomatch', exactIds }), ['a']);
  assert.deepStrictEqual(await ids({ query: 'ssh://nomatch', exactIds, filter: 'recent' }), []);
});

test('open list holds connected and connecting hosts only, in list order', async () => {
  const { openConnections } = await load();
  assert.deepStrictEqual(openConnections(list, statuses).map(item => [item.connection.id, item.status.dot]),
    [['a', 'connected'], ['b', 'connected'], ['c', 'connecting']]);
  assert.deepStrictEqual(openConnections(list, new Map()), []);
  assert.deepStrictEqual(openConnections([], statuses), []);
});
