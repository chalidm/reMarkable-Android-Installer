// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded, allowlisted activity from the tablet's command stream. Raw command
//! output and device-provided prose never become UI progress messages.

#[derive(Default)]
pub(crate) struct ProgressLines {
    line: Vec<u8>,
    discard: bool,
}

impl ProgressLines {
    pub(crate) fn push(&mut self, bytes: &[u8], report: &mut (dyn FnMut(&'static str) + Send)) {
        for &byte in bytes {
            if byte == b'\n' {
                if !self.discard {
                    if let Ok(line) = std::str::from_utf8(&self.line) {
                        if let Some(detail) = activity(line.trim_end_matches('\r')) {
                            report(detail);
                        }
                    }
                }
                self.line.clear();
                self.discard = false;
            } else if !self.discard {
                if self.line.len() < 128 {
                    self.line.push(byte);
                } else {
                    self.line.clear();
                    self.discard = true;
                }
            }
        }
    }
}

fn activity(line: &str) -> Option<&'static str> {
    if let Some(stage) = line.strip_prefix("RMPREPARE_STOCK_STAGE=") {
        return Some(match stage {
            "boot_state" => "Checking the stock slot and update state",
            "required_commands" => "Checking the tablet's system tools",
            "backup_stock_settings" => "Preserving the original stock settings",
            "stop_stock_ui" => "Waiting for the stock interface to stop",
            "disable_automatic_updates" => "Saving the automatic-update setting",
            "inhibit_xovi" => "Disabling Xovi autostart for this boot",
            "reset_pending_update" => "Asking the updater to clear its pending restart",
            "verify_idle_boot_state" => "Verifying that no stock update is pending",
            "reuse_idle_updater" => "Keeping the already-blocked updater stopped",
            "restart_update_manager" => "Waiting for the update manager to restart",
            "reset_update_manager" => "Waiting for the update manager to reset its status",
            "verify_update_manager_idle" => "Checking that the update manager is idle",
            "mask_updater_services" => "Blocking stock updater services",
            "stop_updater_services" => "Waiting for stock updater services to stop",
            "restore_stock_ui" => "Waiting for the stock interface to return",
            "verify_runtime_masks" => "Verifying the stock update guards",
            "sync_stock_settings" => "Flushing stock settings to storage",
            _ => return None,
        });
    }
    Some(match line.strip_prefix("RMINSTALLER_STAGE=")? {
        "verify_mount" => "Opening the Android slot read-only",
        "verify_host" => "Checking installed system files against the signed build",
        "verify_mapping" => "Checking the slot mapping and Android services",
        "verify_rootfs" => "Reading and hashing the installed Android system image",
        "verify_overlay" => "Reading and hashing the installed Android overlay",
        "verify_data" => "Checking the existing Android data image",
        "verify_slot_tool" => "Verifying the boot tool and staging it in memory",
        "verify_unmount" => "Closing the verified Android slot",
        "boot_stop_stock_ui" => "Stopping the stock interface before restart",
        "boot_select_slot" => "Selecting the verified Android slot",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_complete_markers_before_command_exit_across_arbitrary_chunks() {
        let mut lines = ProgressLines::default();
        let mut seen = Vec::new();
        lines.push(b"private output\nRMPREPARE_STOCK_STA", &mut |s| {
            seen.push(s.to_string())
        });
        assert!(seen.is_empty());
        lines.push(
            b"GE=stop_stock_ui\nRMINSTALLER_STAGE=verify_rootfs\n",
            &mut |s| seen.push(s.to_string()),
        );
        assert_eq!(
            seen,
            [
                "Waiting for the stock interface to stop",
                "Reading and hashing the installed Android system image"
            ]
        );
    }

    #[test]
    fn ignores_unknown_malformed_and_oversized_lines_without_losing_next_marker() {
        let mut lines = ProgressLines::default();
        let mut seen = Vec::new();
        lines.push(&[b'x'; 10000], &mut |s| seen.push(s.to_string()));
        assert!(lines.line.len() <= 128);
        lines.push(b"RMINSTALLER_STAGE=verify_host\nRMPREPARE_STOCK_STAGE=private-value\n\xff\nRMINSTALLER_STAGE=verify_data\r\n", &mut |s| seen.push(s.to_string()));
        assert_eq!(seen, ["Checking the existing Android data image"]);
    }
}
