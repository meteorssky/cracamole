// Page suspension detection (run: node --test suspend.test.js).
const test = require('node:test');
const assert = require('node:assert');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = name => import(pathToFileURL(path.join(__dirname, '../../web/js/session/' + name)).href);

async function watch() {
  const { watchSuspension } = await load('suspend.js');
  const page = new EventTarget();
  const clock = { at: 1_000_000 };
  const watcher = watchSuspension({ page, now: () => clock.at });
  const run = seconds => { for (let i = 0; i < seconds; i += 1) { clock.at += 1000; watcher.tick(); } };
  return { page, clock, watcher, run };
}

test('an ordinary page is never considered suspended', async () => {
  const { watcher, run } = await watch();
  assert.equal(watcher.recent(), false);
  run(600);
  assert.equal(watcher.recent(), false);
});

test('a frozen page counts while frozen and shortly after it resumes', async () => {
  const { page, clock, watcher, run } = await watch();
  page.dispatchEvent(new Event('freeze'));
  assert.equal(watcher.recent(), true);
  clock.at += 30000;
  page.dispatchEvent(new Event('resume'));
  run(16);
  assert.equal(watcher.recent(), true, 'the 15 s receive timeout may start over');
  run(10);
  assert.equal(watcher.recent(), false);
});

test('once-a-minute background timers are not a suspension, sleep is', async () => {
  const { clock, watcher } = await watch();
  for (let i = 0; i < 5; i += 1) {
    clock.at += 60000;
    watcher.tick();
  }
  assert.equal(watcher.recent(), false);
  clock.at += 3_600_000;
  assert.equal(watcher.recent(), true, 'even when the failure is the first thing to run');
});

test('stop removes the listeners', async () => {
  const { page, watcher } = await watch();
  watcher.stop();
  page.dispatchEvent(new Event('freeze'));
  assert.equal(watcher.recent(), false);
});

test('a suspension is named as the reason whatever the status code says', async () => {
  const { classify } = await load('reasons.js');
  for (const code of [519, 514, 512]) {
    const result = classify({ wasConnected: true, userInitiated: false, suspended: true, failure: { code, message: '' } });
    assert.equal(result.reason, 'suspended');
    assert.equal(result.canRetry, true);
  }
  assert.equal(classify({ wasConnected: true, userInitiated: true, suspended: true, failure: null }).reason, 'user');
});
