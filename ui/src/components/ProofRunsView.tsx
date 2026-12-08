import { useMemo, useState } from 'react';
import { Badge, gateActionTone, riskTone } from '../formatters';
import type { ProofRunSummary } from '../types';

interface ProofRunsViewProps {
  runs: ProofRunSummary[];
}

export function ProofRunsView({ runs }: ProofRunsViewProps) {
  const [statusFilter, setStatusFilter] = useState<'all' | 'pass' | 'regression'>('all');
  const [query, setQuery] = useState('');
  const [hoveredRunId, setHoveredRunId] = useState<string | null>(null);

  const passCount = runs.filter((r) => r.decision.checks_passed).length;
  const regCount = runs.length - passCount;

  const visibleRuns = useMemo(() => {
    const q = query.trim().toLowerCase();
    return runs.filter((run) => {
      if (statusFilter === 'pass' && !run.decision.checks_passed) return false;
      if (statusFilter === 'regression' && run.decision.checks_passed) return false;
      if (!q) return true;
      return (
        run.run_id.toLowerCase().includes(q) ||
        run.repo.toLowerCase().includes(q) ||
        run.candidate_commit.toLowerCase().includes(q) ||
        String(run.pr_number ?? '').includes(q)
      );
    });
  }, [runs, statusFilter, query]);

  const chartRuns = runs.slice(0, 12);
  const maxAbsDelta = Math.max(
    5,
    ...chartRuns.map((r) => Math.abs(r.tri_fork_p99_delta_ms ?? 0))
  );
  const svgW = 740;
  const svgH = 190;
  const padLeft = 56;
  const padRight = 22;
  const padTop = 22;
  const padBottom = 36;
  const plotW = svgW - padLeft - padRight;
  const plotH = svgH - padTop - padBottom;
  const zeroY = padTop + plotH / 2;
  const slotW = chartRuns.length > 0 ? plotW / chartRuns.length : plotW;
  const barW = Math.min(34, Math.max(10, slotW - 14));
  const hoveredRun = chartRuns.find((r) => r.run_id === hoveredRunId) ?? null;

  return (
    <section aria-label="Proof Runs and Replays">
      {/* Proof Verdict & p99 Delta Trend SVG Chart */}
      {runs.length > 0 && (
        <div className="panel-card" data-testid="proof-runs-trend-chart">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">TRI-FORK REPLAY TREND</span>
              <h3 className="panel-card-title">Proof Verdict &amp; p99 Latency Delta per Run</h3>
              <p className="panel-card-subtitle">
                Negative bars indicate faster p99 latency; positive bars above baseline highlight latency regressions
              </p>
            </div>
            <div className="meta-pills">
              <Badge label={`${passCount} PASS`} tone="ok" />
              <Badge label={`${regCount} REGRESSION`} tone={regCount > 0 ? 'err' : 'neutral'} />
            </div>
          </div>

          <div className="svg-chart-wrap chart-interactive-host">
            <svg
              viewBox={`0 0 ${svgW} ${svgH}`}
              className="precision-svg"
              role="img"
              aria-label="Tri-Fork p99 latency delta trend across proof runs"
              onMouseLeave={() => setHoveredRunId(null)}
            >
              <line x1={padLeft} y1={padTop} x2={svgW - padRight} y2={padTop} className="svg-grid-line" />
              <line x1={padLeft} y1={zeroY} x2={svgW - padRight} y2={zeroY} className="svg-axis-line" />
              <line x1={padLeft} y1={padTop + plotH} x2={svgW - padRight} y2={padTop + plotH} className="svg-grid-line" />

              <text x={padLeft - 8} y={padTop + 4} textAnchor="end" className="svg-axis-label tabular">
                {`+${maxAbsDelta.toFixed(0)}ms`}
              </text>
              <text x={padLeft - 8} y={zeroY + 4} textAnchor="end" className="svg-axis-label tabular">
                0ms
              </text>
              <text x={padLeft - 8} y={padTop + plotH + 4} textAnchor="end" className="svg-axis-label tabular">
                {`-${maxAbsDelta.toFixed(0)}ms`}
              </text>

              {chartRuns.map((run, idx) => {
                const cx = padLeft + idx * slotW + slotW / 2;
                const delta = run.tri_fork_p99_delta_ms;
                const hasDelta = delta !== undefined && delta !== null;
                const magH = hasDelta
                  ? Math.max(4, (Math.abs(delta) / maxAbsDelta) * (plotH / 2))
                  : 4;
                const y = hasDelta && delta > 0 ? zeroY - magH : zeroY;
                const barCls = !run.decision.checks_passed
                  ? 'svg-bar-regressed'
                  : hasDelta && delta <= 0
                    ? 'svg-bar-ok'
                    : 'svg-bar-candidate';
                const isHovered = hoveredRunId === run.run_id;

                return (
                  <g
                    key={run.run_id}
                    className="svg-interactive-group"
                    tabIndex={0}
                    role="button"
                    aria-label={`${run.run_id}: ${hasDelta ? `${delta >= 0 ? '+' : ''}${delta.toFixed(1)}ms` : 'no p99 delta'}`}
                    onMouseEnter={() => setHoveredRunId(run.run_id)}
                    onFocus={() => setHoveredRunId(run.run_id)}
                  >
                    <rect
                      x={cx - slotW / 2 + 2}
                      y={padTop - 4}
                      width={slotW - 4}
                      height={plotH + 30}
                      rx={6}
                      className={isHovered ? 'svg-hover-band svg-hover-band-active' : 'svg-hover-band'}
                    />
                    <rect
                      x={cx - barW / 2}
                      y={hasDelta ? y : zeroY - 2}
                      width={barW}
                      height={hasDelta ? magH : 4}
                      rx={3}
                      className={hasDelta ? barCls : 'svg-bar-baseline'}
                    >
                      <title>
                        {`${run.run_id}: ${hasDelta ? `${delta >= 0 ? '+' : ''}${delta.toFixed(1)}ms` : '—'}`}
                      </title>
                    </rect>
                    <text
                      x={cx}
                      y={svgH - 10}
                      textAnchor="middle"
                      className="svg-axis-label tabular"
                    >
                      {run.pr_number ? `#${run.pr_number}` : run.run_id.slice(0, 7)}
                    </text>
                  </g>
                );
              })}
            </svg>

            {hoveredRun && (
              <div className="chart-tooltip-bar mono tabular">
                <span className="chart-tooltip-title">{hoveredRun.run_id}</span>
                <span>{`${hoveredRun.repo}${hoveredRun.pr_number ? `#${hoveredRun.pr_number}` : ''}`}</span>
                <span>
                  {hoveredRun.tri_fork_p99_delta_ms != null
                    ? `p99 ${hoveredRun.tri_fork_p99_delta_ms >= 0 ? '+' : ''}${hoveredRun.tri_fork_p99_delta_ms.toFixed(1)}ms`
                    : 'p99 —'}
                </span>
                <span>
                  {hoveredRun.browser_diff_pixels != null
                    ? `${hoveredRun.browser_diff_pixels} px diff`
                    : 'Browser: Not run'}
                </span>
              </div>
            )}
          </div>
        </div>
      )}

      <div className="section-header">
        <h2 className="section-title">Tri-Fork Replay &amp; Deterministic Browser Proof Runs</h2>
      </div>

      {runs.length > 0 && (
        <div className="explorer-toolbar" data-testid="proof-runs-filter-bar">
          <div className="filter-pills" role="group" aria-label="Filter proof runs by verdict">
            <button
              type="button"
              className={`filter-pill ${statusFilter === 'all' ? 'filter-pill-active' : ''}`}
              aria-pressed={statusFilter === 'all'}
              onClick={() => setStatusFilter('all')}
            >
              <span>All</span>
              <span className="pill-count mono tabular">{runs.length}</span>
            </button>
            <button
              type="button"
              className={`filter-pill ${statusFilter === 'pass' ? 'filter-pill-active' : ''}`}
              aria-pressed={statusFilter === 'pass'}
              onClick={() => setStatusFilter('pass')}
            >
              <span>Pass</span>
              <span className="pill-count mono tabular">{passCount}</span>
            </button>
            <button
              type="button"
              className={`filter-pill ${statusFilter === 'regression' ? 'filter-pill-active' : ''}`}
              aria-pressed={statusFilter === 'regression'}
              onClick={() => setStatusFilter('regression')}
            >
              <span>Regression</span>
              <span className="pill-count mono tabular">{regCount}</span>
            </button>
          </div>
          <input
            type="search"
            className="explorer-search"
            aria-label="Search proof runs"
            placeholder="Search run ID, repo, PR, or commit..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
      )}

      <div className="table-wrap">
        {runs.length === 0 ? (
          <div className="empty">No recorded PR proof runs.</div>
        ) : visibleRuns.length === 0 ? (
          <div className="empty">No proof runs match the current filter.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Run ID &amp; Time</th>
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
              {visibleRuns.map((run) => {
                const repoPr = run.pr_number ? `${run.repo}#${run.pr_number}` : run.repo;
                const triStatus = run.decision.checks_passed ? 'PASS' : 'REGRESSION';
                const hasP99 =
                  run.tri_fork_p99_delta_ms !== undefined && run.tri_fork_p99_delta_ms !== null;
                const p99Delta = hasP99
                  ? `${run.tri_fork_p99_delta_ms! >= 0 ? '+' : ''}${run.tri_fork_p99_delta_ms!.toFixed(1)}ms`
                  : '—';
                const hasPxDiff =
                  run.browser_diff_pixels !== undefined && run.browser_diff_pixels !== null;
                const pxDiff = hasPxDiff ? `${run.browser_diff_pixels} px` : 'Not run';

                return (
                  <tr key={run.run_id}>
                    <td className="mono">
                      <div>{run.run_id}</div>
                      <div className="muted-text tabular" style={{ fontSize: '0.72rem' }}>
                        {run.created_at_utc}
                      </div>
                    </td>
                    <td className="mono">{repoPr}</td>
                    <td className="mono">{run.candidate_commit.slice(0, 12)}</td>
                    <td>
                      <div className="meta-pills">
                        <Badge
                          label={triStatus}
                          tone={run.decision.checks_passed ? 'ok' : 'err'}
                        />
                        <span className="mono tabular">{p99Delta}</span>
                      </div>
                    </td>
                    <td className="mono tabular">{pxDiff}</td>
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
                      <div>{run.decision.reasons.join('; ') || '—'}</div>
                      <div className="mono muted-text">{run.receipt_id ?? 'no-receipt'}</div>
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
