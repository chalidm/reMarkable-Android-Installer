// SPDX-License-Identifier: GPL-3.0-or-later
// Execute the real run handlers; no tablet, Tauri runtime, browser or network.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const logic = require("../logic.js");
const source = fs.readFileSync(path.join(__dirname, "../app.js"), "utf8");
const runSource = source.slice(source.indexOf("// --- run "), source.indexOf("// --- update path "));
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function node() {
  const queries = new Map();
  return {
    children: [], handlers: {}, hidden: false, disabled: false, checked: false, value: "",
    textContent: "", className: "",
    set innerHTML(value) { this.children = []; this.html = value; },
    get innerHTML() { return this.html; },
    appendChild(child) { this.children.push(child); },
    querySelector(selector) {
      if (!queries.has(selector)) queries.set(selector, node());
      return queries.get(selector);
    },
    addEventListener(name, handler) { this.handlers[name] = handler; },
    removeAttribute(name) { delete this[name]; },
    scrollIntoView() {},
  };
}
const elements = new Map();
const $ = id => {
  if (!elements.has(id)) elements.set(id, node());
  return elements.get(id);
};
let uuid = 0, now = 0, current = null, nextPoll = null, shown = null;
const runs = [], failures = [], events = {};
const state = { plan: null };
const context = vm.createContext({
  $, state, logic, stepTitle: step => step.kind,
  crypto: { randomUUID: () => `00000000-0000-0000-0000-${String(++uuid).padStart(12, "0")}` },
  performance: { now: () => now },
  document: { createElement: node },
  window: { setInterval: () => 1, clearInterval() {}, setTimeout: () => 1 },
  show: stage => { shown = stage; },
  fail: (_element, error) => failures.push(error),
  listen: async (name, listener) => { events[name] = listener; },
  invoke: async (command, args) => {
    if (command === "run_plan") {
      const pending = deferred();
      runs.push({ ...pending, id: args.runId });
      return pending.promise;
    }
    if (command === "current_progress") {
      if (nextPoll) { const pending = nextPoll; nextPoll = null; return pending.promise; }
      return current;
    }
    throw new Error("Unexpected test command: " + command);
  },
});
vm.runInContext(runSource, context);
const api = vm.runInContext("({ pollProgress, updateRunMonitor })", context);
const flush = async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); };
function progress(run, sequence, overallFraction, done = false) {
  const total = state.plan.steps.length;
  return { runId: runs[run].id, sequence, overallFraction, index: done ? total - 1 : 0,
    total, completedSteps: done ? total : 0, state: done ? "done" : "running",
    title: done ? "Final planned stage" : "Safety check", fraction: overallFraction };
}
function emit(value) {
  current = value;
  events["installer://step"]({ payload: value });
}
function plan(kind, total, deleteData = false) {
  state.plan = { kind, steps: Array.from({ length: total }, () => ({ kind: "rebind" })) };
  if (kind === "update_stock") state.plan.stock_update = {
    required_os: "3.28.0.172",
    instructions: ["Open Settings > General > Software.", "Install only exactly 3.28.0.172; otherwise stop."],
  };
  if (kind === "uninstall") state.plan.steps[total - 1] = {
    kind: "remove_android_runtime", delete_user_data: deleteData,
  };
}

(async () => {
  plan("uninstall", 5, true);
  const first = $("start").handlers.click();
  await flush();
  await $("start").handlers.click();
  assert.equal(runs.length, 1, "duplicate Start must not create another operation");
  const oldDone = progress(0, 2, 1, true);
  emit(oldDone);
  assert.equal($("overall-percent").textContent, "99%");
  assert.match($("run-current").textContent, /verifying the result/);
  assert.match($("run-detail").textContent, /Make sure the computer stays awake/);
  assert.doesNotMatch($("run-detail").textContent, /protection remains active/);
  assert.equal(shown, "run", "wait for final inventory before claiming success");
  // An old in-flight poll must neither lock nor contaminate the next run.
  const delayed = deferred();
  nextPoll = delayed;
  const oldPoll = api.pollProgress();
  runs[0].resolve({ facts: { running_slot: "a" }, verifiedAndroidSlot: null, warning: null });
  await first;
  assert.equal(shown, "done");
  assert.match($("done-body").innerHTML, /deleted and its removal verified/);
  assert.equal($("overall-percent").textContent, "100%");

  plan("install", 28);
  const second = $("start").handlers.click();
  await flush();
  assert.equal($("overall-percent").textContent, "0%", "old completion snapshot must be rejected");
  delayed.resolve(oldDone);
  await oldPoll;
  events["installer://step"]({ payload: oldDone });
  assert.equal($("overall-percent").textContent, "0%", "late old events must also be rejected");
  emit(progress(1, 1, 0));
  emit(progress(1, 2, 0.4));
  assert.equal($("overall-percent").textContent, "40%");
  emit(progress(1, 2, 1, true));
  assert.equal($("overall-percent").textContent, "40%", "duplicate sequence cannot change the snapshot");
  emit(progress(1, 1, 0));
  assert.equal($("overall-percent").textContent, "40%", "out-of-order snapshot must be rejected");

  now += 31000;
  await api.pollProgress();
  api.updateRunMonitor();
  assert.match($("run-monitor-status").textContent, /No new progress/);
  now += 16000;
  api.updateRunMonitor();
  assert.match($("run-monitor-status").textContent, /monitoring is not responding/);
  state.hostPowerMode = "wsl";
  emit(progress(1, 3, 1, true));
  assert.match($("run-detail").textContent, /Make sure the computer stays awake/);
  assert.doesNotMatch($("run-detail").textContent, /protection remains active/);
  assert.equal($("overall-percent").textContent, "99%");
  runs[1].reject("Final status check timed out");
  await second;
  assert.equal(shown, "run");
  assert.deepEqual(failures, ["Final status check timed out"]);
  assert.equal($("run-recovery").hidden, false);
  assert.equal($("run-monitor-status").textContent, "");
  assert.equal($("overall-percent").textContent, "99%", "failure must not display success");

  // Restart after a failed operation and verify consent comes from the plan,
  // not a checkbox that could have changed after review.
  plan("uninstall", 5, false);
  $("recovery-delete-data").checked = true;
  const third = $("start").handlers.click();
  await flush();
  state.hostPowerMode = "native";
  emit(progress(2, 1, 1, true));
  assert.match($("run-detail").textContent, /protection remains active/);
  runs[2].resolve({ facts: { running_slot: "a" }, verifiedAndroidSlot: null, warning: null });
  await third;
  assert.match($("done-body").innerHTML, /App data was kept/);
  assert.equal($("overall-percent").textContent, "100%");
  assert.equal($("done-warning").hidden, true);

  // Regression: the exact observed failure was AFTER Android's mandatory
  // health check and key cleanup. A refresh warning is not a failed flash.
  for (const kind of ["install", "boot_android", "uninstall", "restore", "update_stock"]) {
    plan(kind, kind === "install" ? 28 : 5);
    const index = runs.length;
    const finished = $("start").handlers.click();
    await flush();
    emit(progress(index, 1, 1, true));
    assert.equal(shown, "run", "do not infer success from progress alone");
    const warning = "The operation completed, but tablet details could not be refreshed.";
    runs[index].resolve({ facts: null, verifiedAndroidSlot: kind === "install" || kind === "boot_android" ? "b" : null, warning });
    await finished;
    assert.equal(shown, "done");
    assert.equal($("overall-percent").textContent, "100%");
    assert.equal($("done-warning").textContent, warning);
    assert.equal($("done-warning").hidden, false);
    assert.equal($("run-recovery").hidden, true);
    assert.equal(state.facts, null, "never retain pre-operation facts after a lost refresh");
    assert.deepEqual(failures, ["Final status check timed out"], "warning must not enter the error handler");
    assert.equal($("done-stock-guide").hidden, kind !== "update_stock");
    if (kind === "update_stock") {
      assert.match($("done-body").innerHTML, /No firmware update has been installed/);
      assert.equal($("restart-app").textContent, "Reconnect and check version");
      assert.deepEqual($("done-stock-guide").querySelector("ol").children.map(item => item.textContent),
        state.plan.stock_update.instructions, "manual instructions survive completion and a lost status refresh");
      assert.match($("done-stock-guide").innerHTML, /Manual steps still required/);
    }
    if (kind === "install" || kind === "boot_android") {
      assert.match($("done-body").innerHTML, /slot B and started successfully/);
      assert.equal($("done-title").textContent, "Android boot verified");
    }
  }

  // Real boot shape: review and execution each show three unique stages.
  state.plan = { kind: "boot_android", steps: [
    { kind: "rebind" }, { kind: "verify_installed_android", slot: "b" },
    { kind: "prepare_stock" }, { kind: "rebind" },
    { kind: "boot_android", android_slot: "b" }, { kind: "confirm_android_healthy", android_slot: "b" },
  ] };
  const bootIndex = runs.length;
  const boot = $("start").handlers.click();
  await flush();
  assert.deepEqual($("progress").children.map(row => row.querySelector(".what").textContent),
    ["Verify installed Android", "Prepare a safe restart", "Start Android"]);
  // A reconnect/poll can miss ALL events for earlier steps. They must still
  // become complete when a newer snapshot arrives.
  emit({ runId: runs[bootIndex].id, sequence: 1, index: 2, total: 6,
    state: "running", completedSteps: 2, title: "Prepare stock update safety",
    detail: "Waiting for stock updater services to stop", fraction: null, overallFraction: 2 / 6 });
  assert.equal($("progress").children[0].className, "done");
  assert.equal($("progress").children[1].className, "running");
  assert.equal($("progress").children[1].querySelector(".bar").hidden, false);
  assert.equal($("current-bar").value, undefined, "unmeasured work must remain indeterminate");
  assert.equal($("run-current").textContent, "Prepare a safe restart");
  const percent = $("overall-percent").textContent;
  now += 12000;
  emit({ ...current, sequence: 2, detail: "Waiting for stock updater services to stop · waiting 12s" });
  api.updateRunMonitor();
  assert.match($("run-detail").textContent, /waiting 12s/);
  assert.match($("run-monitor-status").textContent, /current stage: 12s/);
  assert.equal($("overall-percent").textContent, percent, "activity must not invent completion");
  emit({ ...current, sequence: 3, index: 5, completedSteps: 5,
    detail: "Waiting for Android to come up", overallFraction: 5 / 6 });
  assert.equal($("progress").children[1].className, "done");
  assert.equal($("progress").children[2].className, "running");
  assert.equal($("run-current").textContent, "Start Android");
  runs[bootIndex].resolve({ facts: { running_slot: "b" }, verifiedAndroidSlot: "b", warning: null });
  await boot;

  plan("boot_android", 5);
  const index = runs.length;
  const refreshed = $("start").handlers.click();
  await flush();
  assert.equal($("done-warning").hidden, true, "a new run clears the previous warning");
  runs[index].resolve({ facts: { running_slot: "b" }, verifiedAndroidSlot: "b", warning: null });
  await refreshed;
  assert.equal($("done-title").textContent, "Android is running");
  assert.equal(state.facts.running_slot, "b");
  assert.equal($("done-warning").hidden, true);
  console.log("Run progress isolation, delayed polls/events, stale monitoring, final inventory, duplicate clicks and recovery passed");
})().catch(error => { console.error(error); process.exitCode = 1; });
