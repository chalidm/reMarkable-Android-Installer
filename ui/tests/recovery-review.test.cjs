// SPDX-License-Identifier: GPL-3.0-or-later
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { create } = require("../recovery-review.js");
const logic = require("../logic.js");

function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
async function flush() {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}
function harness() {
  let time = 0, identifier = 0;
  const callbacks = new Set(), busy = [], updates = [], commands = [];
  let snapshot = null, polling = null;
  const work = [];
  const options = {
    now: () => time,
    every: callback => { callbacks.add(callback); return callback; },
    stop: callback => callbacks.delete(callback),
    makeId: () => "review-" + ++identifier,
    onBusy: value => busy.push(value),
    onUpdate: value => updates.push(value),
    invoke: (command, args) => {
      commands.push(command);
      if (command === "build_recovery_plan") {
        const next = deferred();
        work.push({ ...next, args });
        return next.promise;
      }
      assert.equal(command, "recovery_review_status");
      return polling || Promise.resolve(snapshot);
    },
  };
  return {
    options, busy, updates, commands, work, callbacks,
    get last() { return updates.at(-1); },
    set snapshot(value) { snapshot = value; },
    set polling(value) { polling = value; },
    async advance(seconds, tick = true) {
      time += seconds * 1000;
      if (tick) [...callbacks].forEach(callback => callback());
      await flush();
    },
  };
}

async function testMonitor() {
  const h = harness(), review = create(h.options);
  const result = review.start({ uninstall: true, deleteAndroidData: false });
  assert.deepEqual(h.busy, [true], "busy feedback must precede all desktop work");
  assert.equal(h.last.elapsedSeconds, 0);
  await flush();
  assert.equal(h.work[0].args.request.reviewId, "review-1");
  assert.equal(await review.start({ uninstall: false }), null);
  assert.equal(h.work.length, 1, "duplicate clicks must not queue another review");
  h.snapshot = { requestId: "review-1", sequence: 2, phase: "connecting", idleSeconds: 0 };
  await h.advance(1);
  await h.advance(31);
  assert.equal(h.last.stale, true, "unchanged snapshots must not fake progress");
  assert.equal(h.last.monitorLost, false, "status endpoint is still responding");
  h.snapshot = { requestId: "review-1", sequence: 3, phase: "waiting_for_stock_boot", idleSeconds: 0 };
  await h.advance(1);
  assert.equal(h.last.stale, false);
  assert.equal(h.last.phase, "waiting_for_stock_boot");
  // An older response and another review's response cannot change this phase.
  h.snapshot = { requestId: "review-1", sequence: 2, phase: "connecting", idleSeconds: 0 };
  await h.advance(1);
  assert.equal(h.last.phase, "waiting_for_stock_boot");
  h.snapshot = { requestId: "other", sequence: 99, phase: "building_plan", idleSeconds: 0 };
  await h.advance(1);
  assert.equal(h.last.phase, "waiting_for_stock_boot");
  h.snapshot = { requestId: "review-1", sequence: 4, phase: "waiting_for_stock_boot", idleSeconds: 35 };
  await h.advance(1);
  assert.equal(h.last.stale, true, "a delayed snapshot must retain its real age");
  h.work[0].resolve({ summary: "reviewed" });
  assert.deepEqual(await result, { summary: "reviewed" });
  assert.equal(h.callbacks.size, 0);
  assert.deepEqual(h.busy, [true, false]);
}

async function testTimeoutsAndLateResults() {
  const h = harness(), review = create(h.options);
  h.polling = deferred().promise;
  const result = review.start({ uninstall: true }).catch(error => error);
  await flush();
  await h.advance(16);
  assert.equal(h.last.monitorLost, true, "a hung status IPC cannot stop the clock");
  await h.advance(179);
  assert.match(await result, /stopped responding/);
  assert.equal(review.isRunning(), false);
  assert.equal(h.callbacks.size, 0);
  h.work[0].resolve({ summary: "too late" });
  await flush();
  assert.deepEqual(h.busy, [true, false]);

  h.polling = null;
  const second = review.start({ uninstall: true });
  await flush();
  review.abandon();
  assert.equal(await second, null);
  const third = review.start({ uninstall: false });
  await flush();
  h.work[1].resolve({ summary: "old abandoned plan" });
  await flush();
  assert.equal(review.isRunning(), true, "old results cannot finish a newer review");
  h.work[2].resolve({ summary: "fresh plan" });
  assert.deepEqual(await third, { summary: "fresh plan" });

  const suspended = review.start({ uninstall: true }).catch(error => error);
  await flush();
  await h.advance(196, false);
  h.work[3].resolve({ summary: "late after suspended timers" });
  assert.match(await suspended, /stopped responding/);
  assert.equal(h.callbacks.size, 0);
}

async function testBackendFailure() {
  const h = harness(), review = create(h.options);
  const result = review.start({}).catch(error => error);
  await flush();
  h.work[0].reject("Stock has not become ready for recovery.");
  assert.match(await result, /Stock has not become ready/);
  assert.equal(h.callbacks.size, 0);
  assert.equal(review.isRunning(), false);
}

// Run the actual UI wiring, not an imitation, with the same fake-clock monitor.
async function testClickHandler(succeed) {
  const source = fs.readFileSync(path.join(__dirname, "..", "app.js"), "utf8");
  const wiring = source.slice(source.indexOf("function updateRecoveryEnabled()"),
    source.indexOf('$("recovery-back").addEventListener'));
  const h = harness(), nodes = new Map(), failures = [], stages = [];
  const $ = id => {
    if (!nodes.has(id)) nodes.set(id, {
      disabled: false, hidden: true, textContent: "", checked: false, value: "",
      focus() { this.focused = true; }, setAttribute(name, value) { this[name] = value; },
      addEventListener(name, handler) { this[name] = handler; },
    });
    return nodes.get(id);
  };
  $("recovery-uninstall").checked = true;
  $("restart-stock-recovery").disabled = true;
  const state = { facts: { android_running: false }, restorePrimary: "/backup", plan: { old: true } };
  vm.runInNewContext(wiring, {
    $, state, logic, recoveryReview: null, invoke: h.options.invoke,
    window: { RecoveryReview: { create: options => create({ ...h.options, ...options }) } },
    renderPlan: () => {}, show: stage => stages.push(stage),
    fail: (node, error) => { node.hidden = false; failures.push(error); },
  });
  const result = $("review-recovery").click();
  assert.equal($("review-recovery").disabled, true);
  assert.equal($("review-recovery").textContent, "Reviewing…");
  assert.equal($("review-recovery")["aria-busy"], "true");
  assert.equal($("recovery-review-progress").hidden, false);
  assert.equal($("recovery-review-progress").focused, true);
  assert.equal($("recovery-back").disabled, true);
  assert.equal($("pick-restore-primary").disabled, true);
  assert.equal($("recovery-uninstall").disabled, true);
  assert.equal($("recovery-delete-data").disabled, true);
  assert.equal(state.plan, null, "old plan must be cleared immediately");
  await $("review-recovery").click();
  await flush();
  assert.equal(h.work.length, 1);
  assert.equal(stages.length, 0);
  await h.advance(31);
  assert.match($("recovery-review-stale").textContent, /stale/);
  if (succeed) h.work[0].resolve({ summary: "Safe plan", confirmation: "REMOVE" });
  else h.work[0].reject("Could not connect to the tablet.");
  await result;
  assert.equal($("review-recovery").disabled, false);
  assert.equal($("recovery-back").disabled, false);
  assert.equal($("restart-stock-recovery").disabled, true, "restore original disabled controls");
  assert.equal($("recovery-review-spinner").hidden, true);
  assert.equal(h.callbacks.size, 0);
  assert.equal($("start").disabled, true, "explicit fresh consent is still required");
  if (succeed) {
    assert.deepEqual(stages, ["confirm"]);
    assert.equal($("recovery-review-progress").hidden, true);
    assert.equal($("confirmation").value, "");
    assert.equal($("write-risk").checked, false);
  } else {
    assert.deepEqual(stages, []);
    assert.deepEqual(failures, ["Could not connect to the tablet."]);
    assert.match($("recovery-review-phase").textContent, /Review stopped/);
    assert.equal($("recovery-review-stale").textContent, "");
    assert.equal(state.plan, null);
  }
}

(async () => {
  await testMonitor();
  await testTimeoutsAndLateResults();
  await testBackendFailure();
  await testClickHandler(true);
  await testClickHandler(false);
  console.log("Recovery review loading, liveness, timeouts, late-result and consent tests passed");
})().catch(error => { console.error(error); process.exitCode = 1; });
