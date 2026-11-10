// SPDX-License-Identifier: GPL-3.0-or-later
// Liveness tracks backend work, not the mere arrival of a polling response.
(function expose(root, factory) {
  const api = factory();
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.RecoveryReview = api;
})(typeof globalThis !== "undefined" ? globalThis : this, () => {
  const STALE_MS = 30_000;
  const MONITOR_STALE_MS = 15_000;
  // Backend stops at 180s; allow time for its error to reach the window.
  const DEADLINE_MS = 195_000;
  const TIMEOUT_MESSAGE = "Recovery review stopped responding. No restore or uninstall has started. Keep the tablet awake and connected, then review again. If it repeats, restart the installer and open the active log.";

  function create({ invoke, onUpdate, onBusy, now = () => performance.now(),
    every = (fn) => setInterval(fn, 1000), stop = clearInterval,
    makeId = () => crypto.randomUUID() }) {
    let active = null;
    function update(review) {
      if (active !== review) return;
      const time = now();
      onUpdate({
        phase: review.phase,
        elapsedSeconds: Math.floor((time - review.started) / 1000),
        idleSeconds: Math.floor((time - review.progressAt) / 1000),
        stale: time - review.progressAt >= STALE_MS,
        monitorLost: time - review.contactAt >= MONITOR_STALE_MS,
      });
    }
    function finish(review, value, error) {
      if (active !== review) return;
      stop(review.timer);
      active = null;
      onBusy(false);
      if (error) review.reject(error);
      else review.resolve(value);
    }
    function poll(review) {
      if (review.polling || active !== review) return;
      review.polling = true;
      // Do not await this in the timer: a hung IPC call must not stall the clock.
      Promise.resolve().then(() => invoke("recovery_review_status")).then(snapshot => {
        if (active !== review || snapshot?.requestId !== review.id ||
            !Number.isSafeInteger(snapshot.sequence) || snapshot.sequence < review.sequence) return;
        review.contactAt = now();
        if (snapshot.sequence > review.sequence) {
          review.sequence = snapshot.sequence;
          review.phase = snapshot.phase;
          // A poll arriving late must not present old work as fresh activity.
          review.progressAt = Math.min(now(), now() - Math.max(0, Number(snapshot.idleSeconds) || 0) * 1000);
        }
        update(review);
      }).catch(() => {
        // The independent clock will expose loss of monitoring, without hiding
        // an otherwise successful plan result behind a transient poll failure.
      }).finally(() => { review.polling = false; });
    }
    return {
      isRunning: () => active !== null,
      abandon() {
        if (active) finish(active, null);
      },
      start(request) {
        if (active) return Promise.resolve(null);
        return new Promise((resolve, reject) => {
          const time = now();
          const review = { id: makeId(), started: time, progressAt: time,
            contactAt: time, phase: "waiting_for_session", sequence: 0,
            polling: false, resolve, reject, timer: null };
          active = review;
          onBusy(true);
          update(review);
          review.timer = every(() => {
            if (active !== review) return;
            if (now() - review.started >= DEADLINE_MS) {
              finish(review, null, TIMEOUT_MESSAGE);
              return;
            }
            update(review);
            poll(review);
          });
          Promise.resolve().then(() => {
            if (active !== review) return null;
            return invoke("build_recovery_plan", {
              request: { ...request, reviewId: review.id },
            });
          }).then(plan => {
            // Timers can be throttled while the window is hidden/suspended.
            if (now() - review.started >= DEADLINE_MS) finish(review, null, TIMEOUT_MESSAGE);
            else finish(review, plan);
          }, error => finish(review, null, error));
          poll(review);
        });
      },
    };
  }
  return { create };
});
