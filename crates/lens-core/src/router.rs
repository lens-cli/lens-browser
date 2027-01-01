use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engine_registry::EngineRegistry;
use crate::error::{EXIT_FAILURE, EXIT_TIMEOUT, EXIT_UNSUPPORTED, LensError};
use crate::fs_utils::now_rfc3339;
use crate::operations::{Effect, Operation, OperationRegistry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailurePhase {
    PreDispatch,
    AfterDispatch,
}

#[derive(Debug, Clone)]
pub struct EngineFailure {
    pub failure: String,
    pub phase: FailurePhase,
    pub message: Option<String>,
}

impl EngineFailure {
    pub fn new(failure: impl Into<String>, phase: FailurePhase) -> Self {
        Self {
            failure: failure.into(),
            phase,
            message: None,
        }
    }

    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

#[derive(Debug, Clone)]
pub struct Invocation {
    pub engine: String,
    pub operation: String,
    pub effect: Effect,
    pub timeout_ms: u64,
    pub task_id: String,
    pub attempt: usize,
}

#[derive(Debug, Clone, Default)]
pub struct TaskOptions {
    pub id: Option<String>,
    pub requires: Vec<String>,
    pub identity: bool,
    pub engine: Option<String>,
    pub deadline_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RouteTask {
    pub id: String,
    pub requires: Vec<String>,
    pub identity: bool,
    pub requested_engine: String,
    pub deadline_ms: u64,
    pub pinned_engine: Option<String>,
    pub has_state: bool,
    pub mutated: bool,
    pub dispatched_any: bool,
    pub tentative_engine: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ExecuteOptions {
    pub engine: Option<String>,
    pub deadline_ms: Option<u64>,
}

#[derive(Debug, Clone)]
struct Selection {
    engine: String,
    reason: String,
}

enum RouteAction {
    UnknownOutcome,
    TryNext,
    Fail,
}

pub struct Router {
    pub registry: EngineRegistry,
    pub operations: OperationRegistry,
    pub preferences: Vec<String>,
    pub decisions: Vec<Value>,
    task_seq: u64,
}

impl Router {
    pub fn new(
        registry: EngineRegistry,
        operations: OperationRegistry,
        preferences: Vec<String>,
    ) -> Self {
        Self {
            registry,
            operations,
            preferences,
            decisions: Vec::new(),
            task_seq: 0,
        }
    }

    pub fn hit_rate_report(&self) -> Value {
        use std::collections::{BTreeMap, BTreeSet};
        let mut tasks: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        let mut reasons: BTreeMap<String, u64> = BTreeMap::new();
        let mut outcomes: BTreeMap<String, u64> = BTreeMap::new();
        for decision in &self.decisions {
            let task_id = decision.get("taskId").and_then(Value::as_str).unwrap_or("").to_string();
            tasks.entry(task_id).or_default().push(decision);
            if let Some(reason) = decision.get("reason").and_then(Value::as_str) {
                *reasons.entry(reason.to_string()).or_insert(0) += 1;
            }
            if let Some(outcome) = decision.get("outcome").and_then(Value::as_str) {
                *outcomes.entry(outcome.to_string()).or_insert(0) += 1;
            }
        }
        let mut routed = 0u64;
        let mut pre_dispatch_reselected = 0u64;
        let mut pinned_failures = 0u64;
        let mut unknown_outcomes = 0u64;
        let mut routed_tasks: BTreeSet<String> = BTreeSet::new();
        let mut reselected_tasks: BTreeSet<String> = BTreeSet::new();
        let mut pinned_tasks: BTreeSet<String> = BTreeSet::new();
        let mut unknown_tasks: BTreeSet<String> = BTreeSet::new();
        for (task_id, decisions) in &tasks {
            for decision in decisions {
                let outcome = decision.get("outcome").and_then(Value::as_str).unwrap_or("");
                let reason = decision.get("reason").and_then(Value::as_str).unwrap_or("");
                let action = decision.get("routeAction").and_then(Value::as_str).unwrap_or("");
                if outcome == "ok" {
                    routed_tasks.insert(task_id.clone());
                }
                if reason == "pre_dispatch_reselect" || action == "retried_other_engine" {
                    reselected_tasks.insert(task_id.clone());
                }
                if outcome == "unknown_outcome" {
                    unknown_tasks.insert(task_id.clone());
                }
                let pinned = decision.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                if pinned && !matches!(outcome, "ok" | "unknown_outcome") {
                    pinned_tasks.insert(task_id.clone());
                }
            }
        }
        routed = routed_tasks.len() as u64;
        pre_dispatch_reselected = reselected_tasks.len() as u64;
        pinned_failures = pinned_tasks.len() as u64;
        unknown_outcomes = unknown_tasks.len() as u64;
        json!({
            "totalTasks": tasks.len(),
            "routed": routed,
            "preDispatchReselected": pre_dispatch_reselected,
            "pinnedFailures": pinned_failures,
            "unknownOutcomes": unknown_outcomes,
            "reasons": reasons,
            "outcomes": outcomes,
        })
    }

    pub fn create_task(&mut self, options: TaskOptions) -> RouteTask {
        self.task_seq += 1;
        RouteTask {
            id: options.id.unwrap_or_else(|| format!("task-{}", self.task_seq)),
            requires: dedupe(options.requires),
            identity: options.identity,
            requested_engine: options.engine.unwrap_or_else(|| "auto".to_string()),
            deadline_ms: options.deadline_ms.unwrap_or(5000),
            pinned_engine: None,
            has_state: false,
            mutated: false,
            dispatched_any: false,
            tentative_engine: None,
        }
    }

    fn record(
        &mut self,
        task: &RouteTask,
        operation: &str,
        effect: Effect,
        engine: Option<&str>,
        reason: &str,
        dispatch_state: &str,
        outcome: &str,
        duration_ms: f64,
        extra: Value,
    ) {
        let mut decision = json!({
            "taskId": task.id,
            "operation": operation,
            "effect": effect.as_str(),
            "engine": engine,
            "reason": reason,
            "dispatchState": dispatch_state,
            "outcome": outcome,
            "durationMs": (duration_ms * 1000.0).round() / 1000.0,
            "pinned": task.pinned_engine.is_some(),
            "timestamp": now_rfc3339(),
        });
        if let (Some(target), Some(extra_map)) = (decision.as_object_mut(), extra.as_object()) {
            for (key, value) in extra_map {
                target.insert(key.clone(), value.clone());
            }
        }
        self.decisions.push(decision);
    }

    fn requirements(task: &RouteTask, op: &Operation) -> Vec<String> {
        let mut values = task.requires.clone();
        values.extend(op.requires.clone());
        if task.identity {
            values.push("profile.identity".to_string());
        }
        dedupe(values)
    }

    fn ordered_candidates(&self, required: &[String], attempted: &[String]) -> Vec<String> {
        let rank = |name: &str| -> usize {
            self.preferences
                .iter()
                .position(|item| item == name)
                .unwrap_or(usize::MAX)
        };
        let mut names: Vec<String> = self
            .registry
            .entries()
            .iter()
            .filter(|entry| {
                !attempted.iter().any(|item| item == &entry.name)
                    && entry.manifest.supports(required)
            })
            .map(|entry| entry.name.clone())
            .collect();
        names.sort_by(|a, b| {
            let delta = rank(a).cmp(&rank(b));
            if delta != std::cmp::Ordering::Equal {
                delta
            } else {
                a.cmp(b)
            }
        });
        names
    }

    fn select_candidate(
        &mut self,
        task: &mut RouteTask,
        required: &[String],
        attempted: &[String],
        engine_override: Option<&str>,
    ) -> Result<Option<Selection>, LensError> {
        let requested = engine_override.unwrap_or(task.requested_engine.as_str());
        if let Some(pinned) = task.pinned_engine.clone() {
            if requested != "auto" && requested != pinned {
                return Err(LensError::new(
                    "engine_affinity_violation",
                    format!("Task is pinned to engine \"{pinned}\"; migration after state is blocked."),
                    EXIT_UNSUPPORTED,
                )
                .with_details(json!({ "pinnedEngine": pinned, "requested": requested })));
            }
            let entry = self.registry.get(&pinned)?;
            let missing: Vec<String> = required
                .iter()
                .filter(|item| !entry.manifest.operations.contains(*item))
                .cloned()
                .collect();
            if !missing.is_empty() {
                return Err(LensError::new(
                    "unsupported_capability",
                    format!(
                        "Engine \"{pinned}\" lacks required operations: {}. Pages stay pinned after state; start a new task on an eligible engine.",
                        missing.join(", ")
                    ),
                    EXIT_UNSUPPORTED,
                )
                .with_details(json!({ "engine": pinned, "missing": missing, "pinned": true })));
            }
            return Ok(Some(Selection {
                engine: pinned,
                reason: "pinned_engine".to_string(),
            }));
        }
        if requested != "auto" {
            if attempted.iter().any(|item| item == requested) {
                return Ok(None);
            }
            let entry = self.registry.get(requested)?;
            let missing: Vec<String> = required
                .iter()
                .filter(|item| !entry.manifest.operations.contains(*item))
                .cloned()
                .collect();
            if !missing.is_empty() {
                return Err(LensError::new(
                    "unsupported_capability",
                    format!(
                        "Engine \"{requested}\" lacks required operations: {}.",
                        missing.join(", ")
                    ),
                    EXIT_UNSUPPORTED,
                )
                .with_details(json!({ "engine": requested, "missing": missing })));
            }
            return Ok(Some(Selection {
                engine: requested.to_string(),
                reason: "explicit_engine".to_string(),
            }));
        }
        let candidates = self.ordered_candidates(required, attempted);
        let Some(name) = candidates.first().cloned() else {
            return Ok(None);
        };
        let mut reason = "capability_match".to_string();
        if !attempted.is_empty() {
            reason = "retry_other_engine".to_string();
        } else if let Some(previous) = &task.tentative_engine {
            if previous != &name {
                reason = "pre_dispatch_reselect".to_string();
            }
        }
        task.tentative_engine = Some(name.clone());
        Ok(Some(Selection {
            engine: name,
            reason,
        }))
    }

    pub fn plan(
        &mut self,
        task: &mut RouteTask,
        op_name: &str,
        engine_override: Option<&str>,
    ) -> Result<Value, LensError> {
        let op = self.operations.get(op_name);
        let required = Self::requirements(task, &op);
        let attempted = Vec::new();
        match self.select_candidate(task, &required, &attempted, engine_override) {
            Ok(Some(selection)) => Ok(json!({
                "engine": selection.engine,
                "reason": selection.reason,
                "operation": op_name,
                "effect": op.effect.as_str(),
                "requires": required,
            })),
            Ok(None) => {
                let err = LensError::new(
                    "unsupported_capability",
                    format!("No eligible engine for \"{op_name}\" (requires: {}).", required.join(", ")),
                    EXIT_UNSUPPORTED,
                );
                self.record(
                    task,
                    op_name,
                    op.effect,
                    task.pinned_engine.as_deref(),
                    "no_eligible_engine",
                    "pre_dispatch",
                    &err.code,
                    0.0,
                    json!({}),
                );
                Err(err)
            }
            Err(err) => {
                let engine = err
                    .details
                    .as_ref()
                    .and_then(|value| value.get("engine"))
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
                    .or_else(|| task.pinned_engine.clone());
                let reason = if err.code == "engine_affinity_violation" {
                    "affinity_violation"
                } else {
                    "no_eligible_engine"
                };
                self.record(
                    task,
                    op_name,
                    op.effect,
                    engine.as_deref(),
                    reason,
                    "pre_dispatch",
                    &err.code,
                    0.0,
                    json!({}),
                );
                Err(err)
            }
        }
    }

    pub fn execute<T, F>(
        &mut self,
        task: &mut RouteTask,
        op_name: &str,
        mut invoke: F,
        options: ExecuteOptions,
    ) -> Result<T, LensError>
    where
        F: FnMut(&Invocation) -> Result<T, EngineFailure>,
    {
        let op = self.operations.get(op_name);
        let required = Self::requirements(task, &op);
        let start_all = Instant::now();
        let deadline_ms = options.deadline_ms.unwrap_or(task.deadline_ms);
        let deadline = Duration::from_millis(deadline_ms);
        let mut attempted: Vec<String> = Vec::new();
        let mut attempts: Vec<String> = Vec::new();
        let mut last_failure: Option<EngineFailure> = None;

        loop {
            if start_all.elapsed() >= deadline
                && !attempts.is_empty()
                && let Some(failure) = last_failure.clone()
            {
                let engine = attempts.last().cloned();
                return Err(self.to_lens_error(&failure, op_name, task, &attempts, engine.as_deref()));
            }

            let selection_result = self.select_candidate(
                task,
                &required,
                &attempted,
                options.engine.as_deref(),
            );
            let selection = match selection_result {
                Ok(Some(selection)) => selection,
                Ok(None) => {
                    let failure = last_failure.clone().unwrap_or_else(|| {
                        EngineFailure::new("unsupported_capability", FailurePhase::PreDispatch)
                            .with_message(format!("No eligible engine for \"{op_name}\"."))
                    });
                    let engine = attempted.last().cloned();
                    self.record(
                        task,
                        op_name,
                        op.effect,
                        engine.as_deref(),
                        "no_eligible_engine",
                        phase_str(failure.phase),
                        &failure.failure,
                        start_all.elapsed().as_secs_f64() * 1000.0,
                        json!({}),
                    );
                    return Err(self.to_lens_error(&failure, op_name, task, &attempts, engine.as_deref()));
                }
                Err(err) => {
                    let engine = err
                        .details
                        .as_ref()
                        .and_then(|value| value.get("engine"))
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                        .or_else(|| task.pinned_engine.clone());
                    let reason = if err.code == "engine_affinity_violation" {
                        "affinity_violation"
                    } else {
                        "no_eligible_engine"
                    };
                    self.record(
                        task,
                        op_name,
                        op.effect,
                        engine.as_deref(),
                        reason,
                        "pre_dispatch",
                        &err.code,
                        start_all.elapsed().as_secs_f64() * 1000.0,
                        json!({}),
                    );
                    return Err(err);
                }
            };

            let remaining = deadline.saturating_sub(start_all.elapsed());
            if remaining.is_zero() {
                self.record(
                    task,
                    op_name,
                    op.effect,
                    Some(&selection.engine),
                    &selection.reason,
                    "pre_dispatch",
                    "timeout",
                    start_all.elapsed().as_secs_f64() * 1000.0,
                    json!({}),
                );
                return Err(LensError::new(
                    "timeout",
                    format!("Deadline exceeded before dispatching \"{op_name}\"."),
                    EXIT_TIMEOUT,
                ));
            }

            attempted.push(selection.engine.clone());
            attempts.push(selection.engine.clone());
            let creates_state = matches!(op.effect, Effect::Navigate | Effect::Mutate);
            task.dispatched_any = true;
            if creates_state {
                task.pinned_engine = Some(selection.engine.clone());
                task.has_state = true;
                if op.effect == Effect::Mutate {
                    task.mutated = true;
                }
            }

            let invocation = Invocation {
                engine: selection.engine.clone(),
                operation: op_name.to_string(),
                effect: op.effect,
                timeout_ms: remaining.as_millis() as u64,
                task_id: task.id.clone(),
                attempt: attempts.len(),
            };

            match invoke(&invocation) {
                Ok(result) => {
                    self.record(
                        task,
                        op_name,
                        op.effect,
                        Some(&selection.engine),
                        &selection.reason,
                        "dispatched",
                        "ok",
                        start_all.elapsed().as_secs_f64() * 1000.0,
                        json!({}),
                    );
                    return Ok(result);
                }
                Err(failure) => {
                    let duration_ms = start_all.elapsed().as_secs_f64() * 1000.0;
                    let auto = options
                        .engine
                        .as_deref()
                        .unwrap_or(task.requested_engine.as_str())
                        == "auto";
                    let remaining_ms = deadline.saturating_sub(start_all.elapsed()).as_millis() as u64;
                    let action = route_action(
                        op.effect,
                        &failure,
                        auto,
                        remaining_ms,
                        task.pinned_engine.is_some(),
                    );
                    last_failure = Some(failure.clone());
                    match action {
                        RouteAction::UnknownOutcome => {
                            self.record(
                                task,
                                op_name,
                                op.effect,
                                Some(&selection.engine),
                                &selection.reason,
                                phase_str(failure.phase),
                                "unknown_outcome",
                                duration_ms,
                                json!({ "failure": failure.failure, "routeAction": "unknown_outcome" }),
                            );
                            return Err(LensError::new(
                                "unknown_outcome",
                                format!(
                                    "Outcome unknown for {} operation \"{op_name}\" on engine \"{}\" after {}; not replaying on another engine.",
                                    op.effect.as_str(),
                                    selection.engine,
                                    failure.failure
                                ),
                                EXIT_TIMEOUT,
                            )
                            .with_details(json!({
                                "engine": selection.engine,
                                "operation": op_name,
                                "effect": op.effect.as_str(),
                                "failure": failure.failure,
                            })));
                        }
                        RouteAction::TryNext => {
                            self.record(
                                task,
                                op_name,
                                op.effect,
                                Some(&selection.engine),
                                &selection.reason,
                                phase_str(failure.phase),
                                &failure.failure,
                                duration_ms,
                                json!({ "routeAction": "retried_other_engine" }),
                            );
                            continue;
                        }
                        RouteAction::Fail => {
                            self.record(
                                task,
                                op_name,
                                op.effect,
                                Some(&selection.engine),
                                &selection.reason,
                                phase_str(failure.phase),
                                &failure.failure,
                                duration_ms,
                                json!({ "routeAction": "failed" }),
                            );
                            return Err(self.to_lens_error(
                                &failure,
                                op_name,
                                task,
                                &attempts,
                                Some(&selection.engine),
                            ));
                        }
                    }
                }
            }
        }
    }

    fn to_lens_error(
        &self,
        failure: &EngineFailure,
        op_name: &str,
        task: &RouteTask,
        attempts: &[String],
        engine: Option<&str>,
    ) -> LensError {
        let message = failure.message.clone().unwrap_or_else(|| {
            format!("Operation \"{op_name}\" failed ({}).", failure.failure)
        });
        let details = json!({
            "operation": op_name,
            "engine": engine,
            "attempts": attempts,
            "failure": failure.failure,
            "dispatchedAny": task.dispatched_any,
        });
        match failure.failure.as_str() {
            "timeout" => LensError::new("timeout", message, EXIT_TIMEOUT),
            "unsupported_capability" => LensError::new("unsupported_capability", message, EXIT_UNSUPPORTED),
            "render_required" => LensError::new("render_required", message, EXIT_UNSUPPORTED),
            "identity_required" => LensError::new("identity_required", message, EXIT_UNSUPPORTED),
            "cancelled" => LensError::new("cancelled", message, EXIT_FAILURE),
            "pre_dispatch_error" => LensError::new("pre_dispatch_error", message, EXIT_FAILURE),
            _ => LensError::new("engine_error", message, EXIT_FAILURE),
        }
        .with_details(details)
    }
}

fn dedupe(values: Vec<String>) -> Vec<String> {
    let mut result = Vec::new();
    for value in values {
        if !result.contains(&value) {
            result.push(value);
        }
    }
    result
}

fn phase_str(phase: FailurePhase) -> &'static str {
    match phase {
        FailurePhase::PreDispatch => "pre_dispatch",
        FailurePhase::AfterDispatch => "dispatched",
    }
}

fn route_action(
    effect: Effect,
    failure: &EngineFailure,
    auto: bool,
    remaining_ms: u64,
    pinned_now: bool,
) -> RouteAction {
    let kind = failure.failure.as_str();
    if kind == "cancelled" {
        return if failure.phase == FailurePhase::AfterDispatch
            && matches!(effect, Effect::Navigate | Effect::Mutate)
        {
            RouteAction::UnknownOutcome
        } else {
            RouteAction::Fail
        };
    }
    if matches!(kind, "unsupported_capability" | "render_required" | "identity_required") {
        return if !pinned_now && auto {
            RouteAction::TryNext
        } else {
            RouteAction::Fail
        };
    }
    if kind == "pre_dispatch_error"
        || (kind == "timeout" && failure.phase == FailurePhase::PreDispatch)
    {
        return if !pinned_now && auto {
            RouteAction::TryNext
        } else {
            RouteAction::Fail
        };
    }
    if failure.phase == FailurePhase::AfterDispatch {
        if effect == Effect::Observe {
            return if !pinned_now && auto && remaining_ms > 0 {
                RouteAction::TryNext
            } else {
                RouteAction::Fail
            };
        }
        return RouteAction::UnknownOutcome;
    }
    RouteAction::Fail
}
