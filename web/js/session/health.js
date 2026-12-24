// Decides when a live session deserves a warning. Pure logic: the clock is injected and nothing
// here touches the DOM, Guacamole or the network. It is fed by signals that already exist: the
// once-a-second stats tick, the tunnel's own "unstable" state, and our answers to `sync`.
//
// Every protocol sends a `sync` at least every 5 s, even when the remote screen is static, and
// guacamole.js answers it only after the frames before it were drawn. So "no answer for 8 s" means
// that the picture is stuck (server or browser), not that nothing is happening on the remote.

export const LIMITS = {
  stalledMs: 8000, // no frame boundary drawn for this long
  latencyMs: 500, // round trip that makes typing and pointing hard
  networkMs: 3000, // the network must stay bad this long before warning
  networkClearMs: 3000, // and good this long before the warning goes away
  // Longer than stalledMs: a session that keeps stalling shows one steady warning, not a flicker.
  stalledClearMs: 9000,
  tickGapMs: 3000, // ticks further apart than this: the page was suspended or throttled
};

/**
 * @param {() => number} [now]  monotonic milliseconds
 */
export function createHealth(now = () => performance.now()) {
  let drawnAt = now();
  let tickedAt = drawnAt;
  let unstable = false;
  let networkBadSince = null;
  let shown = null;
  let clearAt = 0;

  // Time spent hidden or suspended says nothing about the connection: start measuring afresh.
  function restart(at) {
    drawnAt = at;
    networkBadSince = null;
  }

  return {
    // A frame boundary was drawn and answered.
    drawn() {
      drawnAt = now();
    },
    // The tunnel received nothing at all for a while (or recovered).
    setUnstable(value) {
      unstable = value;
    },
    /**
     * Call about once a second while connected.
     * @param {{latency:number|null, hidden:boolean}} sample
     * @returns {null|'network'|'stalled'}
     */
    update({ latency, hidden }) {
      const at = now();
      const suspended = at - tickedAt > LIMITS.tickGapMs;
      tickedAt = at;
      if (hidden) {
        restart(at);
        shown = null;
        return shown;
      }
      if (suspended) restart(at);

      const networkBad = unstable || (latency !== null && latency >= LIMITS.latencyMs);
      if (!networkBad) networkBadSince = null;
      else if (networkBadSince === null) networkBadSince = at;

      if (networkBad) {
        // A dead network also stops frames; name the cause, not the symptom.
        if (at - networkBadSince >= LIMITS.networkMs) {
          shown = 'network';
          clearAt = at + LIMITS.networkClearMs;
        }
      } else if (at - drawnAt >= LIMITS.stalledMs) {
        shown = 'stalled';
        clearAt = at + LIMITS.stalledClearMs;
      }
      if (shown && at >= clearAt) shown = null;
      return shown;
    },
  };
}
