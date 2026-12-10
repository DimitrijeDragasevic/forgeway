import { Fragment, useEffect, useMemo, useState } from 'react';
import { Badge, gateActionTone, riskTone } from '../formatters';
import {
  findMatchingForkForRun,
  findMatchingProfileForRun,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildRunsGraphLineage } from '../prLineage';
import type {
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
} from '../types';
import { GraphContextStrip } from './GraphContextStrip';
import { ProtossRelicDeck } from './ProtossRelicDeck';

interface ProofRunsViewProps {
  runs: ProofRunSummary[];
  activeForks?: ForkHandle[];
  profiles?: FeatureComparisonProfile[];
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'runs' }> | null;
}

export function ProofRunsView({
  runs,
  activeForks = [],
  profiles = [],
  awsLive,
  awsEmulator,
  navigator,
  intent,
}: ProofRunsViewProps) {
  const [statusFilter, setStatusFilter] = useState<'all' | 'pass' | 'regression'>('all');
  const [query, setQuery] = useState('');
  const [prFilter, setPrFilter] = useState<number | null>(null);
  const [repoFilter, setRepoFilter] = useState<string | null>(null);
  const [showAllChartRuns, setShowAllChartRuns] = useState(false);
  const [hoveredRunId, setHoveredRunId] = useState<string | null>(null);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [expandedRuns, setExpandedRuns] = useState<Record<string, boolean>>({});
  const [missingRunNotice, setMissingRunNotice] = useState<string | null>(null);

  useEffect(() => {
    if (!intent) return;
    if (intent.statusFilter !== undefined) {
      setStatusFilter(intent.statusFilter);
    } else if (intent.focusRunId) {
      setStatusFilter('all');
    }
    if (intent.searchQuery !== undefined) {
      setQuery(intent.searchQuery);
    }
    setPrFilter(intent.prNumber ?? null);
    setRepoFilter(intent.repo ?? null);

    if (intent.focusRunId) {
      const target = runs.find((r) => r.run_id === intent.focusRunId);
      if (target) {
        setMissingRunNotice(null);
        setSelectedRunId(intent.focusRunId);
        setExpandedRuns((prev) => ({ ...prev, [intent.focusRunId!]: true }));
        scrollToElementId(`proof-run-row-${intent.focusRunId}`);
      } else {
        setMissingRunNotice(`Proof run "${intent.focusRunId}" is not in recent runs.`);
      }
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, runs, navigator]);

  const passCount = runs.filter((r) => r.decision.checks_passed).length;
  const regCount = runs.length - passCount;

  const visibleRuns = useMemo(() => {
    const q = query.trim().toLowerCase();
    return runs.filter((run) => {
      if (statusFilter === 'pass' && !run.decision.checks_passed) return false;
      if (statusFilter === 'regression' && run.decision.checks_passed) return false;
      if (prFilter !== null && run.pr_number !== prFilter) return false;
      if (repoFilter && run.repo.toLowerCase() !== repoFilter.toLowerCase()) return false;
      if (!q) return true;
      return (
        run.run_id.toLowerCase().includes(q) ||
        run.repo.toLowerCase().includes(q) ||
        run.candidate_commit.toLowerCase().includes(q) ||
        String(run.pr_number ?? '').includes(q)
      );
    });
  }, [runs, statusFilter, query, prFilter, repoFilter]);

  const chartRuns = showAllChartRuns ? runs : runs.slice(0, 12);
  const hiddenChartRunsCount = Math.max(0, runs.length - chartRuns.length);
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
  const barW = Math.min(34, Math.max(8, slotW - 14));
  const hoveredRun = chartRuns.find((r) => r.run_id === hoveredRunId) ?? null;
  const focusedRun = useMemo(
    () => hoveredRun ?? runs.find((r) => r.run_id === selectedRunId) ?? null,
    [hoveredRun, runs, selectedRunId]
  );
  const runsLineage = useMemo(
    () =>
      buildRunsGraphLineage(
        runs,
        focusedRun,
        activeForks,
        profiles,
        awsLive,
        awsEmulator
      ),
    [runs, focusedRun, activeForks, profiles, awsLive, awsEmulator]
  );

  const focusRun = (runId: string) => {
    const isVisible = visibleRuns.some((r) => r.run_id === runId);
    if (!isVisible) {
      setStatusFilter('all');
      setQuery('');
      setPrFilter(null);
      setRepoFilter(null);
    }
    setSelectedRunId(runId);
    setExpandedRuns((prev) => ({ ...prev, [runId]: true }));
    scrollToElementId(`proof-run-row-${runId}`);
  };

  return (
    <section aria-label="Proof Runs and Replays">
      <ProtossRelicDeck
        archetype="runs"
        imageSrc="/holo/protoss-replay-conduit.jpg"
        eyebrow="2 · REPLAY · DETERMINISTIC TRAFFIC PROOF"
        title={`${runs.length} Sealed Tri-Fork Proof Runs`}
        subtitle="Recorded L7 HTTP & headless browser replay with noise-subtracted p99 differential verification"
        alertMode={regCount > 0}
        metrics={[
          {
            label: 'Verified Pass',
            value: String(passCount),
            sub: `of ${runs.length} runs`,
            tone: 'cyan',
          },
          {
            label: 'Regressions',
            value: String(regCount),
            sub: regCount > 0 ? 'gate blocked' : 'zero drift',
            tone: regCount > 0 ? 'crimson' : 'gold',
          },
          {
            label: 'Live Twins',
            value: String(activeForks.length),
            sub: `${profiles.length} profiles`,
            tone: 'gold',
          },
        ]}
      />

      {missingRunNotice && (
        <div
          className="inline-callout inline-callout-flex"
          style={{ marginBottom: '0.85rem' }}
        >
          <span className="mono">{missingRunNotice}</span>
          <button
            type="button"
            className="btn-ghost-sm"
            onClick={() => setMissingRunNotice(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {/* Proof Verdict & p99 Delta Trend SVG Chart */}
      {runs.length > 0 && (
        <div className="panel-card" data-testid="proof-runs-trend-chart">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">TRI-FORK REPLAY TREND (CLICK BAR TO INSPECT)</span>
              <h3 className="panel-card-title">Proof Verdict &amp; p99 Latency Delta per Run</h3>
              <p className="panel-card-subtitle">
                Negative bars indicate faster p99 latency; positive bars above baseline highlight latency regressions
              </p>
            </div>
            <div className="meta-pills">
              <Badge label={`${passCount} PASS`} tone="ok" />
              <Badge label={`${regCount} REGRESSION`} tone={regCount > 0 ? 'err' : 'neutral'} />
              {runs.length > 12 && (
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => setShowAllChartRuns((prev) => !prev)}
                >
                  {showAllChartRuns
                    ? 'Show Latest 12'
                    : `Show All ${runs.length} (+${hiddenChartRunsCount})`}
                </button>
              )}
            </div>
          </div>

          <GraphContextStrip lineage={runsLineage} navigator={navigator} compact />

          <div className="svg-chart-wrap chart-interactive-host">
            <svg
              viewBox={`0 0 ${svgW} ${svgH}`}
              className="precision-svg"
              role="group"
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
                const isSelected = selectedRunId === run.run_id;

                return (
                  <g
                    key={run.run_id}
                    className="svg-interactive-group"
                    tabIndex={0}
                    role="button"
                    aria-label={`${run.run_id}: ${hasDelta ? `${delta >= 0 ? '+' : ''}${delta.toFixed(1)}ms` : 'no p99 delta'}`}
                    aria-pressed={isSelected}
                    onMouseEnter={() => setHoveredRunId(run.run_id)}
                    onFocus={() => setHoveredRunId(run.run_id)}
                    onBlur={() =>
                      setHoveredRunId((prev) => (prev === run.run_id ? null : prev))
                    }
                    onClick={() => focusRun(run.run_id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        focusRun(run.run_id);
                      }
                    }}
                  >
                    <rect
                      x={cx - slotW / 2 + 2}
                      y={padTop - 4}
                      width={slotW - 4}
                      height={plotH + 30}
                      rx={6}
                      className={
                        isSelected
                          ? 'svg-hover-band svg-hover-band-selected'
                          : isHovered
                            ? 'svg-hover-band svg-hover-band-active'
                            : 'svg-hover-band'
                      }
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
                <span className="muted-text">Click bar to inspect ↓</span>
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
            {prFilter !== null && (
              <button
                type="button"
                className="filter-pill filter-pill-active mono"
                onClick={() => {
                  setPrFilter(null);
                  setRepoFilter(null);
                }}
              >
                {`${repoFilter ? `${repoFilter}#${prFilter}` : `PR #${prFilter}`} ×`}
              </button>
            )}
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
          <div className="empty-with-actions">
            <div className="empty">No recorded PR proof runs.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'profiles',
                      reason: 'Proof Runs → Feature Lab',
                    })
                  }
                >
                  Open Feature Lab →
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'forks',
                      reason: 'Proof Runs → System Forks',
                    })
                  }
                >
                  Inspect Active Forks →
                </button>
              </div>
            )}
          </div>
        ) : visibleRuns.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No proof runs match the current filter.</div>
            <div className="empty-actions">
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  setStatusFilter('all');
                  setQuery('');
                  setPrFilter(null);
                  setRepoFilter(null);
                }}
              >
                Reset Filters
              </button>
            </div>
          </div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Run ID &amp; Time</th>
                <th>Repo / PR</th>
                <th>Candidate Commit</th>
                <th>Environment, Fork &amp; DB</th>
                <th>Tri-Fork &amp; p99 Delta</th>
                <th>Browser Pixel Diff</th>
                <th>Risk</th>
                <th>Gate Action</th>
                <th>Reasons &amp; Receipt</th>
                <th>Next Step</th>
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
                const isExpanded = Boolean(expandedRuns[run.run_id]);
                const isSelected = selectedRunId === run.run_id;
                const matchingFork = findMatchingForkForRun(activeForks, run);
                const matchingProfile = findMatchingProfileForRun(profiles, run);
                const envSummary = awsLive?.region
                  ? `AWS ${awsLive.region} · Sealed HTTP 599`
                  : awsEmulator?.running
                    ? `AWS Emulator (${awsEmulator.region}) · Sealed HTTP 599`
                    : matchingProfile
                      ? `${matchingProfile.hardware.os}/${matchingProfile.hardware.arch} · Sealed HTTP 599`
                      : 'Sealed HTTP 599';
                const forkSummary = matchingFork
                  ? `Twin ${matchingFork.fork_id}`
                  : 'Tri-Fork CoW';
                const dbSummary = matchingFork?.db_port
                  ? `PostgreSQL :${matchingFork.db_port}`
                  : 'PostgreSQL CoW';

                return (
                  <Fragment key={run.run_id}>
                    <tr
                      id={`proof-run-row-${run.run_id}`}
                      className={isSelected ? 'row-highlighted' : ''}
                    >
                      <td className="mono">
                        <div>{run.run_id}</div>
                        <div className="muted-text tabular" style={{ fontSize: '0.72rem' }}>
                          {run.created_at_utc}
                        </div>
                      </td>
                      <td className="mono">{repoPr}</td>
                      <td className="mono">{run.candidate_commit.slice(0, 12)}</td>
                      <td>
                        <div className="pr-matrix-cell">
                          <span className="mono strong">{envSummary}</span>
                          <span className="pr-matrix-sub mono tabular">
                            {`${forkSummary} · ${dbSummary}`}
                          </span>
                        </div>
                      </td>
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
                        {run.receipt_id && navigator ? (
                          <button
                            type="button"
                            className="inline-link-btn mono"
                            onClick={() =>
                              navigator.openReceipt(run.receipt_id!, `Proof Run ${run.run_id}`)
                            }
                          >
                            {run.receipt_id}
                          </button>
                        ) : (
                          <div className="mono muted-text">{run.receipt_id ?? 'no-receipt'}</div>
                        )}
                      </td>
                      <td>
                        <div className="row-actions-inline">
                          {navigator && run.pr_number !== null && (
                            <button
                              type="button"
                              className="btn-accent"
                              onClick={() =>
                                navigator.navigate({
                                  tab: 'approvals',
                                  prefill: {
                                    repo: run.repo,
                                    prNumber: run.pr_number!,
                                    commitSha: run.candidate_commit,
                                    sourceLabel: `Proof Run ${run.run_id}`,
                                    runId: run.run_id,
                                  },
                                  reason: `Proof Run ${run.run_id} → Review ${repoPr}`,
                                })
                              }
                            >
                              Review PR →
                            </button>
                          )}
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            aria-expanded={isExpanded}
                            onClick={() => {
                              setSelectedRunId(run.run_id);
                              setExpandedRuns((prev) => ({
                                ...prev,
                                [run.run_id]: !prev[run.run_id],
                              }));
                            }}
                          >
                            {isExpanded ? 'Hide' : 'Details'}
                          </button>
                        </div>
                      </td>
                    </tr>
                    {isExpanded && (
                      <tr className="diff-drawer-row">
                        <td colSpan={10}>
                          <div className="diff-drawer" data-testid={`proof-run-drawer-${run.run_id}`}>
                            <span className="diff-drawer-label">Gate Decision &amp; Attestation Trail</span>
                            <div className="mono">
                              {`Commit: ${run.candidate_commit} • Mode: ${run.decision.effective_mode.toUpperCase()} • Distinct Approver: ${run.decision.distinct_approver_satisfied ? 'Satisfied' : 'Pending'}`}
                            </div>
                            <div className="mono">
                              {`Reasons: ${run.decision.reasons.join(' | ') || 'All verification checks passed'}`}
                            </div>
                            {navigator && (
                              <div className="journey-action-bar" style={{ marginTop: '0.6rem' }}>
                                <span className="journey-action-label">Continue From Run</span>
                                <div className="journey-action-buttons">
                                  {run.pr_number !== null && (
                                    <button
                                      type="button"
                                      className="btn-accent"
                                      onClick={() =>
                                        navigator.navigate({
                                          tab: 'approvals',
                                          prefill: {
                                            repo: run.repo,
                                            prNumber: run.pr_number!,
                                            commitSha: run.candidate_commit,
                                            sourceLabel: `Proof Run ${run.run_id}`,
                                            runId: run.run_id,
                                          },
                                          reason: `Proof Run ${run.run_id} → Review ${repoPr}`,
                                        })
                                      }
                                    >
                                      {`Approve / Reject #${run.pr_number} →`}
                                    </button>
                                  )}
                                  {run.receipt_id && (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.openReceipt(
                                          run.receipt_id!,
                                          `Proof Run ${run.run_id}`
                                        )
                                      }
                                    >
                                      Inspect DSSE Receipt
                                    </button>
                                  )}
                                  {matchingFork && (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.navigate({
                                          tab: 'forks',
                                          focusForkId: matchingFork.fork_id,
                                          reason: `Proof Run ${run.run_id} → Fork ${matchingFork.fork_id}`,
                                        })
                                      }
                                    >
                                      {`Inspect Fork ${matchingFork.fork_id} →`}
                                    </button>
                                  )}
                                  {matchingProfile ? (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.navigate({
                                          tab: 'profiles',
                                          profileId: matchingProfile.profile_id,
                                          reason: `Proof Run ${run.run_id} → Feature Lab (${matchingProfile.feature_name})`,
                                        })
                                      }
                                    >
                                      Open Matching Profile →
                                    </button>
                                  ) : profiles.length > 0 ? (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.navigate({
                                          tab: 'profiles',
                                          reason: `Proof Run ${run.run_id} → Feature Lab`,
                                        })
                                      }
                                    >
                                      Open Feature Lab →
                                    </button>
                                  ) : null}
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.copyText(
                                        run.candidate_commit,
                                        `Commit SHA (${run.run_id})`
                                      )
                                    }
                                  >
                                    Copy Commit SHA
                                  </button>
                                </div>
                              </div>
                            )}
                          </div>
                        </td>
                      </tr>
                    )}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
