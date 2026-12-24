// Connection warnings (web/js/session/health.js) and the figures that feed them, on a fake clock.
const test = require('node:test');
const assert = require('node:assert');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = name => import(pathToFileURL(path.join(__dirname, '../../web/js/session', name)).href);

// Runs one tick per second and records every change as [second, level].
async function simulate(seconds, step) {
  const { createHealth } = await load('health.js');
  let clock = 0;
  const health = createHealth(() => clock);
  const changes = [];
  let level = null;
  for (let second = 1; second <= seconds; second++) {
    clock = second * 1000;
    const sample = { latency: 20, hidden: false, ...step(second, health, value => { clock = value; }) };
    if (sample.skip) continue;
    const next = health.update(sample);
    if (next !== level) changes.push([second, next]);
    level = next;
  }
  return changes;
}

test('an idle session with only the 5 s heartbeat never warns', async () => {
  assert.deepEqual(await simulate(3600, (second, health) => {
    if (second % 5 === 0) health.drawn();
  }), []);
});

test('a picture that stops is reported after 8 s and cleared after it stays healthy', async () => {
  assert.deepEqual(await simulate(60, (second, health) => {
    if (second <= 10 || second >= 30) health.drawn();
  }), [[18, 'stalled'], [38, null]]);
});

test('repeated 10 s stalls give one steady warning instead of a flicker', async () => {
  assert.deepEqual(await simulate(300, (second, health) => {
    if (second % 10 === 0) health.drawn();
  }), [[8, 'stalled']]);
});

test('high latency warns only when it lasts, and clears when it is over', async () => {
  const spike = await simulate(30, (second, health) => {
    health.drawn();
    return { latency: second === 10 || second === 11 ? 900 : 20 };
  });
  assert.deepEqual(spike, []);
  const lasting = await simulate(30, (second, health) => {
    health.drawn();
    return { latency: second >= 10 && second < 20 ? 900 : 20 };
  });
  assert.deepEqual(lasting, [[13, 'network'], [22, null]]);
});

test('a silent network is named as the cause although frames stop too', async () => {
  assert.deepEqual(await simulate(40, (second, health) => {
    health.setUnstable(second >= 10 && second < 30);
    if (second < 10 || second >= 30) health.drawn();
  }), [[13, 'network'], [32, null]]);
});

test('no measurement yet is not a problem', async () => {
  assert.deepEqual(await simulate(5, () => ({ latency: null })), []);
});

test('a hidden tab never warns and gets a fresh start when shown again', async () => {
  assert.deepEqual(await simulate(120, (second, health) => {
    if (second >= 100) health.drawn();
    return { hidden: second < 95, latency: second < 95 ? 5000 : 20 };
  }), []);
});

test('waking from suspension does not count the lost time as a stall', async () => {
  assert.deepEqual(await simulate(200, (second, health) => {
    if (second > 10 && second < 150) return { skip: true };
    if (second < 10 || second >= 152) health.drawn();
    return {};
  }), []);
});

test('hiding a tab withdraws a warning', async () => {
  assert.deepEqual(await simulate(12, second => ({ hidden: second >= 10 })),
    [[8, 'stalled'], [10, null]]);
});

test('the quality rating reflects a warning even when the round trip looks fine', async () => {
  const { rate } = await load('stats.js');
  const good = { live: true, rttAvg: 5, jitter: 1, lost: 0, health: null };
  assert.equal(rate(good).label, '良好');
  assert.deepEqual(rate({ ...good, health: 'stalled' }), { level: 'poor', label: '畫面停滯' });
  assert.deepEqual(rate({ ...good, health: 'network' }), { level: 'poor', label: '網路不穩' });
});

test('only answers to sync count as drawn frames', async () => {
  const { createStats } = await load('stats.js');
  let answers = 0;
  const stats = createStats({ onSyncAnswer: () => { answers += 1; } });
  for (const payload of ['4.sync,3.123;', '5.mouse,1.1,1.1,1.0;', '0.,4.ping,2.q1;', '4.size,1.1,1.1;']) {
    stats.sent(payload);
  }
  assert.equal(answers, 1);
  assert.equal(stats.latency(), null);
});
