// SPDX-License-Identifier: GPL-3.0-or-later
// Exercise the real environment lookup without Tauri, Windows interop or a tablet.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const source = fs.readFileSync(path.join(__dirname, "../app.js"), "utf8");
const html = fs.readFileSync(path.join(__dirname, "../index.html"), "utf8");
const powerSource = source.slice(source.indexOf("// --- host power "), source.indexOf("// --- connect "));
const nativeNotice = "The installer requests automatic computer-sleep protection while it works.";
const wslNotice = "WSL detected: automatic computer-sleep protection is disabled. Make sure Windows stays awake.";
const flush = async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); };
function setup() {
  const nodes = new Map([
    ["host-power-notice", { textContent: nativeNotice, hidden: false }],
    ["host-environment-warning", { textContent: "", hidden: true }],
  ]);
  const state = {};
  let resolve, reject;
  const pending = new Promise((yes, no) => { resolve = yes; reject = no; });
  const $ = id => {
    assert.ok(nodes.has(id), "power warning must not alter buttons or other controls");
    return nodes.get(id);
  };
  const context = vm.createContext({
    $, state, invoke: command => {
      assert.equal(command, "host_power_environment");
      return pending;
    },
  });
  vm.runInContext(powerSource, context);
  return { $, state, resolve, reject };
}
(async () => {
  // Before detection resolves there must be no claim that protection is active.
  const wsl = setup();
  assert.equal(wsl.state.hostPowerMode, "unknown");
  assert.equal(wsl.$("host-environment-warning").hidden, false);
  assert.match(wsl.$("host-power-notice").textContent, /stays awake/);
  wsl.resolve(wslNotice);
  await flush();
  assert.equal(wsl.state.hostPowerMode, "wsl");
  assert.equal(wsl.$("host-environment-warning").hidden, false);
  assert.equal(wsl.$("host-environment-warning").textContent, wslNotice);
  assert.equal(wsl.$("host-power-notice").textContent, wslNotice);

  const native = setup();
  native.resolve(null);
  await flush();
  assert.equal(native.state.hostPowerMode, "native");
  assert.equal(native.$("host-environment-warning").hidden, true);
  assert.equal(native.$("host-power-notice").textContent, nativeNotice);

  for (const malformed of [undefined, "", {}, "not a WSL warning"]) {
    const unknown = setup();
    unknown.resolve(malformed);
    await flush();
    assert.equal(unknown.state.hostPowerMode, "unknown");
    assert.equal(unknown.$("host-environment-warning").hidden, false);
    assert.match(unknown.$("host-power-notice").textContent, /could not be determined/);
  }
  const failed = setup();
  failed.reject(new Error("IPC unavailable"));
  await flush();
  assert.equal(failed.state.hostPowerMode, "unknown");
  assert.equal(failed.$("host-environment-warning").hidden, false);

  // A polite, textual notice outside all stages survives every navigation.
  assert.match(html, /<main>\s*<p id="host-environment-warning"[^>]*role="status"[^>]*aria-live="polite"[^>]*aria-atomic="true"[^>]*><\/p>\s*<!-- Connect -->/);
  assert.ok(html.indexOf('id="host-environment-warning"') < html.indexOf('class="stage"'));
  console.log("host power UI tests passed");
})().catch(error => { console.error(error); process.exitCode = 1; });
