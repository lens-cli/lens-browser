use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

struct Waiter {
    id: u64,
    target_id: String,
    tenant: String,
    deadline: Instant,
}

struct State {
    active: HashMap<String, String>,
    queue: VecDeque<Waiter>,
    next_waiter: u64,
    last_tenant: Option<String>,
}

pub struct Admission {
    state: Mutex<State>,
    cv: Condvar,
    pub max_workers: usize,
    pub per_tenant: usize,
    pub max_queue: usize,
    pub aggregate_rss_bytes: AtomicU64,
    pub aggregate_rss_limit: u64,
    pub aggregate_cpu_ms: AtomicU64,
    pub aggregate_cpu_limit_ms: u64,
}

impl Admission {
    pub fn new(
        max_workers: usize,
        per_tenant: usize,
        max_queue: usize,
        aggregate_rss_limit: u64,
        aggregate_cpu_limit_ms: u64,
    ) -> Self {
        Self {
            state: Mutex::new(State {
                active: HashMap::new(),
                queue: VecDeque::new(),
                next_waiter: 0,
                last_tenant: None,
            }),
            cv: Condvar::new(),
            max_workers: max_workers.max(1),
            per_tenant: per_tenant.max(1),
            max_queue,
            aggregate_rss_bytes: AtomicU64::new(0),
            aggregate_rss_limit: aggregate_rss_limit,
            aggregate_cpu_ms: AtomicU64::new(0),
            aggregate_cpu_limit_ms: aggregate_cpu_limit_ms,
        }
    }

    fn ceiling_ok(&self) -> bool {
        let rss = self.aggregate_rss_bytes.load(Ordering::SeqCst);
        let cpu = self.aggregate_cpu_ms.load(Ordering::SeqCst);
        (self.aggregate_rss_limit == 0 || rss < self.aggregate_rss_limit)
            && (self.aggregate_cpu_limit_ms == 0 || cpu < self.aggregate_cpu_limit_ms)
    }

    fn tenant_active(state: &State, tenant: &str) -> usize {
        state.active.values().filter(|value| value.as_str() == tenant).count()
    }

    fn can_admit(&self, state: &State, tenant: &str) -> bool {
        state.active.len() < self.max_workers && Self::tenant_active(state, tenant) < self.per_tenant
    }

    pub fn acquire(&self, target_id: &str, tenant: &str, timeout_ms: u64) -> Result<(), (i64, String)> {
        if !self.ceiling_ok() {
            return Err((-32000, "overloaded: aggregate resource ceiling reached".to_string()));
        }
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
        let mut state = self.state.lock().unwrap();
        if state.queue.is_empty() && self.can_admit(&state, tenant) && self.ceiling_ok() {
            state.last_tenant = Some(tenant.to_string());
            state.active.insert(target_id.to_string(), tenant.to_string());
            return Ok(());
        }
        if state.queue.len() >= self.max_queue {
            return Err((
                -32000,
                format!("overloaded: admission queue full ({} waiting)", state.queue.len()),
            ));
        }
        state.next_waiter += 1;
        let waiter_id = state.next_waiter;
        state.queue.push_back(Waiter {
            id: waiter_id,
            target_id: target_id.to_string(),
            tenant: tenant.to_string(),
            deadline,
        });
        loop {
            let now = Instant::now();
            if now >= deadline {
                state.queue.retain(|candidate| candidate.id != waiter_id);
                self.cv.notify_all();
                return Err((-32000, "overloaded: admission timeout".to_string()));
            }
            if state.active.len() < self.max_workers && self.ceiling_ok() {
                let last = state.last_tenant.clone();
                let eligible: Vec<usize> = state
                    .queue
                    .iter()
                    .enumerate()
                    .filter(|(_, candidate)| {
                        Self::tenant_active(&state, &candidate.tenant) < self.per_tenant
                    })
                    .map(|(index, _)| index)
                    .collect();
                let pick = eligible
                    .iter()
                    .copied()
                    .find(|index| {
                        let candidate = &state.queue[*index];
                        last.as_deref() != Some(candidate.tenant.as_str())
                    })
                    .or_else(|| eligible.first().copied());
                if let Some(index) = pick {
                    if state.queue[index].id == waiter_id {
                        let picked = state.queue.remove(index).unwrap();
                        state.last_tenant = Some(picked.tenant.clone());
                        state.active.insert(picked.target_id, picked.tenant);
                        self.cv.notify_all();
                        return Ok(());
                    }
                }
            }
            let wait = (deadline - now).min(Duration::from_millis(25));
            let (next_state, _) = self.cv.wait_timeout(state, wait).unwrap();
            state = next_state;
        }
    }

    pub fn release(&self, target_id: &str) {
        let mut state = self.state.lock().unwrap();
        if state.active.remove(target_id).is_some() {
            self.cv.notify_all();
        }
    }

    pub fn set_aggregate_rss(&self, bytes: u64) {
        self.aggregate_rss_bytes.store(bytes, Ordering::SeqCst);
        self.cv.notify_all();
    }

    pub fn set_aggregate_cpu(&self, ms: u64) {
        self.aggregate_cpu_ms.store(ms, Ordering::SeqCst);
        self.cv.notify_all();
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let state = self.state.lock().unwrap();
        serde_json::json!({
            "activeTotal": state.active.len(),
            "active": state.active,
            "maxWorkers": self.max_workers,
            "perTenant": self.per_tenant,
            "queued": state.queue.iter().map(|waiter| serde_json::json!({
                "tenant": waiter.tenant,
                "targetId": waiter.target_id,
            })).collect::<Vec<_>>(),
            "aggregateRssBytes": self.aggregate_rss_bytes.load(Ordering::SeqCst),
            "aggregateCpuMs": self.aggregate_cpu_ms.load(Ordering::SeqCst),
            "aggregateRssLimit": self.aggregate_rss_limit,
            "aggregateCpuLimitMs": self.aggregate_cpu_limit_ms,
        })
    }

    pub fn active_total(&self) -> usize {
        self.state.lock().unwrap().active.len()
    }
}
