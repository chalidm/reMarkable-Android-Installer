// SPDX-License-Identifier: GPL-3.0-or-later
// Exercise the actual review and guide handlers without desktop/device I/O.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const source = fs.readFileSync(path.join(__dirname, "../app.js"), "utf8");
function extract(start, end) {
  const begin = source.indexOf(start);
  const finish = source.indexOf(end, begin);
  assert(begin >= 0 && finish > begin);
  return source.slice(begin, finish + end.length);
}
function node() {
  const queries = new Map();
  return {
    children: [], handlers: {}, hidden: false, textContent: "", classList: { add() {} },
    lastElementChild: { textContent: "" },
    set innerHTML(value) { this.html = value; this.children = []; queries.clear(); },
    get innerHTML() { return this.html; },
    appendChild(child) { this.children.push(child); },
    querySelector(selector) {
      if (!queries.has(selector)) queries.set(selector, node());
      return queries.get(selector);
    },
    addEventListener(event, callback) { this.handlers[event] = callback; },
  };
}
const nodes = new Map();
const $ = id => { if (!nodes.has(id)) nodes.set(id, node()); return nodes.get(id); };
const guide = {
  required_os: "3.28.0.172",
  instructions: ["Open Settings > General > Software.", "Install exactly 3.28.0.172; otherwise stop.", "Reconnect after restarting."],
};
const plan = { kind: "update_stock", steps: [{ kind: "rebind" }, { kind: "unmask_updater" }],
  stock_update: guide, confirmation: "update:test", summary: "Re-enable stock updates." };
const state = {};
let shown, calls = 0;
const context = vm.createContext({
  $, state, plan, logic: require("../logic.js"), defaultWriteNotice: "Default notice",
  document: { createElement: node },
  show: stage => { shown = stage; },
  fail: (_target, problem) => { throw problem; },
  invoke: async command => { assert.equal(command, "build_update_plan"); calls++; return plan; },
});
for (const name of ["renderPlan", "stepTitle", "renderStockUpdateGuide"]) {
  vm.runInContext(extract("function " + name + "(", "\n}"), context);
}
for (const id of ["go-update", "update-start"]) {
  vm.runInContext(extract('$("' + id + '").addEventListener', "\n});"), context);
}
function visibleInstructions(id) {
  assert.equal($(id).hidden, false);
  assert.match($(id).innerHTML, /Manual steps still required/);
  assert.match($(id).querySelector(".stock-target").textContent, /3\.28\.0\.172/);
  return $(id).querySelector("ol").children.map(item => item.textContent);
}
(async () => {
  await $("go-update").handlers.click();
  assert.equal(calls, 1);
  assert.equal(shown, "update");
  assert.deepEqual(visibleInstructions("update-stock-guide"), guide.instructions);
  $("update-start").handlers.click();
  assert.equal(shown, "confirm");
  assert.deepEqual(visibleInstructions("confirm-stock-guide"), guide.instructions);
  assert.equal($("plan").children.length, 2, "only automated preparation appears in the execution plan");
  assert.equal($("start").textContent, "Re-enable stock updates");
  assert.equal($("start").disabled, true, "the existing final confirmation is still required");
  // Backend strings must stay text, never active HTML.
  guide.instructions = ['<img src=x onerror="attack()">'];
  vm.runInContext('renderStockUpdateGuide(plan, $("done-stock-guide"))', context);
  assert.equal($("done-stock-guide").querySelector("ol").children[0].textContent, guide.instructions[0]);
  assert.doesNotMatch($("done-stock-guide").innerHTML, /<img/);
  // Revisiting a different operation must clear every old instruction.
  plan.kind = "boot_android";
  vm.runInContext('renderPlan(plan, $("plan")); renderStockUpdateGuide(plan, $("done-stock-guide"));', context);
  assert.equal($("confirm-stock-guide").hidden, true);
  assert.equal($("done-stock-guide").hidden, true);
  assert.equal($("done-stock-guide").innerHTML, "");
  console.log("Stock-update guide tests passed: visible review instructions, honest progress, final consent, safe text and stale-guide clearing.");
})().catch(error => { console.error(error); process.exitCode = 1; });
