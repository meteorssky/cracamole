// 工作階段分頁的決策（執行：node --test tabs.test.js）。
const test = require('node:test');
const assert = require('node:assert');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = () => import(pathToFileURL(path.join(__dirname, '../../web/js/state.js')).href);

test('reopening a host switches to a live tab and rebuilds a dead one', async () => {
  const { reopenAction } = await load();
  assert.strictEqual(reopenAction(undefined), 'create');
  assert.strictEqual(reopenAction('connecting'), 'switch');
  assert.strictEqual(reopenAction('connected'), 'switch');
  assert.strictEqual(reopenAction('closed'), 'recreate');
});

test('closing a background tab keeps the current one', async () => {
  const { currentAfterClose } = await load();
  assert.strictEqual(currentAfterClose(['a', 'b', 'c'], 'a', 'c'), 'c');
});

test('closing the current tab picks the right neighbour, else the left, else nothing', async () => {
  const { currentAfterClose } = await load();
  assert.strictEqual(currentAfterClose(['a', 'b', 'c'], 'a', 'a'), 'b');
  assert.strictEqual(currentAfterClose(['a', 'b', 'c'], 'b', 'b'), 'c');
  assert.strictEqual(currentAfterClose(['a', 'b', 'c'], 'c', 'c'), 'b');
  assert.strictEqual(currentAfterClose(['a'], 'a', 'a'), null);
});

test('arrow keys wrap around the tab list; Home and End jump to the ends', async () => {
  const { tabForKey } = await load();
  const ids = ['a', 'b', 'c'];
  assert.strictEqual(tabForKey(ids, 'a', 'ArrowRight'), 'b');
  assert.strictEqual(tabForKey(ids, 'c', 'ArrowRight'), 'a');
  assert.strictEqual(tabForKey(ids, 'a', 'ArrowLeft'), 'c');
  assert.strictEqual(tabForKey(ids, 'b', 'Home'), 'a');
  assert.strictEqual(tabForKey(ids, 'b', 'End'), 'c');
  assert.strictEqual(tabForKey(ids, 'b', 'Enter'), null);
  assert.strictEqual(tabForKey(ids, 'x', 'ArrowRight'), null);
});
