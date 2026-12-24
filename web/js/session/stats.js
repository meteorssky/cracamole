// Connection quality sampling for one session. Nothing here touches the Guacamole library:
// it watches the tunnel's WebSocket (bytes, ping echoes) and the client's frame syncs.
//
// RTT is browser <-> cracamole-web (the tunnel echoes our own "ping" instructions); it does not
// include the hop from the server to the remote host.

const WINDOW = 30; // RTT samples kept for the average / jitter / graph
const PING_MS = 1000;
const PING_RE = /4\.ping,\d+\.(q\d+)/g;

let armed = null;
let installed = false;

// Replaces WebSocket once so the tunnel's socket created while a Stats is armed can be observed.
// Subclassing keeps every other WebSocket (including test doubles installed earlier) untouched.
function install() {
  if (installed || typeof WebSocket === 'undefined') return;
  installed = true;
  const Base = WebSocket;
  const owners = new WeakMap(); // socket -> Stats
  globalThis.WebSocket = class extends Base {
    constructor(...args) {
      super(...args);
      if (armed) {
        const target = armed;
        armed = null;
        owners.set(this, target);
        target.attach(this);
      }
    }

    // A prototype method (not an own property) so code that wraps WebSocket.prototype.send still works.
    send(payload) {
      owners.get(this)?.sent(payload);
      return super.send(payload);
    }
  };
}

/**
 * @param {object} [hooks]
 * @param {() => void} [hooks.onTick]  once a second while the socket is open
 * @param {() => void} [hooks.onSyncAnswer]  guacamole.js answered a `sync` (the frame was drawn)
 */
export function createStats({ onTick = () => {}, onSyncAnswer = () => {} } = {}) {
  install();
  const rtt = [];
  const sent = new Map(); // ping id -> performance.now()
  let socket = null;
  let seq = 0;
  let timer = null;
  let startedAt = performance.now();
  let rxBytes = 0;
  let txBytes = 0;
  let frames = 0;
  let rate = { rx: 0, tx: 0, fps: 0 };
  let last = { at: startedAt, rx: 0, tx: 0, frames: 0 };
  const losses = []; // when pings went unanswered; only the last minute counts

  function ping() {
    if (!socket || socket.readyState !== 1) return;
    // A ping still unanswered after 5 s counts as lost.
    const now = performance.now();
    for (const [id, at] of sent) {
      if (now - at > 5000) {
        sent.delete(id);
        losses.push(now);
      }
    }
    const id = 'q' + ++seq;
    sent.set(id, now);
    try {
      const frame = '0.,4.ping,' + id.length + '.' + id + ';';
      socket.send(frame);
    } catch {
      sent.delete(id);
    }
  }

  function sample() {
    const now = performance.now();
    const seconds = Math.max((now - last.at) / 1000, 0.001);
    rate = {
      rx: ((rxBytes - last.rx) * 8) / 1000 / seconds,
      tx: ((txBytes - last.tx) * 8) / 1000 / seconds,
      fps: (frames - last.frames) / seconds,
    };
    last = { at: now, rx: rxBytes, tx: txBytes, frames };
  }

  const stats = {
    // Called by the WebSocket wrapper with the tunnel's socket.
    attach(ws) {
      socket = ws;
      startedAt = performance.now();
      last = { at: startedAt, rx: 0, tx: 0, frames: 0 };
      ws.addEventListener('message', event => {
        // The binary tunnel (`?binary=1`) sends image bands as ArrayBuffer messages and
        // control instructions (including our ping echoes) as text; count both.
        if (event.data instanceof ArrayBuffer) {
          rxBytes += event.data.byteLength;
          return;
        }
        const data = typeof event.data === 'string' ? event.data : '';
        rxBytes += data.length;
        if (!data.includes(',4.ping,')) return;
        PING_RE.lastIndex = 0;
        for (let m = PING_RE.exec(data); m; m = PING_RE.exec(data)) {
          const at = sent.get(m[1]);
          if (at === undefined) continue;
          sent.delete(m[1]);
          rtt.push(performance.now() - at);
          if (rtt.length > WINDOW) rtt.shift();
        }
      });
      ws.addEventListener('open', () => {
        ping();
        timer = setInterval(() => {
          sample();
          ping();
          onTick();
        }, PING_MS);
      });
      ws.addEventListener('close', () => stats.stop());
    },
    sent(payload) {
      if (typeof payload !== 'string') return;
      txBytes += payload.length;
      if (payload.startsWith('4.sync,')) onSyncAnswer();
    },
    // Runs fn while the next WebSocket created is bound to this Stats.
    arm(fn) {
      armed = stats;
      try {
        return fn();
      } finally {
        if (armed === stats) armed = null;
      }
    },
    frame() {
      frames += 1;
    },
    // Newest round trip, or the age of the oldest unanswered ping when that is already longer.
    latency() {
      const [oldest] = sent.values();
      const waiting = oldest === undefined ? null : performance.now() - oldest;
      const newest = rtt.length ? rtt[rtt.length - 1] : null;
      return waiting === null || newest === null ? waiting ?? newest : Math.max(waiting, newest);
    },
    stop() {
      clearInterval(timer);
      timer = null;
    },
    snapshot() {
      const cutoff = performance.now() - 60000;
      while (losses.length && losses[0] < cutoff) losses.shift();
      const count = rtt.length;
      const avg = count ? rtt.reduce((a, b) => a + b, 0) / count : null;
      let jitter = null;
      if (count > 1) {
        let total = 0;
        for (let i = 1; i < count; i += 1) total += Math.abs(rtt[i] - rtt[i - 1]);
        jitter = total / (count - 1);
      }
      return {
        rtt: count ? rtt[count - 1] : null,
        rttAvg: avg,
        rttMin: count ? Math.min(...rtt) : null,
        rttMax: count ? Math.max(...rtt) : null,
        jitter,
        history: [...rtt],
        lost: losses.length,
        rxKbps: rate.rx,
        txKbps: rate.tx,
        fps: rate.fps,
        rxBytes,
        txBytes,
        uptimeMs: performance.now() - startedAt,
        live: socket?.readyState === 1,
      };
    },
  };
  return stats;
}

// Overall rating from the latest numbers. Thresholds are for interactive remote work.
export function rate(snapshot) {
  if (!snapshot.live) return { level: 'idle', label: '未連線' };
  if (snapshot.health === 'stalled') return { level: 'poor', label: '畫面停滯' };
  if (snapshot.health === 'network') return { level: 'poor', label: '網路不穩' };
  if (snapshot.rttAvg === null) return { level: 'idle', label: '量測中…' };
  const bad = snapshot.rttAvg > 300 || snapshot.lost >= 3 || (snapshot.jitter ?? 0) > 100;
  if (bad) return { level: 'poor', label: '不佳' };
  const fair = snapshot.rttAvg > 120 || snapshot.lost >= 1 || (snapshot.jitter ?? 0) > 40;
  return fair ? { level: 'fair', label: '普通' } : { level: 'good', label: '良好' };
}
