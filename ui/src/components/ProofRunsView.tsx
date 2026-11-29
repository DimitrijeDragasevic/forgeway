import { Badge, gateActionTone, riskTone } from '../formatters';
import type { ProofRunSummary } from '../types';

interface ProofRunsViewProps {
  runs: ProofRunSummary[];
}

export function ProofRunsView({ runs }: ProofRunsViewProps) {
  return (
    <section aria-label="Proof Runs and Replays">
      <div className="section-header">
        <h2 className="section-title">Tri-Fork Replay &amp; Deterministic Browser Proof Runs</h2>
      </div>
      <div className="table-wrap">
        {runs.length === 0 ? (
          <div className="empty">No recorded PR proof runs.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Run ID</th>
                <th>Repo / PR</th>
                <th>Candidate Commit</th>
                <th>Tri-Fork &amp; p99 Delta</th>
                <th>Browser Pixel Diff</th>
                <th>Risk</th>
                <th>Gate Action</th>
                <th>Reasons &amp; Receipt</th>
              </tr>
            </thead>
            <tbody>
              {runs.map((run) => {
                const repoPr = run.pr_number ? `${run.repo}#${run.pr_number}` : run.repo;
                const triStatus = run.decision.checks_passed ? 'PASS' : 'REGRESSION';
                const p99Delta =
                  run.tri_fork_p99_delta_ms !== undefined && run.tri_fork_p99_delta_ms !== null
                    ? `${run.tri_fork_p99_delta_ms >= 0 ? '+' : ''}${run.tri_fork_p99_delta_ms.toFixed(1)}ms`
                    : '0.0ms';
                const pxDiff =
                  run.browser_diff_pixels !== undefined && run.browser_diff_pixels !== null
                    ? `${run.browser_diff_pixels} px`
                    : run.decision.checks_passed
                      ? '0 px (deterministic)'
                      : 'flagged';
                return (
                  <tr key={run.run_id}>
                    <td className="mono">{run.run_id}</td>
                    <td className="mono">{repoPr}</td>
                    <td className="mono">{run.candidate_commit.slice(0, 12)}</td>
                    <td>
                      <div className="meta-pills">
                        <Badge
                          label={triStatus}
                          tone={run.decision.checks_passed ? 'ok' : 'err'}
                        />
                        <span className="mono">{p99Delta}</span>
                      </div>
                    </td>
                    <td className="mono">{pxDiff}</td>
                    <td>
                      <Badge
                        label={run.decision.computed_risk.toUpperCase()}
                        tone={riskTone(run.decision.computed_risk)}
                      />
                    </td>
                    <td>
                      <Badge
                        label={run.decision.action}
                        tone={gateActionTone(run.decision.action)}
                      />
                    </td>
                    <td>
                      <div>{run.decision.reasons.join('; ') || '-'}</div>
                      <div className="mono">{run.receipt_id ?? 'no-receipt'}</div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
