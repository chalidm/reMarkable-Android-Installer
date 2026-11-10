// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
use super::*;

const FINGERPRINT: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const DEVICE_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Fixture {
    state: AppState,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let state = AppState {
            session: Arc::new(Mutex::new(Session {
                backup_dir: Some(root.join("selected-backup")),
                ..Session::default()
            })),
            cache_dir: root.join("downloads"),
            state_dir: root.join("state"),
            diagnostics: DiagnosticLog::create(&root.join("logs"), "trust-reset-test").unwrap(),
            cancellation: CancellationFlag::default(),
            progress: Arc::new(StdMutex::new(None)),
            operation_running: Arc::new(AtomicBool::new(false)),
            host_trust: HostKeyTrustStore::new(&root.join("state")),
            recovery_reviews: recovery_review::Reviews::default(),
        };
        state
            .host_trust
            .record_verified(DEFAULT_HOST, FINGERPRINT, DEVICE_ID)
            .unwrap();
        Self {
            state,
            _directory: directory,
        }
    }

    async fn assert_unchanged(&self) {
        assert_eq!(
            self.state
                .host_trust
                .trusted_fingerprint(DEFAULT_HOST)
                .unwrap(),
            Some(FINGERPRINT.into())
        );
        assert_eq!(
            self.state.session.lock().await.backup_dir,
            Some(self._directory.path().join("selected-backup"))
        );
    }
}

#[tokio::test]
async fn cancel_preserves_the_pinned_identity_and_session() {
    let fixture = Fixture::new();
    assert!(
        !forget_tablet_host_key_with_confirmation(&fixture.state, async { Ok(false) })
            .await
            .unwrap()
    );
    fixture.assert_unchanged().await;
}

#[tokio::test]
async fn explicit_confirmation_forgets_the_identity_and_clears_the_session() {
    let fixture = Fixture::new();
    assert!(
        forget_tablet_host_key_with_confirmation(&fixture.state, async { Ok(true) })
            .await
            .unwrap()
    );
    assert_eq!(
        fixture
            .state
            .host_trust
            .trusted_fingerprint(DEFAULT_HOST)
            .unwrap(),
        None
    );
    assert!(fixture.state.session.lock().await.backup_dir.is_none());
}

#[tokio::test]
async fn failed_confirmation_preserves_the_pinned_identity_and_session() {
    let fixture = Fixture::new();
    let (sender, receiver) = tokio::sync::oneshot::channel::<bool>();
    drop(sender);
    let result = forget_tablet_host_key_with_confirmation(&fixture.state, async {
        receiver.await.map_err(|_| "dialog unavailable".into())
    })
    .await;
    assert_eq!(result.unwrap_err(), "dialog unavailable");
    fixture.assert_unchanged().await;
}

#[tokio::test]
async fn active_operation_prevents_even_opening_the_confirmation() {
    let fixture = Fixture::new();
    fixture
        .state
        .operation_running
        .store(true, Ordering::Release);
    let result = forget_tablet_host_key_with_confirmation(&fixture.state, async {
        panic!("must not open a dialog during an active operation")
    })
    .await;
    assert!(result.unwrap_err().contains("active operation"));
    fixture.assert_unchanged().await;
}

#[tokio::test]
async fn operation_started_while_confirmation_is_pending_preserves_trust() {
    let fixture = Fixture::new();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let forget = forget_tablet_host_key_with_confirmation(&fixture.state, async {
        receiver.await.map_err(|_| "dialog unavailable".into())
    });
    let operation = async {
        fixture.assert_unchanged().await;
        fixture
            .state
            .operation_running
            .store(true, Ordering::Release);
        sender.send(true).unwrap();
    };
    let (result, ()) = tokio::join!(biased; forget, operation);
    assert!(result.unwrap_err().contains("active operation"));
    fixture.assert_unchanged().await;
}

#[tokio::test]
async fn operation_started_while_waiting_for_the_session_preserves_trust() {
    let fixture = Fixture::new();
    let session = fixture.state.session.lock().await;
    let forget = forget_tablet_host_key_with_confirmation(&fixture.state, async { Ok(true) });
    let operation = async {
        fixture
            .state
            .operation_running
            .store(true, Ordering::Release);
        drop(session);
    };
    let (result, ()) = tokio::join!(biased; forget, operation);
    assert!(result.unwrap_err().contains("active operation"));
    fixture.assert_unchanged().await;
}

#[test]
fn power_environment_ipc_is_allowed_only_for_the_main_window() {
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![host_power_environment])
        .build(tauri::generate_context!())
        .expect("test app must use the real generated permission manifest");
    for (label, allowed) in [("main", true), ("secondary", false)] {
        let window = tauri::WebviewWindowBuilder::new(&app, label, Default::default())
            .build()
            .unwrap();
        let response = tauri::test::get_ipc_response(
            &window,
            tauri::webview::InvokeRequest {
                cmd: "host_power_environment".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: if cfg!(windows) {
                    "http://tauri.localhost"
                } else {
                    "tauri://localhost"
                }
                .parse()
                .unwrap(),
                body: Default::default(),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            },
        );
        if allowed {
            assert_eq!(
                response.unwrap().deserialize::<Option<String>>().unwrap(),
                host_power_environment().map(str::to_string)
            );
        } else {
            assert!(response.is_err(), "unlisted windows must remain denied");
        }
    }
}
