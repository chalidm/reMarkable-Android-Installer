// SPDX-License-Identifier: GPL-3.0-or-later
//! A read-only review's liveness is independent of the locked SSH session.
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const REVIEW_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub request_id: String,
    pub sequence: u64,
    pub phase: &'static str,
    pub status: &'static str,
    pub elapsed_seconds: u64,
    pub idle_seconds: u64,
}

struct Record {
    snapshot: Snapshot,
    started: Instant,
    updated: Instant,
    generation: Arc<()>,
}

#[derive(Clone, Default)]
pub struct Reviews(Arc<Mutex<Option<Record>>>);

impl Reviews {
    pub fn begin(&self, request_id: String) -> Result<Review, String> {
        if request_id.is_empty()
            || request_id.len() > 64
            || !request_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err("Invalid recovery review identifier.".into());
        }
        let mut current = self.0.lock().map_err(|_| "Review status is unavailable.")?;
        if current
            .as_ref()
            .is_some_and(|r| r.snapshot.status == "running")
        {
            return Err("A recovery review is already running. Wait for it to finish.".into());
        }
        let now = Instant::now();
        let generation = Arc::new(());
        *current = Some(Record {
            snapshot: Snapshot {
                request_id: request_id.clone(),
                sequence: 1,
                phase: "waiting_for_session",
                status: "running",
                elapsed_seconds: 0,
                idle_seconds: 0,
            },
            started: now,
            updated: now,
            generation: generation.clone(),
        });
        Ok(Review {
            reviews: self.clone(),
            generation,
        })
    }

    pub fn snapshot(&self) -> Result<Option<Snapshot>, String> {
        self.0
            .lock()
            .map_err(|_| "Review status is unavailable.".into())
            .map(|current| {
                current.as_ref().map(|record| {
                    let mut snapshot = record.snapshot.clone();
                    snapshot.elapsed_seconds = record.started.elapsed().as_secs();
                    snapshot.idle_seconds = record.updated.elapsed().as_secs();
                    snapshot
                })
            })
    }
}

pub struct Review {
    reviews: Reviews,
    generation: Arc<()>,
}

impl Review {
    pub fn update(&self, phase: &'static str) {
        self.change(Some(phase), "running");
    }

    pub fn finish(&self, status: &'static str) {
        self.change(None, status);
    }

    fn change(&self, phase: Option<&'static str>, status: &'static str) {
        if let Ok(mut current) = self.reviews.0.lock() {
            if let Some(record) = current.as_mut().filter(|r| {
                Arc::ptr_eq(&r.generation, &self.generation) && r.snapshot.status == "running"
            }) {
                if let Some(phase) = phase {
                    record.snapshot.phase = phase;
                }
                record.snapshot.status = status;
                record.snapshot.sequence += 1;
                record.updated = Instant::now();
            }
        }
    }
}

impl Drop for Review {
    fn drop(&mut self) {
        self.finish("interrupted");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_does_not_fake_activity_and_duplicate_reviews_are_refused() {
        let reviews = Reviews::default();
        let review = reviews.begin("first".into()).unwrap();
        assert!(reviews.begin("second".into()).is_err());
        let old = Instant::now() - Duration::from_secs(40);
        reviews.0.lock().unwrap().as_mut().unwrap().updated = old;
        assert!(reviews.snapshot().unwrap().unwrap().idle_seconds >= 40);
        assert!(reviews.snapshot().unwrap().unwrap().idle_seconds >= 40);
        review.update("waiting_for_stock_boot");
        assert_eq!(reviews.snapshot().unwrap().unwrap().idle_seconds, 0);
        review.finish("succeeded");
        let second = reviews.begin("second".into()).unwrap();
        drop(review);
        assert_eq!(reviews.snapshot().unwrap().unwrap().request_id, "second");
        assert_eq!(reviews.snapshot().unwrap().unwrap().status, "running");
        drop(second);
        assert_eq!(reviews.snapshot().unwrap().unwrap().status, "interrupted");
    }

    #[tokio::test]
    async fn timeout_drops_a_stalled_review_and_allows_a_fresh_attempt() {
        let reviews = Reviews::default();
        let review = reviews.begin("stalled".into()).unwrap();
        let result = tokio::time::timeout(Duration::from_millis(1), async move {
            let _review = review;
            std::future::pending::<()>().await;
        })
        .await;
        assert!(result.is_err());
        assert_eq!(reviews.snapshot().unwrap().unwrap().status, "interrupted");
        assert!(reviews.begin("retry".into()).is_ok());
    }

    #[test]
    fn completed_guard_cannot_change_a_new_generation_with_the_same_identifier() {
        let reviews = Reviews::default();
        let first = reviews.begin("reused".into()).unwrap();
        first.finish("succeeded");
        let second = reviews.begin("reused".into()).unwrap();
        first.update("late");
        drop(first);
        assert_eq!(reviews.snapshot().unwrap().unwrap().status, "running");
        assert_eq!(
            reviews.snapshot().unwrap().unwrap().phase,
            "waiting_for_session"
        );
        drop(second);
    }
}
