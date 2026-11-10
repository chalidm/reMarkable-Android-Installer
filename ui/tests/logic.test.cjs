// SPDX-License-Identifier: GPL-3.0-or-later
const assert = require("node:assert/strict");
const logic = require("../logic.js");

assert.equal(logic.canConnect(false, "10.11.99.1", "secret"), false);
assert.equal(logic.canConnect(true, "", "secret"), false);
assert.equal(logic.canConnect(true, "10.11.99.1", ""), false);
assert.equal(logic.canConnect(true, "10.11.99.1", "secret"), true);

const automaticPreparation = {
  status: "blocked",
  remedy: { kind: "automatic" },
};
const manualBlocker = {
  status: "blocked",
  remedy: { kind: "manual" },
};
assert.equal(logic.canContinueFromChecks([automaticPreparation]), true);
assert.equal(logic.canContinueFromChecks([automaticPreparation, manualBlocker]), false);

assert.equal(logic.canReviewInstall("release", null, ["release"]), false);
assert.equal(logic.canReviewInstall("other", "/backup", ["release"]), false);
assert.equal(logic.canReviewInstall("release", "/backup", ["release"]), true);

assert.equal(
  logic.preferredRelease("android-3.27", "android-3.28", ["android-3.27", "android-3.28"]),
  "android-3.27",
);
assert.equal(
  logic.preferredRelease(null, "android-3.28", ["android-3.28"]),
  "android-3.28",
);
assert.equal(logic.preferredRelease("missing", "also-missing", ["available"]), null);

assert.equal(logic.canReviewRecovery(null, false), false);
assert.equal(logic.canReviewRecovery("/primary", false), true);
assert.equal(logic.canReviewRecovery(null, true), true);
assert.equal(logic.preferredRecoveryBackup(null, null), null);
assert.equal(logic.preferredRecoveryBackup(null, { primaryBackupSet: null }), null);
assert.equal(
  logic.preferredRecoveryBackup(null, { primaryBackupSet: "/recorded/run/backup" }),
  "/recorded/run/backup",
);
assert.equal(
  logic.preferredRecoveryBackup(
    "/relocated/backup",
    { primaryBackupSet: "/recorded/run/backup" },
  ),
  "/relocated/backup",
);

const plan = { confirmation: "install:device:slot-a" };
assert.equal(logic.canStart(plan, false, plan.confirmation), false);
assert.equal(logic.canStart(plan, true, "wrong"), false);
assert.equal(logic.canStart(plan, true, plan.confirmation), true);

assert.equal(logic.progressPercent(0, false), 0);
assert.equal(logic.progressPercent(0.427, false), 42);
assert.equal(logic.progressPercent(1, false), 99);
assert.equal(logic.progressPercent(0.5, true), 100);
assert.equal(logic.progressPercent(Number.NaN, false), 0);

assert.equal(logic.formatTransferRate(Number.NaN), null);
assert.equal(logic.formatTransferRate(0), null);
assert.equal(logic.formatTransferRate(875), "875 B/s");
assert.equal(logic.formatTransferRate(1_250), "1.3 kB/s");
assert.equal(logic.formatTransferRate(12_500_000), "12.5 MB/s");
assert.equal(logic.formatTransferRate(1_500_000_000), "1.5 GB/s");

console.log("UI consent and disabled-state rules passed");

// Presence is a navigation hint, never permission to bypass backend validation.
for (const [model, compatible] of [
  ["reMarkable Ferrari", ["fsl,imx8mm"]], ["reMarkable Chiappa", ["fsl,imx93"]],
]) {
  const facts = { model, compatible, android_running: false, inactive_android_present: false };
  const enabled = value => Object.values(value).map(action => action.enabled);
  assert.deepEqual(enabled(logic.tabletActions(facts, null)), [false, false, true, false]);
  facts.inactive_android_present = true;
  assert.deepEqual(enabled(logic.tabletActions(facts, null)), [false, true, true, true]);
  facts.android_running = true;
  facts.inactive_android_present = false;
  assert.deepEqual(enabled(logic.tabletActions(facts, null)), [true, false, true, true]);
  assert.deepEqual(enabled(logic.tabletActions(facts, { sessionId: "interrupted" })), [true, false, false, false]);
  facts.android_running = false;
  assert.deepEqual(enabled(logic.tabletActions(facts, { sessionId: "interrupted" })), [false, false, false, false]);
}
for (const facts of [null, {}, { model: "reMarkable Chiappa", compatible: ["fsl,imx8mm"], android_running: true }]) {
  assert.ok(Object.values(logic.tabletActions(facts, null)).every(action => !action.enabled));
}
console.log("Tablet action availability passed for both models and all installation states");

const bootSteps = [
  { kind: "rebind" }, { kind: "verify_installed_android", slot: "b" },
  { kind: "prepare_stock" }, { kind: "rebind" },
  { kind: "boot_android" }, { kind: "confirm_android_healthy" },
];
assert.deepEqual(logic.progressStages({kind: "boot_android", steps: bootSteps}).map(s => [s.title, s.start, s.end]), [
  ["Verify installed Android", 0, 2], ["Prepare a safe restart", 2, 4], ["Start Android", 4, 6],
]);
assert.equal(logic.progressStages({kind: "boot_android", steps: bootSteps.filter((_, i) => i !== 2 && i !== 3)}).length, 2);
assert.equal(logic.progressStages({kind: "install", steps: bootSteps}).length, bootSteps.length);
