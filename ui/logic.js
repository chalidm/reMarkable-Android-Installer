// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
// Pure button-state rules shared by the browser UI and host-side tests.

(function expose(root, factory) {
  const api = factory();
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  root.InstallerLogic = api;
})(typeof globalThis !== "undefined" ? globalThis : this, () => ({
  canConnect(riskAcknowledged, host, password) {
    return Boolean(riskAcknowledged && host.trim() && password);
  },

  // These choices guide navigation only. The backend revalidates every operation.
  tabletActions(facts, pendingRecovery) {
    const supported = Boolean(facts && (
      (facts.model === "reMarkable Ferrari" && facts.compatible?.includes("fsl,imx8mm")) ||
      (facts.model === "reMarkable Chiappa" && facts.compatible?.includes("fsl,imx93"))
    ));
    const active = facts?.android_running === true;
    const installed = active || facts?.inactive_android_present === true;
    const blocked = "Open recovery to finish restoring the interrupted installation first.";
    const unavailable = "This tablet is not a supported Paper Pro or Paper Pro Move.";
    return {
      stock: {
        enabled: supported && active,
        detail: !supported ? unavailable : active
          ? "Boot the original reMarkable OS slot. Android and its app data stay installed."
          : "The original stock system is already running.",
      },
      android: {
        enabled: supported && installed && !active && !pendingRecovery,
        detail: !supported ? unavailable : pendingRecovery ? blocked : active
          ? "The Android slot is already active. To reboot into Android, boot stock first, then choose Boot Android."
          : installed ? "Verify the installed Android, boot its slot, and launch Android. No downloads or reinstallation."
            : "Android is not installed. Install Android first to enable this option.",
      },
      install: {
        label: installed ? "Reinstall or Update Android" : "Install Android",
        enabled: supported && !pendingRecovery,
        detail: !supported ? unavailable : pendingRecovery ? blocked : active
          ? "Return to the original stock slot, then choose a release and review the installation."
          : installed ? "Review a new installation on the Android slot. Existing app data is kept when compatible."
            : "Choose a compatible release, back up stock, and review the installation.",
      },
      uninstall: {
        enabled: supported && installed && !pendingRecovery,
        detail: !supported ? unavailable : pendingRecovery ? blocked : installed
          ? "Restore stock on the Android slot. App data is kept unless you choose to delete it."
          : "Android is not installed. Recovery options are available below.",
      },
    };
  },

  canContinueFromChecks(checks) {
    return !checks.some((check) =>
      check.status === "blocked" && check.remedy?.kind !== "automatic"
    );
  },

  canReviewInstall(chosenRelease, backupDir, installableReleaseIds) {
    return Boolean(
      chosenRelease && backupDir && installableReleaseIds.includes(chosenRelease)
    );
  },

  preferredRelease(catalogRelease, currentRelease, availableReleaseIds) {
    if (catalogRelease && availableReleaseIds.includes(catalogRelease)) {
      return catalogRelease;
    }
    if (currentRelease && availableReleaseIds.includes(currentRelease)) {
      return currentRelease;
    }
    return null;
  },

  canReviewRecovery(primaryBackup, uninstall) {
    return Boolean(uninstall || primaryBackup);
  },

  preferredRecoveryBackup(currentSelection, pending) {
    if (typeof currentSelection === "string" && currentSelection.length > 0) {
      return currentSelection;
    }
    const path = pending?.primaryBackupSet;
    return typeof path === "string" && path.length > 0 ? path : null;
  },

  canStart(plan, writeRiskAcknowledged, confirmation) {
    return Boolean(
      plan && writeRiskAcknowledged && confirmation.trim() === plan.confirmation
    );
  },

  // Compact display groups only. The backend retains its independent safety
  // gates and immutable step indexes, including the check after preparation.
  progressStages(plan) {
    const steps = plan?.steps || [];
    const stages = [];
    let preparing = false;
    for (const [index, step] of steps.entries()) {
      let key = `step-${index}`, title = null;
      if (plan.kind === "boot_android") {
        if (step.kind === "prepare_stock") preparing = true;
        if (step.kind === "verify_installed_android" || (step.kind === "rebind" && !preparing)) {
          key = "verify"; title = "Verify installed Android";
        } else if (step.kind === "prepare_stock" || (step.kind === "rebind" && preparing)) {
          key = "prepare"; title = "Prepare a safe restart";
        } else if (["boot_android", "confirm_android_healthy"].includes(step.kind)) {
          key = "boot"; title = "Start Android";
        }
      }
      const previous = stages[stages.length - 1];
      if (previous?.key === key) previous.end = index + 1;
      else stages.push({ key, title, start: index, end: index + 1 });
    }
    return stages;
  },

  progressPercent(overallFraction, complete) {
    if (complete) return 100;
    const fraction = Number.isFinite(overallFraction)
      ? Math.max(0, Math.min(1, overallFraction))
      : 0;
    // Never announce 100% while the final verification is still running.
    return Math.min(99, Math.floor(fraction * 100));
  },

  formatTransferRate(bytesPerSecond) {
    if (!Number.isFinite(bytesPerSecond) || bytesPerSecond <= 0) return null;
    const units = ["B/s", "kB/s", "MB/s", "GB/s"];
    let value = bytesPerSecond;
    let unit = 0;
    while (value >= 1000 && unit < units.length - 1) {
      value /= 1000;
      unit += 1;
    }
    const digits = unit === 0 || value >= 100 ? 0 : 1;
    return `${value.toFixed(digits)} ${units[unit]}`;
  },
}));
