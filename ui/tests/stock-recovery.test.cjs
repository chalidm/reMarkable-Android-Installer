// SPDX-License-Identifier: GPL-3.0-or-later
// Exercise the real recovery click handler with a pending desktop command.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const source = fs.readFileSync(path.join(__dirname, "..", "app.js"), "utf8");
const handler = source.match(
  /\$\("restart-stock-recovery"\)\.addEventListener\("click", (async \(\) => \{[\s\S]*?\n\})\);/,
);
assert.ok(handler, "stock recovery click handler must exist");

async function exercise(succeed) {
  const nodes = new Map();
  const element = (id) => {
    if (!nodes.has(id)) nodes.set(id, { hidden: false, disabled: false, textContent: "" });
    return nodes.get(id);
  };
  let resolve;
  let reject;
  const pending = new Promise((done, fail) => { resolve = done; reject = fail; });
  const failures = [];
  const state = { facts: { android_running: true }, pendingRecovery: null };
  let recoveryOpened = false;
  const click = vm.runInNewContext(`(${handler[1]})`, {
    $: element,
    state,
    invoke: (command, args) => {
      assert.equal(command, "restart_stock_for_recovery");
      assert.equal(args, undefined);
      return pending;
    },
    openRecovery: async () => { recoveryOpened = true; },
    fail: (_element, problem) => { failures.push(problem); },
  });
  const running = click();
  const button = element("restart-stock-recovery");
  const status = element("restart-stock-recovery-status");
  assert.equal(button.disabled, true);
  assert.equal(button.textContent, "Returning to stock…");
  assert.match(status.textContent, /safely shutting down Android/);
  assert.match(status.textContent, /several minutes/);
  assert.match(status.textContent, /Keep the tablet connected by USB/);
  assert.match(status.textContent, /leave this installer open/);
  assert.match(status.textContent, /finish its boot checks/);
  assert.equal(recoveryOpened, false, "recovery must remain pending until the backend confirms readiness");
  if (succeed) {
    resolve({ android_running: false });
  } else {
    reject("stock boot acknowledgement timed out");
  }
  await running;
  assert.equal(button.disabled, false);
  assert.equal(button.textContent, "Boot untouched stock slot");
  if (succeed) {
    assert.equal(state.facts.android_running, false);
    assert.equal(recoveryOpened, true);
    assert.equal(failures.length, 0);
  } else {
    assert.equal(recoveryOpened, false);
    assert.equal(state.facts.android_running, true);
    assert.deepEqual(failures, ["stock boot acknowledgement timed out"]);
    assert.equal(status.textContent, "", "a failure must not leave a stale in-progress notice");
  }
}

(async () => {
  await exercise(true);
  await exercise(false);
  console.log("Stock recovery waiting, success and failure UI behavior passed");
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
