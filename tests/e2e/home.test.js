const test = require('node:test');
const assert = require('node:assert/strict');
const load = () => import('../../web/js/views/home.js');

test('last use is a clock time today and a date otherwise', async () => {
  const { usedText } = await load();
  const now = new Date(2026, 11, 25, 18, 0).getTime();
  assert.equal(usedText(new Date(2026, 11, 25, 9, 5).getTime(), now), '今天 09:05');
  assert.equal(usedText(new Date(2026, 11, 24, 23, 59).getTime(), now), '12/24 23:59');
  assert.equal(usedText(new Date(2025, 11, 25, 9, 5).getTime(), now), '2025/12/25');
  assert.equal(usedText(undefined, now), '');
  assert.equal(usedText('bad', now), '');
});

test('only a host with a checkable identity can lack one', async () => {
  const { lacksIdentity } = await load();
  assert.equal(lacksIdentity({ params: {} }, null), false);
  assert.equal(lacksIdentity({ params: {} }, 'host-key'), true);
  assert.equal(lacksIdentity({ params: { 'host-key': 'x' } }, 'host-key'), false);
  assert.equal(lacksIdentity({ params: { 'server-cert-sha256': 'x' } }, 'certificate'), false);
});
