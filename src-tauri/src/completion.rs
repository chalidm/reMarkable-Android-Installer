// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! A verified plan completion is distinct from an optional status refresh.

use rm_android_installer_core::{DeviceFacts, Plan, Slot, Step};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletedOperation {
    pub facts: Option<DeviceFacts>,
    pub verified_android_slot: Option<Slot>,
    pub warning: Option<&'static str>,
}

pub fn verified_android_slot(plan: &Plan) -> Option<Slot> {
    // Only the final mandatory health step proves that Android booted. An
    // earlier reboot request alone must never produce a successful boot claim.
    match plan.steps.last() {
        Some(Step::ConfirmAndroidHealthy { android_slot, .. }) => Some(*android_slot),
        _ => None,
    }
}

impl CompletedOperation {
    /// Call only after Executor::run returned Ok, including key cleanup.
    pub fn from_completed_plan(plan: &Plan, facts: Option<DeviceFacts>) -> Self {
        let verified_android_slot = verified_android_slot(plan);
        let warning = if facts.is_some() {
            None
        } else if verified_android_slot.is_some() {
            Some("Android started successfully and passed its health check, but the latest tablet details could not be refreshed. If Android is working, no reflash or restore is needed because of this warning. Reconnect before starting another operation. Keep your recovery backup.")
        } else {
            Some("The operation completed and passed its required checks, but the latest tablet details could not be refreshed. Do not repeat the operation solely because of this warning. Reconnect before starting another operation. Keep your recovery backup.")
        };
        Self {
            facts,
            verified_android_slot,
            warning,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rm_android_installer_core::PlanKind;

    fn plan(kind: PlanKind, steps: Vec<Step>) -> Plan {
        Plan {
            kind,
            stock_update: None,
            steps,
            confirmation: String::new(),
            summary: String::new(),
        }
    }

    #[test]
    fn confirmed_android_retains_success_without_fabricating_current_facts() {
        for kind in [PlanKind::Install, PlanKind::BootAndroid] {
            let plan = plan(
                kind,
                vec![Step::ConfirmAndroidHealthy {
                    android_slot: Slot::B,
                    timeout_s: 240,
                }],
            );
            let result = CompletedOperation::from_completed_plan(&plan, None);
            assert!(result.facts.is_none());
            assert_eq!(result.verified_android_slot, Some(Slot::B));
            assert!(result.warning.unwrap().contains("no reflash or restore"));
            let json = serde_json::to_value(result).unwrap();
            assert_eq!(json["verifiedAndroidSlot"], "b");
            assert!(json["facts"].is_null());
        }
    }

    #[test]
    fn non_boot_completions_do_not_claim_android_health() {
        for kind in [
            PlanKind::Restore,
            PlanKind::Uninstall,
            PlanKind::UpdateStock,
        ] {
            let result = CompletedOperation::from_completed_plan(&plan(kind, vec![]), None);
            assert!(result.facts.is_none());
            assert!(result.verified_android_slot.is_none());
            assert!(result.warning.unwrap().contains("operation completed"));
        }
    }
}
