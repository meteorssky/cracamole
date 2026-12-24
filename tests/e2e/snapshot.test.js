const test = require('node:test');
const assert = require('node:assert/strict');
const load = () => import('../../web/js/session/snapshot.js');

test('a snapshot keeps the aspect ratio inside its box', async () => {
  const { snapshotSize } = await load();
  assert.deepEqual(snapshotSize(1920, 1080), { width: 640, height: 360 });
  assert.deepEqual(snapshotSize(1000, 2000), { width: 180, height: 360 });
  assert.deepEqual(snapshotSize(4000, 5), { width: 640, height: 1 });
});

test('a small source is not enlarged and an empty one gives nothing', async () => {
  const { snapshotSize } = await load();
  assert.deepEqual(snapshotSize(100, 50), { width: 100, height: 50 });
  for (const [width, height] of [[0, 0], [100, 0], [undefined, 5], [NaN, 5]]) {
    assert.equal(snapshotSize(width, height), null);
  }
});
