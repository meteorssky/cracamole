// Keeps one image that cannot be decoded or drawn from freezing the display, and reports it.
//
// guacamole.js blocks its ordered draw queue until createImageBitmap() resolves and never handles
// a rejection; an exception while drawing likewise leaves the frame in the queue for good. Either
// way no later `sync` is answered. Here every decode ends, with a transparent stand-in if need be,
// and no image draw throws; the server is then asked to send the screen again (`refresh`).
// Bitmaps, which guacamole.js leaves to the garbage collector, are closed once drawn.
// `diag` messages put these events, stuck frames and page suspensions into the server log.

export const LIMITS = {
  // Background tabs may run this timer late (1 s, at worst 1 min steps), never early.
  decodeMs: 10000,
  stalledMs: 8000, // a `sync` unanswered for longer than this
  refreshMinMs: 1000,
  refreshMaxMs: 30000,
  refreshResetMs: 60000, // this long without a failure: start over at refreshMinMs
  diagGapMs: 1000, // at most one `diag` of a kind in this time
};

/**
 * @param {object} options
 * @param {Guacamole.Display} options.display  its drawBlob and flush are wrapped
 * @param {(...elements:string[]) => void} options.send  sends one tunnel instruction
 * @param {() => boolean} options.connected  nothing is sent unless this is true
 * @param {() => number} [options.now]  monotonic milliseconds
 * @returns {{tick:() => void, stop:() => void}}  call tick about once a second while connected
 */
export function guardDisplay({ display, send, connected, now = () => performance.now() }) {
  const waiting = []; // when each unanswered `sync` arrived; answers come in order
  const reported = {}; // diag kind -> when it was last sent
  const counts = { 'decode-failed': 0, 'decode-timeout': 0, 'draw-failed': 0 };
  let decoding = 0;
  let stalledSince = null;
  let refreshTimer = null;
  let refreshDelay = LIMITS.refreshMinMs;
  let failedAt = -Infinity;
  let visibilityAt = now();
  let freezeAt = visibilityAt;
  let stopped = false;
  let blank = null;

  function diag(kind, a, b = 0) {
    if (stopped || !connected()) return;
    const at = now();
    if (at - (reported[kind] ?? -Infinity) < LIMITS.diagGapMs) return;
    reported[kind] = at;
    send('diag', kind, document.hidden ? '1' : '0', String(Math.round(a)), String(b));
  }

  // Failures until the timer fires share one request; repeated ones are spaced further apart.
  function requestRefresh() {
    const at = now();
    if (at - failedAt > LIMITS.refreshResetMs) refreshDelay = LIMITS.refreshMinMs;
    failedAt = at;
    if (refreshTimer !== null) return;
    refreshTimer = setTimeout(() => {
      refreshTimer = null;
      if (connected()) send('refresh');
    }, refreshDelay);
    refreshDelay = Math.min(refreshDelay * 2, LIMITS.refreshMaxMs);
  }

  function failure(kind, bytes) {
    if (stopped) return;
    counts[kind] += 1;
    diag(kind, counts[kind], bytes);
    requestRefresh();
  }

  // Stands in for the layer guacamole.js draws one image on: draws it once, never throws.
  function once(layer) {
    let done = false;
    return {
      drawImage(x, y, image) {
        // A frame runs again if another of its operations threw; the bitmap is closed by then.
        if (done) return;
        done = true;
        try {
          layer.drawImage(x, y, image);
        } catch {
          failure('draw-failed', 0);
        } finally {
          if (image !== blank) image.close?.(); // ImageBitmap only; an <img> has no close
        }
      },
    };
  }

  // Always resolves: with the bitmap, or with a transparent pixel after a failure or a timeout.
  function decode(native, source) {
    return new Promise(resolve => {
      let done = false;
      const finish = image => {
        done = true;
        decoding -= 1;
        clearTimeout(timer);
        resolve(image);
      };
      const giveUp = kind => {
        if (done) return;
        blank ??= Object.assign(document.createElement('canvas'), { width: 1, height: 1 });
        finish(blank);
        failure(kind, source.size);
      };
      decoding += 1;
      const timer = setTimeout(() => giveUp('decode-timeout'), LIMITS.decodeMs);
      const failed = () => giveUp('decode-failed');
      try {
        native.call(globalThis, source).then(bitmap => {
          if (done) bitmap.close();
          else finish(bitmap);
        }, failed);
      } catch {
        failed();
      }
    });
  }

  const drawBlob = display.drawBlob;
  display.drawBlob = function guardedDrawBlob(layer, x, y, blob) {
    const args = [once(layer), x, y, blob]; // drawBlob uses nothing but drawImage of the layer
    const native = globalThis.createImageBitmap;
    if (!native) return drawBlob.apply(this, args); // the Image fallback handles load errors
    // Swapped only for this synchronous call, in which guacamole.js starts the decode.
    globalThis.createImageBitmap = source => decode(native, source);
    try {
      return drawBlob.apply(this, args);
    } finally {
      globalThis.createImageBitmap = native;
    }
  };

  // A frame's flush callback is what answers its `sync`.
  const flush = display.flush;
  display.flush = function watchedFlush(callback, ...rest) {
    waiting.push(now());
    return flush.call(this, () => {
      waiting.shift();
      callback?.();
      checkRecovered();
    }, ...rest);
  };

  function checkRecovered() {
    if (stalledSince === null) return;
    const at = now();
    if (waiting.length && at - waiting[0] > LIMITS.stalledMs) return;
    diag('recovered', at - stalledSince, decoding);
    stalledSince = null;
  }

  const onVisibility = () => {
    const at = now();
    diag(document.hidden ? 'hidden' : 'visible', at - visibilityAt);
    visibilityAt = at;
  };
  const onPageState = kind => () => {
    const at = now();
    diag(kind, at - freezeAt);
    freezeAt = at;
  };
  const listeners = [
    ['visibilitychange', onVisibility],
    ['freeze', onPageState('frozen')],
    ['resume', onPageState('resumed')],
  ];
  for (const [type, listener] of listeners) document.addEventListener(type, listener);

  return {
    tick() {
      if (stopped || stalledSince !== null || !waiting.length || !connected()) return;
      const age = now() - waiting[0];
      if (age <= LIMITS.stalledMs) return;
      stalledSince = waiting[0];
      diag('stalled', age, decoding);
    },
    stop() {
      stopped = true;
      clearTimeout(refreshTimer);
      refreshTimer = null;
      for (const [type, listener] of listeners) document.removeEventListener(type, listener);
    },
  };
}
