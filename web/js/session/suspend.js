// Knows whether the page was recently suspended: a background tab frozen by the browser, or the
// whole computer asleep. No script runs meanwhile, so the tunnel times out through no fault of the
// network or the remote host; such an ending is reported as its own reason and reconnected
// automatically (views/stage.js).

export const LIMITS = {
  // Background tabs run timers as rarely as once a minute; a longer silence is a suspension.
  gapMs: 90000,
  // How long after waking a tunnel failure still counts. Longer than the tunnel's 15 s receive
  // timeout, which may start over with the page.
  recentMs: 20000,
};

/**
 * @param {object} [options]
 * @param {EventTarget} [options.page]
 * @param {() => number} [options.now]  wall clock: a monotonic one may stop while asleep
 * @returns {{tick:() => void, recent:() => boolean, stop:() => void}}  call tick about once a second
 */
export function watchSuspension({ page = document, now = () => Date.now() } = {}) {
  let tickedAt = now();
  let frozen = false;
  let wokeAt = -Infinity;

  const onFreeze = () => { frozen = true; };
  const onResume = () => {
    frozen = false;
    wokeAt = now();
  };
  page.addEventListener('freeze', onFreeze);
  page.addEventListener('resume', onResume);

  function tick() {
    const at = now();
    if (at - tickedAt > LIMITS.gapMs) wokeAt = at;
    tickedAt = at;
  }

  return {
    tick,
    // Whether a tunnel failure happening now is explained by a suspension.
    recent() {
      tick(); // the failure may be the first thing that runs after waking
      return frozen || now() - wokeAt <= LIMITS.recentMs;
    },
    stop() {
      page.removeEventListener('freeze', onFreeze);
      page.removeEventListener('resume', onResume);
    },
  };
}
