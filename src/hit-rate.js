export function summarizeRouting(decisions = []) {
  const summary = {
    total: decisions.length,
    routed: 0,
    preDispatchReselected: 0,
    pinnedFailure: 0,
    unknownOutcome: 0,
    failed: 0,
    byReason: {},
    byEngine: {},
    byOutcome: {},
  };
  for (const decision of decisions) {
    const reason = decision.reason ?? 'unknown';
    const engine = decision.engine ?? 'none';
    const outcome = decision.outcome ?? 'unknown';
    summary.byReason[reason] = (summary.byReason[reason] ?? 0) + 1;
    summary.byEngine[engine] = (summary.byEngine[engine] ?? 0) + 1;
    summary.byOutcome[outcome] = (summary.byOutcome[outcome] ?? 0) + 1;
    if (outcome === 'ok') {
      summary.routed += 1;
    } else {
      summary.failed += 1;
      if (outcome === 'unknown_outcome') summary.unknownOutcome += 1;
      else if (decision.pinned) summary.pinnedFailure += 1;
    }
    if (reason === 'pre_dispatch_reselect') summary.preDispatchReselected += 1;
  }
  return summary;
}
