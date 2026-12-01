//! Priority-aware, fair per-project LLM concurrency slot scheduler.
//!
//! Interactive foreground calls (`QueryAnswer`, `Rerank`) get first claim on
//! freed slots and keep one reserved slot when `max_concurrent >= 2`.
//! Background calls (`Consolidation`, `AutoImprove`, `Bootstrap`, `Lint`,
//! `Profile`, `Dream`, `Experience`, `Unspecified`) enforce a per-project
//! concurrency ceiling and wake queued projects in fair round-robin order.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::error::LlmResult;
use crate::health::CandidateHealth;
use crate::provider::LlmProvider;
use crate::types::{
    ChatRequest, ChatResponse, LlmOperationId, LlmSubject, LlmWorkload, StructuredResponse,
};

/// Default server-wide maximum concurrent LLM requests (`0` disables gating).
pub const DEFAULT_LLM_MAX_CONCURRENT: usize = 4;

/// Default maximum concurrent background LLM requests per `(workspace, project)`.
pub const DEFAULT_LLM_MAX_BACKGROUND_PER_PROJECT: usize = 2;

const MAX_TRACKED_SCOPE_SEQUENCES: usize = 1024;

type ScopeKey = Option<(String, String)>;

fn scope_key(subject: Option<&LlmSubject>) -> ScopeKey {
    subject.and_then(|s| Some((s.workspace.clone()?, s.project.clone()?)))
}

const fn bg_total_cap(config: &LlmSchedulerConfig) -> usize {
    if config.max_concurrent >= 2 {
        config.max_concurrent - 1
    } else {
        1
    }
}

/// Concurrency limits for [`LlmSlotScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmSchedulerConfig {
    /// Maximum total concurrent LLM calls across all workloads (`0` = unlimited).
    pub max_concurrent: usize,
    /// Maximum concurrent background LLM calls for one `(workspace, project)`.
    pub max_background_per_project: usize,
}

impl Default for LlmSchedulerConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_LLM_MAX_CONCURRENT,
            max_background_per_project: DEFAULT_LLM_MAX_BACKGROUND_PER_PROJECT,
        }
    }
}

/// Instantaneous content-free snapshot of [`LlmSlotScheduler`] state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmSchedulerSnapshot {
    /// Configured total concurrency limit (`0` = unlimited).
    pub max_concurrent: usize,
    /// Configured per-project background concurrency limit.
    pub max_background_per_project: usize,
    /// Foreground calls currently holding a slot.
    pub in_flight_foreground: usize,
    /// Background calls currently holding a slot.
    pub in_flight_background: usize,
    /// Foreground calls queued waiting for a slot.
    pub waiting_foreground: usize,
    /// Background calls queued waiting for a slot.
    pub waiting_background: usize,
}

struct Waiter {
    id: u64,
    tx: oneshot::Sender<()>,
}

#[derive(Default)]
struct SchedulerInner {
    next_waiter_id: u64,
    grant_seq: u64,
    in_flight_foreground: usize,
    in_flight_background: usize,
    waiting_foreground: usize,
    waiting_background: usize,
    in_flight_by_project: HashMap<(String, String), usize>,
    foreground_waiters: VecDeque<Waiter>,
    scope_ring: VecDeque<ScopeKey>,
    background_queues: HashMap<ScopeKey, VecDeque<Waiter>>,
    last_grant_seq: HashMap<ScopeKey, u64>,
}

impl SchedulerInner {
    const fn in_flight_total(&self) -> usize {
        self.in_flight_foreground
            .saturating_add(self.in_flight_background)
    }

    fn can_admit_immediately(
        &self,
        config: &LlmSchedulerConfig,
        is_foreground: bool,
        scope: &ScopeKey,
    ) -> bool {
        if config.max_concurrent == 0 {
            return true;
        }
        if is_foreground {
            return self.foreground_waiters.is_empty()
                && self.in_flight_total() < config.max_concurrent;
        }
        let bg_cap = bg_total_cap(config);
        let per_project_cap = config.max_background_per_project.max(1);
        let under_project_cap = match scope {
            Some(pair) => {
                self.in_flight_by_project.get(pair).copied().unwrap_or(0) < per_project_cap
            }
            None => true,
        };
        let scope_has_waiters = self
            .background_queues
            .get(scope)
            .is_some_and(|queue| !queue.is_empty());
        self.foreground_waiters.is_empty()
            && !scope_has_waiters
            && self.in_flight_total() < config.max_concurrent
            && self.in_flight_background < bg_cap
            && under_project_cap
    }

    fn grant_slot(&mut self, is_foreground: bool, scope: &ScopeKey) {
        if is_foreground {
            self.in_flight_foreground = self.in_flight_foreground.saturating_add(1);
        } else {
            self.in_flight_background = self.in_flight_background.saturating_add(1);
            if let Some(pair) = scope {
                let entry = self.in_flight_by_project.entry(pair.clone()).or_insert(0);
                *entry = entry.saturating_add(1);
            }
            self.grant_seq = self.grant_seq.wrapping_add(1);
            if self.last_grant_seq.len() >= MAX_TRACKED_SCOPE_SEQUENCES
                && !self.last_grant_seq.contains_key(scope)
            {
                self.last_grant_seq.retain(|key, _| {
                    self.background_queues.contains_key(key)
                        || key
                            .as_ref()
                            .is_some_and(|pair| self.in_flight_by_project.contains_key(pair))
                });
            }
            self.last_grant_seq.insert(scope.clone(), self.grant_seq);
        }
    }

    fn release_slot(&mut self, is_foreground: bool, scope: &ScopeKey) {
        if is_foreground {
            self.in_flight_foreground = self.in_flight_foreground.saturating_sub(1);
        } else {
            self.in_flight_background = self.in_flight_background.saturating_sub(1);
            if let Some(pair) = scope
                && let Some(count) = self.in_flight_by_project.get_mut(pair)
            {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.in_flight_by_project.remove(pair);
                }
            }
        }
    }

    fn enqueue_waiter(&mut self, waiter: Waiter, is_foreground: bool, scope: ScopeKey) {
        if is_foreground {
            self.foreground_waiters.push_back(waiter);
            self.waiting_foreground = self.waiting_foreground.saturating_add(1);
        } else {
            let queue = self.background_queues.entry(scope.clone()).or_default();
            if queue.is_empty() {
                self.scope_ring.push_back(scope);
            }
            queue.push_back(waiter);
            self.waiting_background = self.waiting_background.saturating_add(1);
        }
    }

    fn remove_waiter(&mut self, id: u64, is_foreground: bool, scope: &ScopeKey) -> bool {
        if is_foreground {
            if let Some(pos) = self.foreground_waiters.iter().position(|w| w.id == id) {
                self.foreground_waiters.remove(pos);
                self.waiting_foreground = self.waiting_foreground.saturating_sub(1);
                return true;
            }
            return false;
        }
        if let Some(queue) = self.background_queues.get_mut(scope)
            && let Some(pos) = queue.iter().position(|w| w.id == id)
        {
            queue.remove(pos);
            self.waiting_background = self.waiting_background.saturating_sub(1);
            if queue.is_empty() {
                self.background_queues.remove(scope);
                self.scope_ring.retain(|key| key != scope);
            }
            return true;
        }
        false
    }

    fn pick_next_eligible_background_scope(&self, per_project_cap: usize) -> Option<ScopeKey> {
        let mut best: Option<(u64, ScopeKey)> = None;
        for scope in &self.scope_ring {
            let under_cap = match scope {
                Some(pair) => {
                    self.in_flight_by_project.get(pair).copied().unwrap_or(0) < per_project_cap
                }
                None => true,
            };
            if !under_cap {
                continue;
            }
            let seq = self.last_grant_seq.get(scope).copied().unwrap_or(0);
            if best.as_ref().is_none_or(|(best_seq, _)| seq < *best_seq) {
                best = Some((seq, scope.clone()));
            }
        }
        best.map(|(_, scope)| scope)
    }

    fn dispatch_ready(&mut self, config: &LlmSchedulerConfig) {
        if config.max_concurrent == 0 {
            return;
        }
        while self.in_flight_total() < config.max_concurrent {
            let Some(waiter) = self.foreground_waiters.pop_front() else {
                break;
            };
            self.waiting_foreground = self.waiting_foreground.saturating_sub(1);
            if waiter.tx.send(()).is_ok() {
                self.grant_slot(true, &None);
            }
        }

        if !self.foreground_waiters.is_empty() {
            return;
        }

        let bg_cap = bg_total_cap(config);
        let per_project_cap = config.max_background_per_project.max(1);
        while self.in_flight_total() < config.max_concurrent && self.in_flight_background < bg_cap {
            let Some(next_scope) = self.pick_next_eligible_background_scope(per_project_cap) else {
                break;
            };
            let maybe_waiter = if let Some(queue) = self.background_queues.get_mut(&next_scope) {
                let w = queue.pop_front();
                if queue.is_empty() {
                    self.background_queues.remove(&next_scope);
                    self.scope_ring.retain(|key| key != &next_scope);
                } else if let Some(pos) = self.scope_ring.iter().position(|key| key == &next_scope)
                {
                    self.scope_ring.remove(pos);
                    self.scope_ring.push_back(next_scope.clone());
                }
                w
            } else {
                None
            };
            let Some(waiter) = maybe_waiter else {
                break;
            };
            self.waiting_background = self.waiting_background.saturating_sub(1);
            if waiter.tx.send(()).is_ok() {
                self.grant_slot(false, &next_scope);
            }
        }
    }
}

/// Async concurrency coordinator shared across configured [`LlmProvider`] routes.
#[derive(Clone)]
pub struct LlmSlotScheduler {
    config: LlmSchedulerConfig,
    inner: Arc<Mutex<SchedulerInner>>,
}

impl Default for LlmSlotScheduler {
    fn default() -> Self {
        Self::new(LlmSchedulerConfig::default())
    }
}

impl LlmSlotScheduler {
    /// Build a new scheduler enforcing `config`.
    #[must_use]
    pub fn new(config: LlmSchedulerConfig) -> Self {
        Self {
            config,
            inner: Arc::new(Mutex::new(SchedulerInner::default())),
        }
    }

    /// Configured concurrency limits.
    #[must_use]
    pub const fn config(&self) -> LlmSchedulerConfig {
        self.config
    }

    /// Read instantaneous active and queued slot counts.
    #[must_use]
    pub fn snapshot(&self) -> LlmSchedulerSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        LlmSchedulerSnapshot {
            max_concurrent: self.config.max_concurrent,
            max_background_per_project: self.config.max_background_per_project,
            in_flight_foreground: inner.in_flight_foreground,
            in_flight_background: inner.in_flight_background,
            waiting_foreground: inner.waiting_foreground,
            waiting_background: inner.waiting_background,
        }
    }

    /// Acquire a concurrency slot for `(workload, subject)`.
    ///
    /// Cancellation-safe: dropping the returned future before completion cleans
    /// up its queued waiter or transfers any just-dispatched slot to the next
    /// eligible caller.
    pub async fn acquire(
        &self,
        workload: LlmWorkload,
        subject: Option<&LlmSubject>,
    ) -> LlmSlotPermit {
        let is_foreground = workload.is_foreground();
        let scope = scope_key(subject);
        let (id, rx) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.can_admit_immediately(&self.config, is_foreground, &scope) {
                inner.grant_slot(is_foreground, &scope);
                return LlmSlotPermit {
                    scheduler: self.clone(),
                    is_foreground,
                    scope,
                };
            }
            let id = inner.next_waiter_id;
            inner.next_waiter_id = inner.next_waiter_id.wrapping_add(1);
            let (tx, rx) = oneshot::channel();
            inner.enqueue_waiter(Waiter { id, tx }, is_foreground, scope.clone());
            (id, rx)
        };

        let mut guard = WaiterGuard {
            scheduler: self.clone(),
            id,
            is_foreground,
            scope: scope.clone(),
            rx,
            armed: true,
        };
        if (&mut guard.rx).await.is_ok() {
            guard.armed = false;
            LlmSlotPermit {
                scheduler: self.clone(),
                is_foreground,
                scope,
            }
        } else {
            guard.armed = false;
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.grant_slot(is_foreground, &scope);
            LlmSlotPermit {
                scheduler: self.clone(),
                is_foreground,
                scope,
            }
        }
    }
}

struct WaiterGuard {
    scheduler: LlmSlotScheduler,
    id: u64,
    is_foreground: bool,
    scope: ScopeKey,
    rx: oneshot::Receiver<()>,
    armed: bool,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut inner = self
            .scheduler
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if inner.remove_waiter(self.id, self.is_foreground, &self.scope) {
            inner.dispatch_ready(&self.scheduler.config);
        } else if self.rx.try_recv().is_ok() {
            inner.release_slot(self.is_foreground, &self.scope);
            inner.dispatch_ready(&self.scheduler.config);
        }
    }
}

/// RAII permit releasing its slot and waking the next eligible waiter on drop.
pub struct LlmSlotPermit {
    scheduler: LlmSlotScheduler,
    is_foreground: bool,
    scope: ScopeKey,
}

impl Drop for LlmSlotPermit {
    fn drop(&mut self) {
        let mut inner = self
            .scheduler
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        inner.release_slot(self.is_foreground, &self.scope);
        inner.dispatch_ready(&self.scheduler.config);
    }
}

/// [`LlmProvider`] decorator that acquires an [`LlmSlotPermit`] around each call.
pub struct ScheduledLlmProvider {
    inner: Arc<dyn LlmProvider>,
    scheduler: LlmSlotScheduler,
}

impl ScheduledLlmProvider {
    /// Wrap `inner` with `scheduler`.
    #[must_use]
    pub fn new(inner: Arc<dyn LlmProvider>, scheduler: LlmSlotScheduler) -> Self {
        Self { inner, scheduler }
    }
}

#[async_trait]
impl LlmProvider for ScheduledLlmProvider {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn model(&self) -> &str {
        self.inner.model()
    }

    async fn complete(&self, request: ChatRequest) -> LlmResult<ChatResponse> {
        self.complete_with_operation_id(request, LlmOperationId::new())
            .await
    }

    async fn complete_with_operation_id(
        &self,
        request: ChatRequest,
        operation_id: LlmOperationId,
    ) -> LlmResult<ChatResponse> {
        let _permit = self
            .scheduler
            .acquire(operation_id.workload(), operation_id.subject())
            .await;
        self.inner
            .complete_with_operation_id(request, operation_id)
            .await
    }

    async fn complete_structured_raw(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
    ) -> LlmResult<serde_json::Value> {
        self.complete_structured_raw_with_operation_id(request, schema, LlmOperationId::new())
            .await
    }

    async fn complete_structured_raw_with_operation_id(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
        operation_id: LlmOperationId,
    ) -> LlmResult<serde_json::Value> {
        let _permit = self
            .scheduler
            .acquire(operation_id.workload(), operation_id.subject())
            .await;
        self.inner
            .complete_structured_raw_with_operation_id(request, schema, operation_id)
            .await
    }

    async fn complete_structured_with_usage(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
        operation_id: Option<LlmOperationId>,
    ) -> LlmResult<StructuredResponse> {
        let (workload, subject) = match &operation_id {
            Some(op) => (op.workload(), op.subject()),
            None => (LlmWorkload::Unspecified, None),
        };
        let _permit = self.scheduler.acquire(workload, subject).await;
        self.inner
            .complete_structured_with_usage(request, schema, operation_id)
            .await
    }

    fn candidate_health(&self) -> Vec<CandidateHealth> {
        self.inner.candidate_health()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tokio::sync::Notify;

    use super::*;
    use crate::types::Usage;

    fn project_subject(project: &str) -> LlmSubject {
        LlmSubject {
            workspace: Some("default".into()),
            project: Some(project.into()),
            user: None,
        }
    }

    #[tokio::test]
    async fn foreground_priority_and_reserved_slot() {
        let scheduler = LlmSlotScheduler::new(LlmSchedulerConfig {
            max_concurrent: 2,
            max_background_per_project: 2,
        });
        let bg1 = scheduler
            .acquire(LlmWorkload::Consolidation, Some(&project_subject("proj-a")))
            .await;
        assert_eq!(scheduler.snapshot().in_flight_background, 1);

        // Second background call must wait because 1 of 2 slots is reserved for foreground.
        let bg2_acquired = Arc::new(AtomicBool::new(false));
        let bg2_flag = bg2_acquired.clone();
        let sched_bg2 = scheduler.clone();
        let bg2_handle = tokio::spawn(async move {
            let permit = sched_bg2
                .acquire(LlmWorkload::Consolidation, Some(&project_subject("proj-b")))
                .await;
            bg2_flag.store(true, Ordering::SeqCst);
            permit
        });
        tokio::task::yield_now().await;
        while scheduler.snapshot().waiting_background < 1 {
            tokio::task::yield_now().await;
        }
        assert!(!bg2_acquired.load(Ordering::SeqCst));

        // Foreground QueryAnswer acquires the reserved 2nd slot immediately!
        let fg1 = tokio::time::timeout(
            Duration::from_millis(200),
            scheduler.acquire(LlmWorkload::QueryAnswer, None),
        )
        .await
        .expect("foreground call must acquire reserved slot without waiting");
        assert_eq!(
            scheduler.snapshot(),
            LlmSchedulerSnapshot {
                max_concurrent: 2,
                max_background_per_project: 2,
                in_flight_foreground: 1,
                in_flight_background: 1,
                waiting_foreground: 0,
                waiting_background: 1,
            }
        );

        // Now release bg1 while queuing another foreground call so both slots are held
        // by foreground calls, then verify a queued foreground call wakes BEFORE bg2!
        let fg2_sched = scheduler.clone();
        let fg2_handle =
            tokio::spawn(async move { fg2_sched.acquire(LlmWorkload::Rerank, None).await });
        while scheduler.snapshot().waiting_foreground < 1 {
            tokio::task::yield_now().await;
        }
        drop(bg1);
        let fg2 = tokio::time::timeout(Duration::from_millis(200), fg2_handle)
            .await
            .expect("foreground waiter must wake ahead of queued background waiter")
            .unwrap();
        assert!(!bg2_acquired.load(Ordering::SeqCst));
        assert_eq!(scheduler.snapshot().in_flight_foreground, 2);
        assert_eq!(scheduler.snapshot().waiting_background, 1);

        // With 2 foreground calls in flight and bg2 already queued, queue fg3 and
        // drop fg1: fg3 must STILL wake ahead of bg2!
        let fg3_sched = scheduler.clone();
        let fg3_handle =
            tokio::spawn(async move { fg3_sched.acquire(LlmWorkload::QueryAnswer, None).await });
        while scheduler.snapshot().waiting_foreground < 1 {
            tokio::task::yield_now().await;
        }
        drop(fg1);
        let fg3 = tokio::time::timeout(Duration::from_millis(200), fg3_handle)
            .await
            .expect("fg3 must wake before bg2")
            .unwrap();
        assert!(!bg2_acquired.load(Ordering::SeqCst));

        drop(fg2);
        drop(fg3);
        let bg2 = tokio::time::timeout(Duration::from_millis(200), bg2_handle)
            .await
            .expect("bg2 wakes once foreground work clears")
            .unwrap();
        assert!(bg2_acquired.load(Ordering::SeqCst));
        drop(bg2);
        assert_eq!(scheduler.snapshot().in_flight_background, 0);
        assert_eq!(scheduler.snapshot().in_flight_foreground, 0);
    }

    #[tokio::test]
    async fn per_project_background_cap_and_round_robin_fairness() {
        // Part 1: max_concurrent = 3 (bg_cap = 2), max_background_per_project = 1.
        // Project A cannot hold both background slots, while Project B can take the 2nd!
        let scheduler = LlmSlotScheduler::new(LlmSchedulerConfig {
            max_concurrent: 3,
            max_background_per_project: 1,
        });
        let a1 = scheduler
            .acquire(LlmWorkload::Consolidation, Some(&project_subject("proj-a")))
            .await;
        let a2_sched = scheduler.clone();
        let a2_done = Arc::new(AtomicBool::new(false));
        let a2_done_flag = a2_done.clone();
        let a2_task = tokio::spawn(async move {
            let p = a2_sched
                .acquire(LlmWorkload::Consolidation, Some(&project_subject("proj-a")))
                .await;
            a2_done_flag.store(true, Ordering::SeqCst);
            p
        });
        while scheduler.snapshot().waiting_background < 1 {
            tokio::task::yield_now().await;
        }
        assert!(!a2_done.load(Ordering::SeqCst));

        // Project B acquires the 2nd background slot immediately despite Project A waiting.
        let b1 = tokio::time::timeout(
            Duration::from_millis(200),
            scheduler.acquire(LlmWorkload::Consolidation, Some(&project_subject("proj-b"))),
        )
        .await
        .expect("project B must not be blocked by project A's per-project cap");
        assert_eq!(scheduler.snapshot().in_flight_background, 2);
        drop(a1);
        let a2 = tokio::time::timeout(Duration::from_millis(200), a2_task)
            .await
            .unwrap()
            .unwrap();
        drop(b1);
        drop(a2);

        // Part 2: Queued background calls from Project A (x3) and Project B (x2)
        // drain in fair A, B alternation!
        let rr_scheduler = LlmSlotScheduler::new(LlmSchedulerConfig {
            max_concurrent: 2, // bg_cap = 1 so wakeup order is strictly sequential
            max_background_per_project: 1,
        });
        // Hold both slots with foreground calls while A1, A2, A3 and B1, B2 queue.
        let fg_hold_1 = rr_scheduler.acquire(LlmWorkload::QueryAnswer, None).await;
        let fg_hold_2 = rr_scheduler.acquire(LlmWorkload::QueryAnswer, None).await;

        let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let mut handles = Vec::new();
        for (idx, (label, proj)) in [
            ("A1", "proj-a"),
            ("A2", "proj-a"),
            ("A3", "proj-a"),
            ("B1", "proj-b"),
            ("B2", "proj-b"),
        ]
        .into_iter()
        .enumerate()
        {
            let sched = rr_scheduler.clone();
            let order_ref = order.clone();
            handles.push(tokio::spawn(async move {
                let permit = sched
                    .acquire(LlmWorkload::Consolidation, Some(&project_subject(proj)))
                    .await;
                order_ref.lock().unwrap().push(label);
                tokio::task::yield_now().await;
                drop(permit);
            }));
            while rr_scheduler.snapshot().waiting_background < idx + 1 {
                tokio::task::yield_now().await;
            }
        }

        // Release both foreground holds so the background slot opens and drains all 5.
        drop(fg_hold_1);
        drop(fg_hold_2);
        for h in handles {
            tokio::time::timeout(Duration::from_secs(1), h)
                .await
                .unwrap()
                .unwrap();
        }
        assert_eq!(
            *order.lock().unwrap(),
            vec!["A1", "B1", "A2", "B2", "A3"],
            "queued background calls must alternate fairly across projects"
        );
    }

    #[tokio::test]
    async fn cancellation_safety_does_not_leak_permits_or_stall_waiters() {
        let scheduler = LlmSlotScheduler::new(LlmSchedulerConfig {
            max_concurrent: 1,
            max_background_per_project: 1,
        });
        let p1 = scheduler.acquire(LlmWorkload::QueryAnswer, None).await;

        // 1. Cancel a queued waiter while p1 is still held.
        {
            let mut fut = Box::pin(scheduler.acquire(LlmWorkload::QueryAnswer, None));
            assert!(futures_poll_once(&mut fut).await.is_none());
            assert_eq!(scheduler.snapshot().waiting_foreground, 1);
        }
        assert_eq!(scheduler.snapshot().waiting_foreground, 0);
        assert_eq!(scheduler.snapshot().in_flight_foreground, 1);

        // 2. Race cancellation: p1 drops and transfers slot to a queued waiter whose
        // future is then dropped BEFORE ever being polled again, while a third waiter
        // is behind it! The third waiter must receive the transferred slot without stalling.
        let mut cancelled_waiter = Box::pin(scheduler.acquire(LlmWorkload::QueryAnswer, None));
        assert!(futures_poll_once(&mut cancelled_waiter).await.is_none());
        let sched3 = scheduler.clone();
        let third_handle =
            tokio::spawn(async move { sched3.acquire(LlmWorkload::QueryAnswer, None).await });
        while scheduler.snapshot().waiting_foreground < 2 {
            tokio::task::yield_now().await;
        }

        // Drop p1 -> slot is sent to `cancelled_waiter` on its oneshot channel.
        drop(p1);
        // Drop `cancelled_waiter` WITHOUT polling it -> `WaiterGuard::drop` must reclaim
        // the uncollected permit and dispatch `third_handle`!
        drop(cancelled_waiter);

        let p3 = tokio::time::timeout(Duration::from_millis(200), third_handle)
            .await
            .expect("cancelled granted waiter must transfer permit to next waiter")
            .unwrap();
        assert_eq!(scheduler.snapshot().in_flight_foreground, 1);
        drop(p3);
        assert_eq!(
            scheduler.snapshot(),
            LlmSchedulerSnapshot {
                max_concurrent: 1,
                max_background_per_project: 1,
                in_flight_foreground: 0,
                in_flight_background: 0,
                waiting_foreground: 0,
                waiting_background: 0,
            }
        );
    }

    async fn futures_poll_once<F: std::future::Future + Unpin>(fut: &mut F) -> Option<F::Output> {
        std::future::poll_fn(|cx| match std::pin::Pin::new(&mut *fut).poll(cx) {
            std::task::Poll::Ready(v) => std::task::Poll::Ready(Some(v)),
            std::task::Poll::Pending => std::task::Poll::Ready(None),
        })
        .await
    }

    struct GateProvider {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl LlmProvider for GateProvider {
        fn name(&self) -> &'static str {
            "gate"
        }
        fn model(&self) -> &str {
            "gate-model"
        }
        async fn complete(&self, _request: ChatRequest) -> LlmResult<ChatResponse> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(ChatResponse {
                text: "ok".into(),
                usage: Some(Usage {
                    input_tokens: 3,
                    output_tokens: 2,
                }),
                model: "gate-model".into(),
            })
        }
        async fn complete_structured_raw(
            &self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> LlmResult<serde_json::Value> {
            Ok(serde_json::json!({"ok": true}))
        }
    }

    #[tokio::test]
    async fn scheduled_provider_enforces_slots_around_provider_calls() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let scheduler = LlmSlotScheduler::new(LlmSchedulerConfig {
            max_concurrent: 1,
            max_background_per_project: 1,
        });
        let provider = Arc::new(ScheduledLlmProvider::new(
            Arc::new(GateProvider {
                entered: entered.clone(),
                release: release.clone(),
            }),
            scheduler.clone(),
        ));

        let p1 = provider.clone();
        let t1 = tokio::spawn(async move {
            p1.complete_with_operation_id(
                ChatRequest::user_prompt("first"),
                LlmOperationId::for_workload(LlmWorkload::QueryAnswer),
            )
            .await
        });
        entered.notified().await;
        assert_eq!(scheduler.snapshot().in_flight_foreground, 1);

        let p2 = provider.clone();
        let t2 = tokio::spawn(async move {
            p2.complete_with_operation_id(
                ChatRequest::user_prompt("second"),
                LlmOperationId::for_workload(LlmWorkload::Consolidation)
                    .with_subject(project_subject("proj-a")),
            )
            .await
        });
        while scheduler.snapshot().waiting_background < 1 {
            tokio::task::yield_now().await;
        }

        release.notify_one();
        t1.await.unwrap().unwrap();
        entered.notified().await;
        assert_eq!(scheduler.snapshot().in_flight_background, 1);
        release.notify_one();
        t2.await.unwrap().unwrap();
        assert_eq!(scheduler.snapshot().in_flight_background, 0);
    }
}
