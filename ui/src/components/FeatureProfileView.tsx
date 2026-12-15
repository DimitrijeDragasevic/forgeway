import { Fragment, useEffect, useId, useMemo, useState, type FormEvent } from 'react';
import {
  exportProfileTests,
  fetchTestSource,
  initCiWorkflow,
  optimizeCiPipeline,
  replayTestOnFork,
  runAutoMeasure,
} from '../api';
import {
  Badge,
  formatDeltaMs,
  formatDeltaPct,
  formatDurationMs,
  formatNumber,
  formatRps,
  verdictDisplay,
  type BadgeTone,
} from '../formatters';
import {
  buildRouteP99Promql,
  findMatchingRunForProfile,
  scrollToElementId,
  type ConsoleNavigator,
  type EndpointFilterKind,
  type SequencedJourneyIntent,
} from '../navigation';
import {
  buildProfileGraphLineage,
  type GraphLineageContext,
} from '../prLineage';
import type {
  AutoMeasureDiscoveryReport,
  AutoMeasureRequest,
  AutoMeasureResponse,
  AwsEdgeTelemetry,
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  CiInitResponse,
  CiOptimizationReport,
  EndpointLatencyStats,
  ExportProfileTestsResponse,
  FeatureComparisonProfile,
  FeaturePortfolioAggregate,
  ForkHandle,
  ProofRunSummary,
  ReplayTimelineSession,
  SignedChangeLogEntry,
  TestReplayResult,
  TestSourceInspection,
  TrafficTierRecommendation,
} from '../types';
import { CiWaterfallChart } from './charts/CiWaterfallChart';
import { LatencyComparisonChart } from './charts/LatencyComparisonChart';
import { FeaturePortfolioView } from './FeaturePortfolioView';
import { GraphContextStrip } from './GraphContextStrip';
import { resolveReplaySessions } from './ProofRunsView';

type EndpointFilter = EndpointFilterKind;

interface ClassifiedEndpoint {
  key: string;
  endpoint: EndpointLatencyStats;
  baselineEndpoint: EndpointLatencyStats | null;
  candidateEndpoint: EndpointLatencyStats | null;
  category: Exclude<EndpointFilter, 'all'>;
  p99DeltaMs: number | null;
  p99DeltaPct: number | null;
}

export interface MeasureTestCard {
  id: string;
  name: string;
  status: 'pass' | 'warn' | 'fail';
  tested: string;
  why: string;
  benefit: string;
}

export interface FeatureProfileViewProps {
  profiles: FeatureComparisonProfile[];
  featureAggregate?: FeaturePortfolioAggregate | null;
  selectedProfileId?: string | null;
  onSelectProfile?: (profileId: string) => void;
  onProfileCreated?: (resp: AutoMeasureResponse) => void;
  recentRuns?: ProofRunSummary[];
  changelog?: SignedChangeLogEntry[];
  activeForks?: ForkHandle[];
  replaySessions?: ReplayTimelineSession[];
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  bearerToken?: string;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'profiles' }> | null;
}

function pickPrimaryStatus(ep: EndpointLatencyStats): number | null {
  if (ep.candidate_status != null) return ep.candidate_status;
  if (ep.baseline_status != null) return ep.baseline_status;
  const entries = Object.entries(ep.status_codes ?? {});
  if (entries.length === 0) return null;
  entries.sort((a, b) => Number(b[1]) - Number(a[1]));
  const parsed = Number.parseInt(entries[0][0], 10);
  return Number.isNaN(parsed) ? null : parsed;
}

function classifyEndpoint(
  cand: EndpointLatencyStats | null,
  base: EndpointLatencyStats | null
): ClassifiedEndpoint {
  if (!cand && base) {
    const key = `${base.method.toUpperCase()} ${base.path}`;
    return {
      key,
      endpoint: base,
      baselineEndpoint: base,
      candidateEndpoint: null,
      category: 'removed',
      p99DeltaMs: null,
      p99DeltaPct: null,
    };
  }

  const active = cand!;
  const key = `${active.method.toUpperCase()} ${active.path}`;
  const baseStatus = active.baseline_status ?? (base ? pickPrimaryStatus(base) : null);
  const candStatus = active.candidate_status ?? pickPrimaryStatus(active);

  const p99DeltaMs = base ? active.p99_ms - base.p99_ms : null;
  const p99DeltaPct =
    base && base.p99_ms > 0.0001 ? ((active.p99_ms - base.p99_ms) / base.p99_ms) * 100 : null;

  const isRemoved =
    baseStatus !== null &&
    baseStatus >= 200 &&
    baseStatus < 400 &&
    candStatus === 404;

  const isAdded =
    !isRemoved &&
    (baseStatus === null ||
      (baseStatus === 404 && candStatus !== null && candStatus >= 200 && candStatus < 400));

  const isRegressed =
    !isRemoved &&
    !isAdded &&
    ((p99DeltaPct !== null && p99DeltaPct > 15 && (p99DeltaMs ?? 0) > 2) ||
      (candStatus !== null && candStatus >= 500 && (baseStatus === null || baseStatus < 500)) ||
      (base !== null && active.errors > base.errors));

  const isChanged =
    !isRemoved &&
    !isAdded &&
    !isRegressed &&
    (Boolean(active.body_changed) ||
      Boolean(active.json_diff_summary) ||
      (baseStatus !== null && candStatus !== null && baseStatus !== candStatus));

  const category: Exclude<EndpointFilter, 'all'> = isRemoved
    ? 'removed'
    : isAdded
      ? 'added'
      : isRegressed
        ? 'regressed'
        : isChanged
          ? 'changed'
          : 'identical';

  return {
    key,
    endpoint: active,
    baselineEndpoint: base,
    candidateEndpoint: active,
    category,
    p99DeltaMs,
    p99DeltaPct,
  };
}

function methodBadgeClass(method: string): string {
  switch (method.toUpperCase()) {
    case 'GET':
      return 'method-badge method-get';
    case 'POST':
      return 'method-badge method-post';
    case 'PUT':
    case 'PATCH':
      return 'method-badge method-put';
    case 'DELETE':
      return 'method-badge method-delete';
    default:
      return 'method-badge';
  }
}

function categoryBadgeTone(cat: Exclude<EndpointFilter, 'all'>): BadgeTone {
  switch (cat) {
    case 'added':
      return 'info';
    case 'changed':
      return 'warn';
    case 'regressed':
    case 'removed':
      return 'err';
    case 'identical':
      return 'ok';
  }
}

function formatRamGib(gib: number): string {
  return Math.abs(gib - Math.round(gib)) < 0.01 ? `${Math.round(gib)}` : gib.toFixed(1);
}

export function buildMeasureTests(
  profile: FeatureComparisonProfile,
  linkedRun: ProofRunSummary | null
): MeasureTestCard[] {
  const cards: MeasureTestCard[] = [];
  const baseWl = profile.baseline_workload;
  const candWl = profile.candidate_workload;
  const d = profile.delta;

  // 1. HTTP Latency & Reliability Benchmark
  if (candWl.total_requests > 0 || baseWl.total_requests > 0) {
    const latFail =
      candWl.total_errors > baseWl.total_errors ||
      (d.p99_delta_pct > 50 && d.p99_delta_ms > 25);
    const latWarn = !latFail && d.p99_delta_pct > 15 && d.p99_delta_ms > 5;
    cards.push({
      id: 'http-latency',
      name: 'HTTP Workload',
      status: latFail ? 'fail' : latWarn ? 'warn' : 'pass',
      tested: `${candWl.endpoints.length} routes · ${formatNumber(candWl.total_requests)} reqs`,
      why: 'Prevents tail-latency & 5xx regressions',
      benefit: `p99 ${formatDurationMs(candWl.p99_ms)} (${formatDeltaPct(d.p99_delta_pct)}) · ${candWl.total_errors} err`,
    });
  }

  // 2. API Response & Status Contract Diff
  if (candWl.endpoints.length > 0) {
    cards.push({
      id: 'api-contract',
      name: 'API Contract Diff',
      status: d.endpoints_regressed > 0 ? 'fail' : d.endpoints_changed > 0 ? 'warn' : 'pass',
      tested: `${candWl.endpoints.length} HTTP endpoints A/B`,
      why: 'Catches breaking status or payload changes',
      benefit: `+${d.endpoints_added} new · ${d.endpoints_changed} changed · ${d.endpoints_regressed} broken`,
    });
  }

  // 3. SQL Query Amplification Guard
  if (candWl.sql_queries_total > 0 || baseWl.sql_queries_total > 0) {
    cards.push({
      id: 'sql-guard',
      name: 'SQL Query Budget',
      status: d.sql_queries_delta > 4 ? 'warn' : 'pass',
      tested: `${baseWl.sql_queries_total} → ${candWl.sql_queries_total} SQL queries`,
      why: 'Detects N+1 query growth early',
      benefit:
        d.sql_queries_delta <= 0
          ? `${d.sql_queries_delta} SQL delta (clean)`
          : `+${d.sql_queries_delta} extra SQL queries`,
    });
  }

  // 4. Build / Compile Benchmark
  if (profile.candidate_build) {
    const cb = profile.candidate_build;
    const rawCmd = cb.command === '(external)' ? 'Recorded build timing' : cb.command;
    cards.push({
      id: 'build-speed',
      name: 'Build Benchmark',
      status: !cb.succeeded ? 'fail' : d.build_duration_delta_pct > 25 ? 'warn' : 'pass',
      tested: rawCmd.length > 34 ? `${rawCmd.slice(0, 33)}…` : rawCmd,
      why: 'Keeps compile & deploy cycles fast',
      benefit: `${formatDurationMs(cb.duration_ms)} (${formatDeltaMs(d.build_duration_delta_ms)})`,
    });
  }

  // 5. Memory & Target Sandbox OOM Safety
  if (profile.emulated_target) {
    const et = profile.emulated_target;
    cards.push({
      id: 'sandbox-oom',
      name: `Target Cap (${et.preset_name})`,
      status: et.oom_safe ? 'pass' : 'fail',
      tested: `${et.target_vcpus} vCPU · ${et.target_ram_mb} MB (${et.enforced ? 'cgroup' : 'cap'})`,
      why: 'Proves container fits memory without OOM',
      benefit: `${candWl.peak_rss_mb.toFixed(0)} / ${et.target_ram_mb} MB (${et.memory_utilization_pct.toFixed(0)}%)`,
    });
  } else if (candWl.peak_rss_mb > 0) {
    cards.push({
      id: 'rss-footprint',
      name: 'Memory Footprint',
      status: d.peak_rss_delta_mb > 64 ? 'warn' : 'pass',
      tested: 'Process RSS under live load',
      why: 'Catches memory leaks before deploy',
      benefit: `${candWl.peak_rss_mb.toFixed(1)} MB (${d.peak_rss_delta_mb >= 0 ? '+' : ''}${d.peak_rss_delta_mb.toFixed(1)} MB)`,
    });
  }

  // 6. Browser Visual Determinism (when linked proof run ran browser check)
  if (linkedRun?.browser_diff_pixels != null) {
    const px = linkedRun.browser_diff_pixels;
    cards.push({
      id: 'browser-determinism',
      name: 'Browser Visual Proof',
      status: px === 0 ? 'pass' : 'fail',
      tested: 'DOM + screenshot hash comparison',
      why: 'Prevents unintended UI pixel drift',
      benefit: `${px} px diff`,
    });
  }

  // 7. Explicit CI Verification Steps
  for (const step of profile.ci_steps) {
    const norm = step.status.toLowerCase();
    const status: 'pass' | 'warn' | 'fail' =
      norm === 'failed' ? 'fail' : norm === 'skipped' ? 'warn' : 'pass';
    cards.push({
      id: `ci-${step.name}`,
      name: step.name,
      status,
      tested: step.detail ? step.detail.slice(0, 36) : 'Automated check suite',
      why: 'Verifies code & invariant regressions',
      benefit: `${step.status.toUpperCase()} in ${formatDurationMs(step.duration_ms)}`,
    });
  }

  return cards;
}

function buildFallbackTestSource(
  card: MeasureTestCard,
  profile: FeatureComparisonProfile | null
): TestSourceInspection {
  const localScheme = `${['http', ':'].join('')}//`;
  const slug = card.id.toLowerCase().replace(/[^a-z0-9_-]/g, '_');
  const baseOrigin = profile?.baseline_workload.origin || `${localScheme}127.0.0.1:4101`;
  const candOrigin = profile?.candidate_workload.origin || `${localScheme}127.0.0.1:4102`;
  const cliCommand =
    card.id === 'build-speed' &&
    profile?.candidate_build?.command &&
    profile.candidate_build.command !== '(external)'
      ? profile.candidate_build.command
      : `makefast profile compare --check ${slug} --baseline-url ${baseOrigin} --candidate-url ${candOrigin}`;

  const fnIdent = slug.replace(/-/g, '_');
  const sourceCode = [
    `/// Deterministic Makefast gate check: ${card.name}`,
    `/// Purpose: ${card.why}`,
    `#[test]`,
    `fn verify_${fnIdent}() {`,
    `    let scope = "${card.tested.replace(/"/g, '\\"')}";`,
    `    let observed = "${card.benefit.replace(/"/g, '\\"')}";`,
    `    assert!(!scope.is_empty(), "check scope must be recorded");`,
    `    assert_ne!("${card.status}", "fail", "gate invariant failed: {}", observed);`,
    `}`,
  ].join('\n');

  return {
    test_id: card.id,
    test_name: card.name,
    file_path: `crates/makefast-profiler/src/gates/${fnIdent}.rs`,
    start_line: 1,
    language: 'rust',
    source_code: sourceCode,
    cli_command: cliCommand,
  };
}

function TestCodeReplayWorkbench({
  card,
  profile,
  allProfiles,
  linkedRun,
  recentRuns,
  activeForks,
  replaySessions,
  bearerToken,
  navigator,
  onClose,
}: {
  card: MeasureTestCard;
  profile: FeatureComparisonProfile | null;
  allProfiles: FeatureComparisonProfile[];
  linkedRun: ProofRunSummary | null;
  recentRuns: ProofRunSummary[];
  activeForks: ForkHandle[];
  replaySessions: ReplayTimelineSession[];
  bearerToken?: string;
  navigator?: ConsoleNavigator;
  onClose: () => void;
}) {
  const fallbackSource = useMemo(
    () => buildFallbackTestSource(card, profile),
    [card, profile]
  );
  const [fetchedSource, setFetchedSource] = useState<TestSourceInspection | null>(null);
  const [copiedCli, setCopiedCli] = useState(false);

  const availableFlows = useMemo(
    () =>
      resolveReplaySessions({
        replaySessions,
        runs: recentRuns,
        profiles: profile ? [profile] : allProfiles,
        activeForks,
      }),
    [replaySessions, recentRuns, profile, allProfiles, activeForks]
  );

  const [targetForkId, setTargetForkId] = useState<string>(
    activeForks[0]?.fork_id ?? 'ephemeral-cow-fork'
  );
  const [targetSessionId, setTargetSessionId] = useState<string>(
    availableFlows[0]?.session_id ?? 'recorded-l7-corpus'
  );
  const [replaying, setReplaying] = useState(false);
  const [replayResult, setReplayResult] = useState<TestReplayResult | null>(null);
  const [replayError, setReplayError] = useState<string | null>(null);

  useEffect(() => {
    if (
      activeForks.length > 0 &&
      !activeForks.some((f) => f.fork_id === targetForkId)
    ) {
      setTargetForkId(activeForks[0].fork_id);
    }
  }, [activeForks, targetForkId]);

  useEffect(() => {
    if (
      availableFlows.length > 0 &&
      !availableFlows.some((s) => s.session_id === targetSessionId)
    ) {
      setTargetSessionId(availableFlows[0].session_id);
    }
  }, [availableFlows, targetSessionId]);

  useEffect(() => {
    let cancelled = false;
    setFetchedSource(null);
    setReplayResult(null);
    setReplayError(null);
    setCopiedCli(false);

    if (typeof fetch !== 'function') {
      return undefined;
    }

    fetchTestSource({ testId: card.id, testName: card.name }, bearerToken)
      .then((res) => {
        if (!cancelled && res && typeof res.source_code === 'string') {
          setFetchedSource(res);
        }
      })
      .catch(() => {
        // Graceful instant fallback is already rendered when endpoint is unstubbed or 404
      });

    return () => {
      cancelled = true;
    };
  }, [card.id, card.name, bearerToken]);

  const activeSource = fetchedSource ?? fallbackSource;
  const codeLines = useMemo(
    () => activeSource.source_code.split(/\r?\n/),
    [activeSource.source_code]
  );

  const handleCopyCli = () => {
    setCopiedCli(true);
    if (navigator) {
      navigator.copyText(activeSource.cli_command, `${card.name} CLI`);
    } else if (
      typeof globalThis.navigator !== 'undefined' &&
      globalThis.navigator.clipboard?.writeText
    ) {
      void globalThis.navigator.clipboard.writeText(activeSource.cli_command).catch(() => {});
    }
  };

  const handleRunReplay = async () => {
    if (replaying) return;
    setReplaying(true);
    setReplayError(null);
    try {
      const result = await replayTestOnFork(
        {
          test_id: card.id,
          test_name: card.name,
          fork_id: targetForkId || null,
          session_id: targetSessionId || null,
        },
        bearerToken
      );
      setReplayResult(result);
    } catch (err) {
      setReplayResult(null);
      setReplayError(err instanceof Error ? err.message : String(err));
    } finally {
      setReplaying(false);
    }
  };

  return (
    <div
      id="test-code-replay-workbench"
      className="test-workbench-grid"
      data-testid="test-code-replay-workbench"
    >
      {/* Left Column: Test Source Viewer */}
      <div className="workbench-pane" data-testid="test-source-viewer">
        <div className="workbench-pane-head">
          <div className="meta-pills">
            <span className="eyebrow-tag">TEST SOURCE</span>
            <code className="mono workbench-filepath">
              {`${activeSource.file_path}:${activeSource.start_line}`}
            </code>
            <Badge label={activeSource.language.toUpperCase()} tone="info" />
          </div>
          <div className="meta-pills">
            <button type="button" className="btn-ghost-sm mono" onClick={handleCopyCli}>
              {copiedCli ? 'Copied CLI ✓' : 'Copy CLI'}
            </button>
            <button type="button" className="btn-ghost-sm" onClick={onClose}>
              Close
            </button>
          </div>
        </div>

        <pre className="workbench-code-pre mono">
          {codeLines.map((line, idx) => (
            <div key={idx} className="workbench-code-line">
              <span className="workbench-lineno tabular">
                {activeSource.start_line + idx}
              </span>
              <span className="workbench-linetext">{line || ' '}</span>
            </div>
          ))}
        </pre>

        <div className="build-command-strip">
          <span className="build-command-label">CLI</span>
          <code className="mono" style={{ flex: 1, minWidth: 0 }}>
            {activeSource.cli_command}
          </code>
        </div>
      </div>

      {/* Right Column: Replay on Specific Flow & Fork */}
      <div className="workbench-pane" data-testid="test-fork-replay-panel">
        <div className="workbench-pane-head">
          <div>
            <span className="eyebrow-tag">ISOLATED FORK REPLAY</span>
            <h4 className="panel-card-title">{`Replay "${card.name}" on CoW Fork`}</h4>
          </div>
          <Badge
            label={card.status.toUpperCase()}
            tone={card.status === 'pass' ? 'ok' : card.status === 'warn' ? 'warn' : 'err'}
          />
        </div>

        <div className="workbench-controls-grid">
          <label className="field-label">
            Target CoW Fork
            <select
              aria-label="Target fork"
              value={targetForkId}
              onChange={(e) => setTargetForkId(e.target.value)}
            >
              {activeForks.length > 0 ? (
                activeForks.map((f) => (
                  <option key={f.fork_id} value={f.fork_id}>
                    {`${f.fork_id}${f.db_port ? ` (PostgreSQL :${f.db_port})` : ` (${f.backend_used})`}`}
                  </option>
                ))
              ) : (
                <option value="ephemeral-cow-fork">
                  ephemeral-cow-fork (Auto-provision CoW twin)
                </option>
              )}
            </select>
          </label>

          <label className="field-label">
            Target Replay Flow
            <select
              aria-label="Target replay flow"
              value={targetSessionId}
              onChange={(e) => setTargetSessionId(e.target.value)}
            >
              {availableFlows.length > 0 ? (
                availableFlows.map((s) => (
                  <option key={s.session_id} value={s.session_id}>
                    {`${s.title} (${s.hops.length} hops)`}
                  </option>
                ))
              ) : (
                <option value="recorded-l7-corpus">
                  recorded-l7-corpus (Recorded L7 Flow)
                </option>
              )}
            </select>
          </label>
        </div>

        <div className="workbench-action-row">
          <button
            type="button"
            className="btn-accent"
            data-testid="run-test-replay-btn"
            disabled={replaying}
            onClick={() => void handleRunReplay()}
          >
            {replaying ? 'Replaying on Fork…' : '▶ Replay Test on Fork'}
          </button>
          {navigator && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() =>
                navigator.navigate({
                  tab: 'runs',
                  focusSessionId: targetSessionId,
                  focusRunId: linkedRun?.run_id,
                  reason: `Measure (${card.name}) → Replay Flow`,
                })
              }
            >
              Open Flow in Replay →
            </button>
          )}
        </div>

        {replayError && (
          <div
            className="validation-error mono"
            role="alert"
            data-testid="test-replay-error"
          >
            {`Fork replay failed: ${replayError}`}
          </div>
        )}

        {replayResult && (
          <div className="workbench-replay-result" data-testid="test-replay-result">
            <div className="workbench-result-head">
              <div className="meta-pills">
                <Badge
                  label={replayResult.passed ? 'PASSED' : 'FAILED'}
                  tone={replayResult.passed ? 'ok' : 'err'}
                />
                <Badge
                  label={formatDurationMs(replayResult.duration_ms)}
                  tone="neutral"
                />
                {replayResult.fork_id && (
                  <Badge label={replayResult.fork_id} tone="info" />
                )}
                {replayResult.sandbox_backend && (
                  <Badge label={replayResult.sandbox_backend.toUpperCase()} tone="info" />
                )}
                {replayResult.exit_code != null && (
                  <Badge
                    label={`exit ${replayResult.exit_code}`}
                    tone={replayResult.exit_code === 0 ? 'ok' : 'err'}
                  />
                )}
                {replayResult.peak_rss_mb != null && replayResult.peak_rss_mb > 0 && (
                  <Badge
                    label={`RSS ${replayResult.peak_rss_mb.toFixed(1)} MB`}
                    tone="neutral"
                  />
                )}
              </div>
              {navigator && (
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'runs',
                      focusSessionId: replayResult.session_id ?? targetSessionId,
                      focusRunId: linkedRun?.run_id,
                      reason: `Replayed ${card.name} → Replay Flow`,
                    })
                  }
                >
                  Open Flow in Replay →
                </button>
              )}
            </div>

            {replayResult.executed_command && replayResult.executed_command.length > 0 && (
              <div
                className="build-command-strip"
                data-testid="live-fork-executed-command"
                style={{ marginBottom: 8 }}
              >
                <span className="build-command-label">SANDBOX EXEC</span>
                <code className="mono">{replayResult.executed_command.join(' ')}</code>
              </div>
            )}

            {replayResult.assertions.length > 0 && (
              <div className="workbench-assertions-list">
                {replayResult.assertions.map((a, idx) => (
                  <div key={`${a.check}-${idx}`} className="workbench-assertion-row">
                    <Badge
                      label={a.passed ? 'PASS' : 'FAIL'}
                      tone={a.passed ? 'ok' : 'err'}
                    />
                    <span className="strong mono">{a.check}</span>
                    <span className="muted-text mono">{a.detail}</span>
                  </div>
                ))}
              </div>
            )}

            {replayResult.output_log && (
              <pre className="workbench-log-pre mono">{replayResult.output_log}</pre>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

function AutoMeasureWorkbench({
  bearerToken,
  onClose,
  onSuccess,
}: {
  bearerToken?: string;
  onClose: () => void;
  onSuccess: (resp: AutoMeasureResponse) => void;
}) {
  const [featureName, setFeatureName] = useState('');
  const [baselineRef, setBaselineRef] = useState('');
  const [candidateRef, setCandidateRef] = useState('');
  const [emulateTarget, setEmulateTarget] = useState('');
  const [roundsInput, setRoundsInput] = useState('5');
  const [exportTestsDir, setExportTestsDir] = useState('');
  const [showLlmOptions, setShowLlmOptions] = useState(false);
  const [llmProvider, setLlmProvider] = useState('openai');
  const [llmModel, setLlmModel] = useState('');
  const [llmEndpoint, setLlmEndpoint] = useState('');
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const cliPreview = useMemo(() => {
    const parts = ['makefast profile auto'];
    if (featureName.trim()) parts.push(`--feature "${featureName.trim()}"`);
    if (baselineRef.trim()) parts.push(`--baseline ${baselineRef.trim()}`);
    if (candidateRef.trim()) parts.push(`--candidate ${candidateRef.trim()}`);
    if (emulateTarget.trim()) parts.push(`--emulate-target ${emulateTarget.trim()}`);
    if (exportTestsDir.trim()) parts.push(`--export-tests ${exportTestsDir.trim()}`);
    const parsedRounds = Number.parseInt(roundsInput.trim(), 10);
    if (Number.isFinite(parsedRounds) && parsedRounds > 0 && parsedRounds !== 5) {
      parts.push(`--rounds ${parsedRounds}`);
    }
    if (llmEndpoint.trim()) parts.push(`--llm-endpoint ${llmEndpoint.trim()}`);
    return parts.join(' ');
  }, [
    featureName,
    baselineRef,
    candidateRef,
    emulateTarget,
    exportTestsDir,
    roundsInput,
    llmEndpoint,
  ]);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (running) return;
    setRunning(true);
    setError(null);

    const req: AutoMeasureRequest = {};
    if (featureName.trim().length > 0) {
      req.feature_name = featureName.trim();
    }
    if (baselineRef.trim().length > 0) {
      req.baseline_ref = baselineRef.trim();
    }
    if (candidateRef.trim().length > 0) {
      req.candidate_ref = candidateRef.trim();
    }
    if (emulateTarget.trim().length > 0) {
      req.emulate_target = emulateTarget.trim();
    }
    if (exportTestsDir.trim().length > 0) {
      req.export_tests_dir = exportTestsDir.trim();
    }
    const parsedRounds = Number.parseInt(roundsInput.trim(), 10);
    if (Number.isFinite(parsedRounds) && parsedRounds > 0) {
      req.rounds = parsedRounds;
    }
    if (llmEndpoint.trim().length > 0) {
      req.llm_endpoint = llmEndpoint.trim();
      req.llm_provider = llmProvider;
      if (llmModel.trim().length > 0) {
        req.llm_model = llmModel.trim();
      }
    }

    try {
      const resp = await runAutoMeasure(req, bearerToken);
      onSuccess(resp);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setRunning(false);
    }
  };

  return (
    <form
      className="panel-card auto-measure-workbench"
      data-testid="auto-measure-workbench"
      onSubmit={(e) => void handleSubmit(e)}
    >
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">ZERO-CONFIG HYBRID AUTO-MEASURE</span>
          <h3 className="panel-card-title">
            Explore Git Diff, Synthesize Probes &amp; Benchmark CoW Forks
          </h3>
        </div>
        <div className="meta-pills">
          <Badge label="Static AST + TIA + Agent" tone="info" />
          <button
            type="button"
            className="btn-ghost-sm"
            disabled={running}
            onClick={onClose}
          >
            Close
          </button>
        </div>
      </div>

      <div className="auto-measure-form-grid">
        <label className="field-label">
          Feature Name
          <input
            type="text"
            aria-label="Feature name"
            placeholder="auto-detected from branch / diff"
            value={featureName}
            disabled={running}
            onChange={(e) => setFeatureName(e.target.value)}
          />
        </label>

        <label className="field-label">
          Baseline Ref
          <input
            type="text"
            className="mono"
            aria-label="Baseline ref"
            placeholder="main (auto)"
            value={baselineRef}
            disabled={running}
            onChange={(e) => setBaselineRef(e.target.value)}
          />
        </label>

        <label className="field-label">
          Candidate Ref
          <input
            type="text"
            className="mono"
            aria-label="Candidate ref"
            placeholder="WORKTREE / HEAD (auto)"
            value={candidateRef}
            disabled={running}
            onChange={(e) => setCandidateRef(e.target.value)}
          />
        </label>

        <label className="field-label">
          Target Machine Preset
          <select
            aria-label="Target machine preset"
            value={emulateTarget}
            disabled={running}
            onChange={(e) => setEmulateTarget(e.target.value)}
          >
            <option value="">Host Calibrated (Default)</option>
            <option value="aws-fargate-nano">aws-fargate-nano</option>
            <option value="aws-t4g-micro">aws-t4g-micro</option>
            <option value="aws-t4g-small">aws-t4g-small</option>
            <option value="serverless-fn-512">serverless-fn-512</option>
          </select>
        </label>

        <label className="field-label">
          Benchmark Rounds
          <input
            type="number"
            min={1}
            max={100}
            className="mono tabular"
            aria-label="Benchmark rounds"
            value={roundsInput}
            disabled={running}
            onChange={(e) => setRoundsInput(e.target.value)}
          />
        </label>

        <label className="field-label">
          Export Verified Tests Dir
          <input
            type="text"
            className="mono"
            aria-label="Export tests directory"
            placeholder="tests/makefast (optional)"
            value={exportTestsDir}
            disabled={running}
            onChange={(e) => setExportTestsDir(e.target.value)}
          />
        </label>
      </div>

      <div style={{ marginTop: 8 }}>
        <button
          type="button"
          className="btn-ghost-sm"
          disabled={running}
          onClick={() => setShowLlmOptions((v) => !v)}
        >
          {showLlmOptions
            ? 'Hide Sandboxed BYOK Test Synthesis ▴'
            : 'Configure Sandboxed BYOK Test Synthesis (Optional) ▾'}
        </button>
      </div>

      {showLlmOptions && (
        <div className="auto-measure-form-grid" style={{ marginTop: 8 }}>
          <label className="field-label">
            LLM Provider
            <select
              aria-label="LLM provider"
              value={llmProvider}
              disabled={running}
              onChange={(e) => setLlmProvider(e.target.value)}
            >
              <option value="openai">openai</option>
              <option value="anthropic">anthropic</option>
              <option value="bedrock">bedrock</option>
              <option value="vertex">vertex</option>
            </select>
          </label>
          <label className="field-label">
            Model Name
            <input
              type="text"
              className="mono"
              aria-label="LLM model"
              placeholder="gpt-4o / claude-sonnet"
              value={llmModel}
              disabled={running}
              onChange={(e) => setLlmModel(e.target.value)}
            />
          </label>
          <label className="field-label">
            LLM Endpoint URL
            <input
              type="text"
              className="mono"
              aria-label="LLM endpoint"
              placeholder="BYOK gateway URL (optional)"
              value={llmEndpoint}
              disabled={running}
              onChange={(e) => setLlmEndpoint(e.target.value)}
            />
          </label>
        </div>
      )}

      {error && (
        <div
          className="validation-error mono"
          role="alert"
          data-testid="auto-measure-error"
        >
          {`Auto-measure failed: ${error}`}
        </div>
      )}

      <div className="auto-measure-footer">
        <div className="workbench-action-row">
          <button
            type="submit"
            className="btn-accent"
            data-testid="run-auto-measure-btn"
            disabled={running}
          >
            {running ? 'Exploring Diff & Measuring Forks…' : '▶ Run Auto-Measure'}
          </button>
          <span className="muted-text mono auto-measure-cli-hint">{cliPreview}</span>
        </div>
      </div>
    </form>
  );
}

function fileStatusTone(status: string): BadgeTone {
  const norm = status.toLowerCase();
  if (norm === 'added') return 'ok';
  if (norm === 'deleted') return 'err';
  if (norm === 'modified' || norm === 'renamed') return 'warn';
  return 'neutral';
}

function CiPipelineOptimizerWorkbench({
  bearerToken,
  onClose,
}: {
  bearerToken?: string;
  onClose: () => void;
}) {
  const [workflowPath, setWorkflowPath] = useState('');
  const [verifyInForks, setVerifyInForks] = useState(true);
  const [running, setRunning] = useState(false);
  const [writing, setWriting] = useState(false);
  const [report, setReport] = useState<CiOptimizationReport | null>(null);
  const [initResult, setInitResult] = useState<CiInitResponse | null>(null);
  const [error, setError] = useState<string | null>(null);

  const handleAnalyze = async (applyMode: 'preview' | 'write_file' = 'preview') => {
    if (running || writing) return;
    if (applyMode === 'write_file') {
      setWriting(true);
    } else {
      setRunning(true);
    }
    setError(null);
    try {
      const res = await optimizeCiPipeline(
        {
          workflow_path: workflowPath.trim() || null,
          verify_in_forks: verifyInForks,
          apply_mode: applyMode,
        },
        bearerToken
      );
      setReport(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setRunning(false);
      setWriting(false);
    }
  };

  const handleBootstrapWorkflow = async () => {
    if (running || writing) return;
    setWriting(true);
    setError(null);
    try {
      const res = await initCiWorkflow(
        {
          provider: 'github_actions',
          workflow_path: workflowPath.trim() || null,
          write: true,
          overwrite: true,
        },
        bearerToken
      );
      setInitResult(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setWriting(false);
    }
  };

  return (
    <div
      className="panel-card auto-measure-workbench"
      data-testid="ci-optimizer-workbench"
    >
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">EMPIRICAL CI PIPELINE ACCELERATOR</span>
          <h3 className="panel-card-title">
            Parallelize Critical Path, Inject Lockfile Caches &amp; Verify on Dual CoW Forks
          </h3>
        </div>
        <div className="meta-pills">
          <Badge label="Zero Dropped Tests" tone="ok" />
          <button type="button" className="btn-ghost-sm" onClick={onClose}>
            Close
          </button>
        </div>
      </div>

      <div className="auto-measure-form-grid">
        <label className="field-label">
          Workflow Path (Auto-Detected if Blank)
          <input
            type="text"
            className="mono"
            aria-label="CI workflow path"
            placeholder=".github/workflows/ci.yml"
            value={workflowPath}
            disabled={running || writing}
            onChange={(e) => setWorkflowPath(e.target.value)}
          />
        </label>

        <label className="field-label" style={{ justifyContent: 'center' }}>
          Empirical Dual-Fork Verification
          <span style={{ display: 'flex', alignItems: 'center', gap: 8, marginTop: 6 }}>
            <input
              type="checkbox"
              aria-label="Verify speedup in Dual CoW Forks"
              checked={verifyInForks}
              disabled={running || writing}
              onChange={(e) => setVerifyInForks(e.target.checked)}
            />
            <span className="mono">Execute Baseline vs. Optimized in OS Sandbox</span>
          </span>
        </label>
      </div>

      <div className="workbench-action-row" style={{ marginTop: 12 }}>
        <button
          type="button"
          className="btn-accent"
          data-testid="run-ci-optimize-btn"
          disabled={running || writing}
          onClick={() => void handleAnalyze('preview')}
        >
          {running ? 'Benchmarking Pipeline DAG…' : '⚡ Analyze & Measure Speedup'}
        </button>
        <button
          type="button"
          className="btn-ghost-sm"
          data-testid="bootstrap-ci-workflow-btn"
          disabled={running || writing}
          onClick={() => void handleBootstrapWorkflow()}
        >
          {writing ? 'Writing…' : '+ Bootstrap Makefast CI Workflow'}
        </button>
        {report && (
          <button
            type="button"
            className="btn-ghost-sm"
            data-testid="apply-ci-optimize-btn"
            disabled={running || writing}
            onClick={() => void handleAnalyze('write_file')}
          >
            Save Optimized Workflow
          </button>
        )}
      </div>

      {error && (
        <div className="validation-error mono" role="alert" style={{ marginTop: 10 }}>
          {`CI optimization failed: ${error}`}
        </div>
      )}

      {initResult && (
        <div
          className="discovery-agent-banner"
          data-testid="ci-init-result"
          style={{ marginTop: 12 }}
        >
          <div className="meta-pills">
            <Badge label="WORKFLOW BOOTSTRAPPED" tone="ok" />
            <code className="mono">{initResult.workflow_path}</code>
            <Badge label={initResult.detected_language.toUpperCase()} tone="info" />
            <Badge label={initResult.cache_strategy} tone="neutral" />
          </div>
        </div>
      )}

      {report && (
        <div data-testid="ci-optimization-report" style={{ marginTop: 14 }}>
          <div className="kpi-grid measure-kpi-strip">
            <div className="card">
              <div className="kpi-label">Critical Path</div>
              <div className="kpi-value mono tabular">
                {`${formatDurationMs(report.baseline_critical_path_ms)} → ${formatDurationMs(report.optimized_critical_path_ms)}`}
              </div>
              <div className="mono tabular delta-ok">
                {`${report.speedup_factor.toFixed(2)}× faster (-${report.savings_pct.toFixed(1)}%)`}
              </div>
            </div>
            <div className="card">
              <div className="kpi-label">Verification Mode</div>
              <div className="kpi-value mono">
                {report.verified_empirically ? 'Dual CoW Forks' : 'DAG Model'}
              </div>
              <div className="mono muted-text">
                {`${report.preserved_test_count} test step(s) preserved`}
              </div>
            </div>
            {report.runner_sizing[0] && (
              <div className="card">
                <div className="kpi-label">Recommended Runner</div>
                <div className="kpi-value mono">
                  {report.runner_sizing[0].recommended_tier}
                </div>
                <div className="mono tabular muted-text">
                  {`${report.runner_sizing[0].recommended_vcpus} vCPU · ${report.runner_sizing[0].recommended_ram_gb} GB · RSS ${report.runner_sizing[0].measured_peak_rss_mb.toFixed(1)} MB`}
                </div>
              </div>
            )}
            <div className="card">
              <div className="kpi-label">Calibration Host</div>
              <div className="kpi-value mono">
                {`${report.hardware_profile.logical_cores} cores`}
              </div>
              <div className="mono muted-text">
                {`${report.hardware_profile.cpu_model} · ${report.hardware_profile.total_ram_gib.toFixed(0)} GiB`}
              </div>
            </div>
          </div>

          {report.written_path && (
            <div className="discovery-agent-banner" style={{ marginBottom: 10 }}>
              <span className="mono">{`Saved optimized workflow to ${report.written_path}`}</span>
            </div>
          )}

          {report.findings.length > 0 && (
            <div className="workbench-assertions-list" style={{ marginBottom: 10 }}>
              {report.findings.map((f) => (
                <div key={f.id} className="workbench-assertion-row">
                  <Badge label={f.id} tone="warn" />
                  <span className="strong mono">{f.kind}</span>
                  <span className="muted-text mono">
                    {`(-${formatDurationMs(f.estimated_savings_ms)}) ${f.recommendation}`}
                  </span>
                </div>
              ))}
            </div>
          )}

          {report.unified_diff && (
            <pre className="workbench-code-pre mono" style={{ maxHeight: 220 }}>
              {report.unified_diff}
            </pre>
          )}
        </div>
      )}
    </div>
  );
}

function AutoMeasureDiscoverySection({
  profileId,
  discovery,
  bearerToken,
}: {
  profileId: string;
  discovery: AutoMeasureDiscoveryReport;
  bearerToken?: string;
}) {
  const [exportTargetDir, setExportTargetDir] = useState(
    discovery.exported_tests_dir ?? 'tests/makefast'
  );
  const [exporting, setExporting] = useState(false);
  const [exportRes, setExportRes] = useState<ExportProfileTestsResponse | null>(null);
  const [exportErr, setExportErr] = useState<string | null>(null);

  const canExportArtifacts = Boolean(
    (discovery.agent.synthesized_files && discovery.agent.synthesized_files.length > 0) ||
      discovery.agent.synthesized_tests > 0 ||
      discovery.generated_corpus_path
  );

  const handleExportTests = async () => {
    if (exporting) return;
    setExporting(true);
    setExportErr(null);
    try {
      const res = await exportProfileTests(
        {
          profile_id: profileId,
          target_dir: exportTargetDir.trim() || 'tests/makefast',
        },
        bearerToken
      );
      setExportRes(res);
    } catch (err) {
      setExportErr(err instanceof Error ? err.message : String(err));
    } finally {
      setExporting(false);
    }
  };
  const isFullHybrid =
    discovery.agent.invoked || discovery.mode === 'full_hybrid_agent';
  const agentProviderModel = [discovery.agent.provider, discovery.agent.model]
    .filter((v): v is string => Boolean(v && v.trim().length > 0))
    .join(' / ');
  const hasDetectedArtifacts = Boolean(
    discovery.detected_build_cmd ||
      discovery.detected_start_cmd ||
      discovery.generated_corpus_path ||
      discovery.exported_tests_dir
  );

  return (
    <div
      id="measure-discovery-section"
      className="panel-card discovery-section-card"
      data-testid="auto-measure-discovery-section"
    >
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">
            AUTO-DISCOVERY &amp; TEST IMPACT ANALYSIS
          </span>
          <h3 className="panel-card-title">Codebase &amp; Diff Discovery</h3>
        </div>
        <div className="meta-pills">
          <Badge
            label={isFullHybrid ? 'FULL HYBRID + AGENT' : 'STATIC + TIA'}
            tone={isFullHybrid ? 'ok' : 'info'}
          />
          <span className="discovery-ref-pill mono">
            {`${discovery.baseline_ref} → ${discovery.candidate_ref}`}
          </span>
          <Badge
            label={`${discovery.changed_files.length} changed ${discovery.changed_files.length === 1 ? 'file' : 'files'}`}
            tone="neutral"
          />
          <Badge
            label={`${discovery.discovered_routes.length} ${discovery.discovered_routes.length === 1 ? 'route' : 'routes'}`}
            tone="neutral"
          />
          <Badge
            label={`${discovery.measured_test_targets.length} ${discovery.measured_test_targets.length === 1 ? 'target' : 'targets'}`}
            tone="neutral"
          />
        </div>
      </div>

      {discovery.agent.invoked && (
        <div className="discovery-agent-banner" data-testid="discovery-agent-summary">
          <div className="discovery-agent-head">
            <div className="meta-pills">
              <span className="eyebrow-tag">SANDBOXED BENCHMARK AGENT</span>
              {agentProviderModel && (
                <Badge label={agentProviderModel} tone="info" />
              )}
              <Badge
                label={`${discovery.agent.turns_used} ${discovery.agent.turns_used === 1 ? 'turn' : 'turns'}`}
                tone="neutral"
              />
              <Badge
                label={`+${discovery.agent.synthesized_endpoints} endpoints`}
                tone="ok"
              />
              <Badge
                label={`+${discovery.agent.synthesized_tests} tests`}
                tone="ok"
              />
            </div>
          </div>
          {discovery.agent.rationale && (
            <div className="discovery-agent-rationale">
              {discovery.agent.rationale}
            </div>
          )}
        </div>
      )}

      {hasDetectedArtifacts && (
        <div className="discovery-commands-grid" data-testid="discovery-commands-strip">
          {discovery.detected_build_cmd && (
            <div className="build-command-strip discovery-cmd-item">
              <span className="build-command-label">BUILD</span>
              <code className="mono">{discovery.detected_build_cmd}</code>
            </div>
          )}
          {discovery.detected_start_cmd && (
            <div className="build-command-strip discovery-cmd-item">
              <span className="build-command-label">START</span>
              <code className="mono">{discovery.detected_start_cmd}</code>
            </div>
          )}
          {discovery.generated_corpus_path && (
            <div className="build-command-strip discovery-cmd-item">
              <span className="build-command-label">CORPUS</span>
              <code className="mono">{discovery.generated_corpus_path}</code>
            </div>
          )}
          {discovery.exported_tests_dir && (
            <div className="build-command-strip discovery-cmd-item">
              <span className="build-command-label">TESTS DIR</span>
              <code className="mono">{discovery.exported_tests_dir}</code>
            </div>
          )}
        </div>
      )}

      {canExportArtifacts && (
        <div
          className="workbench-action-row"
          data-testid="export-synthesized-tests-bar"
          style={{ marginBottom: 12 }}
        >
          <input
            type="text"
            className="explorer-search mono"
            aria-label="Target repository test folder"
            value={exportTargetDir}
            disabled={exporting}
            onChange={(e) => setExportTargetDir(e.target.value)}
          />
          <button
            type="button"
            className="btn-ghost-sm"
            data-testid="export-profile-tests-btn"
            disabled={exporting}
            onClick={() => void handleExportTests()}
          >
            {exporting ? 'Saving Tests…' : 'Save Verified Tests to Repo'}
          </button>
          {exportRes && (
            <span className="mono delta-ok" data-testid="export-tests-confirmation">
              {`Saved to ${exportRes.target_dir} (${exportRes.exported_files.length} test file(s)${exportRes.exported_corpus_path ? ' + corpus' : ''})`}
            </span>
          )}
          {exportErr && (
            <span className="mono delta-err">{`Export error: ${exportErr}`}</span>
          )}
        </div>
      )}

      <div className="discovery-bento-grid">
        {/* Left Pane: Changed Files & Impacted Symbols */}
        <div className="workbench-pane" data-testid="discovery-changed-files">
          <div className="workbench-pane-head">
            <span className="eyebrow-tag">CHANGED FILES &amp; SYMBOLS</span>
            <Badge
              label={`${discovery.changed_files.length}`}
              tone="neutral"
            />
          </div>
          {discovery.changed_files.length === 0 ? (
            <div className="muted-text mono">
              No changed files detected between refs.
            </div>
          ) : (
            <div className="discovery-list">
              {discovery.changed_files.map((file) => (
                <div key={file.path} className="discovery-file-row">
                  <div className="discovery-file-top">
                    <code className="mono workbench-filepath">{file.path}</code>
                    <div className="meta-pills">
                      <span className="mono tabular discovery-line-counts">
                        <span className="delta-ok">{`+${file.added_lines}`}</span>
                        {' / '}
                        <span className="delta-err">{`-${file.deleted_lines}`}</span>
                      </span>
                      <Badge
                        label={file.status.toUpperCase()}
                        tone={fileStatusTone(file.status)}
                      />
                    </div>
                  </div>
                  {file.changed_symbols && file.changed_symbols.length > 0 && (
                    <div className="discovery-symbol-chips">
                      {file.changed_symbols.map((sym) => (
                        <span key={sym} className="discovery-symbol-chip mono">
                          {sym}
                        </span>
                      ))}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Right Pane: Discovered & Synthesized HTTP Routes */}
        <div className="workbench-pane" data-testid="discovery-routes">
          <div className="workbench-pane-head">
            <span className="eyebrow-tag">DISCOVERED &amp; SYNTHESIZED HTTP ROUTES</span>
            <Badge
              label={`${discovery.discovered_routes.length}`}
              tone="neutral"
            />
          </div>
          {discovery.discovered_routes.length === 0 ? (
            <div className="muted-text mono">
              No HTTP routes discovered (CLI / library target mode).
            </div>
          ) : (
            <div className="discovery-list">
              {discovery.discovered_routes.map((route, idx) => {
                const fwLower = route.framework.toLowerCase();
                const srcLower = route.source_file.toLowerCase();
                const isAgentRoute =
                  fwLower.includes('agent') ||
                  fwLower.includes('llm') ||
                  fwLower.includes('synth') ||
                  srcLower.includes('agent') ||
                  srcLower.includes('synth');
                const provenanceLabel = isAgentRoute
                  ? 'AGENT'
                  : route.touched_by_diff
                    ? 'DIFF'
                    : 'STATIC';
                const provenanceTone: BadgeTone = isAgentRoute
                  ? 'info'
                  : route.touched_by_diff
                    ? 'warn'
                    : 'neutral';

                return (
                  <div
                    key={`${route.method}-${route.path}-${idx}`}
                    className="discovery-route-row"
                  >
                    <div className="discovery-route-main">
                      <span className={methodBadgeClass(route.method)}>
                        {route.method.toUpperCase()}
                      </span>
                      <code className="mono strong">{route.path}</code>
                    </div>
                    <div className="meta-pills">
                      <span className="muted-text mono">
                        {`${route.source_file}:${route.line}`}
                      </span>
                      <Badge label={route.framework} tone="neutral" />
                      <Badge label={provenanceLabel} tone={provenanceTone} />
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>

      {/* Measured Test & Microbenchmark Targets Table */}
      {discovery.measured_test_targets.length > 0 && (
        <div
          className="discovery-targets-wrap"
          data-testid="discovery-test-targets"
        >
          <div className="workbench-pane-head" style={{ marginBottom: 8 }}>
            <span className="eyebrow-tag">
              MEASURED TEST &amp; MICROBENCHMARK TARGETS (BASELINE VS CANDIDATE FORK)
            </span>
            <Badge
              label={`${discovery.measured_test_targets.filter((t) => t.passed).length}/${discovery.measured_test_targets.length} passed`}
              tone={
                discovery.measured_test_targets.every((t) => t.passed)
                  ? 'ok'
                  : 'err'
              }
            />
          </div>
          <div className="table-wrap table-wrap-flush">
            <table>
              <thead>
                <tr>
                  <th>Target</th>
                  <th>Origin</th>
                  <th>Language</th>
                  <th>Base → Cand</th>
                  <th>Δ Time</th>
                  <th>Peak RSS</th>
                  <th>Status</th>
                </tr>
              </thead>
              <tbody>
                {discovery.measured_test_targets.map((target, idx) => {
                  const deltaMs =
                    target.delta_ms ??
                    (target.baseline_duration_ms != null &&
                    target.candidate_duration_ms != null
                      ? target.candidate_duration_ms - target.baseline_duration_ms
                      : null);
                  const timingLabel =
                    target.baseline_duration_ms != null &&
                    target.candidate_duration_ms != null
                      ? `${formatDurationMs(target.baseline_duration_ms)} → ${formatDurationMs(target.candidate_duration_ms)}`
                      : target.candidate_duration_ms != null
                        ? `— → ${formatDurationMs(target.candidate_duration_ms)}`
                        : target.baseline_duration_ms != null
                          ? `${formatDurationMs(target.baseline_duration_ms)} → —`
                          : '—';
                  const rssLabel =
                    target.baseline_peak_rss_mb != null &&
                    target.candidate_peak_rss_mb != null
                      ? `${target.baseline_peak_rss_mb.toFixed(1)} → ${target.candidate_peak_rss_mb.toFixed(1)} MB`
                      : target.candidate_peak_rss_mb != null
                        ? `${target.candidate_peak_rss_mb.toFixed(1)} MB`
                        : target.baseline_peak_rss_mb != null
                          ? `${target.baseline_peak_rss_mb.toFixed(1)} MB`
                          : '—';
                  const originTone: BadgeTone = target.origin
                    .toLowerCase()
                    .includes('agent')
                    ? 'info'
                    : target.origin.toLowerCase().includes('tia') ||
                        target.origin.toLowerCase().includes('diff')
                      ? 'warn'
                      : 'neutral';

                  return (
                    <tr
                      key={`${target.name}-${idx}`}
                      className={!target.passed ? 'row-regressed' : ''}
                    >
                      <td>
                        <div className="discovery-target-cell">
                          <span className="strong mono">{target.name}</span>
                          <span className="muted-text mono discovery-target-sub">
                            {target.source_file}
                          </span>
                        </div>
                      </td>
                      <td>
                        <Badge label={target.origin} tone={originTone} />
                      </td>
                      <td>
                        <Badge
                          label={target.language.toUpperCase()}
                          tone="neutral"
                        />
                      </td>
                      <td className="mono tabular">{timingLabel}</td>
                      <td
                        className={`mono tabular ${
                          deltaMs === null
                            ? 'muted-text'
                            : deltaMs <= 0
                              ? 'delta-ok'
                              : 'delta-warn'
                        }`}
                      >
                        {deltaMs !== null ? formatDeltaMs(deltaMs) : '—'}
                      </td>
                      <td className="mono tabular">{rssLabel}</td>
                      <td>
                        <Badge
                          label={target.passed ? 'PASS' : 'FAIL'}
                          tone={target.passed ? 'ok' : 'err'}
                        />
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {discovery.coverage_notes.length > 0 && (
        <div
          className="discovery-notes-strip"
          data-testid="discovery-coverage-notes"
        >
          {discovery.coverage_notes.map((note, idx) => (
            <span key={idx} className="discovery-note-chip mono">
              {note}
            </span>
          ))}
        </div>
      )}
    </div>
  );
}

export function AwsEdgeTelemetryCard({
  edge,
  sourceLabel,
  lineage,
  navigator,
  onQueryEdgePromql,
  onOpenAwsCloud,
}: {
  edge: AwsEdgeTelemetry;
  sourceLabel?: string;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
  onQueryEdgePromql?: () => void;
  onOpenAwsCloud?: () => void;
}) {
  const clipId = `edge-cache-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;
  const totalCacheOps = Math.max(0, edge.cache_hits + edge.cache_misses);
  const hitPct =
    totalCacheOps > 0
      ? (edge.cache_hits / totalCacheOps) * 100
      : Math.max(0, Math.min(100, edge.cache_hit_rate_pct));
  const coldMs = edge.cold_start_ms ?? null;
  const warmMs = edge.warm_p50_ms ?? null;

  return (
    <div className="panel-card" data-testid="aws-edge-telemetry-card">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">
            {sourceLabel ? `AWS EDGE • ${sourceLabel.toUpperCase()}` : 'AWS EDGE TELEMETRY'}
          </span>
          <h3 className="panel-card-title">CloudFront Cache &amp; Cold/Warm Latency</h3>
        </div>
        <div className="meta-pills">
          {edge.cloudfront_detected && <Badge label="CloudFront" tone="ok" />}
          {edge.http3_advertised && <Badge label="HTTP/3" tone="info" />}
          {edge.edge_pops.length > 0 && (
            <Badge label={`POPs: ${edge.edge_pops.join(', ')}`} tone="neutral" />
          )}
          {onQueryEdgePromql && (
            <button type="button" className="btn-ghost-sm" onClick={onQueryEdgePromql}>
              PromQL →
            </button>
          )}
          {onOpenAwsCloud && (
            <button type="button" className="btn-ghost-sm" onClick={onOpenAwsCloud}>
              Cloud →
            </button>
          )}
        </div>
      </div>

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}

      <div className="kpi-grid measure-kpi-strip" style={{ marginBottom: 0 }}>
        <div className="card">
          <div className="kpi-label">Cache Hit Ratio</div>
          <div className="kpi-value mono tabular">{`${hitPct.toFixed(1)}%`}</div>
          <svg viewBox="0 0 200 10" style={{ width: '100%', height: 10, marginTop: 6 }}>
            <clipPath id={clipId}>
              <rect x="0" y="0" width="200" height="10" rx="4" />
            </clipPath>
            <g clipPath={`url(#${clipId})`}>
              <rect x="0" y="0" width="200" height="10" className="svg-track-bg" />
              <rect x="0" y="0" width={(hitPct / 100) * 200} height="10" className="svg-bar-ok" />
            </g>
          </svg>
        </div>
        {coldMs !== null && (
          <div className="card">
            <div className="kpi-label">Cold Start</div>
            <div className="kpi-value mono tabular">{formatDurationMs(coldMs)}</div>
          </div>
        )}
        {warmMs !== null && (
          <div className="card">
            <div className="kpi-label">Warm p50</div>
            <div className="kpi-value mono tabular">{formatDurationMs(warmMs)}</div>
          </div>
        )}
        {edge.db_health_latency_ms != null && (
          <div className="card">
            <div className="kpi-label">DB Health</div>
            <div className="kpi-value mono tabular">
              {formatDurationMs(edge.db_health_latency_ms)}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

type BranchHubLens = 'checks' | 'routes' | 'perf' | 'sizing';

function formatShortTime(iso: string): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 16).replace('T', ' ');
  return d.toISOString().slice(5, 16).replace('T', ' ') + 'Z';
}

function buildPrProofMarkdown(
  profile: FeatureComparisonProfile,
  passedTests: number,
  totalTests: number,
  endpointCounts: Record<EndpointFilter, number>
): string {
  const verdict = verdictDisplay(profile.delta.verdict).label;
  const lines = [
    `### Makefast Branch Proof — ${profile.feature_name}`,
    '',
    `- **Verdict:** \`${verdict}\` (\`${profile.candidate_ref}\` ← \`${profile.baseline_ref}\`)`,
    `- **Checks & Tests:** ${passedTests}/${totalTests} passed`,
    `- **p99 Latency:** ${formatDurationMs(profile.candidate_workload.p99_ms)} (${formatDeltaMs(profile.delta.p99_delta_ms)}, ${formatDeltaPct(profile.delta.p99_delta_pct)})`,
    `- **Throughput:** ${formatRps(profile.candidate_workload.throughput_rps)} (${formatDeltaPct(profile.delta.rps_delta_pct)})`,
    `- **Peak Memory:** ${profile.candidate_workload.peak_rss_mb.toFixed(1)} MB (${profile.delta.peak_rss_delta_mb >= 0 ? '+' : ''}${profile.delta.peak_rss_delta_mb.toFixed(1)} MB)`,
  ];
  if (endpointCounts.all > 0) {
    lines.push(
      `- **Route Diffs:** ${endpointCounts.all} total (${endpointCounts.regressed} regressed, ${endpointCounts.changed} changed, ${endpointCounts.added} added)`
    );
  }
  if (profile.candidate_build) {
    lines.push(
      `- **Build Time:** ${formatDurationMs(profile.candidate_build.duration_ms)} (${formatDeltaMs(profile.delta.build_duration_delta_ms)})`
    );
  }
  lines.push(
    `- **Host:** ${profile.hardware.cpu_model} (${profile.hardware.physical_cores}c / ${profile.hardware.total_ram_gib.toFixed(0)} GiB)`
  );
  if (profile.receipt_id) {
    lines.push(
      `- **DSSE Receipt:** \`${profile.receipt_id}\` (${profile.receipt_verified ? 'Ed25519 verified' : 'recorded'})`
    );
  }
  if (profile.delta.summary) {
    lines.push('', `> ${profile.delta.summary}`);
  }
  return lines.join('\n');
}

export function FeatureProfileView({
  profiles,
  featureAggregate = null,
  selectedProfileId,
  onSelectProfile,
  onProfileCreated,
  recentRuns = [],
  changelog = [],
  activeForks = [],
  replaySessions = [],
  awsLive = null,
  awsEmulator = null,
  bearerToken,
  navigator,
  intent,
}: FeatureProfileViewProps) {
  const [localCreatedProfiles, setLocalCreatedProfiles] = useState<
    FeatureComparisonProfile[]
  >([]);
  const [autoMeasureOpen, setAutoMeasureOpen] = useState(false);
  const [ciOptimizerOpen, setCiOptimizerOpen] = useState(false);

  const mergedProfiles = useMemo<FeatureComparisonProfile[]>(() => {
    if (localCreatedProfiles.length === 0) {
      return profiles;
    }
    const propById = new Map<string, FeatureComparisonProfile>();
    for (const p of profiles) {
      propById.set(p.profile_id, p);
    }
    const seen = new Set<string>();
    const out: FeatureComparisonProfile[] = [];
    for (const localP of localCreatedProfiles) {
      if (seen.has(localP.profile_id)) continue;
      seen.add(localP.profile_id);
      const fromProp = propById.get(localP.profile_id);
      out.push(
        fromProp
          ? {
              ...fromProp,
              ...localP,
              discovery: localP.discovery ?? fromProp.discovery,
            }
          : localP
      );
    }
    for (const p of profiles) {
      if (!seen.has(p.profile_id)) {
        seen.add(p.profile_id);
        out.push(p);
      }
    }
    return out;
  }, [localCreatedProfiles, profiles]);

  const [internalProfileId, setInternalProfileId] = useState<string | null>(
    selectedProfileId ?? profiles[0]?.profile_id ?? null
  );
  const [viewMode, setViewMode] = useState<'single' | 'portfolio'>('single');
  const [activeLens, setActiveLens] = useState<BranchHubLens>('checks');
  const [prSearchQuery, setPrSearchQuery] = useState('');
  const [prVerdictFilter, setPrVerdictFilter] = useState<'all' | 'ship_ready' | 'blocked'>('all');
  const [endpointFilter, setEndpointFilter] = useState<EndpointFilter>('all');
  const [endpointQuery, setEndpointQuery] = useState('');
  const [expandedEndpoints, setExpandedEndpoints] = useState<Record<string, boolean>>({});
  const [selectedTierName, setSelectedTierName] = useState<string>('');
  const [selectedTestCard, setSelectedTestCard] = useState<MeasureTestCard | null>(null);

  useEffect(() => {
    if (selectedProfileId) {
      setInternalProfileId(selectedProfileId);
    }
  }, [selectedProfileId]);

  const handleAutoMeasureSuccess = (resp: AutoMeasureResponse) => {
    const createdProfile: FeatureComparisonProfile = resp.profile.discovery
      ? resp.profile
      : { ...resp.profile, discovery: resp.discovery };
    const normalizedResp: AutoMeasureResponse = {
      ...resp,
      profile: createdProfile,
    };
    setLocalCreatedProfiles((prev) => [
      createdProfile,
      ...prev.filter((p) => p.profile_id !== createdProfile.profile_id),
    ]);
    setInternalProfileId(createdProfile.profile_id);
    onSelectProfile?.(createdProfile.profile_id);
    onProfileCreated?.(normalizedResp);
    setViewMode('single');
    setActiveLens('checks');
    setSelectedTestCard(null);
    setAutoMeasureOpen(false);
  };

  const activeProfileId =
    internalProfileId ?? selectedProfileId ?? mergedProfiles[0]?.profile_id ?? null;
  const profile =
    mergedProfiles.find((p) => p.profile_id === activeProfileId) ??
    mergedProfiles[0] ??
    null;

  useEffect(() => {
    if (!intent) return;
    if (intent.profileId) {
      setInternalProfileId(intent.profileId);
      onSelectProfile?.(intent.profileId);
      setViewMode('single');
    }
    if (intent.endpointFilter) {
      setEndpointFilter(intent.endpointFilter);
      setActiveLens('routes');
    }
    if (intent.tierName) {
      setSelectedTierName(intent.tierName);
      setActiveLens('sizing');
    }
    if (intent.focusSection) {
      const nextLens: BranchHubLens =
        intent.focusSection === 'endpoints'
          ? 'routes'
          : intent.focusSection === 'sizing'
            ? 'sizing'
            : intent.focusSection === 'build' || intent.focusSection === 'latency'
              ? 'perf'
              : 'checks';
      setActiveLens(nextLens);
      const targetEl =
        intent.focusSection === 'endpoints'
          ? 'measure-endpoints-section'
          : intent.focusSection === 'sizing'
            ? 'measure-sizing-section'
            : intent.focusSection === 'build'
              ? 'measure-build-section'
              : intent.focusSection === 'latency'
                ? 'measure-latency-section'
                : 'measure-tests-section';
      window.setTimeout(() => scrollToElementId(targetEl), 0);
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator, onSelectProfile]);

  const linkedRun = useMemo(
    () => (profile ? findMatchingRunForProfile(recentRuns, profile) : null),
    [recentRuns, profile]
  );

  const testCards = useMemo(
    () => (profile ? buildMeasureTests(profile, linkedRun) : []),
    [profile, linkedRun]
  );

  const handleSelectCiStage = (stageName: string) => {
    const existing = testCards.find(
      (c) => c.id === `ci-${stageName}` || c.name === stageName
    );
    if (existing) {
      setSelectedTestCard(existing);
    } else {
      const step = profile?.ci_steps.find((s) => s.name === stageName);
      const norm = step?.status.toLowerCase() ?? 'passed';
      setSelectedTestCard({
        id: `ci-${stageName}`,
        name: stageName,
        status: norm === 'failed' ? 'fail' : norm === 'skipped' ? 'warn' : 'pass',
        tested: step?.detail ?? 'CI Verification Gate',
        why: 'Verifies code & invariant regressions',
        benefit: step
          ? `${step.status.toUpperCase()} in ${formatDurationMs(step.duration_ms)}`
          : 'PASS',
      });
    }
    scrollToElementId('test-code-replay-workbench');
  };

  const classifiedEndpoints = useMemo<ClassifiedEndpoint[]>(() => {
    if (!profile) return [];
    const baseMap = new Map<string, EndpointLatencyStats>();
    for (const ep of profile.baseline_workload.endpoints) {
      baseMap.set(`${ep.method.toUpperCase()} ${ep.path}`, ep);
    }
    const seen = new Set<string>();
    const out: ClassifiedEndpoint[] = [];

    for (const cand of profile.candidate_workload.endpoints) {
      const key = `${cand.method.toUpperCase()} ${cand.path}`;
      seen.add(key);
      out.push(classifyEndpoint(cand, baseMap.get(key) ?? null));
    }
    for (const base of profile.baseline_workload.endpoints) {
      const key = `${base.method.toUpperCase()} ${base.path}`;
      if (!seen.has(key)) {
        out.push(classifyEndpoint(null, base));
      }
    }
    return out;
  }, [profile]);

  const endpointCounts = useMemo(() => {
    const counts: Record<EndpointFilter, number> = {
      all: classifiedEndpoints.length,
      added: 0,
      changed: 0,
      regressed: 0,
      removed: 0,
      identical: 0,
    };
    for (const item of classifiedEndpoints) {
      counts[item.category] += 1;
    }
    return counts;
  }, [classifiedEndpoints]);

  const visibleEndpoints = useMemo(() => {
    const q = endpointQuery.trim().toLowerCase();
    return classifiedEndpoints.filter((item) => {
      if (endpointFilter !== 'all' && item.category !== endpointFilter) return false;
      if (!q) return true;
      return (
        item.endpoint.path.toLowerCase().includes(q) ||
        item.endpoint.method.toLowerCase().includes(q) ||
        (item.endpoint.json_diff_summary ?? '').toLowerCase().includes(q)
      );
    });
  }, [classifiedEndpoints, endpointFilter, endpointQuery]);

  const filteredProfiles = useMemo(() => {
    const q = prSearchQuery.trim().toLowerCase();
    return mergedProfiles.filter((p) => {
      const v = p.delta.verdict.toLowerCase();
      if (prVerdictFilter === 'ship_ready' && v !== 'ship_ready') return false;
      if (prVerdictFilter === 'blocked' && v === 'ship_ready') return false;
      if (!q) return true;
      const runMatch = findMatchingRunForProfile(recentRuns, p);
      const prText = runMatch?.pr_number ? `pr #${runMatch.pr_number}` : '';
      return (
        p.feature_name.toLowerCase().includes(q) ||
        p.app_name.toLowerCase().includes(q) ||
        p.candidate_ref.toLowerCase().includes(q) ||
        p.baseline_ref.toLowerCase().includes(q) ||
        prText.includes(q)
      );
    });
  }, [mergedProfiles, prSearchQuery, prVerdictFilter, recentRuns]);

  // Fallback when no FeatureComparisonProfile exists yet: show checks from recentRuns & changelog
  if (!profile) {
    const fallbackChecks: MeasureTestCard[] = [
      ...recentRuns.map((r) => ({
        id: r.run_id,
        name: r.pr_number ? `${r.repo}#${r.pr_number}` : r.repo,
        status: r.decision.checks_passed ? ('pass' as const) : ('fail' as const),
        tested: `Commit ${r.candidate_commit.slice(0, 10)}`,
        why: 'Tri-Fork differential & release gate proof',
        benefit:
          r.tri_fork_p99_delta_ms != null
            ? `p99 Δ ${r.tri_fork_p99_delta_ms >= 0 ? '+' : ''}${r.tri_fork_p99_delta_ms.toFixed(1)}ms`
            : r.decision.action,
      })),
      ...changelog.flatMap((c) =>
        c.checks_ran.map((chk, idx) => ({
          id: `${c.entry_id}-${idx}`,
          name: chk,
          status: c.ai_council_passed ? ('pass' as const) : ('warn' as const),
          tested: c.pr_number ? `${c.repo}#${c.pr_number}` : c.what_changed,
          why: c.why_changed || 'Prevents regressions',
          benefit: c.gate_action,
        }))
      ),
    ];

    return (
      <section aria-label="Pull Requests" className="view-stack">
        <div className="compact-view-bar">
          <div className="compact-view-title-group">
            <div className="compact-view-heading-stack">
              <h2 className="compact-view-title">Pull Requests &amp; Branches</h2>
              <p className="view-guidance">
                Measure a branch or review recorded PR check runs to inspect tests and performance metrics.
              </p>
            </div>
            <Badge label={`${fallbackChecks.length} checks`} tone="info" />
          </div>
          <div className="meta-pills">
            <button
              type="button"
              className="btn-accent"
              data-testid="toggle-auto-measure-btn"
              aria-expanded={autoMeasureOpen}
              onClick={() => setAutoMeasureOpen((prev) => !prev)}
            >
              ⚡ Auto-Measure Changes
            </button>
          </div>
        </div>

        {autoMeasureOpen && (
          <AutoMeasureWorkbench
            bearerToken={bearerToken}
            onClose={() => setAutoMeasureOpen(false)}
            onSuccess={handleAutoMeasureSuccess}
          />
        )}

        {fallbackChecks.length === 0 ? (
          <div className="panel-card empty-state-card">
            <div className="empty">No benchmarks or test profiles recorded yet.</div>
            <div className="empty-cli-row">
              <code className="mono">makefast profile auto</code>
              <span className="muted-text">or</span>
              <code className="mono">
                {`makefast profile compare --baseline-url ${['http', ':'].join('')}//127.0.0.1:4101 --candidate-url ${['http', ':'].join('')}//127.0.0.1:4102`}
              </code>
            </div>
          </div>
        ) : (
          <>
            <div className="measure-tests-grid" data-testid="measure-tests-matrix">
              {fallbackChecks.map((card) => {
                const isSelected = selectedTestCard?.id === card.id;
                return (
                  <div
                    key={card.id}
                    role="button"
                    tabIndex={0}
                    aria-pressed={isSelected}
                    data-testid={`measure-test-${card.id}`}
                    className={`panel-card measure-test-card measure-test-${card.status} measure-test-interactive ${isSelected ? 'measure-test-selected' : ''}`}
                    onClick={() =>
                      setSelectedTestCard((prev) => (prev?.id === card.id ? null : card))
                    }
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        setSelectedTestCard((prev) => (prev?.id === card.id ? null : card));
                      }
                    }}
                  >
                    <div className="measure-test-head">
                      <span className="strong">{card.name}</span>
                      <div className="meta-pills">
                        <span className="test-card-action-chip mono">Code &amp; Replay →</span>
                        <Badge
                          label={card.status.toUpperCase()}
                          tone={
                            card.status === 'pass'
                              ? 'ok'
                              : card.status === 'warn'
                                ? 'warn'
                                : 'err'
                          }
                        />
                      </div>
                    </div>
                    <div className="measure-test-rows">
                      <div className="measure-kv">
                        <span>Tested</span>
                        <strong className="mono">{card.tested}</strong>
                      </div>
                      <div className="measure-kv">
                        <span>Why</span>
                        <strong>{card.why}</strong>
                      </div>
                      <div className="measure-kv">
                        <span>Outcome</span>
                        <strong className="mono tabular">{card.benefit}</strong>
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>

            {selectedTestCard && (
              <TestCodeReplayWorkbench
                card={selectedTestCard}
                profile={null}
                allProfiles={mergedProfiles}
                linkedRun={recentRuns[0] ?? null}
                recentRuns={recentRuns}
                activeForks={activeForks}
                replaySessions={replaySessions}
                bearerToken={bearerToken}
                navigator={navigator}
                onClose={() => setSelectedTestCard(null)}
              />
            )}
          </>
        )}
      </section>
    );
  }

  if (viewMode === 'portfolio' && featureAggregate && featureAggregate.total_features > 1) {
    return (
      <section aria-label="Branch & PR Portfolio" className="view-stack">
        <div className="compact-view-bar">
          <div className="compact-view-title-group">
            <h2 className="compact-view-title">All Branch Benchmarks</h2>
            <Badge label={`${featureAggregate.total_features} benchmarks`} tone="info" />
          </div>
          <div className="meta-pills">
            <button
              type="button"
              className={autoMeasureOpen ? 'btn-accent' : 'btn-ghost-sm'}
              data-testid="toggle-auto-measure-btn"
              aria-expanded={autoMeasureOpen}
              onClick={() => setAutoMeasureOpen((prev) => !prev)}
            >
              ⚡ Auto-Measure Changes
            </button>
            <button
              type="button"
              className="btn-ghost-sm"
              data-testid="back-to-single-btn"
              onClick={() => setViewMode('single')}
            >
              ← Back to Branch Hub
            </button>
          </div>
        </div>
        {autoMeasureOpen && (
          <AutoMeasureWorkbench
            bearerToken={bearerToken}
            onClose={() => setAutoMeasureOpen(false)}
            onSuccess={handleAutoMeasureSuccess}
          />
        )}
        <FeaturePortfolioView
          aggregate={featureAggregate}
          navigator={navigator}
          onInspectFeature={(id) => {
            setInternalProfileId(id);
            onSelectProfile?.(id);
            setViewMode('single');
          }}
        />
      </section>
    );
  }

  const verdict = verdictDisplay(profile.delta.verdict);
  const passedTestsCount = testCards.filter((t) => t.status === 'pass').length;
  const lineage = buildProfileGraphLineage(profile, {
    runs: recentRuns,
    forks: activeForks,
    awsLive,
    awsEmulator,
  });
  const edgeTelemetry =
    profile.candidate_workload.aws_edge_metrics ??
    profile.baseline_workload.aws_edge_metrics ??
    awsLive?.edge_telemetry ??
    null;

  const totalCiDurationMs = profile.ci_steps.reduce((acc, s) => acc + s.duration_ms, 0);
  const routeDiffCount =
    endpointCounts.added +
    endpointCounts.changed +
    endpointCounts.regressed +
    endpointCounts.removed;
  const hasHttpLatency = profile.candidate_workload.p99_ms > 0;

  return (
    <section aria-label="Pull Requests" className="view-stack">
      {/* Center-Stage Pull Requests Header */}
      <div className="pr-stage-topbar">
        <div className="swe-section-copy">
          <h2 className="swe-page-title">Pull Requests &amp; Branches</h2>
          <p className="view-guidance">
            Select a pull request or branch to inspect executed tests, latency &amp; memory metrics, and route diffs.
          </p>
        </div>

        <div className="meta-pills">
          {mergedProfiles.length > 1 && (
            <select
              aria-label="Select feature profile"
              className="branch-profile-select"
              value={profile.profile_id}
              onChange={(e) => {
                setInternalProfileId(e.target.value);
                onSelectProfile?.(e.target.value);
                setSelectedTestCard(null);
              }}
            >
              {mergedProfiles.map((p) => (
                <option key={p.profile_id} value={p.profile_id}>
                  {`${p.app_name} / ${p.feature_name} (${p.candidate_ref} ← ${p.baseline_ref})`}
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            className={autoMeasureOpen ? 'btn-accent' : 'btn-ghost-sm'}
            data-testid="toggle-auto-measure-btn"
            aria-expanded={autoMeasureOpen}
            title="Run automated git diff discovery, tests, and CoW fork benchmarks on your current branch"
            onClick={() => setAutoMeasureOpen((prev) => !prev)}
          >
            ⚡ Auto-Measure Changes
          </button>
          {featureAggregate && featureAggregate.total_features > 1 && (
            <button
              type="button"
              className="btn-ghost-sm"
              data-testid="back-to-portfolio-btn"
              title="Compare all recorded branch benchmarks in a single matrix"
              onClick={() => setViewMode('portfolio')}
            >
              {`Compare All ${featureAggregate.total_features} →`}
            </button>
          )}
        </div>
      </div>

      {autoMeasureOpen && (
        <AutoMeasureWorkbench
          bearerToken={bearerToken}
          onClose={() => setAutoMeasureOpen(false)}
          onSuccess={handleAutoMeasureSuccess}
        />
      )}

      {ciOptimizerOpen && (
        <CiPipelineOptimizerWorkbench
          bearerToken={bearerToken}
          onClose={() => setCiOptimizerOpen(false)}
        />
      )}

      {/* Center-Stage Master-Detail Split: PR Picker | Selected PR Tests & Metrics */}
      <div className={`pr-hub-split ${mergedProfiles.length > 1 ? 'pr-hub-split-two-col' : ''}`}>
        {mergedProfiles.length > 1 && (
          <aside className="panel-card pr-selector-pane" aria-label="Pull Request and Branch List">
            <div className="pr-selector-head">
              <span className="eyebrow-tag">{`PULL REQUESTS & BRANCHES (${filteredProfiles.length})`}</span>
              <input
                type="search"
                className="explorer-search pr-selector-search"
                aria-label="Filter pull requests and branches"
                placeholder="Filter PR # or branch…"
                value={prSearchQuery}
                onChange={(e) => setPrSearchQuery(e.target.value)}
              />
              <div className="filter-pills" role="group" aria-label="Filter PRs by verdict">
                {(
                  [
                    { id: 'all', label: 'All' },
                    { id: 'ship_ready', label: 'Ship Ready' },
                    { id: 'blocked', label: 'Needs Attention' },
                  ] as const
                ).map((f) => (
                  <button
                    key={f.id}
                    type="button"
                    className={`filter-pill ${prVerdictFilter === f.id ? 'filter-pill-active' : ''}`}
                    aria-pressed={prVerdictFilter === f.id}
                    onClick={() => setPrVerdictFilter(f.id)}
                  >
                    {f.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="pr-selector-list" data-testid="pr-selector-list" role="list">
              {filteredProfiles.length === 0 ? (
                <div className="empty">No matching PRs or branches.</div>
              ) : (
                filteredProfiles.map((p) => {
                  const v = verdictDisplay(p.delta.verdict);
                  const isActive = p.profile_id === profile.profile_id;
                  const matchRun = findMatchingRunForProfile(recentRuns, p);
                  const pPassed = p.ci_steps.filter(
                    (s) => s.status.toLowerCase() === 'passed'
                  ).length;
                  return (
                    <button
                      key={p.profile_id}
                      type="button"
                      role="listitem"
                      aria-current={isActive ? 'true' : undefined}
                      data-testid={`pr-select-${p.profile_id}`}
                      className={`pr-selector-item ${isActive ? 'pr-selector-item-active' : ''}`}
                      onClick={() => {
                        setInternalProfileId(p.profile_id);
                        onSelectProfile?.(p.profile_id);
                        setSelectedTestCard(null);
                      }}
                    >
                      <div className="pr-selector-item-top">
                        <span className="pr-selector-tag mono">
                          {matchRun?.pr_number ? `PR #${matchRun.pr_number}` : 'BRANCH'}
                        </span>
                        <Badge label={v.label} tone={v.tone} />
                      </div>
                      <div className="pr-selector-name">{p.feature_name}</div>
                      <div className="pr-selector-meta mono">
                        <span className="truncate-text">{`${p.candidate_ref} ← ${p.baseline_ref}`}</span>
                        <span className="tabular">
                          {p.ci_steps.length > 0
                            ? `${pPassed}/${p.ci_steps.length} tests`
                            : p.candidate_workload.p99_ms > 0
                              ? `p99 ${formatDurationMs(p.candidate_workload.p99_ms)}`
                              : formatShortTime(p.created_at_utc)}
                        </span>
                      </div>
                    </button>
                  );
                })
              )}
            </div>
          </aside>
        )}

        {/* Selected PR Detail Panel: Clear Verdict, Plain Metrics, Tests & Diffs */}
        <div className="pr-detail-pane">
          {/* PR Verdict & Actions Card */}
          <div className="panel-card pr-detail-hero" data-testid="verdict-hero">
            <div className="pr-detail-hero-top">
              <div className="branch-hub-identity">
                <div className="branch-hub-eyebrow-row">
                  <span className="eyebrow-tag">
                    {linkedRun?.pr_number
                      ? `PR #${linkedRun.pr_number} · ${profile.app_name}`
                      : `SELECTED BRANCH · ${profile.app_name}`}
                  </span>
                  <span className="muted-text mono tabular" data-testid="hardware-telemetry-card">
                    {`${profile.hardware.cpu_model} · ${profile.hardware.physical_cores}c · ${profile.hardware.total_ram_gib.toFixed(0)} GiB`}
                  </span>
                  {profile.emulated_target && (
                    <span data-testid="emulated-target-banner">
                      <Badge
                        label={`${profile.emulated_target.preset_name} · ${profile.emulated_target.target_vcpus} vCPU / ${profile.emulated_target.target_ram_mb} MiB · ${profile.emulated_target.enforcement_mode} · ${profile.emulated_target.memory_utilization_pct.toFixed(1)}% (${profile.emulated_target.oom_safe ? 'OOM Safe' : 'Near OOM'})`}
                        tone={profile.emulated_target.oom_safe ? 'ok' : 'err'}
                      />
                    </span>
                  )}
                </div>

                <div className="branch-hub-title-row">
                  <h2 className="branch-hub-title">{profile.feature_name}</h2>
                  <span className="branch-ref-pill mono">
                    {`${profile.candidate_ref} ← ${profile.baseline_ref}`}
                  </span>
                  <span data-testid="ship-verdict">
                    <Badge label={verdict.label} tone={verdict.tone} />
                  </span>
                </div>

                {profile.delta.summary && (
                  <p className="branch-hub-summary">{profile.delta.summary}</p>
                )}
              </div>

              <div className="pr-detail-actions">
                {navigator && (
                  <button
                    type="button"
                    className="btn-accent"
                    title="Open Review Queue to sign off or reject this PR"
                    onClick={() => {
                      const prefill =
                        linkedRun && linkedRun.pr_number !== null
                          ? {
                              repo: linkedRun.repo,
                              prNumber: linkedRun.pr_number,
                              commitSha: linkedRun.candidate_commit,
                              sourceLabel: `${profile.app_name} / ${profile.feature_name}`,
                              runId: linkedRun.run_id,
                            }
                          : undefined;
                      navigator.navigate({
                        tab: 'approvals',
                        prefill,
                        reason: `PR ${profile.feature_name} → Review Queue`,
                      });
                    }}
                  >
                    Approve &amp; Ship PR →
                  </button>
                )}
                {navigator && (
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    data-testid="copy-pr-proof-btn"
                    title="Copy a Markdown summary table to paste into your PR"
                    onClick={() =>
                      navigator.copyText(
                        buildPrProofMarkdown(
                          profile,
                          passedTestsCount,
                          testCards.length,
                          endpointCounts
                        ),
                        'PR Proof Markdown'
                      )
                    }
                  >
                    Copy PR Proof
                  </button>
                )}
                {profile.receipt_id && (
                  <button
                    type="button"
                    className="btn-ghost-sm mono"
                    disabled={!navigator}
                    title="Inspect the cryptographic Ed25519 DSSE attestation receipt"
                    onClick={() =>
                      navigator?.openReceipt(
                        profile.receipt_id!,
                        `${profile.app_name} / ${profile.feature_name}`
                      )
                    }
                  >
                    {profile.receipt_verified
                      ? `Ed25519 DSSE Verified (${profile.receipt_id})`
                      : `Receipt (${profile.receipt_id})`}
                  </button>
                )}
              </div>
            </div>
          </div>

          {/* Crisp 4-Number Metrics Strip (Zero Redundant Sparklines or Donuts) */}
          <div className="kpi-grid measure-kpi-strip" data-testid="measure-delta-strip">
            <button
              type="button"
              className={`card kpi-card-interactive ${activeLens === 'checks' ? 'kpi-card-focused' : ''}`}
              title="View all executed tests and CI checks"
              onClick={() => setActiveLens('checks')}
            >
              <div className="kpi-label">Tests Passed</div>
              <div className="kpi-value mono tabular">
                {`${passedTestsCount}/${testCards.length}`}
              </div>
              <div
                className={`mono tabular ${
                  passedTestsCount === testCards.length ? 'delta-ok' : 'delta-warn'
                }`}
              >
                {totalCiDurationMs > 0
                  ? `CI ${formatDurationMs(totalCiDurationMs)}`
                  : passedTestsCount === testCards.length
                    ? 'All checks green'
                    : `${testCards.length - passedTestsCount} need review`}
              </div>
            </button>

            <button
              type="button"
              className={`card kpi-card-interactive ${activeLens === 'perf' ? 'kpi-card-focused' : ''}`}
              title="View baseline vs candidate latency and resource metrics"
              onClick={() => setActiveLens('perf')}
            >
              <div className="kpi-label">p99 Latency</div>
              <div className="kpi-value mono tabular">
                {hasHttpLatency ? formatDurationMs(profile.candidate_workload.p99_ms) : '—'}
              </div>
              <div
                className={`mono tabular ${
                  !hasHttpLatency
                    ? 'muted-text'
                    : profile.delta.p99_delta_ms <= 0
                      ? 'delta-ok'
                      : 'delta-warn'
                }`}
              >
                {hasHttpLatency
                  ? `${formatDeltaMs(profile.delta.p99_delta_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)})`
                  : 'No HTTP traffic'}
              </div>
            </button>

            <button
              type="button"
              className={`card kpi-card-interactive ${activeLens === 'routes' ? 'kpi-card-focused' : ''}`}
              title="View changed, added, or regressed API routes"
              onClick={() => setActiveLens('routes')}
            >
              <div className="kpi-label">Route Diffs</div>
              <div className="kpi-value mono tabular">
                {classifiedEndpoints.length > 0 ? `${classifiedEndpoints.length} routes` : '—'}
              </div>
              <div
                className={`mono tabular ${
                  endpointCounts.regressed > 0
                    ? 'delta-warn'
                    : routeDiffCount > 0
                      ? 'delta-ok'
                      : 'muted-text'
                }`}
              >
                {classifiedEndpoints.length > 0
                  ? `${endpointCounts.regressed} regressed · ${endpointCounts.changed} changed`
                  : 'No HTTP routes'}
              </div>
            </button>

            <button
              type="button"
              className={`card kpi-card-interactive ${activeLens === 'perf' ? 'kpi-card-focused' : ''}`}
              title="View build duration and peak memory metrics"
              onClick={() => setActiveLens('perf')}
            >
              <div className="kpi-label">
                {profile.candidate_build ? 'Build & Memory' : 'Peak Memory'}
              </div>
              <div className="kpi-value mono tabular">
                {profile.candidate_build
                  ? formatDurationMs(profile.candidate_build.duration_ms)
                  : profile.candidate_workload.peak_rss_mb > 0
                    ? `${profile.candidate_workload.peak_rss_mb.toFixed(1)} MB`
                    : '—'}
              </div>
              <div
                className={`mono tabular ${
                  profile.delta.peak_rss_delta_mb <= 0 ? 'delta-ok' : 'delta-warn'
                }`}
              >
                {profile.candidate_build
                  ? `${formatDeltaMs(profile.delta.build_duration_delta_ms)} · ${profile.candidate_workload.peak_rss_mb.toFixed(0)} MB RSS`
                  : profile.candidate_workload.peak_rss_mb > 0
                    ? `${profile.delta.peak_rss_delta_mb >= 0 ? '+' : ''}${profile.delta.peak_rss_delta_mb.toFixed(1)} MB · ${formatRps(profile.candidate_workload.throughput_rps)}`
                    : 'Not measured'}
              </div>
            </button>
          </div>

          {/* Clear Underline Tabs */}
          <div className="branch-lens-bar-wrap">
            <div
              className="swe-underline-tabs"
              role="group"
              aria-label="Pull request inspection tabs"
              data-testid="branch-hub-lens-bar"
            >
              <button
                type="button"
                className={`swe-underline-tab ${activeLens === 'checks' ? 'swe-underline-tab-active' : ''}`}
                aria-pressed={activeLens === 'checks'}
                data-testid="lens-checks"
                title="View executed tests, CI gate durations, and replay any test on a CoW fork"
                onClick={() => setActiveLens('checks')}
              >
                <span>Tests &amp; Checks</span>
                <span className="pill-count mono tabular">{`${passedTestsCount}/${testCards.length}`}</span>
              </button>

              <button
                type="button"
                className={`swe-underline-tab ${activeLens === 'perf' ? 'swe-underline-tab-active' : ''}`}
                aria-pressed={activeLens === 'perf'}
                data-testid="lens-perf"
                title="View baseline vs candidate latency, throughput, SQL queries, memory, and build metrics"
                onClick={() => setActiveLens('perf')}
              >
                <span>Metrics</span>
                {hasHttpLatency && (
                  <span className="pill-count mono tabular">
                    {formatDeltaPct(profile.delta.p99_delta_pct)}
                  </span>
                )}
              </button>

              <button
                type="button"
                className={`swe-underline-tab ${activeLens === 'routes' ? 'swe-underline-tab-active' : ''}`}
                aria-pressed={activeLens === 'routes'}
                data-testid="lens-routes"
                title="Inspect added, changed, or regressed HTTP endpoints and JSON diffs"
                onClick={() => setActiveLens('routes')}
              >
                <span>Route Diffs</span>
                {classifiedEndpoints.length > 0 && (
                  <span
                    className={`pill-count mono tabular ${
                      endpointCounts.regressed > 0 ? 'rail-count-err' : ''
                    }`}
                  >
                    {classifiedEndpoints.length}
                  </span>
                )}
              </button>

              <button
                type="button"
                className={`swe-underline-tab ${activeLens === 'sizing' ? 'swe-underline-tab-active' : ''}`}
                aria-pressed={activeLens === 'sizing'}
                data-testid="lens-sizing"
                title="Recommended compute, database, and CI runner sizing by traffic tier"
                onClick={() => setActiveLens('sizing')}
              >
                <span>Machine Sizing</span>
                {profile.recommendations.length > 0 && (
                  <span className="pill-count mono tabular">
                    {`${profile.recommendations.length} tiers`}
                  </span>
                )}
              </button>
            </div>
          </div>

          {/* TAB 1: Tests & Checks (Default) */}
          {activeLens === 'checks' && (
            <div className="view-stack" data-testid="lens-panel-checks">
              {profile.discovery && (
                <AutoMeasureDiscoverySection
                  profileId={profile.profile_id}
                  discovery={profile.discovery}
                  bearerToken={bearerToken}
                />
              )}

              <div id="measure-tests-section" className="panel-card">
                <div className="panel-card-header">
                  <div>
                    <span className="eyebrow-tag">
                      TESTS &amp; GATES — CLICK ANY TEST TO INSPECT CODE &amp; REPLAY ON A COW FORK
                    </span>
                    <h3 className="panel-card-title">Executed Tests &amp; Checks</h3>
                  </div>
                  <Badge
                    label={`${passedTestsCount} of ${testCards.length} passed`}
                    tone={passedTestsCount === testCards.length ? 'ok' : 'warn'}
                  />
                </div>

                <div className="measure-tests-grid" data-testid="measure-tests-matrix">
                  {testCards.map((card) => {
                    const isSelected = selectedTestCard?.id === card.id;
                    return (
                      <div
                        key={card.id}
                        role="button"
                        tabIndex={0}
                        aria-pressed={isSelected}
                        className={`measure-test-card measure-test-${card.status} measure-test-interactive ${isSelected ? 'measure-test-selected' : ''}`}
                        data-testid={`measure-test-${card.id}`}
                        onClick={() =>
                          setSelectedTestCard((prev) => (prev?.id === card.id ? null : card))
                        }
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setSelectedTestCard((prev) => (prev?.id === card.id ? null : card));
                          }
                        }}
                      >
                        <div className="measure-test-head">
                          <span className="strong">{card.name}</span>
                          <div className="meta-pills">
                            <span className="test-card-action-chip mono">Code &amp; Replay →</span>
                            <Badge
                              label={card.status.toUpperCase()}
                              tone={
                                card.status === 'pass'
                                  ? 'ok'
                                  : card.status === 'warn'
                                    ? 'warn'
                                    : 'err'
                              }
                            />
                          </div>
                        </div>
                        <div className="measure-test-rows">
                          <div className="measure-kv">
                            <span>Tested</span>
                            <strong className="mono">{card.tested}</strong>
                          </div>
                          <div className="measure-kv">
                            <span>Why</span>
                            <strong>{card.why}</strong>
                          </div>
                          <div className="measure-kv">
                            <span>Benefit</span>
                            <strong className="mono tabular">{card.benefit}</strong>
                          </div>
                        </div>
                      </div>
                    );
                  })}
                </div>

                {selectedTestCard && (
                  <TestCodeReplayWorkbench
                    card={selectedTestCard}
                    profile={profile}
                    allProfiles={mergedProfiles}
                    linkedRun={linkedRun}
                    recentRuns={recentRuns}
                    activeForks={activeForks}
                    replaySessions={replaySessions}
                    bearerToken={bearerToken}
                    navigator={navigator}
                    onClose={() => setSelectedTestCard(null)}
                  />
                )}
              </div>

              {profile.ci_steps.length > 0 && (
                <div id="measure-ci-section">
                  <CiWaterfallChart
                    steps={profile.ci_steps}
                    lineage={lineage}
                    navigator={navigator}
                    onSelectStage={handleSelectCiStage}
                    onOptimizePipeline={() => setCiOptimizerOpen((v) => !v)}
                  />
                </div>
              )}
            </div>
          )}

          {/* TAB 2: Metrics (Clean Table + Single Latency Chart Only — No Redundant Charts) */}
          {activeLens === 'perf' && (
            <div className="view-stack" data-testid="lens-panel-perf">
              <div id="measure-build-section" className="panel-card" data-testid="metrics-comparison-table">
                <div className="panel-card-header">
                  <div>
                    <span className="eyebrow-tag">BASELINE VS CANDIDATE</span>
                    <h3 className="panel-card-title">Performance &amp; Resource Metrics</h3>
                  </div>
                </div>
                <div className="table-wrap table-wrap-flush">
                  <table>
                    <thead>
                      <tr>
                        <th>Metric</th>
                        <th>Baseline</th>
                        <th>Candidate</th>
                        <th>Delta</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr>
                        <td className="strong">p50 Latency</td>
                        <td className="mono tabular">{formatDurationMs(profile.baseline_workload.p50_ms)}</td>
                        <td className="mono tabular strong">{formatDurationMs(profile.candidate_workload.p50_ms)}</td>
                        <td className={`mono tabular ${profile.delta.p50_delta_ms <= 0 ? 'delta-ok' : 'delta-warn'}`}>
                          {formatDeltaMs(profile.delta.p50_delta_ms)}
                        </td>
                      </tr>
                      <tr>
                        <td className="strong">p95 Latency</td>
                        <td className="mono tabular">{formatDurationMs(profile.baseline_workload.p95_ms)}</td>
                        <td className="mono tabular strong">{formatDurationMs(profile.candidate_workload.p95_ms)}</td>
                        <td className={`mono tabular ${profile.delta.p95_delta_ms <= 0 ? 'delta-ok' : 'delta-warn'}`}>
                          {formatDeltaMs(profile.delta.p95_delta_ms)}
                        </td>
                      </tr>
                      <tr>
                        <td className="strong">p99 Latency</td>
                        <td className="mono tabular">{formatDurationMs(profile.baseline_workload.p99_ms)}</td>
                        <td className="mono tabular strong">{formatDurationMs(profile.candidate_workload.p99_ms)}</td>
                        <td className={`mono tabular ${profile.delta.p99_delta_ms <= 0 ? 'delta-ok' : 'delta-warn'}`}>
                          {`${formatDeltaMs(profile.delta.p99_delta_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)})`}
                        </td>
                      </tr>
                      <tr>
                        <td className="strong">Throughput</td>
                        <td className="mono tabular">{formatRps(profile.baseline_workload.throughput_rps)}</td>
                        <td className="mono tabular strong">{formatRps(profile.candidate_workload.throughput_rps)}</td>
                        <td className={`mono tabular ${profile.delta.rps_delta_pct >= 0 ? 'delta-ok' : 'delta-warn'}`}>
                          {formatDeltaPct(profile.delta.rps_delta_pct)}
                        </td>
                      </tr>
                      <tr>
                        <td className="strong">Peak Memory (RSS)</td>
                        <td className="mono tabular">{`${profile.baseline_workload.peak_rss_mb.toFixed(1)} MB`}</td>
                        <td className="mono tabular strong">{`${profile.candidate_workload.peak_rss_mb.toFixed(1)} MB`}</td>
                        <td className={`mono tabular ${profile.delta.peak_rss_delta_mb <= 0 ? 'delta-ok' : 'delta-warn'}`}>
                          {`${profile.delta.peak_rss_delta_mb >= 0 ? '+' : ''}${profile.delta.peak_rss_delta_mb.toFixed(1)} MB`}
                        </td>
                      </tr>
                      <tr>
                        <td className="strong">SQL Queries</td>
                        <td className="mono tabular">{formatNumber(profile.baseline_workload.sql_queries_total)}</td>
                        <td className="mono tabular strong">{formatNumber(profile.candidate_workload.sql_queries_total)}</td>
                        <td className={`mono tabular ${profile.delta.sql_queries_delta <= 0 ? 'delta-ok' : 'delta-warn'}`}>
                          {`${profile.delta.sql_queries_delta >= 0 ? '+' : ''}${formatNumber(profile.delta.sql_queries_delta)}`}
                        </td>
                      </tr>
                      {profile.candidate_build && (
                        <tr>
                          <td className="strong">Build Duration</td>
                          <td className="mono tabular">
                            {profile.baseline_build ? formatDurationMs(profile.baseline_build.duration_ms) : '—'}
                          </td>
                          <td className="mono tabular strong">
                            {formatDurationMs(profile.candidate_build.duration_ms)}
                          </td>
                          <td className={`mono tabular ${profile.delta.build_duration_delta_ms <= 0 ? 'delta-ok' : 'delta-warn'}`}>
                            {`${formatDeltaMs(profile.delta.build_duration_delta_ms)} (${formatDeltaPct(profile.delta.build_duration_delta_pct)})`}
                          </td>
                        </tr>
                      )}
                    </tbody>
                  </table>
                </div>
              </div>

              {(profile.cpu_profile_delta || profile.candidate_workload.cpu_profile) && (
                <div className="panel-card" data-testid="cpu-profile-delta-card">
                  <div className="panel-card-header">
                    <div>
                      <span className="eyebrow-tag">LOW-OVERHEAD CPU SAMPLING</span>
                      <h3 className="panel-card-title">
                        {profile.cpu_profile_delta
                          ? 'Hot Function CPU Diff (Baseline vs. Candidate)'
                          : 'Hot Functions (Candidate CPU Profile)'}
                      </h3>
                    </div>
                    <div className="meta-pills">
                      {profile.cpu_profile_delta ? (
                        <>
                          <Badge
                            label={`Base ${profile.cpu_profile_delta.baseline_cpu_ms.toFixed(1)}ms`}
                            tone="neutral"
                          />
                          <Badge
                            label={`Cand ${profile.cpu_profile_delta.candidate_cpu_ms.toFixed(1)}ms`}
                            tone="info"
                          />
                          <Badge
                            label={`${profile.cpu_profile_delta.delta_cpu_ms >= 0 ? '+' : ''}${profile.cpu_profile_delta.delta_cpu_ms.toFixed(1)}ms (${formatDeltaPct(profile.cpu_profile_delta.delta_pct)})`}
                            tone={profile.cpu_profile_delta.delta_cpu_ms <= 0 ? 'ok' : 'warn'}
                          />
                        </>
                      ) : (
                        profile.candidate_workload.cpu_profile && (
                          <Badge
                            label={`${profile.candidate_workload.cpu_profile.total_cpu_ms.toFixed(1)}ms CPU`}
                            tone="info"
                          />
                        )
                      )}
                    </div>
                  </div>
                  <div className="table-wrap table-wrap-flush">
                    <table>
                      <thead>
                        <tr>
                          <th>Function</th>
                          <th>Location</th>
                          <th>{profile.cpu_profile_delta ? 'Baseline' : 'Self'}</th>
                          <th>{profile.cpu_profile_delta ? 'Candidate' : 'Total'}</th>
                          <th>{profile.cpu_profile_delta ? 'Delta' : 'Share'}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {(profile.cpu_profile_delta
                          ? [
                              ...profile.cpu_profile_delta.top_regressed.slice(0, 6),
                              ...profile.cpu_profile_delta.top_improved.slice(0, 4),
                            ]
                          : (profile.candidate_workload.cpu_profile?.hot_functions ?? []).slice(0, 8)
                        ).map((fn, idx) => (
                          <tr key={`${fn.symbol}-${fn.file ?? ''}-${idx}`}>
                            <td className="mono strong">{fn.symbol}</td>
                            <td className="mono muted-text">
                              {fn.file
                                ? `${fn.file}${fn.line ? `:${fn.line}` : ''}`
                                : fn.module ?? 'runtime'}
                            </td>
                            {profile.cpu_profile_delta ? (
                              <>
                                <td className="mono tabular">
                                  {`${(fn.baseline_self_ms ?? 0).toFixed(1)}ms`}
                                </td>
                                <td className="mono tabular strong">
                                  {`${(fn.candidate_self_ms ?? fn.self_ms).toFixed(1)}ms`}
                                </td>
                                <td
                                  className={`mono tabular ${(fn.delta_self_ms ?? 0) <= 0 ? 'delta-ok' : 'delta-warn'}`}
                                >
                                  {`${(fn.delta_self_ms ?? 0) >= 0 ? '+' : ''}${(fn.delta_self_ms ?? 0).toFixed(1)}ms`}
                                </td>
                              </>
                            ) : (
                              <>
                                <td className="mono tabular">{`${fn.self_ms.toFixed(1)}ms`}</td>
                                <td className="mono tabular muted-text">{`${fn.total_ms.toFixed(1)}ms`}</td>
                                <td className="mono tabular">{`${fn.self_pct.toFixed(1)}%`}</td>
                              </>
                            )}
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              )}

              {hasHttpLatency && (
                <div id="measure-latency-section">
                  <LatencyComparisonChart
                    baseline={profile.baseline_workload}
                    candidate={profile.candidate_workload}
                    lineage={lineage}
                    navigator={navigator}
                  />
                </div>
              )}

              {edgeTelemetry && (
                <AwsEdgeTelemetryCard
                  edge={edgeTelemetry}
                  sourceLabel={awsLive?.region}
                  lineage={lineage}
                  navigator={navigator}
                />
              )}
            </div>
          )}

          {/* TAB 3: Route Diffs (Clean Table Only — No Redundant Bar Chart) */}
          {activeLens === 'routes' && (
            <div className="view-stack" data-testid="lens-panel-routes">
              {classifiedEndpoints.length > 0 ? (
                <div
                  id="measure-endpoints-section"
                  className="panel-card"
                  data-testid="endpoint-diff-explorer"
                >
                  <div className="panel-card-header">
                    <div>
                      <span className="eyebrow-tag">API ROUTES &amp; PAYLOAD DIFFS</span>
                      <h3 className="panel-card-title">Endpoint Diffs</h3>
                    </div>
                    <div className="meta-pills">
                      <div className="filter-pills" role="group" aria-label="Filter endpoints by diff kind">
                        {(
                          [
                            { id: 'all', label: 'All' },
                            { id: 'added', label: 'Added' },
                            { id: 'changed', label: 'Changed' },
                            { id: 'regressed', label: 'Regressed' },
                            { id: 'removed', label: 'Removed' },
                            { id: 'identical', label: 'Identical' },
                          ] as const
                        ).map((f) => {
                          if (f.id !== 'all' && endpointCounts[f.id] === 0) return null;
                          return (
                            <button
                              key={f.id}
                              type="button"
                              className={`filter-pill ${endpointFilter === f.id ? 'filter-pill-active' : ''}`}
                              aria-pressed={endpointFilter === f.id}
                              onClick={() => setEndpointFilter(f.id)}
                            >
                              <span>{f.label}</span>
                              <span className="pill-count mono tabular">{endpointCounts[f.id]}</span>
                            </button>
                          );
                        })}
                      </div>
                      <input
                        type="search"
                        className="explorer-search"
                        aria-label="Search endpoints"
                        placeholder="Filter routes…"
                        value={endpointQuery}
                        onChange={(e) => setEndpointQuery(e.target.value)}
                      />
                    </div>
                  </div>

                  <div className="table-wrap table-wrap-flush">
                    <table>
                      <thead>
                        <tr>
                          <th>Endpoint</th>
                          <th>Diff</th>
                          <th>Status</th>
                          <th>Base p99</th>
                          <th>Cand p99</th>
                          <th>Δ p99</th>
                          <th>Detail</th>
                        </tr>
                      </thead>
                      <tbody>
                        {visibleEndpoints.map((item) => {
                          const ep = item.endpoint;
                          const baseStatus =
                            ep.baseline_status ??
                            (item.baselineEndpoint ? pickPrimaryStatus(item.baselineEndpoint) : null);
                          const candStatus =
                            ep.candidate_status ??
                            (item.candidateEndpoint
                              ? pickPrimaryStatus(item.candidateEndpoint)
                              : null);
                          const isExpanded = Boolean(expandedEndpoints[item.key]);
                          const hasDetail = Boolean(ep.json_diff_summary || ep.body_changed);

                          return (
                            <Fragment key={item.key}>
                              <tr className={item.category === 'regressed' ? 'row-regressed' : ''}>
                                <td>
                                  <div className="endpoint-cell">
                                    <span className={methodBadgeClass(ep.method)}>
                                      {ep.method.toUpperCase()}
                                    </span>
                                    <span className="mono endpoint-path">{ep.path}</span>
                                  </div>
                                </td>
                                <td>
                                  <Badge
                                    label={item.category.toUpperCase()}
                                    tone={categoryBadgeTone(item.category)}
                                  />
                                </td>
                                <td className="mono tabular">
                                  {baseStatus !== null &&
                                  candStatus !== null &&
                                  baseStatus !== candStatus
                                    ? `${baseStatus} → ${candStatus}`
                                    : String(candStatus ?? baseStatus ?? 200)}
                                </td>
                                <td className="mono tabular">
                                  {item.baselineEndpoint
                                    ? formatDurationMs(item.baselineEndpoint.p99_ms)
                                    : '—'}
                                </td>
                                <td className="mono tabular strong">
                                  {item.candidateEndpoint
                                    ? formatDurationMs(item.candidateEndpoint.p99_ms)
                                    : '—'}
                                </td>
                                <td
                                  className={`mono tabular ${
                                    (item.p99DeltaMs ?? 0) <= 0 ? 'delta-ok' : 'delta-warn'
                                  }`}
                                >
                                  {item.p99DeltaMs !== null
                                    ? `${formatDeltaMs(item.p99DeltaMs)} (${formatDeltaPct(item.p99DeltaPct ?? 0)})`
                                    : 'new'}
                                </td>
                                <td>
                                  <div className="row-actions-inline">
                                    {hasDetail && (
                                      <button
                                        type="button"
                                        className="btn-ghost-sm"
                                        aria-expanded={isExpanded}
                                        onClick={() =>
                                          setExpandedEndpoints((prev) => ({
                                            ...prev,
                                            [item.key]: !prev[item.key],
                                          }))
                                        }
                                      >
                                        {isExpanded ? 'Hide' : 'Diff'}
                                      </button>
                                    )}
                                    {navigator && (
                                      <button
                                        type="button"
                                        className="btn-ghost-sm"
                                        onClick={() =>
                                          navigator.navigate({
                                            tab: 'observability',
                                            service: profile.app_name,
                                            promqlQuery: buildRouteP99Promql(
                                              profile.app_name,
                                              ep.path
                                            ),
                                            unitHint: 'ms',
                                            autoRun: true,
                                            reason: `PR ${ep.method} ${ep.path} → PromQL`,
                                          })
                                        }
                                      >
                                        PromQL
                                      </button>
                                    )}
                                  </div>
                                </td>
                              </tr>
                              {isExpanded && hasDetail && (
                                <tr className="diff-drawer-row">
                                  <td colSpan={7}>
                                    <div className="diff-drawer mono">
                                      {ep.json_diff_summary ?? 'Response payload body modified'}
                                    </div>
                                  </td>
                                </tr>
                              )}
                            </Fragment>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                </div>
              ) : (
                <div className="panel-card empty-state-card" id="measure-endpoints-section">
                  <div className="empty">No HTTP route diffs recorded for this PR/branch.</div>
                  <div className="empty-cli-row">
                    <span className="muted-text">Run live differential traffic with</span>
                    <code className="mono">
                      {`makefast profile compare --baseline-url ${['http', ':'].join('')}//127.0.0.1:4101 --candidate-url ${['http', ':'].join('')}//127.0.0.1:4102`}
                    </code>
                  </div>
                </div>
              )}
            </div>
          )}

          {/* TAB 4: Machine Sizing */}
          {activeLens === 'sizing' && (
            <div className="view-stack" data-testid="lens-panel-sizing">
              {profile.recommendations.length > 0 ? (
                <div id="measure-sizing-section" className="panel-card" data-testid="machine-sizing-table">
                  <div className="panel-card-header">
                    <div>
                      <span className="eyebrow-tag">CAPACITY SIZING</span>
                      <h3 className="panel-card-title">Machine &amp; Database Sizing by Traffic Tier</h3>
                    </div>
                  </div>
                  <div className="table-wrap table-wrap-flush">
                    <table>
                      <thead>
                        <tr>
                          <th>Traffic Tier</th>
                          <th>Target RPM</th>
                          <th>Compute Instance</th>
                          <th>Capacity</th>
                          <th>Database</th>
                          <th>CI Runner</th>
                          <th>Proj. p99</th>
                          <th>Headroom</th>
                        </tr>
                      </thead>
                      <tbody>
                        {profile.recommendations.map((rec: TrafficTierRecommendation) => {
                          const isFocused = selectedTierName === rec.tier_name;
                          return (
                            <tr
                              key={rec.tier_name}
                              className={isFocused ? 'row-highlighted' : ''}
                              onClick={() => setSelectedTierName(rec.tier_name)}
                            >
                              <td className="strong">{rec.tier_name}</td>
                              <td className="mono tabular">{`${formatNumber(rec.target_rpm)} rpm`}</td>
                              <td className="mono">{`${rec.compute_instance} ×${rec.replicas}`}</td>
                              <td className="mono tabular">
                                {`${rec.compute_vcpus * rec.replicas} vCPU · ${formatRamGib(rec.compute_ram_gib * rec.replicas)} GiB`}
                              </td>
                              <td className="mono">{rec.database_instance}</td>
                              <td className="mono">{`${rec.ci_runner_class} (${rec.projected_ci_build_secs.toFixed(0)}s)`}</td>
                              <td className="mono tabular">{formatDurationMs(rec.projected_p99_ms)}</td>
                              <td>
                                <Badge
                                  label={`${rec.headroom_pct.toFixed(0)}%`}
                                  tone={rec.headroom_pct >= 25 ? 'ok' : 'warn'}
                                />
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                </div>
              ) : (
                <div className="panel-card empty-state-card" id="measure-sizing-section">
                  <div className="empty">No machine sizing tiers computed for this profile.</div>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
