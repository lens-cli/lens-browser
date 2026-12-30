import { EXIT, LensError } from './errors.js';
import { manifestSupports } from './manifest.js';
import { OperationRegistry } from './operations.js';

export class EngineFailure extends Error {
  constructor(failure, { phase = 'after_dispatch', message, details } = {}) {
    super(message ?? failure);
    this.name = 'EngineFailure';
    this.failure = failure;
    this.phase = phase === 'pre_dispatch' ? 'pre_dispatch' : 'after_dispatch';
    this.details = details;
  }
}

let taskSeq = 0;

export class RouteTask {
  constructor(router, { id, requires = [], identity = false, engine = 'auto', deadlineMs = 5000 } = {}) {
    this.router = router;
    this.id = id ?? `task-${++taskSeq}`;
    this.requires = [...new Set(requires)];
    this.identity = Boolean(identity);
    this.requestedEngine = engine ?? 'auto';
    this.deadlineMs = deadlineMs;
    this.pinnedEngine = null;
    this.hasState = false;
    this.mutated = false;
    this.dispatchedAny = false;
    this.tentativeEngine = null;
  }

  get pinned() {
    return this.pinnedEngine !== null;
  }
}

function roundMs(value) {
  return Math.round(value * 1000) / 1000;
}

export class Router {
  constructor({ registry, operations = new OperationRegistry(), preferences = [], onDecision = null } = {}) {
    if (!registry) throw new LensError('invalid_router', 'Router requires an engine registry.', EXIT.USAGE);
    this.registry = registry;
    this.operations = operations;
    this.preferences = preferences;
    this.onDecision = onDecision;
    this.decisions = [];
  }

  createTask(options = {}) {
    return new RouteTask(this, options);
  }

  #record(decision) {
    this.decisions.push(decision);
    if (this.onDecision) this.onDecision(decision);
  }

  #decision(task, operation, effect, engine, reason, dispatchState, outcome, durationMs, extra = {}) {
    return {
      taskId: task.id,
      operation,
      effect,
      engine,
      reason,
      dispatchState,
      outcome,
      durationMs: roundMs(durationMs),
      pinned: task.pinnedEngine !== null,
      timestamp: new Date().toISOString(),
      ...extra,
    };
  }

  #requirements(task, op) {
    const req = [...task.requires, ...op.requires];
    if (task.identity) req.push('profile.identity');
    return [...new Set(req)];
  }

  #orderedCandidates(required, attempted) {
    const rank = (name) => {
      const index = this.preferences.indexOf(name);
      return index === -1 ? Number.MAX_SAFE_INTEGER : index;
    };
    return this.registry
      .entries()
      .filter((entry) => !attempted.has(entry.name) && manifestSupports(entry.manifest, required))
      .sort((a, b) => {
        const delta = rank(a.name) - rank(b.name);
        if (delta !== 0) return delta;
        return a.name.localeCompare(b.name);
      });
  }

  #selectCandidate(task, op, required, { attempted, engineOverride }) {
    const requested = engineOverride ?? task.requestedEngine ?? 'auto';
    if (task.pinnedEngine) {
      if (requested !== 'auto' && requested !== task.pinnedEngine) {
        throw new LensError(
          'engine_affinity_violation',
          `Task is pinned to engine "${task.pinnedEngine}"; migration after state is blocked.`,
          EXIT.UNSUPPORTED,
          { pinnedEngine: task.pinnedEngine, requested },
        );
      }
      const entry = this.registry.get(task.pinnedEngine);
      const missing = required.filter((item) => !entry.manifest.operations.has(item));
      if (missing.length > 0) {
        throw new LensError(
          'unsupported_capability',
          `Engine "${task.pinnedEngine}" lacks required operations: ${missing.join(', ')}. Pages stay pinned after state; start a new task on an eligible engine.`,
          EXIT.UNSUPPORTED,
          { engine: task.pinnedEngine, missing, pinned: true },
        );
      }
      return { entry, reason: 'pinned_engine' };
    }
    if (requested !== 'auto') {
      if (attempted.has(requested)) return null;
      const entry = this.registry.get(requested);
      const missing = required.filter((item) => !entry.manifest.operations.has(item));
      if (missing.length > 0) {
        throw new LensError(
          'unsupported_capability',
          `Engine "${requested}" lacks required operations: ${missing.join(', ')}.`,
          EXIT.UNSUPPORTED,
          { engine: requested, missing },
        );
      }
      return { entry, reason: 'explicit_engine' };
    }
    const [entry] = this.#orderedCandidates(required, attempted);
    if (!entry) return null;
    let reason = 'capability_match';
    if (attempted.size > 0) reason = 'retry_other_engine';
    else if (task.tentativeEngine && task.tentativeEngine !== entry.name) reason = 'pre_dispatch_reselect';
    task.tentativeEngine = entry.name;
    return { entry, reason };
  }

  plan(task, opName, { engine } = {}) {
    const op = this.operations.get(opName);
    const required = this.#requirements(task, op);
    const attempted = new Set();
    try {
      const selection = this.#selectCandidate(task, op, required, { attempted, engineOverride: engine });
      if (!selection) {
        throw new LensError(
          'unsupported_capability',
          `No eligible engine for "${opName}" (requires: ${required.join(', ') || 'none'}).`,
          EXIT.UNSUPPORTED,
          { required },
        );
      }
      return { engine: selection.entry.name, reason: selection.reason, operation: opName, effect: op.effect, requires: required };
    } catch (err) {
      const engineName = err.details?.engine ?? task.pinnedEngine ?? null;
      const reason = err.code === 'engine_affinity_violation' ? 'affinity_violation' : 'no_eligible_engine';
      this.#record(this.#decision(task, opName, op.effect, engineName, reason, 'pre_dispatch', err.code, 0));
      throw err;
    }
  }

  async execute(task, opName, invoke, { engine, deadlineMs } = {}) {
    if (typeof invoke !== 'function') {
      throw new LensError('invalid_invocation', 'execute requires an invoke function.', EXIT.USAGE);
    }
    const op = this.operations.get(opName);
    const required = this.#requirements(task, op);
    const startAll = performance.now();
    const deadline = startAll + (deadlineMs ?? task.deadlineMs ?? 5000);
    const attempted = new Set();
    const attempts = [];
    let lastFailure = null;

    while (true) {
      if (performance.now() >= deadline && attempts.length > 0 && lastFailure) {
        throw this.#toLensError(lastFailure, opName, task, attempts, null);
      }

      let selection;
      try {
        selection = this.#selectCandidate(task, op, required, { attempted, engineOverride: engine });
      } catch (err) {
        this.#record(
          this.#decision(
            task,
            opName,
            op.effect,
            err.details?.engine ?? task.pinnedEngine ?? null,
            err.code === 'engine_affinity_violation' ? 'affinity_violation' : 'no_eligible_engine',
            'pre_dispatch',
            err.code,
            performance.now() - startAll,
          ),
        );
        throw err;
      }

      if (!selection) {
        const failure = lastFailure ?? { failure: 'unsupported_capability', phase: 'pre_dispatch', message: `No eligible engine for "${opName}".` };
        this.#record(
          this.#decision(
            task,
            opName,
            op.effect,
            [...attempted].pop() ?? null,
            'no_eligible_engine',
            failure.phase,
            failure.failure,
            performance.now() - startAll,
          ),
        );
        throw this.#toLensError(failure, opName, task, attempts, [...attempted].pop() ?? null);
      }

      const { entry, reason } = selection;
      const remaining = deadline - performance.now();
      if (remaining <= 0) {
        const err = new LensError('timeout', `Deadline exceeded before dispatching "${opName}".`, EXIT.TIMEOUT);
        this.#record(this.#decision(task, opName, op.effect, entry.name, reason, 'pre_dispatch', 'timeout', performance.now() - startAll));
        throw err;
      }

      attempted.add(entry.name);
      attempts.push(entry.name);
      const createsState = op.effect === 'navigate' || op.effect === 'mutate';
      task.dispatchedAny = true;
      if (createsState) {
        task.pinnedEngine = entry.name;
        task.hasState = true;
        task.mutated ||= op.effect === 'mutate';
      }

      let timer = null;
      try {
        const invokePromise = Promise.resolve().then(() =>
          invoke({
            engine: entry.name,
            operation: opName,
            effect: op.effect,
            timeoutMs: remaining,
            taskId: task.id,
            attempt: attempts.length,
          }),
        );
        invokePromise.catch(() => {});
        const timeoutPromise = new Promise((_, reject) => {
          timer = setTimeout(
            () => reject(new EngineFailure('timeout', { phase: 'after_dispatch', message: `Operation "${opName}" timed out on engine "${entry.name}".` })),
            Math.max(1, remaining),
          );
        });
        const result = await Promise.race([invokePromise, timeoutPromise]);
        clearTimeout(timer);
        this.#record(this.#decision(task, opName, op.effect, entry.name, reason, 'dispatched', 'ok', performance.now() - startAll));
        return result;
      } catch (err) {
        if (timer) clearTimeout(timer);
        const failure = this.#normalizeFailure(err);
        const durationMs = performance.now() - startAll;
        const auto = (engine ?? task.requestedEngine ?? 'auto') === 'auto';
        const action = this.#routeAction({
          effect: op.effect,
          failure,
          auto,
          remainingMs: deadline - performance.now(),
          pinnedNow: task.pinnedEngine !== null,
        });
        lastFailure = failure;
        if (action === 'unknown_outcome') {
          this.#record(
            this.#decision(task, opName, op.effect, entry.name, reason, failure.phase, 'unknown_outcome', durationMs, {
              failure: failure.failure,
              routeAction: 'unknown_outcome',
            }),
          );
          throw new LensError(
            'unknown_outcome',
            `Outcome unknown for ${op.effect} operation "${opName}" on engine "${entry.name}" after ${failure.failure}; not replaying on another engine.`,
            EXIT.TIMEOUT,
            { engine: entry.name, operation: opName, effect: op.effect, failure: failure.failure },
          );
        }
        if (action === 'try_next') {
          this.#record(
            this.#decision(task, opName, op.effect, entry.name, reason, failure.phase, failure.failure, durationMs, {
              routeAction: 'retried_other_engine',
            }),
          );
          continue;
        }
        this.#record(
          this.#decision(task, opName, op.effect, entry.name, reason, failure.phase, failure.failure, durationMs, {
            routeAction: 'failed',
          }),
        );
        throw this.#toLensError(failure, opName, task, attempts, entry.name);
      }
    }
  }

  #normalizeFailure(err) {
    if (err instanceof EngineFailure) {
      return { failure: err.failure, phase: err.phase, message: err.message };
    }
    if (err instanceof LensError) {
      return { failure: err.code, phase: 'after_dispatch', message: err.message };
    }
    return { failure: 'engine_error', phase: 'after_dispatch', message: err?.message ?? String(err) };
  }

  #routeAction({ effect, failure, auto, remainingMs, pinnedNow }) {
    const { failure: kind, phase } = failure;
    if (kind === 'cancelled') {
      return phase === 'after_dispatch' && (effect === 'navigate' || effect === 'mutate') ? 'unknown_outcome' : 'fail';
    }
    if (kind === 'unsupported_capability' || kind === 'render_required' || kind === 'identity_required') {
      return !pinnedNow && auto ? 'try_next' : 'fail';
    }
    if (kind === 'pre_dispatch_error' || (kind === 'timeout' && phase === 'pre_dispatch')) {
      return !pinnedNow && auto ? 'try_next' : 'fail';
    }
    if (phase === 'after_dispatch') {
      if (effect === 'observe') {
        return !pinnedNow && auto && remainingMs > 0 ? 'try_next' : 'fail';
      }
      return 'unknown_outcome';
    }
    return 'fail';
  }

  #toLensError(failure, opName, task, attempts, engine) {
    const details = { operation: opName, effect: task.mutated ? 'mutate' : undefined, engine, attempts, failure: failure.failure };
    const message = failure.message ?? `Operation "${opName}" failed (${failure.failure}).`;
    switch (failure.failure) {
      case 'timeout':
        return new LensError('timeout', message, EXIT.TIMEOUT, details);
      case 'unsupported_capability':
        return new LensError('unsupported_capability', message, EXIT.UNSUPPORTED, details);
      case 'render_required':
        return new LensError('render_required', message, EXIT.UNSUPPORTED, details);
      case 'identity_required':
        return new LensError('identity_required', message, EXIT.UNSUPPORTED, details);
      case 'cancelled':
        return new LensError('cancelled', message, EXIT.FAILURE, details);
      case 'pre_dispatch_error':
        return new LensError('pre_dispatch_error', message, EXIT.FAILURE, details);
      default:
        return new LensError('engine_error', message, EXIT.FAILURE, details);
    }
  }
}
