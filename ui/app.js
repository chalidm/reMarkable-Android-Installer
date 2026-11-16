// UI wiring. Every decision shown here comes from the Rust core; this file only
// renders it and collects consent.

const invoke = window.__TAURI__.core.invoke;
const listen = window.__TAURI__.event.listen;
const logic = window.InstallerLogic;
const TABLET_HOST = "10.11.99.1";

const $ = (id) => document.getElementById(id);
const state = {
  facts: null, preflight: null, releases: [], chosen: null, plan: null,
  host: TABLET_HOST, backupDir: null,
  pendingRecovery: null, restorePrimary: null,
  confirmBack: "choose",
  hostPowerMode: "unknown",
  actionIntent: "install", actionBusy: false, stockNext: "actions",
};

// Stages that are detours rather than steps of their own borrow the rail
// position of the step they belong to, so the stepper never goes blank.
const STEPPER_HOME = { source: "actions", stock: "actions", update: "checks", recovery: "actions" };
let recoveryReview = null;

function show(stage) {
  // Navigation must invalidate an outstanding review's eventual response.
  if (stage !== "recovery") recoveryReview?.abandon();
  document.querySelectorAll("main .stage").forEach((section) => {
    section.hidden = section.dataset.stage !== stage;
  });
  const bootOnly = state.plan?.kind === "boot_android" && ["confirm", "run", "done"].includes(stage);
  const order = bootOnly ? ["connect", "actions", "confirm", "run", "done"]
    : ["connect", "actions", "checks", "choose", "confirm", "run", "done"];
  const at = order.indexOf(STEPPER_HOME[stage] || stage);
  document.querySelectorAll("#stepper li").forEach((item) => {
    const index = order.indexOf(item.dataset.stage);
    item.hidden = index < 0;
    if (item.dataset.stage === "run") item.lastChild.textContent = bootOnly ? "Boot Android" : "Install";
    item.classList.toggle("active", index === at);
    item.classList.toggle("complete", at > -1 && index > -1 && index < at);
    if (index === at) item.setAttribute("aria-current", "step");
    else item.removeAttribute("aria-current");
  });
  const heading = document.querySelector(`main .stage[data-stage="${stage}"] h2`);
  if (heading) {
    heading.setAttribute("tabindex", "-1");
    heading.focus();
  }
}

function gb(bytes) {
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.round(bytes / 1e6)} MB`;
}

function deviceFamily(facts) {
  if (facts?.model === "reMarkable Ferrari" && facts?.compatible?.includes("fsl,imx8mm")) return "ferrari";
  if (facts?.model === "reMarkable Chiappa" && facts?.compatible?.includes("fsl,imx93")) return "chiappa";
  return null;
}

function deviceName(facts) {
  const family = deviceFamily(facts);
  if (family === "chiappa") return "Paper Pro Move";
  if (family === "ferrari") return "Paper Pro";
  return "reMarkable tablet";
}

function fail(element, error) {
  const message = typeof error === "string" ? error.trim() : "";
  element.textContent = message ||
    "Something went wrong. Please try again or open the active log for technical details.";
  element.hidden = false;
}

// Diagnostics are local-only. Opening uses the exact backend-owned active log;
// export is always a deliberate file-picker action. Neither uploads anything.
$("open-log").addEventListener("click", async () => {
  const status = $("log-status");
  try {
    await invoke("open_active_log");
    status.textContent = "Opened the active diagnostic log. Nothing was uploaded.";
  } catch (problem) {
    status.textContent = typeof problem === "string" ? problem : "Could not open the active log.";
  }
});

$("save-log").addEventListener("click", async () => {
  const status = $("log-status");
  try {
    const destination = await invoke("export_diagnostic_log");
    if (destination) status.textContent = "Saved a copy of the diagnostic log.";
  } catch (problem) {
    status.textContent = typeof problem === "string" ? problem : "Could not save the diagnostic log.";
  }
});

for (const [id, destination] of [
  ["open-github", "github"],
  ["open-website", "website"],
]) {
  $(id).addEventListener("click", async () => {
    try {
      await invoke("open_project_link", { destination });
    } catch (problem) {
      $("log-status").textContent = typeof problem === "string"
        ? problem
        : "Could not open the project page.";
    }
  });
}

invoke("installer_build_identity").then((identity) => {
  $("build-info").textContent = identity;
}).catch(() => {
  $("build-info").textContent = "Installer build identity unavailable";
});

// --- host power ------------------------------------------------------------

const nativePowerNotice = $("host-power-notice").textContent;
const unknownPowerNotice = "Make sure this computer stays awake until the installer finishes. Computer-sleep protection status could not be determined. Keep the computer plugged into power and the laptop lid open; do not sleep, hibernate or shut down.";

function renderHostPowerEnvironment(warning) {
  const native = warning === null;
  const wsl = typeof warning === "string" && warning.startsWith("WSL detected:");
  state.hostPowerMode = native ? "native" : wsl ? "wsl" : "unknown";
  const banner = $("host-environment-warning");
  banner.textContent = native ? "" : wsl ? warning : unknownPowerNotice;
  banner.hidden = native;
  $("host-power-notice").textContent = native ? nativePowerNotice : banner.textContent;
}

// Do not claim protection while IPC is pending, or if the status lookup fails.
// This informational lookup never blocks connection or starting an operation.
renderHostPowerEnvironment(undefined);
invoke("host_power_environment").then(renderHostPowerEnvironment)
  .catch(() => renderHostPowerEnvironment(undefined));

// --- connect ---------------------------------------------------------------

function updateConnectEnabled() {
  $("connect").disabled = !logic.canConnect(
    $("initial-risk").checked,
    TABLET_HOST,
    $("password").value,
  );
}

$("initial-risk").addEventListener("change", updateConnectEnabled);
$("password").addEventListener("input", updateConnectEnabled);

$("forget-tablet-key").addEventListener("click", async () => {
  const button = $("forget-tablet-key");
  if (button.disabled) return;
  button.disabled = true;
  const error = $("connect-error");
  error.hidden = true;
  try {
    // The backend owns the native confirmation and leaves trust intact on cancel.
    if (await invoke("forget_tablet_host_key") !== true) return;
    error.textContent = "The old tablet identity was forgotten. Connect again to trust the tablet currently attached by USB.";
    error.hidden = false;
  } catch (problem) {
    fail(error, problem);
  } finally {
    button.disabled = false;
  }
});

let connecting = false;
$("connect-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (connecting || !logic.canConnect($("initial-risk").checked, TABLET_HOST, $("password").value)) return;
  connecting = true;
  $("initial-risk").disabled = true;
  $("password").disabled = true;
  $("forget-tablet-key").disabled = true;
  const button = $("connect");
  const error = $("connect-error");
  error.hidden = true;
  button.disabled = true;
  button.textContent = "Connecting…";
  try {
    state.host = TABLET_HOST;
    const password = $("password").value;
    const result = await invoke("connect", {
      host: state.host,
      password,
      initialRiskAcknowledged: $("initial-risk").checked,
    });
    state.facts = result.facts;
    state.restorePrimary = null;
    $("replace-android-data").checked = false;
    $("recovery-uninstall").checked = false;
    $("recovery-delete-data").checked = false;
    $("recovery-delete-data").disabled = true;
    $("restore-primary-path").textContent = "No backup folder chosen.";
    $("pick-restore-primary").textContent = "Choose backup folder…";
    $("password").value = "";
    state.pendingRecovery = await invoke("pending_recovery");
    showActions();
  } catch (problem) {
    fail(error, problem);
  } finally {
    connecting = false;
    $("initial-risk").disabled = false;
    $("password").disabled = false;
    $("forget-tablet-key").disabled = false;
    button.textContent = "Connect";
    updateConnectEnabled();
  }
});

// --- connected tablet actions -----------------------------------------------

function showActions(message = "") {
  if (!state.facts) { show("connect"); return; }
  // Plans and release selections must never survive a return to the action screen.
  state.plan = null;
  state.preflight = null;
  state.chosen = null;
  $("start").disabled = true;
  const facts = state.facts;
  const options = logic.tabletActions(facts, state.pendingRecovery);
  const slot = facts.running_slot.toUpperCase();
  $("actions-summary").textContent = `${deviceName(facts)} · ${facts.android_running
    ? `Android slot ${slot} is active`
    : `Stock ${facts.os_version} is running on slot ${slot}`}.`;
  $("actions-pending").hidden = !state.pendingRecovery;
  for (const [id, option] of [
    ["action-stock", options.stock], ["boot-installed", options.android],
    ["action-install", options.install], ["action-uninstall", options.uninstall],
  ]) $(id).disabled = !option.enabled;
  $("action-stock-detail").textContent = options.stock.detail;
  $("action-android-detail").textContent = options.android.detail;
  $("action-install-title").textContent = options.install.label;
  $("action-install").textContent = options.install.label;
  $("action-install-detail").textContent = options.install.detail;
  $("action-uninstall-detail").textContent = options.uninstall.detail;
  $("actions-error").hidden = true;
  $("actions-status").textContent = message;
  show("actions");
}

async function tabletAction(work) {
  if (state.actionBusy) return;
  state.actionBusy = true;
  $("action-controls").disabled = true;
  $("actions-error").hidden = true;
  $("actions-status").textContent = "Checking the tablet…";
  try {
    await work();
  } catch (problem) {
    showActions();
    fail($("actions-error"), problem);
  } finally {
    state.actionBusy = false;
    $("action-controls").disabled = false;
    $("actions-status").textContent = "";
  }
}

async function refreshActionFacts() {
  state.facts = await invoke("refresh_facts");
  state.pendingRecovery = await invoke("pending_recovery");
}

async function loadReleasesAndCheck() {
  // Only install/reinstall needs the authenticated download catalog.
  const index = await invoke("load_releases");
  state.releases = index.releases;
  await runChecks();
  show("checks");
}

async function continueTabletAction(intent) {
  state.actionIntent = intent;
  await refreshActionFacts();
  if (state.pendingRecovery) {
    await openRecovery(state.pendingRecovery);
    return;
  }
  if (state.facts.android_running) {
    if (intent === "install") openStock("install");
    else showActions();
    return;
  }
  if (intent === "boot") {
    await reviewInstalledAndroid();
    return;
  }
  $("actions-status").textContent = "Loading the release list and checking the tablet…";
  try {
    await loadReleasesAndCheck();
  } catch (problem) {
    fail($("source-error"), problem);
    show("source");
  }
}

$("action-install").addEventListener("click", () => tabletAction(() => continueTabletAction("install")));
$("boot-installed").addEventListener("click", () => tabletAction(() => continueTabletAction("boot")));
$("actions-refresh").addEventListener("click", () => tabletAction(async () => {
  await refreshActionFacts();
  showActions();
}));
$("actions-recovery").addEventListener("click", () => tabletAction(async () => {
  $("recovery-uninstall").checked = false;
  $("recovery-delete-data").checked = false;
  $("recovery-delete-data").disabled = true;
  await openRecovery();
}));
$("action-uninstall").addEventListener("click", () => tabletAction(async () => {
  await refreshActionFacts();
  if (!logic.tabletActions(state.facts, state.pendingRecovery).uninstall.enabled) {
    showActions();
    return;
  }
  // Removing app data is always a separate, unchecked choice.
  $("recovery-uninstall").checked = true;
  $("recovery-delete-data").checked = false;
  $("recovery-delete-data").disabled = false;
  await openRecovery(state.pendingRecovery);
}));
for (const id of ["source-back", "checks-back"]) {
  $(id).addEventListener("click", () => showActions());
}

function openStock(next = "actions") {
  state.stockNext = next;
  $("stock-summary").textContent = next === "install"
    ? "To install Android, first restart into the original stock slot. Then the installer will check compatible releases."
    : "Use the original reMarkable system on the slot without the Android installation.";
  $("stock-ack").checked = false;
  $("stock-start").disabled = true;
  $("stock-error").hidden = true;
  $("stock-status").textContent = "";
  show("stock");
}

$("action-stock").addEventListener("click", () => openStock());
$("stock-back").addEventListener("click", () => showActions());
$("stock-ack").addEventListener("change", () => {
  $("stock-start").disabled = !$("stock-ack").checked;
});
$("stock-start").addEventListener("click", async () => {
  if (state.actionBusy || !$("stock-ack").checked) return;
  state.actionBusy = true;
  for (const id of ["stock-start", "stock-back", "stock-ack"]) $(id).disabled = true;
  $("stock-error").hidden = true;
  $("stock-status").textContent = "Verifying the stock slot, shutting down Android, and restarting. Keep USB connected while stock finishes starting; this can take several minutes.";
  try {
    state.facts = await invoke("restart_stock_for_recovery");
    state.preflight = null;
    state.plan = null;
    if (state.stockNext === "install") await continueTabletAction("install");
    else showActions("The original stock slot is ready. Android remains installed.");
  } catch (problem) {
    $("stock-status").textContent = "";
    fail($("stock-error"), problem);
  } finally {
    state.actionBusy = false;
    for (const id of ["stock-back", "stock-ack"]) $(id).disabled = false;
    $("stock-ack").checked = false;
    $("stock-start").disabled = true;
  }
});

// --- published catalog ------------------------------------------------------

$("retry-manifest").addEventListener("click", async () => {
  $("source-error").hidden = true;
  if (state.actionBusy) return;
  state.actionBusy = true;
  for (const id of ["retry-manifest", "source-back", "source-recovery"]) $(id).disabled = true;
  try {
    await continueTabletAction(state.actionIntent);
  } catch (problem) {
    fail($("source-error"), problem);
  } finally {
    state.actionBusy = false;
    for (const id of ["retry-manifest", "source-back", "source-recovery"]) $(id).disabled = false;
  }
});

async function refreshChecks(reloadCatalog) {
  if (state.actionBusy) return;
  state.actionBusy = true;
  const controls = ["checks-back", "recheck", "reload-releases", "open-recovery", "to-choose", "go-update"];
  const previous = controls.map(id => [id, $(id).disabled]);
  controls.forEach(id => { $(id).disabled = true; });
  $("checks-error").hidden = true;
  const button = $(reloadCatalog ? "reload-releases" : "recheck");
  const label = button.textContent;
  button.textContent = "Checking…";
  try {
    state.facts = await invoke("refresh_facts");
    if (reloadCatalog) await loadReleasesAndCheck();
    else await runChecks();
  } catch (problem) {
    fail($("checks-error"), problem);
  } finally {
    state.actionBusy = false;
    previous.forEach(([id, disabled]) => { $(id).disabled = disabled; });
    button.textContent = label;
  }
}

$("reload-releases").addEventListener("click", () => refreshChecks(true));

// --- checks ----------------------------------------------------------------

async function runChecks() {
  state.preflight = await invoke("preflight");
  const facts = state.facts;
  const compatibleReleaseIds = state.releases.filter((release) =>
    release.device === deviceFamily(facts) &&
    release.requires_base_os === facts.os_version &&
    release.requires_kernel_release === facts.kernel_release &&
    release.requires_quill_sha256 === facts.quill_library_sha256
  ).map((release) => release.id);
  state.chosen = logic.preferredRelease(
    state.preflight.release_id,
    state.chosen,
    compatibleReleaseIds,
  );
  $("device-summary").textContent =
    `${deviceName(facts)} running stock ${facts.os_version} on slot ${facts.running_slot.toUpperCase()}. ` +
    `Android would go on slot ${facts.running_slot === "a" ? "B" : "A"}, ` +
    `leaving the system you are using now untouched.`;

  const container = $("checks");
  container.innerHTML = "";
  for (const check of state.preflight.checks) {
    const row = document.createElement("div");
    const remedy = check.remedy;
    const automatic = check.status === "blocked" && remedy?.kind === "automatic";
    row.className = `check ${automatic ? "warn automatic" : check.status}`;
    let extra = "";
    if (remedy && remedy.kind === "manual") extra = remedy.instructions;
    else if (remedy && remedy.kind === "automatic")
      extra = `Ready to continue. After final confirmation, this app will: ${remedy.label}.`;
    else if (remedy && remedy.kind === "impossible") extra = remedy.reason;
    else if (remedy && remedy.kind === "update_stock")
      extra = `Your tablet runs ${remedy.device_os}; the image needs ${remedy.needed_os}.`;
    row.innerHTML =
      `<div class="dot"></div><div><h3></h3><p></p>${extra ? '<div class="remedy"></div>' : ""}</div>`;
    row.querySelector("h3").textContent = check.title;
    row.querySelector("p").textContent = check.detail;
    if (extra) row.querySelector(".remedy").textContent = extra;
    container.appendChild(row);
  }

  const blocked = state.preflight.checks.filter((check) => check.status === "blocked");
  const needsUpdate = blocked.find((check) => check.remedy && check.remedy.kind === "update_stock");

  $("to-choose").hidden = !logic.canContinueFromChecks(state.preflight.checks);
  $("go-update").hidden = true;

  if (needsUpdate) offerUpdatePath(needsUpdate.remedy);
}

$("recheck").addEventListener("click", () => refreshChecks(false));

$("to-choose").addEventListener("click", () => {
  renderReleases();
  show("choose");
});

async function reviewInstalledAndroid() {
  try {
    state.plan = await invoke("build_boot_plan");
    renderPlan(state.plan, $("plan"));
    $("plan-summary").textContent = state.plan.summary;
    $("token").textContent = state.plan.confirmation;
    $("confirmation").value = "";
    $("write-risk").checked = false;
    $("start").disabled = true;
    state.confirmBack = "actions";
    show("confirm");
  } catch (problem) {
    showActions();
    fail($("actions-error"), problem);
  }
}

// --- recovery and uninstall -------------------------------------------------

async function openRecovery(knownPending = null) {
  state.pendingRecovery = knownPending || await invoke("pending_recovery");
  const pending = state.pendingRecovery;
  const card = $("pending-recovery");
  card.hidden = !pending;
  if (pending) {
    const recordedBackup = logic.preferredRecoveryBackup(null, pending);
    const selectedBackup = logic.preferredRecoveryBackup(state.restorePrimary, pending);
    state.restorePrimary = selectedBackup;
    $("restore-primary-path").textContent = selectedBackup
      ? `${selectedBackup === recordedBackup ? "Recorded" : "Selected"} backup selected: ${selectedBackup}`
      : "The recorded backup folder is unavailable. Choose its current location.";
    $("pick-restore-primary").textContent = selectedBackup
      ? "Choose a different backup folder…"
      : "Choose backup folder…";
    $("pending-recovery-detail").textContent =
      `Session ${pending.sessionId} reached ${pending.currentTitle || "the inactive-root write"} ` +
      `on slot ${pending.targetSlot.toUpperCase()} and did not complete.`;
  }
  $("stock-recovery-bridge").hidden = !state.facts?.android_running;
  $("restart-stock-recovery-status").textContent = "";
  updateRecoveryEnabled();
  $("recovery-error").hidden = true;
  show("recovery");
}

$("open-recovery").addEventListener("click", async () => {
  $("checks-error").hidden = true;
  try {
    await openRecovery();
  } catch (problem) {
    fail($("checks-error"), problem);
  }
});

$("restart-stock-recovery").addEventListener("click", async () => {
  const button = $("restart-stock-recovery");
  const status = $("restart-stock-recovery-status");
  $("recovery-error").hidden = true;
  button.disabled = true;
  button.textContent = "Returning to stock…";
  status.textContent = "Verifying stock, safely shutting down Android, rebooting, and waiting for stock to finish its boot checks. This can take several minutes. Keep the tablet connected by USB and leave this installer open.";
  try {
    state.facts = await invoke("restart_stock_for_recovery");
    status.textContent = "Untouched stock is running. Recovery is now available.";
    $("stock-recovery-bridge").hidden = true;
    await openRecovery(state.pendingRecovery);
  } catch (problem) {
    status.textContent = "";
    fail($("recovery-error"), problem);
  } finally {
    button.disabled = false;
    button.textContent = "Boot untouched stock slot";
  }
});
$("source-recovery").addEventListener("click", async () => {
  $("source-error").hidden = true;
  try {
    await openRecovery();
  } catch (problem) {
    fail($("source-error"), problem);
  }
});

$("pick-restore-primary").addEventListener("click", async () => {
  $("recovery-error").hidden = true;
  try {
    const selected = await invoke("pick_restore_set");
    if (selected) {
      state.restorePrimary = selected;
      $("restore-primary-path").textContent = `Selected backup: ${selected}`;
      $("pick-restore-primary").textContent = "Choose a different backup folder…";
      updateRecoveryEnabled();
    }
  } catch (problem) {
    fail($("recovery-error"), problem);
  }
});

$("recovery-uninstall").addEventListener("change", (event) => {
  $("recovery-delete-data").disabled = !event.target.checked;
  if (!event.target.checked) $("recovery-delete-data").checked = false;
  updateRecoveryEnabled();
});

function updateRecoveryEnabled() {
  const reviewing = recoveryReview?.isRunning();
  const uninstall = $("recovery-uninstall").checked;
  $("review-recovery").textContent = reviewing ? "Reviewing…" : uninstall
    ? "Review uninstall"
    : "Restore inactive slot…";
  $("review-recovery").disabled = reviewing || Boolean(state.facts?.android_running) ||
    !logic.canReviewRecovery(state.restorePrimary, uninstall);
}

const reviewPhases = {
  waiting_for_session: "Starting review and waiting for the tablet connection…",
  connecting: "Reconnecting to the tablet…",
  reading_tablet: "Reading the tablet’s current system and slot information…",
  waiting_for_stock_boot: "Waiting for stock reMarkable OS to finish its boot checks…",
  checking_safety: "Checking the tablet identity and recovery safety gates…",
  reading_recovery_records: "Reading saved recovery records on this computer…",
  building_plan: "Preparing the restore or uninstall plan…",
};
const reviewControls = [
  "pick-restore-primary", "recovery-uninstall", "recovery-delete-data",
  "restart-stock-recovery", "recovery-back",
];
let reviewControlStates = [];
recoveryReview = window.RecoveryReview.create({
  invoke,
  onBusy(busy) {
    if (busy) {
      reviewControlStates = reviewControls.map(id => [id, $(id).disabled]);
      reviewControls.forEach(id => { $(id).disabled = true; });
    } else {
      reviewControlStates.forEach(([id, disabled]) => { $(id).disabled = disabled; });
    }
    $("review-recovery").setAttribute("aria-busy", String(busy));
    $("recovery-review-spinner").hidden = !busy;
    updateRecoveryEnabled();
  },
  onUpdate({ phase, elapsedSeconds, idleSeconds, stale, monitorLost }) {
    const description = reviewPhases[phase] || "Finishing the recovery review…";
    // Do not repeatedly announce an unchanged phase or the ticking clock.
    if ($("recovery-review-phase").textContent !== description) {
      $("recovery-review-phase").textContent = description;
    }
    $("recovery-review-timing").textContent =
      `Elapsed: ${elapsedSeconds}s · Last backend activity: ${idleSeconds}s ago`;
    const warning = monitorLost
      ? "Progress monitoring has stopped responding. This review may be stale. Keep the tablet connected; the review will stop if it cannot finish."
      : stale
        ? "No new backend activity for at least 30 seconds. The review may be stalled; a slow connection or disk can also cause this. Keep the tablet connected while the remaining checks time out."
        : "";
    if ($("recovery-review-stale").textContent !== warning) {
      $("recovery-review-stale").textContent = warning;
    }
  },
});

$("review-recovery").addEventListener("click", async () => {
  if (recoveryReview.isRunning()) return;
  $("recovery-error").hidden = true;
  state.plan = null;
  $("start").disabled = true;
  $("recovery-review-progress").hidden = false;
  $("recovery-review-progress").focus();
  try {
    const plan = await recoveryReview.start({
      uninstall: $("recovery-uninstall").checked,
      deleteAndroidData: $("recovery-delete-data").checked,
    });
    if (!plan) return; // Abandoned or superseded: never navigate on a late result.
    state.plan = plan;
    $("recovery-review-progress").hidden = true;
    renderPlan(state.plan, $("plan"));
    $("plan-summary").textContent = state.plan.summary;
    $("token").textContent = state.plan.confirmation;
    $("confirmation").value = "";
    $("write-risk").checked = false;
    $("start").disabled = true;
    state.confirmBack = "recovery";
    show("confirm");
  } catch (problem) {
    $("recovery-review-phase").textContent = "Review stopped. No restore or uninstall has started.";
    $("recovery-review-stale").textContent = "";
    fail($("recovery-error"), problem);
  }
});

$("recovery-back").addEventListener("click", () => showActions());

// --- choose ----------------------------------------------------------------

function renderReleases() {
  const container = $("releases");
  container.innerHTML = "";

  const installable = state.releases.filter((r) =>
    r.device === deviceFamily(state.facts) &&
    r.requires_base_os === state.facts.os_version &&
    r.requires_kernel_release === state.facts.kernel_release &&
    r.requires_quill_sha256 === state.facts.quill_library_sha256
  );
  const selected = installable.find((release) => release.id === state.chosen);
  const sourceArtifact = selected?.corresponding_source;
  $("source-offer").hidden = !sourceArtifact;
  $("source-offer-error").hidden = true;
  $("release-empty").hidden = installable.length !== 0;
  $("release-empty").textContent = installable.length === 0
    ? "No published release currently matches this tablet. Return to Checks for details."
    : "";
  for (const release of installable) {
    const button = document.createElement("button");
    button.className = "release";
    button.setAttribute("aria-pressed", String(state.chosen === release.id));
    const bytes = release.host_payload.size_bytes + release.runtime_rootfs.size_bytes +
      release.runtime_overlay.size_bytes;
    button.innerHTML = "<strong></strong><small></small>";
    button.querySelector("strong").textContent = release.name;
    button.querySelector("small").textContent =
      `Built for stock ${release.requires_base_os} · about ${gb(bytes)} to download`;
    button.addEventListener("click", () => {
      state.chosen = release.id;
      renderReleases();
    });
    container.appendChild(button);
  }
  const canReview = logic.canReviewInstall(
    state.chosen,
    state.backupDir,
    installable.map((release) => release.id),
  );
  $("to-confirm").disabled = !canReview;
  // Offer fresh storage only when there is leftover app data to decide about.
  const leftoverData = Boolean(state.facts && state.facts.reusable_android_data_channel)
    || state.storageRefused === true;
  $("existing-data-choice").hidden = !leftoverData;
  if (!leftoverData) $("replace-android-data").checked = false;
  $("review-requirement").textContent = !state.chosen
    ? "Select a matching published release to continue."
    : !state.backupDir
      ? "Choose a folder for the verified stock backup to continue."
      : "Release and backup folder selected. Ready to review the complete plan.";
}

$("source-offer-download").addEventListener("click", async () => {
  const button = $("source-offer-download");
  const error = $("source-offer-error");
  error.hidden = true;
  button.disabled = true;
  try {
    await invoke("open_corresponding_source", { releaseId: state.chosen });
  } catch (problem) {
    fail(error, problem);
  } finally {
    button.disabled = false;
  }
});

$("back-to-checks").addEventListener("click", () => show("checks"));

$("pick-backup-dir").addEventListener("click", async () => {
  $("choose-error").hidden = true;
  try {
    const selected = await invoke("pick_backup_dir");
    if (selected) {
      state.backupDir = selected;
      $("backup-dir-path").textContent = selected;
      renderReleases();
    }
  } catch (problem) {
    fail($("choose-error"), problem);
  }
});

$("to-confirm").addEventListener("click", async () => {
  $("choose-error").hidden = true;
  try {
    state.plan = await invoke("build_install_plan", {
      request: {
        releaseId: state.chosen,
        replaceAndroidData: !$("existing-data-choice").hidden && $("replace-android-data").checked,
      },
    });
    renderPlan(state.plan, $("plan"));
    $("plan-summary").textContent = state.plan.summary;
    $("token").textContent = state.plan.confirmation;
    $("confirmation").value = "";
    $("write-risk").checked = false;
    $("start").disabled = true;
    state.confirmBack = "choose";
    show("confirm");
  } catch (problem) {
    fail($("choose-error"), problem);
  }
});

const defaultWriteNotice = $("write-notice").textContent;
function renderPlan(plan, target) {
  const bootOnly = plan.kind === "boot_android";
  const updatingStock = plan.kind === "update_stock";
  $("confirm-title").textContent = bootOnly ? "Boot installed Android"
    : updatingStock ? "Review update preparation" : "Review before anything is written";
  $("write-notice-title").textContent = bootOnly ? "Before restarting" : "Final device-write disclaimer";
  $("write-notice").textContent = bootOnly
    ? "The installer verifies Android, prepares stock update guards if needed, selects the Android slot and restarts. Existing system images and Android data are not rewritten. A failed boot can require recovery; keep USB and power connected."
    : updatingStock
      ? "This re-enables the tablet's stock updater. A later stock update can replace Android in the inactive slot. Check the offered version against the instructions below before installing it. You accept responsibility for re-enabling updates."
    : defaultWriteNotice;
  $("write-acceptance").textContent = bootOnly
    ? "I accept responsibility for changing the boot slot and restarting."
    : updatingStock ? "I accept responsibility for re-enabling stock updates."
    : "I accept full responsibility for these device writes.";
  $("start").textContent = bootOnly ? "Boot Android" : updatingStock ? "Re-enable stock updates" : "Start";
  renderStockUpdateGuide(plan, $("confirm-stock-guide"));
  target.innerHTML = "";
  logic.progressStages(plan).forEach((stage, index) => {
    const step = plan.steps[stage.start];
    const item = document.createElement("li");
    // Mirrors Step::is_destructive in the core crate. Checking a slot is not
    // on this list: verification must never be able to change one.
    const destructive = [
      "prepare_stock", "normalize_inactive_filesystem", "compose_android_root", "stage_slot_tool",
      "install_runtime_asset", "create_android_storage", "boot_android",
      "unmask_updater", "clone_stock_root", "restore_inactive_root", "remove_android_runtime",
      "restore_stock_policy",
    ].some(kind => plan.steps.slice(stage.start, stage.end).some(part => part.kind === kind));
    if (destructive) item.classList.add("destructive");
    item.innerHTML = `<span class="n">${index + 1}</span><span class="what"></span><span class="n"></span>`;
    item.querySelector(".what").textContent = stage.title || stepTitle(step);
    if (destructive) item.lastElementChild.textContent = "changes the tablet";
    target.appendChild(item);
  });
}

// Mirrors Step::title in the core crate for display only.
function stepTitle(step) {
  switch (step.kind) {
    case "rebind": return "Re-check the tablet and safety gates";
    case "download": return `Download ${step.artifact}`;
    case "backup_slot": return `Back up inactive stock slot ${step.slot.toUpperCase()}`;
    case "verify_restore_backup": return `Verify backup for slot ${step.slot.toUpperCase()}`;
    case "clone_stock_root": return `Clone stock slot ${step.source_slot.toUpperCase()} to inactive slot ${step.target_slot.toUpperCase()}`;
    case "verify_cloned_root": return `Verify slot ${step.target_slot.toUpperCase()} matches stock slot ${step.source_slot.toUpperCase()}`;
    case "restore_inactive_root": return step.slot === step.source_slot
      ? `Restore original slot ${step.slot.toUpperCase()}`
      : `Seed slot ${step.slot.toUpperCase()} from current stock slot ${step.source_slot.toUpperCase()}`;
    case "verify_restored_root": return step.slot === step.source_slot
      ? `Read back restored slot ${step.slot.toUpperCase()}`
      : `Read back seeded slot ${step.slot.toUpperCase()}`;
    case "prepare_stock": return "Prepare stock update safety";
    case "verify_inactive_root": return `Check stock baseline on slot ${step.slot.toUpperCase()}`;
    case "normalize_inactive_filesystem": return `Prepare slot ${step.slot.toUpperCase()} filesystem`;
    case "verify_inactive_filesystem": return `Verify slot ${step.slot.toUpperCase()} filesystem`;
    case "compose_android_root": return `Build Android on slot ${step.slot.toUpperCase()}`;
    case "verify_composed_root": return `Verify slot ${step.slot.toUpperCase()}`;
    case "verify_installed_android": return `Verify installed Android on slot ${step.slot.toUpperCase()}`;
    case "stage_slot_tool": return "Prepare the slot tool";
    case "install_runtime_asset": return `Install ${step.artifact}`;
    case "settle_existing_android_storage": return step.replace
      ? "Remove existing Android app data"
      : "Check existing Android app data";
    case "create_android_storage": return "Prepare Android storage";
    case "remove_android_runtime": return step.delete_user_data
      ? "Remove Android runtime and app data"
      : "Remove Android runtime and keep app data";
    case "restore_stock_policy": return "Restore normal stock update settings";
    case "boot_android": return `Make Android slot ${step.android_slot.toUpperCase()} the default and boot it`;
    case "confirm_android_healthy": return "Confirm Android is healthy";
    case "unmask_updater": return "Re-enable stock updates";
    default: return step.kind;
  }
}

$("back-to-choose").addEventListener("click", () => state.confirmBack === "actions" ? showActions() : show(state.confirmBack));

function updateStartEnabled() {
  $("start").disabled = !logic.canStart(
    state.plan,
    $("write-risk").checked,
    $("confirmation").value,
  );
}
$("confirmation").addEventListener("input", updateStartEnabled);
$("write-risk").addEventListener("change", updateStartEnabled);

// --- run -------------------------------------------------------------------

function renderStockUpdateGuide(plan, target) {
  target.innerHTML = "";
  const guide = plan.kind === "update_stock" ? plan.stock_update : null;
  target.hidden = !guide;
  if (!guide) return;
  target.innerHTML = `<h3>Manual steps still required</h3><p class="stock-target"></p><ol></ol>`;
  target.querySelector(".stock-target").textContent =
    `Required stock OS: ${guide.required_os}. After re-enabling updates, complete these steps on the tablet.`;
  const list = target.querySelector("ol");
  for (const instruction of guide.instructions) {
    const item = document.createElement("li");
    item.textContent = instruction;
    list.appendChild(item);
  }
}

function progressPhase(step) {
  if (!step) return "Working through the installation plan";
  switch (step.kind) {
    case "download": return "Downloading and verifying release files";
    case "backup_slot": return "Creating the verified inactive-root backup";
    case "verify_restore_backup": return "Checking the stock backup";
    case "prepare_stock": return "Securing stock update state";
    case "clone_stock_root": return "Cloning stock to the inactive slot";
    case "verify_cloned_root": return "Comparing both complete stock roots";
    case "restore_inactive_root": return "Preparing the inactive system slot";
    case "verify_restored_root": return "Reading the inactive slot back";
    case "verify_inactive_root":
    case "normalize_inactive_filesystem":
    case "verify_inactive_filesystem": return "Validating the stock foundation";
    case "install_runtime_asset":
    case "create_android_storage":
    case "stage_slot_tool": return "Installing the Android runtime";
    case "compose_android_root": return "Building the Android system";
    case "verify_composed_root":
    case "verify_installed_android": return "Verifying the Android installation";
    case "boot_android": return "Restarting into Android";
    case "confirm_android_healthy": return "Waiting for Android to become ready";
    case "remove_android_runtime": return "Removing the Android runtime";
    case "restore_stock_policy":
    case "unmask_updater": return "Restoring stock update settings";
    default: return "Re-checking the tablet and safety gates";
  }
}

function makeProgressItem(index, total, title) {
  const item = document.createElement("li");
  item.className = "pending";
  item.innerHTML =
    `<span class="n"></span><span class="what"></span>` +
    `<span class="detail"></span><progress class="bar" max="100" hidden></progress>`;
  item.querySelector(".n").textContent = `${index + 1}/${total}`;
  item.querySelector(".what").textContent = title;
  item.querySelector(".detail").textContent = "Waiting";
  return item;
}

function initializeProgress(plan) {
  const list = $("progress");
  list.innerHTML = "";
  $("progress-list-title").textContent = plan?.kind === "boot_android" ? "Boot stages" : "Operation stages";
  const stages = logic.progressStages(plan);
  const total = stages.length;
  for (const [index, stage] of stages.entries()) {
    list.appendChild(makeProgressItem(index, total, stage.title || stepTitle(plan.steps[stage.start])));
  }
  activeStageIndex = -1;
  stageStartedAt = performance.now();
  $("run-phase").textContent = plan?.kind === "boot_android" ? "Preparing to boot Android" : "Preparing the operation";
  $("run-current").textContent = total ? `Ready to start ${total} stages` : "Starting…";
  $("overall-percent").textContent = "0%";
  $("overall-bar").value = 0;
  $("progress-count").textContent = `0 of ${total} stages complete`;
  $("current-percent").textContent = "Current stage: waiting";
  $("transfer-speed").hidden = true;
  $("transfer-speed").textContent = "";
  $("current-bar").removeAttribute("value");
  $("run-detail").textContent = "The installer is starting the first safety check.";
  renderedOverallFraction = -1;
}

let renderedOverallFraction = -1;
let progressPollTimer = null;
let progressPollBusy = null;
let progressPollFailures = 0;
let activeRunId = null;
let progressSequence = 0;
let progressChangedAt = 0;
let progressResponseAt = 0;
let runStartedAt = 0;
let activeStageIndex = -1;
let stageStartedAt = 0;

function updateRunMonitor() {
  if (!activeRunId) return;
  const now = performance.now();
  const elapsed = Math.floor((now - runStartedAt) / 1000);
  const idle = Math.floor((now - progressChangedAt) / 1000);
  const stageElapsed = Math.floor((now - stageStartedAt) / 1000);
  const unavailable = now - progressResponseAt >= 15000 || progressPollFailures >= 3;
  $("run-monitor-status").textContent = unavailable
    ? `Elapsed: ${elapsed}s. Progress monitoring is not responding. The operation has not been cancelled; keep USB connected and check the active log.`
    : idle >= 30
      ? `Elapsed: ${elapsed}s. No new progress for ${idle}s. A long stage may still be working; keep USB connected and check the active log if this continues.`
      : `Elapsed: ${elapsed}s · current stage: ${stageElapsed}s. Progress monitoring is active.`;
}

function renderProgress(progress) {
  if (!activeRunId || progress.runId !== activeRunId) return;
  if (!Number.isSafeInteger(progress.sequence) || progress.sequence < 1) return;
  progressResponseAt = performance.now();
  if (progress.sequence <= progressSequence) return;
  const {
    index, total, title, state: status, detail, fraction,
    overallFraction, completedSteps, bytesPerSecond,
  } = progress;
  if (!Number.isInteger(index) || !Number.isInteger(total) || total < 1) return;
  if (index < 0 || index >= total || total !== state.plan?.steps?.length) return;

  const completed = Number.isInteger(completedSteps)
    ? completedSteps
    : index + (status === "done" ? 1 : 0);
  const fallbackOverall = (index + (status === "done" ? 1 : (fraction || 0))) / Math.max(total, 1);
  const normalizedOverall = Number.isFinite(overallFraction)
    ? Math.max(0, Math.min(1, overallFraction))
    : Math.max(0, Math.min(1, fallbackOverall));
  // An event can overtake a polling response. Never let a late snapshot move
  // the visible installation backwards.
  if (normalizedOverall + Number.EPSILON < renderedOverallFraction) return;
  progressSequence = progress.sequence;
  progressChangedAt = performance.now();
  renderedOverallFraction = Math.max(renderedOverallFraction, normalizedOverall);

  const stages = logic.progressStages(state.plan);
  const displayIndex = stages.findIndex(stage => index >= stage.start && index < stage.end);
  const stage = stages[displayIndex];
  const stageChanged = activeStageIndex !== displayIndex;
  if (stageChanged) {
    activeStageIndex = displayIndex;
    stageStartedAt = performance.now();
  }
  const displayTitle = stage.title || title;
  const list = $("progress");
  // Polling can skip intermediate events. Reconcile all completed rows from
  // the backend snapshot instead of leaving earlier rows stuck on Running.
  stages.forEach((entry, position) => {
    if (entry.end > completed) return;
    const row = list.children[position];
    row.className = "done";
    row.querySelector(".n").textContent = "✓";
    row.querySelector(".detail").textContent = "Complete";
    row.querySelector(".bar").hidden = true;
  });
  const item = list.children[displayIndex];
  const stageDone = completed >= stage.end;
  item.className = stageDone ? "done" : "running";
  item.querySelector(".n").textContent = stageDone ? "✓" : `${displayIndex + 1}/${stages.length}`;
  item.querySelector(".what").textContent = displayTitle;
  const formattedRate = logic.formatTransferRate(bytesPerSecond);
  const visibleDetail = detail || (stageDone ? "Complete" : "Starting…");
  item.querySelector(".detail").textContent = formattedRate
    ? `${visibleDetail} · ${formattedRate}` : visibleDetail;
  const bar = item.querySelector(".bar");
  const hasStepFraction = Number.isFinite(fraction);
  const stepPercent = hasStepFraction
    ? Math.round(((index - stage.start) + Math.max(0, Math.min(1, fraction))) / (stage.end - stage.start) * 100)
    : null;
  bar.hidden = stageDone;
  if (hasStepFraction) bar.value = stepPercent;
  else bar.removeAttribute("value");

  const allDone = status === "done" && completed >= total;
  // The final tablet inventory is still pending after the last plan step.
  const overallPercent = logic.progressPercent(normalizedOverall, false);
  $("overall-percent").textContent = `${overallPercent}%`;
  $("overall-bar").value = overallPercent;
  const phase = progressPhase(state.plan?.steps?.[index]);
  if ($("run-phase").textContent !== phase) $("run-phase").textContent = phase;
  $("run-current").textContent = displayTitle;
  $("progress-count").textContent =
    `${stages.filter(entry => entry.end <= completed).length} of ${stages.length} stages complete · stage ${displayIndex + 1} of ${stages.length}`;
  $("run-detail").textContent = formattedRate
    ? `${visibleDetail} · ${formattedRate}`
    : visibleDetail;
  const transferSpeed = $("transfer-speed");
  if (Number.isFinite(bytesPerSecond)) {
    transferSpeed.hidden = false;
    transferSpeed.textContent = bytesPerSecond > 0 && formattedRate
      ? `Download speed: ${formattedRate}`
      : "Download paused · reconnecting…";
  } else {
    transferSpeed.hidden = true;
    transferSpeed.textContent = "";
  }

  const currentBar = $("current-bar");
  if (hasStepFraction) {
    currentBar.value = stepPercent;
    $("current-percent").textContent = `Current stage: ${stepPercent}%`;
  } else {
    currentBar.removeAttribute("value");
    $("current-percent").textContent = stageDone
      ? "Current stage: complete"
      : "Current stage: working — duration varies";
  }
  if (allDone) {
    $("run-phase").textContent = "Checking the final tablet status";
    $("run-current").textContent = "All planned stages finished; verifying the result…";
    const powerReminder = state.hostPowerMode === "native"
      ? "Computer sleep protection remains active."
      : "Make sure the computer stays awake until this finishes.";
    $("run-detail").textContent = "The operation passed all required checks. Refreshing tablet details (up to 30 seconds, including one reconnect). Keep USB connected. " + powerReminder;
    $("current-percent").textContent = "Final status check: in progress";
    currentBar.removeAttribute("value");
  }
  updateRunMonitor();
  if (stageChanged) item.scrollIntoView({ block: "nearest" });
}

const progressListenerReady = listen("installer://step", (event) => {
  renderProgress(event.payload);
}).then(() => true).catch(async (problem) => {
  await invoke("report_progress_listener_failure", {
    message: String(problem),
  }).catch(() => {});
  return false;
});

async function pollProgress() {
  const runId = activeRunId;
  if (!runId || progressPollBusy === runId) return;
  progressPollBusy = runId;
  try {
    const progress = await invoke("current_progress");
    if (activeRunId !== runId) return;
    progressPollFailures = 0;
    progressResponseAt = performance.now();
    if (progress) renderProgress(progress);
  } catch (problem) {
    if (activeRunId !== runId) return;
    progressPollFailures += 1;
    if (progressPollFailures === 3) {
      $("run-detail").textContent =
        "The progress display is temporarily unavailable. The active operation has not been cancelled.";
    }
  } finally {
    if (progressPollBusy === runId) progressPollBusy = null;
  }
}

function startProgressPolling() {
  stopProgressPolling();
  progressPollFailures = 0;
  void pollProgress();
  progressPollTimer = window.setInterval(() => {
    updateRunMonitor();
    void pollProgress();
  }, 500);
}

function stopProgressPolling() {
  if (progressPollTimer !== null) {
    window.clearInterval(progressPollTimer);
    progressPollTimer = null;
  }
}

$("start").addEventListener("click", async () => {
  if (activeRunId) return;
  const runId = crypto.randomUUID();
  const runPlan = state.plan;
  activeRunId = runId;
  progressSequence = 0;
  runStartedAt = progressChangedAt = progressResponseAt = performance.now();
  initializeProgress(state.plan);
  updateRunMonitor();
  $("start").disabled = true;
  $("run-error").hidden = true;
  $("run-recovery").hidden = true;
  $("done-warning").hidden = true;
  $("done-warning").textContent = "";
  $("run-title").textContent = {
    install: "Installing Android",
    boot_android: "Booting installed Android",
    update_stock: "Re-enabling stock updates",
    restore: "Restoring stock",
    uninstall: "Removing Android",
  }[state.plan.kind] || "Working";
  show("run");
  await Promise.race([
    progressListenerReady,
    new Promise((resolve) => window.setTimeout(resolve, 1000)),
  ]);
  const runPromise = invoke("run_plan", {
    runId,
    confirmation: $("confirmation").value.trim(),
    writeRiskAcknowledged: $("write-risk").checked,
  });

  startProgressPolling();
  try {
    // Mandatory plan verification and the optional display refresh are
    // separate results. Missing refreshed facts must never become stale facts.
    const result = await runPromise;
    if (activeRunId !== runId) return;
    $("overall-percent").textContent = "100%";
    $("overall-bar").value = 100;
    state.facts = result.facts;
    $("done-warning").textContent = result.warning || "";
    $("done-warning").hidden = !result.warning;
    renderStockUpdateGuide(runPlan, $("done-stock-guide"));
    $("restart-app").textContent = runPlan.kind === "update_stock"
      ? "Reconnect and check version" : "Start again";
    if (state.plan.kind === "install" || state.plan.kind === "boot_android") {
      $("done-title").textContent = result.warning ? "Android boot verified" : "Android is running";
      $("done-body").innerHTML =
        `<p>Android ${state.plan.kind === "install" ? "is installed" : "was verified"} on slot ` +
        `${result.verifiedAndroidSlot.toUpperCase()} and started successfully.</p>` +
        `<p>Android stays selected after restart. Your untouched stock system remains on the other ` +
        `slot, and the vendor boot counter falls back to it after repeated failed Android boots.</p>`;
    } else if (state.plan.kind === "update_stock") {
      $("done-title").textContent = "Finish the update on your tablet";
      $("done-body").innerHTML =
        `<p>Stock updates have been re-enabled. No firmware update has been installed.</p>` +
        `<p>Complete the manual steps below, then reconnect to verify the stock version before installing Android.</p>`;
    } else if (state.plan.kind === "restore") {
      $("done-title").textContent = "Stock slot restored";
      $("done-body").innerHTML =
        `<p>The inactive root was restored exactly from its original verified backup and read back in full.</p>` +
        `<p>The selected boot slot was not changed. Android runtime files and app data were retained.</p>`;
    } else {
      $("done-title").textContent = "Android removed";
      $("done-body").innerHTML =
        `<p>The inactive slot was cloned directly from the untouched running stock root and both complete roots were compared before Android runtime files were removed.</p>` +
        `<p>The stock backup files were retained. App data was ${runPlan.steps.some(step => step.kind === "remove_android_runtime" && step.delete_user_data) ? "deleted and its removal verified" : "kept"}.</p>`;
    }
    show("done");
  } catch (problem) {
    // A refusal of leftover Android app data is resolved on the choose page,
    // so keep the fresh-storage choice available there after reconnecting.
    if (runPlan.kind === "install" && /Android app data/.test(String(problem))) {
      state.storageRefused = true;
    }
    fail($("run-error"), problem);
    $("run-recovery").hidden = false;
  } finally {
    if (activeRunId === runId) {
      stopProgressPolling();
      activeRunId = null;
      $("run-monitor-status").textContent = "";
    }
  }
});

$("run-recovery").addEventListener("click", async () => {
  $("run-error").hidden = true;
  try {
    const pending = await invoke("pending_recovery");
    if (pending) {
      await openRecovery(pending);
      return;
    }
    state.facts = await invoke("refresh_facts");
    await runChecks();
    show("checks");
  } catch (problem) {
    fail($("run-error"), problem);
  }
});

// --- update path -----------------------------------------------------------

function offerUpdatePath(remedy) {
  const explanation = $("update-explain");
  explanation.innerHTML =
    `<p>Your tablet runs stock <strong data-value="device-os"></strong>. The published Android image ` +
    `is built on stock <strong data-value="needed-os"></strong>, and Android borrows the display driver ` +
    `from whichever stock version it sits beside, so the two have to match.</p>` +
    `<p><strong>What this installer does:</strong> re-enable stock updates and show the manual steps. ` +
    `You must open Settings on the tablet and install an update only if it offers the exact required version. ` +
    `If it offers another version or no update, stop and wait for a compatible Android release. ` +
    `This installer cannot select, reinstall or downgrade stock firmware.</p>`;
  explanation.querySelector('[data-value="device-os"]').textContent = remedy.device_os;
  explanation.querySelector('[data-value="needed-os"]').textContent = remedy.needed_os;
  $("go-update").hidden = false;
}

$("go-update").addEventListener("click", async () => {
  $("checks-error").hidden = true;
  try {
    state.plan = await invoke("build_update_plan");
    renderPlan(state.plan, $("update-plan"));
    renderStockUpdateGuide(state.plan, $("update-stock-guide"));
    $("update-error").hidden = true;
    show("update");
  } catch (problem) {
    fail($("checks-error"), problem);
  }
});

$("update-back").addEventListener("click", () => show("checks"));

$("update-start").addEventListener("click", () => {
  $("token").textContent = state.plan.confirmation;
  $("plan-summary").textContent = state.plan.summary;
  renderPlan(state.plan, $("plan"));
  $("confirmation").value = "";
  $("write-risk").checked = false;
  $("start").disabled = true;
  state.confirmBack = "update";
  show("confirm");
});

$("restart-app").addEventListener("click", () => window.location.reload());

show("connect");
