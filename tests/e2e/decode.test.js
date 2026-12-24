// A failed or endless image decode must not freeze the display (web/js/session/decode.js).
// The display queue and the sync handling under test are the real web/vendor/guacamole.js.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { pathToFileURL } = require('node:url');

const load = () => import(pathToFileURL(path.join(__dirname, '../../web/js/session/decode.js')).href);

// Just enough DOM for Guacamole.Display; canvases record what is drawn on them.
let failDraws = 0; // the next N drawImage calls throw
function fakeElement(tag, drawn) {
  const drawImage = image => {
    if (image.closeCount) throw new Error('InvalidStateError: closed bitmap');
    if (failDraws > 0) {
      failDraws -= 1;
      throw new Error('draw failed');
    }
    drawn.push(image);
  };
  const context = new Proxy({ drawImage }, {
    get: (target, name) => (name in target ? target[name] : () => {}),
    set: () => true,
  });
  return { tag, style: {}, width: 0, height: 0, appendChild() {}, removeChild() {}, getContext: () => context };
}

const drawn = [];
const documentListeners = new Map();
globalThis.window = globalThis;
globalThis.document = {
  hidden: false,
  createElement: tag => fakeElement(tag, drawn),
  addEventListener: (type, listener) => documentListeners.set(type, listener),
  removeEventListener: (type, listener) => {
    if (documentListeners.get(type) === listener) documentListeners.delete(type);
  },
};
vm.runInThisContext(fs.readFileSync(path.join(__dirname, '../../web/vendor/guacamole.js'), 'utf8'));

const bitmap = name => ({ name, width: 4, height: 4, closeCount: 0, close() { this.closeCount += 1; } });
const settle = () => new Promise(resolve => setImmediate(resolve));

/**
 * A real client on a fake tunnel, with a controllable createImageBitmap.
 * `decodes` lists one {resolve, reject} per image in arrival order.
 */
async function setup(t, { guard = true } = {}) {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1000000 });
  drawn.length = 0;
  failDraws = 0;
  documentListeners.clear();
  globalThis.document.hidden = false;
  const decodes = [];
  const native = () => new Promise((resolve, reject) => decodes.push({ resolve, reject }));
  globalThis.createImageBitmap = native;
  t.after(() => { delete globalThis.createImageBitmap; });

  const sent = [];
  const tunnel = new Guacamole.Tunnel();
  tunnel.sendMessage = (...elements) => sent.push(elements.map(String));
  const client = new Guacamole.Client(tunnel);
  const display = client.getDisplay();
  const session = { connected: true };
  let monitor = null;
  if (guard) {
    const { guardDisplay } = await load();
    monitor = guardDisplay({
      display,
      send: (...elements) => tunnel.sendMessage(...elements),
      connected: () => session.connected,
      now: () => Date.now(),
    });
  }
  return {
    display, decodes, sent, session, monitor, native,
    image(bytes = 100) {
      display.drawBlob(display.getDefaultLayer(), 0, 0, new Blob([new Uint8Array(bytes)]));
    },
    sync: timestamp => tunnel.oninstruction('sync', [String(timestamp)]),
    answers: () => sent.filter(m => m[0] === 'sync').map(m => Number(m[1])),
    refreshes: () => sent.filter(m => m[0] === 'refresh').length,
    diags: kind => sent.filter(m => m[0] === 'diag' && (!kind || m[1] === kind)).map(m => m.slice(1)),
    async advance(ms) {
      t.mock.timers.tick(ms);
      await settle();
    },
  };
}

// Three frames with one image each.
function threeFrames(s) {
  for (const timestamp of [1, 2, 3]) {
    s.image(100 * timestamp);
    s.sync(timestamp);
  }
}

test('without the guard one lost decode stops every later sync (the bug)', async t => {
  const s = await setup(t, { guard: false });
  threeFrames(s);
  s.decodes[0].resolve(bitmap('a'));
  s.decodes[2].resolve(bitmap('c'));
  await s.advance(600000);
  assert.deepEqual(s.answers(), [1]);
});

test('a failed decode in the middle is replaced by a transparent image and syncs stay in order', async t => {
  const s = await setup(t);
  threeFrames(s);
  const [a, c] = [bitmap('a'), bitmap('c')];
  s.decodes[2].resolve(c);
  await settle();
  s.decodes[0].resolve(a);
  await settle();
  assert.deepEqual(s.answers(), [1]);
  s.decodes[1].reject(new Error('broken image'));
  await settle();
  assert.deepEqual(s.answers(), [1, 2, 3]);
  assert.equal(drawn.length, 3);
  assert.equal(drawn[0], a);
  assert.deepEqual([drawn[1].tag, drawn[1].width, drawn[1].height], ['canvas', 1, 1]);
  assert.equal(drawn[2], c);
  assert.deepEqual(s.diags(), [['decode-failed', '0', '1', '200']]);
});

test('a decode that never finishes gives way after 10 s and a late bitmap is closed', async t => {
  const s = await setup(t);
  threeFrames(s);
  s.decodes[0].resolve(bitmap('a'));
  s.decodes[2].resolve(bitmap('c'));
  await s.advance(9999);
  assert.deepEqual(s.answers(), [1]);
  await s.advance(1);
  assert.deepEqual(s.answers(), [1, 2, 3]);
  assert.deepEqual(s.diags('decode-timeout'), [['decode-timeout', '0', '1', '200']]);
  const late = bitmap('late');
  s.decodes[1].resolve(late);
  await settle();
  assert.equal(late.closeCount, 1);
  assert.equal(drawn.includes(late), false);
});

test('a timely bitmap is drawn as is, closed exactly once after drawing, and nothing is reported', async t => {
  const s = await setup(t);
  s.image();
  s.sync(1);
  const a = bitmap('a');
  s.decodes[0].resolve(a);
  await settle();
  await s.advance(600000);
  assert.equal(drawn[0], a);
  assert.equal(a.closeCount, 1);
  assert.equal(s.decodes.length, 1);
  assert.deepEqual(s.sent.filter(m => m[0] !== 'nop'), [['sync', '1']]); // nop: the client keep-alive
});

test('a draw that throws does not wedge the queue: later syncs are answered and a refresh asked', async t => {
  const s = await setup(t);
  failDraws = 1;
  const [a, b] = [bitmap('a'), bitmap('b')];
  s.image();
  s.sync(1);
  s.decodes[0].resolve(a);
  await settle();
  s.image();
  s.sync(2);
  s.decodes[1].resolve(b);
  await settle();
  assert.deepEqual(s.answers(), [1, 2]);
  assert.deepEqual(drawn, [b]);
  assert.deepEqual([a.closeCount, b.closeCount], [1, 1]);
  assert.deepEqual(s.diags(), [['draw-failed', '0', '1', '0']]);
  await s.advance(1000);
  assert.equal(s.refreshes(), 1);
});

test('a throwing draw among several frames of one flush leaves the others intact', async t => {
  const s = await setup(t);
  threeFrames(s);
  const bitmaps = [bitmap('a'), bitmap('b'), bitmap('c')];
  s.decodes[1].resolve(bitmaps[1]);
  s.decodes[2].resolve(bitmaps[2]);
  await settle();
  assert.deepEqual(s.answers(), []);
  failDraws = 1; // the first frame, drawn together with the other two
  s.decodes[0].resolve(bitmaps[0]);
  await settle();
  assert.deepEqual(s.answers(), [1, 2, 3]);
  assert.deepEqual(drawn, [bitmaps[1], bitmaps[2]]);
  assert.deepEqual(bitmaps.map(b => b.closeCount), [1, 1, 1]);
  await s.advance(1000);
  assert.equal(s.refreshes(), 1);
});

test('the shared stand-in is never closed, even when drawing it throws', async t => {
  const s = await setup(t);
  threeFrames(s);
  failDraws = 1;
  for (const decode of s.decodes) decode.reject(new Error('broken'));
  await settle();
  assert.deepEqual(s.answers(), [1, 2, 3]);
  assert.equal(drawn.length, 2);
  assert.equal(drawn[0], drawn[1]);
});

test('running a frame again neither redraws nor reports the closed bitmap', async t => {
  const s = await setup(t);
  const a = bitmap('a');
  s.image();
  s.decodes[0].resolve(a);
  await settle();
  // Another operation of the same frame throws once, so guacamole.js runs the whole frame again.
  let throwOnce = true;
  const other = { drawImage() { if (throwOnce) { throwOnce = false; throw new Error('other'); } } };
  s.display.drawImage(other, 0, 0, a);
  assert.throws(() => s.sync(1), /other/);
  s.sync(2);
  assert.deepEqual(s.answers(), [1, 2]);
  assert.deepEqual(drawn, [a]);
  assert.equal(a.closeCount, 1);
  assert.deepEqual(s.diags(), []);
});

test('a draw that throws on the Image fallback path is reported too', async t => {
  const s = await setup(t);
  delete globalThis.createImageBitmap;
  const images = [];
  globalThis.Image = class { constructor() { images.push(this); this.width = this.height = 4; } };
  t.after(() => { delete globalThis.Image; });
  s.image();
  s.sync(1);
  failDraws = 1;
  images[0].onload();
  assert.deepEqual(s.answers(), [1]);
  assert.deepEqual(s.diags(), [['draw-failed', '0', '1', '0']]);
});

test('createImageBitmap is restored after every call, including one that throws', async t => {
  const s = await setup(t);
  s.image();
  assert.equal(globalThis.createImageBitmap, s.native);
  const throwing = () => { throw new TypeError('bad source'); };
  globalThis.createImageBitmap = throwing;
  s.image();
  s.sync(1);
  assert.equal(globalThis.createImageBitmap, throwing);
  s.decodes[0].resolve(bitmap('a'));
  await settle();
  assert.deepEqual(s.answers(), [1]);
  // The swap itself is undone even when the display throws during the call.
  const { guardDisplay } = await load();
  const broken = { drawBlob() { throw new Error('display'); }, flush() {} };
  guardDisplay({ display: broken, send() {}, connected: () => true }).stop();
  assert.throws(() => broken.drawBlob(), /display/);
  assert.equal(globalThis.createImageBitmap, throwing);
});

test('without createImageBitmap the stock path is left alone', async t => {
  const s = await setup(t);
  delete globalThis.createImageBitmap;
  const images = [];
  globalThis.Image = class { constructor() { images.push(this); } };
  t.after(() => { delete globalThis.Image; });
  s.image();
  assert.equal(globalThis.createImageBitmap, undefined);
  assert.equal(images.length, 1);
});

test('failures are merged and refresh requests back off from 1 s to 30 s, then start over', async t => {
  const s = await setup(t);
  const fail = async () => {
    s.image();
    s.decodes.at(-1).reject(new Error('broken'));
    await settle();
  };
  // The next request must go out after exactly `delay` ms.
  const expectRefresh = async delay => {
    const before = s.refreshes();
    await s.advance(delay - 1);
    assert.equal(s.refreshes(), before, `not before ${delay} ms`);
    await s.advance(1);
    assert.equal(s.refreshes(), before + 1, `after ${delay} ms`);
  };
  for (const delay of [1000, 2000, 4000, 8000, 16000, 30000, 30000]) {
    await fail();
    await fail();
    await expectRefresh(delay);
  }
  assert.deepEqual(s.sent.find(m => m[0] === 'refresh'), ['refresh']);
  await s.advance(61000);
  await fail();
  await expectRefresh(1000);
});

test('decode reports are limited to one per second and count every failure', async t => {
  const s = await setup(t);
  const fail = async () => {
    s.image(7);
    s.decodes.at(-1).reject(new Error('broken'));
    await settle();
  };
  await fail();
  await fail();
  await s.advance(1000);
  await fail();
  assert.deepEqual(s.diags('decode-failed'), [
    ['decode-failed', '0', '1', '7'],
    ['decode-failed', '0', '3', '7'],
  ]);
});

test('nothing is sent once the session is no longer connected or the guard is stopped', async t => {
  for (const end of [s => { s.session.connected = false; }, s => s.monitor.stop()]) {
    await t.test('ended', async sub => {
      const s = await setup(sub);
      s.image();
      s.image();
      s.sync(1);
      s.decodes[0].reject(new Error('broken'));
      await settle();
      end(s);
      s.sent.length = 0;
      await s.advance(9000);
      s.monitor.tick();
      await s.advance(60000);
      assert.deepEqual(s.sent.filter(m => !['sync', 'nop'].includes(m[0])), []);
    });
  }
});

test('stop removes the page listeners', async t => {
  const s = await setup(t);
  assert.deepEqual([...documentListeners.keys()].sort(), ['freeze', 'resume', 'visibilitychange']);
  s.monitor.stop();
  assert.equal(documentListeners.size, 0);
});

test('a sync left unanswered for more than 8 s is reported once, and so is the recovery', async t => {
  const s = await setup(t);
  const tickFor = async seconds => {
    for (let i = 0; i < seconds; i++) {
      await s.advance(1000);
      s.monitor.tick();
    }
  };
  s.image();
  s.sync(1);
  globalThis.document.hidden = true; // a background tab is judged too
  await tickFor(8);
  assert.deepEqual(s.diags('stalled'), []);
  await tickFor(1);
  assert.deepEqual(s.diags('stalled'), [['stalled', '1', '9000', '1']]);
  await s.advance(500);
  s.decodes[0].resolve(bitmap('a'));
  await settle();
  assert.deepEqual(s.answers(), [1]);
  assert.deepEqual(s.diags('recovered'), [['recovered', '1', '9500', '0']]);
  await tickFor(20);
  assert.equal(s.diags().length, 2);
});

test('prompt answers are never reported as a stall', async t => {
  const s = await setup(t);
  for (let second = 1; second <= 30; second++) {
    s.sync(second);
    await s.advance(1000);
    s.monitor.tick();
  }
  assert.equal(s.answers().length, 30);
  assert.deepEqual(s.diags(), []);
});

test('page state changes are reported with the time since the previous one of the same kind', async t => {
  const s = await setup(t);
  const fire = async (type, after, hidden) => {
    await s.advance(after);
    globalThis.document.hidden = hidden;
    documentListeners.get(type)();
  };
  await fire('visibilitychange', 5000, true);
  await fire('freeze', 2000, true);
  await fire('resume', 3000, true);
  await fire('visibilitychange', 1500, false);
  await fire('visibilitychange', 100, true);
  await fire('visibilitychange', 100, false); // a second "visible" within 1 s is dropped
  assert.deepEqual(s.diags(), [
    ['hidden', '1', '5000', '0'],
    ['frozen', '1', '7000', '0'],
    ['resumed', '1', '3000', '0'],
    ['visible', '0', '6500', '0'],
    ['hidden', '1', '100', '0'],
  ]);
});

test('page state changes are not sent before the session is connected', async t => {
  const s = await setup(t);
  s.session.connected = false;
  documentListeners.get('visibilitychange')();
  assert.deepEqual(s.sent, []);
});
