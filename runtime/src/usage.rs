// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Fixed aggregate counters only. Never accepts DeviceFacts, diagnostics,
//! credentials, paths, timestamps, arbitrary labels or persistent identifiers.
use rm_android_installer_core as core;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSignal {
    InstallationStarted,
    InstallationSucceeded,
    InstallationFailed,
    ArtifactDownloaded,
    DownloadsReady,
    BuildInstalled,
    SlotSwitched,
    AndroidLaunched,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum EventKind {
    InstallationStarted,
    InstallationSucceeded,
    InstallationFailed,
    BuildDownloaded,
    BuildInstalled,
    SlotSwitched,
    AndroidLaunched,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(transparent)]
struct ApprovedBuild(&'static str);
impl ApprovedBuild {
    fn for_release(release: Option<&str>) -> Self {
        static BUILDS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
        let builds = BUILDS.get_or_init(|| {
            serde_json::from_str(include_str!("../../config/usage-builds.json"))
                .expect("compiled usage build registry must be valid")
        });
        Self(
            release
                .and_then(|id| builds.get(id).map(String::as_str))
                .unwrap_or("other"),
        )
    }
}

#[derive(Debug, Serialize)]
struct Counter {
    schema: u8,
    event: EventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<ApprovedBuild>,
}

enum QueueItem {
    Counter(Counter),
    Flush(oneshot::Sender<()>),
}

#[derive(Clone, Default)]
pub struct UsageClient {
    sender: Option<mpsc::Sender<QueueItem>>,
}

impl UsageClient {
    /// Every accepted installer operation reports to the configured receiver.
    /// Source builds without a receiver remain inert. Never uses package auth.
    pub fn configured() -> Self {
        let Some(config) = &core::installer_build_config().usage else {
            return Self::default();
        };
        let endpoint = config.endpoint.clone();
        let (sender, mut receiver) = mpsc::channel::<QueueItem>(32);
        tokio::spawn(async move {
            while let Some(item) = receiver.recv().await {
                let counter = match item {
                    QueueItem::Counter(counter) => counter,
                    QueueItem::Flush(done) => {
                        let _ = done.send(());
                        continue;
                    }
                };
                // One attempt, no persistent queue or retries. A new connection
                // per report avoids cookies, pooled-session linkage and tokens.
                let Ok(client) = http_client() else {
                    continue;
                };
                let _ = client.post(&endpoint).json(&counter).send().await;
                // No response body, Set-Cookie, tracking token, error or server
                // data is consumed, retained, logged or returned to the caller.
            }
        });
        Self {
            sender: Some(sender),
        }
    }

    pub fn available() -> bool {
        core::installer_build_config().usage.is_some()
    }

    fn emit(&self, event: EventKind, build: Option<ApprovedBuild>) {
        if let Some(sender) = &self.sender {
            // Never backpressure an installer operation on a statistics server.
            let _ = sender.try_send(QueueItem::Counter(Counter {
                schema: 1,
                event,
                build,
            }));
        }
    }

    /// CLI-only best-effort drain after the tablet operation has finished.
    /// Timeout drops the wait, never retries or creates durable report state.
    pub async fn flush(&self) {
        let Some(sender) = &self.sender else {
            return;
        };
        let (done, received) = oneshot::channel();
        if sender.try_send(QueueItem::Flush(done)).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(1), received).await;
        }
    }

    pub fn slot_switched(&self) {
        self.emit(EventKind::SlotSwitched, None);
    }
}

fn http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .https_only(true)
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()
}

#[derive(Default)]
struct OperationState {
    started: bool,
    finished: bool,
    downloaded: bool,
    downloads_reported: bool,
    installed: bool,
    switched: bool,
    launched: bool,
}

/// In-memory booleans prevent duplicate emissions during one operation. They
/// are never serialized or assigned an ID, and disappear when the plan ends.
#[derive(Clone, Default)]
pub struct UsageOperation {
    client: UsageClient,
    build: Option<ApprovedBuild>,
    state: Arc<Mutex<OperationState>>,
}

impl UsageOperation {
    pub fn new(client: UsageClient, release: Option<&str>) -> Self {
        Self {
            client,
            build: Some(ApprovedBuild::for_release(release)),
            state: Arc::default(),
        }
    }

    pub fn record(&self, signal: UsageSignal) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        use UsageSignal as S;
        let event = match signal {
            S::InstallationStarted if !state.started => {
                state.started = true;
                Some((EventKind::InstallationStarted, self.build))
            }
            S::InstallationSucceeded | S::InstallationFailed
                if state.started && !state.finished =>
            {
                state.finished = true;
                Some((
                    if matches!(signal, S::InstallationSucceeded) {
                        EventKind::InstallationSucceeded
                    } else {
                        EventKind::InstallationFailed
                    },
                    self.build,
                ))
            }
            S::ArtifactDownloaded => {
                state.downloaded = true;
                None
            }
            S::DownloadsReady if state.started && state.downloaded && !state.downloads_reported => {
                state.downloads_reported = true;
                Some((EventKind::BuildDownloaded, self.build))
            }
            S::BuildInstalled if state.started && !state.installed => {
                state.installed = true;
                Some((EventKind::BuildInstalled, self.build))
            }
            S::SlotSwitched if !state.switched => {
                state.switched = true;
                Some((EventKind::SlotSwitched, None))
            }
            S::AndroidLaunched if !state.launched => {
                state.launched = true;
                Some((EventKind::AndroidLaunched, None))
            }
            _ => None,
        };
        if let Some((event, build)) = event {
            self.client.emit(event, build);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder(release: Option<&str>) -> (UsageOperation, mpsc::Receiver<QueueItem>) {
        let (sender, receiver) = mpsc::channel(32);
        (
            UsageOperation::new(
                UsageClient {
                    sender: Some(sender),
                },
                release,
            ),
            receiver,
        )
    }
    fn drain(receiver: &mut mpsc::Receiver<QueueItem>) -> Vec<serde_json::Value> {
        let mut result = Vec::new();
        while let Ok(item) = receiver.try_recv() {
            if let QueueItem::Counter(event) = item {
                result.push(serde_json::to_value(event).unwrap());
            }
        }
        result
    }

    #[test]
    fn unknown_builds_never_transmit_arbitrary_identifying_text() {
        let (operation, mut receiver) =
            recorder(Some("serial=secret-device;192.0.2.99;/home/person"));
        operation.record(UsageSignal::InstallationStarted);
        operation.record(UsageSignal::InstallationFailed);
        let events = drain(&mut receiver);
        assert_eq!(
            events[0],
            serde_json::json!({"schema":1,"event":"installation_started","build":"other"})
        );
        assert_eq!(
            events[1],
            serde_json::json!({"schema":1,"event":"installation_failed","build":"other"})
        );
    }

    #[test]
    fn retries_and_cache_hits_do_not_inflate_build_downloads_or_outcomes() {
        for transferred in [false, true] {
            let (operation, mut receiver) = recorder(None);
            for _ in 0..2 {
                operation.record(UsageSignal::InstallationStarted);
            }
            if transferred {
                for _ in 0..5 {
                    operation.record(UsageSignal::ArtifactDownloaded);
                }
            }
            for _ in 0..2 {
                operation.record(UsageSignal::DownloadsReady);
                operation.record(UsageSignal::BuildInstalled);
                operation.record(UsageSignal::SlotSwitched);
                operation.record(UsageSignal::AndroidLaunched);
                operation.record(UsageSignal::InstallationSucceeded);
                operation.record(UsageSignal::InstallationFailed);
            }
            let events = drain(&mut receiver);
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e["event"] == "build_downloaded")
                    .count(),
                usize::from(transferred)
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e["event"] == "installation_succeeded")
                    .count(),
                1
            );
            assert!(!events.iter().any(|e| e["event"] == "installation_failed"));
            for e in events
                .iter()
                .filter(|e| e["event"] == "slot_switched" || e["event"] == "android_launched")
            {
                assert_eq!(
                    e.as_object().unwrap().len(),
                    2,
                    "no device, build, direction, slot or session attributes"
                );
            }
        }
    }

    #[test]
    fn boot_only_has_no_install_or_download_counters() {
        let (operation, mut receiver) = recorder(None);
        operation.record(UsageSignal::SlotSwitched);
        operation.record(UsageSignal::AndroidLaunched);
        assert_eq!(drain(&mut receiver).len(), 2);
    }

    #[test]
    fn request_body_and_headers_have_no_identifiers_or_client_fingerprint_fields() {
        let client = http_client().unwrap();
        let request = client
            .post("https://counts.example.invalid/v1/count")
            .json(&Counter {
                schema: 1,
                event: EventKind::SlotSwitched,
                build: None,
            })
            .build()
            .unwrap();
        for field in [
            "user-agent",
            "authorization",
            "cookie",
            "referer",
            "x-request-id",
            "x-forwarded-for",
        ] {
            assert!(!request.headers().contains_key(field));
        }
        assert_eq!(
            request.body().unwrap().as_bytes().unwrap(),
            br#"{"schema":1,"event":"slot_switched"}"#
        );
    }
}
