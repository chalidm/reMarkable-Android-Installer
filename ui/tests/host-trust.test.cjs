// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const source = fs.readFileSync(path.join(__dirname, "../app.js"), "utf8");
const start = source.indexOf('$("forget-tablet-key").addEventListener');
const end = source.indexOf("\n});", start) + 4;
assert(start >= 0 && end > start, "exercise the real forget-key handler");

function setup() {
  let click, resolve, reject;
  const pending = new Promise((yes, no) => { resolve = yes; reject = no; });
  const button = { disabled: false, addEventListener: (_, handler) => { click = handler; } };
  const error = { hidden: true, textContent: "" };
  const calls = [];
  const context = vm.createContext({
    $: id => {
      assert(["forget-tablet-key", "connect-error"].includes(id));
      return id === "forget-tablet-key" ? button : error;
    },
    invoke: command => { calls.push(command); return pending; },
    fail: (element, problem) => { element.textContent = problem.message; element.hidden = false; },
    window: { confirm: () => { throw new Error("must use backend confirmation"); } },
  });
  vm.runInContext(source.slice(start, end), context);
  return { click, resolve, reject, button, error, calls };
}

(async () => {
  for (const decision of [true, false, undefined]) {
    const h = setup();
    const first = h.click();
    assert.equal(h.button.disabled, true);
    assert.equal(h.error.hidden, true, "do not report success before confirmation");
    await h.click();
    assert.deepEqual(h.calls, ["forget_tablet_host_key"], "ignore duplicate clicks while pending");
    h.resolve(decision);
    await first;
    assert.equal(h.button.disabled, false);
    assert.equal(h.error.hidden, decision !== true);
    if (decision === true) assert.match(h.error.textContent, /identity was forgotten/);
    else assert.equal(h.error.textContent, "", "cancel must not claim an identity was removed");
  }
  const failed = setup();
  const click = failed.click();
  failed.reject(new Error("confirmation unavailable"));
  await click;
  assert.equal(failed.button.disabled, false);
  assert.equal(failed.error.hidden, false);
  assert.equal(failed.error.textContent, "confirmation unavailable");
  console.log("host trust UI tests passed: confirmation, cancellation, failure and duplicate clicks");
})().catch(error => { console.error(error); process.exitCode = 1; });
