// SPDX-License-Identifier: GPL-3.0-or-later
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const ui = path.resolve(__dirname, "..");
const installer = path.resolve(ui, "..");
const html = fs.readFileSync(path.join(ui, "index.html"), "utf8");
const app = fs.readFileSync(path.join(ui, "app.js"), "utf8");
const styles = fs.readFileSync(path.join(ui, "styles.css"), "utf8");
const tauri = fs.readFileSync(path.join(installer, "src-tauri/src/main.rs"), "utf8");
const executor = fs.readFileSync(path.join(installer, "runtime/src/executor.rs"), "utf8");
const device = fs.readFileSync(path.join(installer, "runtime/src/device.rs"), "utf8");
const hostSleep = fs.readFileSync(path.join(installer, "runtime/src/host_sleep.rs"), "utf8");
const workspace = fs.readFileSync(path.join(installer, "runtime/src/workspace.rs"), "utf8");
const config = JSON.parse(fs.readFileSync(path.join(installer, "src-tauri/tauri.conf.json"), "utf8"));
const capability = JSON.parse(fs.readFileSync(
  path.join(installer, "src-tauri/capabilities/main-window.json"),
  "utf8",
));
const appManifest = fs.readFileSync(path.join(installer, "src-tauri/build.rs"), "utf8");
const appCommands = new Set([...appManifest.matchAll(/"([a-z_]+)"/g)].map(match => match[1]));
const handler = tauri.match(/\.invoke_handler\(tauri::generate_handler!\[([\s\S]*?)\]\)/);
assert(handler, "backend must register the app commands");
const registeredCommands = new Set(handler[1].match(/\b[a-z_]+\b/g));
for (const [, command] of app.matchAll(/\binvoke\("([a-z_]+)"/g)) {
  assert(appCommands.has(command), `${command} is missing from the app permission manifest`);
  assert(registeredCommands.has(command), `${command} is missing from the backend handler`);
  assert(capability.permissions.includes(`allow-${command.replaceAll("_", "-")}`),
    `${command} is not allowed for the main window`);
}
assert.doesNotMatch(app, /window\.(?:confirm|alert|prompt)\s*\(/,
  "use backend native dialogs instead of the plugin's asynchronous browser shims");
const buildConfig = JSON.parse(fs.readFileSync(
  path.join(installer, "config/installer-build.example.json"),
  "utf8",
));
const appIcon = fs.readFileSync(path.join(ui, "app-icon.png"));

const htmlIds = new Set([...html.matchAll(/\bid="([^"]+)"/g)].map((match) => match[1]));
assert(!htmlIds.has("package-access"));
assert(!htmlIds.has("source-package-access"));
assert.doesNotMatch(app, /unlock_package_access/);
assert(!capability.permissions.includes("allow-unlock-package-access"));
for (const match of app.matchAll(/\$\("([^"]+)"\)/g)) {
  assert(htmlIds.has(match[1]), `app.js refers to missing #${match[1]}`);
}

for (const match of app.matchAll(/invoke\("([a-z0-9_]+)"/g)) {
  assert(tauri.includes(match[1]), `frontend command ${match[1]} is not registered by Tauri`);
}

assert.match(html, /Not affiliated with or endorsed by reMarkable AS/);
assert.match(html, /id="host-power-notice"/);
assert.match(html, /laptop lid open/);
assert.match(executor, /HostSleepGuard::acquire[\s\S]*?\.await\?;[\s\S]*?self\.run_inhibited/);
assert.match(tauri, /async fn prepare_recovery_plan[\s\S]*?HostSleepGuard::acquire/);
assert.match(tauri, /async fn restart_stock_for_recovery[\s\S]*?HostSleepGuard::acquire/);
assert.match(hostSleep, /PowerRequestSystemRequired/);
assert.match(hostSleep, /PowerRequestExecutionRequired/);
assert.match(hostSleep, /PreventUserIdleSystemSleep/);
assert.match(hostSleep, /org\.freedesktop\.login1\.Manager/);
assert.match(hostSleep, /host_sleep_inhibitor_failed/);
const runner = tauri.slice(tauri.indexOf("async fn run_plan("), tauri.indexOf("\nfn main()"));
assert.match(runner, /let _host_awake = [\s\S]*HostSleepGuard::acquire[\s\S]*"gui_plan_completion"[\s\S]*executor\s*\.run\([\s\S]*post_operation::refresh/);
assert.doesNotMatch(runner, /drop\(_host_awake\)/);
assert.match(runner, /session\.device = None/);
assert.match(runner, /session\.facts = final_facts\.clone\(\)/);
assert.match(runner, /same_physical_tablet\(&facts, &fresh\)/);
assert.match(runner, /Ok\(completed\)/);
assert.match(html, /id="done-warning" role="status" aria-atomic="true" hidden/);
assert.match(app, /\$\("done-warning"\)\.textContent = result\.warning/);
assert.match(device, /remote_command_started/);
assert.doesNotMatch(hostSleep, /PowerRequestDisplayRequired|PowerRequestAwayModeRequired/);
assert.equal(config.productName, "reMarkable Android");
assert.equal(config.app.windows[0].title, "Android for reMarkable - Installer - Unofficial");
assert.equal(config.app.windows[0].width, 1080);
assert.equal(config.app.windows[0].height, 820);
assert.match(html, /<h1>reMarkable Android<\/h1>/);
assert.match(html, /<img class="mark" src="app-icon\.png"/);
assert.equal(appIcon.subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
assert.equal(appIcon.readUInt32BE(16), 128);
assert.equal(appIcon.readUInt32BE(20), 128);
for (const icon of ["icon.png", "icon.ico", "icon.icns", "app-icon-source.png"]) {
  assert(fs.statSync(path.join(installer, "src-tauri/icons", icon)).size > 1024);
}
assert.notEqual(config.identifier, "com.remarkable.android.installer");
assert.match(app, /logic\.canConnect/);
assert.match(app, /logic\.canContinueFromChecks/);
assert.match(app, /logic\.canStart/);
assert.match(app, /logic\.progressPercent/);
assert.match(app, /logic\.preferredRelease/);
assert.match(app, /export_diagnostic_log/);
assert.match(app, /open_active_log/);
assert.doesNotMatch(app, /diagnostic_log_path/);
assert.match(html, /id="open-log">Open active log/);
assert.match(html, /diagnostic log stays on this computer and is never uploaded automatically/);
assert.doesNotMatch(html, /id="usage-counts"/);
assert.doesNotMatch(html, /id="initial-risk"[^>]*checked/);
assert.match(html, /agree to the usage counts described above/);
assert.match(html, /Usage counts are always enabled/);
assert.match(html, /<form id="connect-form"/);
assert.doesNotMatch(app, /shareUsageCounts|usage_counts_available/);
assert.doesNotMatch(tauri, /share_usage_counts|usage_counts_available/);
assert.match(tauri, /UsageClient::configured\(\)/);
assert.match(html, /only the technical information needed/);
assert.doesNotMatch(html, /Active local log:|AppData\\Roaming/);
assert.match(app, /installer_build_identity/);
assert.match(html, /id="build-info"/);
assert.match(styles, /\.build-info\s*\{[^}]*overflow-wrap:\s*anywhere/s);
assert.match(styles, /\[hidden\]\s*\{[^}]*display:\s*none\s*!important/s);
assert.match(styles, /body\s*\{[^}]*height:\s*100%[^}]*overflow:\s*hidden/s);
assert.match(styles, /\.shell\s*\{[^}]*height:\s*100%[^}]*overflow:\s*hidden/s);
assert.match(styles, /\.rail\s*\{[^}]*overflow-y:\s*auto/s);
assert.match(styles, /main\s*\{[^}]*overflow-y:\s*auto/s);
assert.match(html, /id="reload-releases"/);
assert.match(html, /data-stage="actions"/);
assert.match(html, /id="boot-installed" aria-describedby="action-android-detail"/);
assert.doesNotMatch(html.slice(html.indexOf('<div class="rail-foot">'), html.indexOf('</aside>')), /boot-installed/);
assert.match(html, /id="source-offer"/);
assert.match(html, /id="source-offer-download"/);
assert.match(html, /class="card danger backup-choice"/);
assert.match(html, /Choose a stock-backup folder/);
assert.match(html, /id="pick-backup-dir"/);
assert.match(html, /hash-verified download cache/);
assert.match(tauri, /InstallationWorkspace::allocate/);
assert.match(tauri, /diagnostics\.relocate\(&workspace\.logs\)/);
assert.match(
  tauri,
  /async fn build_recovery_plan[\s\S]*refresh_recovery_inventory\(&mut session, &state\.diagnostics, review\)\.await/,
);
assert.match(
  tauri,
  /async fn refresh_recovery_inventory[\s\S]*tablet\.reconnect\(\)\.await[\s\S]*session\.facts = Some\(fresh\.clone\(\)\)/,
);
assert.match(workspace, /root\.join\(DOWNLOADS_DIRECTORY\)/);
assert.match(workspace, /backup: run\.join\("backup"\)/);
assert.match(workspace, /logs: run\.join\("logs"\)/);
assert.match(executor, /verifying the cached copy/);
assert.match(executor, /digest == expected_sha256/);
assert.match(executor, /download_cache_hit/);
assert.match(device, /RMINSTALLER_HASH_PROGRESS/);
assert.match(device, /CHUNK_MIB: u64 = 16/);
assert.match(device, /rm-android-installer-\$\$/);
assert.match(device, /systemctl mask --runtime "\$unit"/);
assert.match(device, /prepare_reboot_access/);
assert.match(device, /temporary_reboot_access_removed/);
assert.match(device, /rm_android_installer_core::remote::STOCK_KERNEL_IDENTITY_SCRIPT/);
assert.match(device, /"fitImage\.ahab"/);
assert.doesNotMatch(device, /stock_fit_prefix/);
assert.match(device, /RMINSTALLER_STOCK_REBOOT_FAILED stage=%s status=%s/);
assert.match(html, /id="stock-recovery-bridge"/);
assert.match(html, /id="restart-stock-recovery"/);
assert.match(
  styles,
  /#pending-recovery:not\(\[hidden\]\) \+ #stock-recovery-bridge:not\(\[hidden\]\)\s*\{[^}]*margin-top:\s*16px/s,
);
assert.match(app, /invoke\("restart_stock_for_recovery"\)/);
assert.match(tauri, /async fn restart_stock_for_recovery/);
assert.match(device, /crate::stock_recovery::wait_for_stock_boot\(/);
assert.match(device, /"boot_acknowledged": true/);
assert.match(tauri, /wait_for_stock_boot_acknowledgement_with_progress\(\s*&fresh,/);
assert.match(tauri, /wait_for_stock_boot_acknowledgement\(&current,/);
assert.match(html, /id="stock-recovery-time-notice"[\s\S]*?several minutes[\s\S]*?connected by USB/);
assert.match(html, /aria-describedby="stock-recovery-time-notice"/);
assert.match(html, /id="restart-stock-recovery-status" role="status" aria-atomic="true"/);
assert.match(app, /logic\.preferredRecoveryBackup\(state\.restorePrimary, pending\)/);
assert.match(app, /"Recorded" : "Selected"/);
assert.match(tauri, /recorded_recovery_backup_selected/);
assert.match(tauri, /session\.restore_primary_set = Some\(path\)/);
assert.match(html, /its recorded backup is selected\s+automatically/);
assert.match(html, /id="review-recovery" disabled>Restore inactive slot/);
assert.match(app, /logic\.canReviewInstall\(\s*state\.chosen,\s*state\.backupDir/s);
assert.match(tauri, /Choose a folder for the stock backup before continuing/);
assert.match(tauri, /No test package is currently available/);
assert.doesNotMatch(tauri, /surface the whole chain/);
assert.doesNotMatch(app, /backupCopy|restoreCopy|discover_automatic_backup/);
assert.doesNotMatch(tauri, /backup_copy|discover_automatic_backup|automatic_backup_set/);
assert.match(styles, /\.text-link\s*\{[^}]*text-decoration:\s*underline/s);
assert.match(app, /corresponding_source/);
assert.match(app, /open_corresponding_source/);
assert.match(tauri, /open_js_links_on_click\(false\)/);
assert.match(tauri, /RM_INSTALLER_BUILD_ID/);
assert.match(tauri, /"build_id"/);
for (const id of [
  "overall-percent", "overall-bar", "progress-count",
  "current-percent", "current-bar", "run-phase", "run-current",
  "transfer-speed",
]) {
  assert(htmlIds.has(id), `progress display is missing #${id}`);
}
assert.match(app, /overallFraction/);
assert.match(app, /completedSteps/);
assert.match(app, /bytesPerSecond/);
assert.match(app, /logic\.formatTransferRate/);
assert.match(styles, /\.progress-overview\s*\{/);
assert.match(styles, /\.card\s*>\s*p\s*\{[^}]*margin:\s*0/s);
assert.match(
  styles,
  /\.stage\s*>\s*\.card\s*\+\s*button,[\s\S]*\.stage\s*>\s*\.card\s*\+\s*\.plan\s*\{[^}]*margin-top:\s*18px/s,
);
assert.match(
  styles,
  /\.stage\s*>\s*\.error:not\(\[hidden\]\)\s*\+\s*:not\(\.actions\)\s*\{[^}]*margin-top:\s*14px/s,
);
assert(capability.windows.includes("main"));
assert(capability.permissions.includes("core:event:allow-listen"));
assert(capability.permissions.includes("core:event:allow-unlisten"));
assert.match(app, /invoke\("current_progress"\)/);
assert.match(app, /progressListenerReady/);
assert.match(tauri, /WindowEvent::CloseRequested/);
assert.match(tauri, /api\.prevent_close\(\)/);
assert.match(tauri, /Close and cancel/);
assert.match(tauri, /Keep running/);
assert.match(tauri, /inactive system slot unfinished/);
assert.match(tauri, /close_cancellation\.cancel\(\)/);
assert.match(html, /© 2026 Chalid Raqami/);
assert.match(html, /id="open-github">GitHub/);
assert.match(html, /id="open-website">Website/);
assert.match(app, /open_project_link/);
assert.match(tauri, /installer_build_config\(\)\.project_links/);
assert.match(buildConfig.project_links.github, /^https:\/\//);
assert.match(buildConfig.project_links.website, /^https:\/\//);
assert.doesNotMatch(html, /class="safety"/);
assert.match(app, /Android stays selected after restart/);
assert.doesNotMatch(html, /Files on this computer|Release list address|id="change-source"/);
assert.doesNotMatch(app, /use_local_release|pick_artifact|manifestUrl/);
assert.doesNotMatch(tauri, /RM_INSTALLER_MANIFEST|use_local_release|pick_artifact/);
assert.doesNotMatch(app, /\bfetch\s*\(|XMLHttpRequest|sendBeacon/);
assert.doesNotMatch(app, /innerHTML[\s\S]{0,300}\$\{remedy\./);

// Leftover Android app data: kept by default, deleted only by an explicit,
// initially unchecked choice that is offered only when such data exists.
const core = fs.readFileSync(path.join(installer, "core/src/plan.rs"), "utf8");
assert.match(html, /<input type="checkbox" id="replace-android-data" \/>/);
assert.doesNotMatch(html, /id="replace-android-data"[^>]*checked/);
assert.match(html, /id="existing-data-choice" hidden/);
assert.match(app, /replaceAndroidData: !\$\("existing-data-choice"\)\.hidden && \$\("replace-android-data"\)\.checked/);
assert.match(app, /\$\("replace-android-data"\)\.checked = false;/);
assert.match(app, /case "settle_existing_android_storage": return step\.replace/);
assert.match(tauri, /#\[serde\(default\)\]\s+replace_android_data: bool/);
assert.match(core, /"install-delete-app-data:"/);
for (const title of ["Remove existing Android app data", "Check existing Android app data"]) {
  assert.ok(app.includes(`"${title}"`) && core.includes(`"${title}"`), title);
}
// Each refusal of leftover app data has its own wording; only real damage or
// an unusable file points the user at deleting it.
for (const reason of [
  "is damaged and could not be repaired automatically",
  "is not a storage file this release can reuse",
  "is in use by a running Android system",
  "could not be checked; it was left unchanged",
]) {
  assert.ok(tauri.includes(reason) && executor.includes(reason), reason);
}

console.log("UI/Tauri static contracts passed");
