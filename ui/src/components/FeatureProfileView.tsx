import { Fragment, useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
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
  findMatchingRunForProfile,
  scrollToElementId,
  type ConsoleNavigator,
  type EndpointFilterKind,
  type SequencedJourneyIntent,
} from '../navigation';
import { createHttpTransport, type ConsoleTransport } from '../transport';
import type {
  AutoMeasureRequest,
  AutoMeasureResponse,
  EndpointLatencyStats,
  ExportProfileTestsResponse,
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
  ReplayTimelineSession,
  TestReplayResult,
  TestSourceInspection,
} from '../types';
import { CiWaterfallChart } from './charts/CiWaterfallChart';
import { LatencyComparisonChart } from './charts/LatencyComparisonChart';
import { resolveReplaySessions } from './ProofRunsView';

type EndpointFilter = EndpointFilterKind;
type DetailTab = 'checks' | 'metrics' | 'routes' | 'sizing';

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
  summary: string;
  metric: string;
}

function buildPrReportMarkdown(profile: FeatureComparisonProfile): string {
  const verdict = verdictDisplay(profile.delta.verdict);
  const lines: string[] = [
    `## Forgeway Report — ${verdict.label} (${profile.feature_name})`,
    '',
    `Refs: \`${profile.baseline_ref}\` → \`${profile.candidate_ref}\` | p99: ${formatDurationMs(profile.candidate_workload.p99_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)}) | Memory: ${profile.candidate_workload.peak_rss_mb.toFixed(1)} MB`,
  ];

  const failureReasons = profile.delta.failure_reasons ?? [];
  if (failureReasons.length > 0) {
    lines.push('', '### Why This PR Failed');
    for (const r of failureReasons) {
      lines.push(`- ${r}`);
    }
  }

  const measuredTests = profile.discovery?.measured_test_targets ?? [];
  if (measuredTests.length > 0) {
    lines.push(
      '',
      '### Tests',
      '',
      '| Test | Status | What It Checked | Timing |',
      '| :--- | :---: | :--- | ---: |'
    );
    for (const t of measuredTests) {
      const timing =
        t.baseline_duration_ms != null && t.candidate_duration_ms != null
          ? `${t.baseline_duration_ms}ms → ${t.candidate_duration_ms}ms`
          : t.candidate_duration_ms != null
            ? `${t.candidate_duration_ms}ms`
            : '—';
      const detail = t.measures ?? t.rationale ?? '—';
      lines.push(
        `| \`${t.name}\` (\`${t.source_file}\`) | ${t.passed ? 'PASS' : 'FAIL'} | ${detail} | ${timing} |`
      );
    }
  }

  if (profile.statistical_comparison) {
    lines.push('', '### Speed Confidence', `- ${profile.statistical_comparison.summary}`);
  }

  const verLines: string[] = [];
  if (profile.db_post_state_diff) {
    verLines.push(
      `- **Database State (${profile.db_post_state_diff.passed ? 'PASS' : 'FAIL'}):** ${profile.db_post_state_diff.summary}`
    );
  }
  if (profile.invariants) {
    verLines.push(
      `- **Data Invariants (${profile.invariants.passed ? 'PASS' : 'FAIL'}):** ${profile.invariants.passed_rules}/${profile.invariants.total_rules} passed`
    );
  }
  if (profile.property_exploration) {
    verLines.push(
      `- **API Properties (${profile.property_exploration.passed ? 'PASS' : 'FAIL'}):** ${profile.property_exploration.summary}`
    );
  }
  if (profile.race_proof) {
    verLines.push(
      `- **Concurrency (${profile.race_proof.passed ? 'PASS' : 'FAIL'}):** ${profile.race_proof.summary}`
    );
  }
  if (profile.diff_mutations) {
    verLines.push(
      `- **Test Coverage (${profile.diff_mutations.passed ? 'PASS' : 'FAIL'}):** ${profile.diff_mutations.summary}`
    );
  }
  if (profile.browser_boundary_probe) {
    verLines.push(
      `- **UI Edge Cases (${profile.browser_boundary_probe.passed ? 'PASS' : 'FAIL'}):** ${profile.browser_boundary_probe.summary}`
    );
  }
  if (verLines.length > 0) {
    lines.push('', '### Verification', ...verLines);
  }

  return lines.join('\n');
}

export interface FeatureProfileViewProps {
  profiles: FeatureComparisonProfile[];
  selectedProfileId?: string | null;
  onSelectProfile?: (profileId: string) => void;
  onProfileCreated?: (resp: AutoMeasureResponse) => void;
  recentRuns?: ProofRunSummary[];
  activeForks?: ForkHandle[];
  replaySessions?: ReplayTimelineSession[];
  bearerToken?: string;
  navigator?: ConsoleNavigator;
  transport?: ConsoleTransport;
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
    return {
      key: `${base.method.toUpperCase()} ${base.path}`,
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
    baseStatus !== null && baseStatus >= 200 && baseStatus < 400 && candStatus === 404;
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

function categoryLabel(cat: Exclude<EndpointFilter, 'all'>): string {
  switch (cat) {
    case 'added':
      return 'Added';
    case 'changed':
      return 'Changed';
    case 'regressed':
      return 'Slower';
    case 'removed':
      return 'Removed';
    case 'identical':
      return 'Same';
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

  if (candWl.total_requests > 0 || baseWl.total_requests > 0) {
    const latFail =
      candWl.total_errors > baseWl.total_errors ||
      (d.p99_delta_pct > 50 && d.p99_delta_ms > 25);
    const latWarn = !latFail && d.p99_delta_pct > 15 && d.p99_delta_ms > 5;
    cards.push({
      id: 'http-latency',
      name: 'HTTP Latency',
      status: latFail ? 'fail' : latWarn ? 'warn' : 'pass',
      summary: `${candWl.endpoints.length} routes · ${formatNumber(candWl.total_requests)} reqs`,
      metric: `p99 ${formatDurationMs(candWl.p99_ms)} (${formatDeltaPct(d.p99_delta_pct)})`,
    });
  }

  if (candWl.endpoints.length > 0) {
    cards.push({
      id: 'api-contract',
      name: 'API Responses',
      status: d.endpoints_regressed > 0 ? 'fail' : d.endpoints_changed > 0 ? 'warn' : 'pass',
      summary: `${candWl.endpoints.length} routes compared`,
      metric: `+${d.endpoints_added} new · ${d.endpoints_changed} changed · ${d.endpoints_regressed} broken`,
    });
  }

  if (candWl.sql_queries_total > 0 || baseWl.sql_queries_total > 0) {
    cards.push({
      id: 'sql-guard',
      name: 'SQL Queries',
      status: d.sql_queries_delta > 4 ? 'warn' : 'pass',
      summary: `${baseWl.sql_queries_total} → ${candWl.sql_queries_total} queries`,
      metric: d.sql_queries_delta <= 0 ? 'No extra queries' : `+${d.sql_queries_delta} queries`,
    });
  }

  if (profile.candidate_build) {
    const cb = profile.candidate_build;
    cards.push({
      id: 'build-speed',
      name: 'Build',
      status: !cb.succeeded ? 'fail' : d.build_duration_delta_pct > 25 ? 'warn' : 'pass',
      summary: cb.command === '(external)' ? 'Build command' : cb.command.slice(0, 36),
      metric: `${formatDurationMs(cb.duration_ms)} (${formatDeltaMs(d.build_duration_delta_ms)})`,
    });
  }

  if (profile.emulated_target) {
    const et = profile.emulated_target;
    cards.push({
      id: 'sandbox-oom',
      name: `Memory (${et.preset_name})`,
      status: et.oom_safe ? 'pass' : 'fail',
      summary: `${et.target_vcpus} vCPU · ${et.target_ram_mb} MB`,
      metric: `${candWl.peak_rss_mb.toFixed(0)} / ${et.target_ram_mb} MB`,
    });
  } else if (candWl.peak_rss_mb > 0) {
    cards.push({
      id: 'rss-footprint',
      name: 'Memory',
      status: d.peak_rss_delta_mb > 64 ? 'warn' : 'pass',
      summary: 'Peak RSS',
      metric: `${candWl.peak_rss_mb.toFixed(1)} MB (${d.peak_rss_delta_mb >= 0 ? '+' : ''}${d.peak_rss_delta_mb.toFixed(1)} MB)`,
    });
  }

  if (linkedRun?.browser_diff_pixels != null) {
    const px = linkedRun.browser_diff_pixels;
    cards.push({
      id: 'browser-determinism',
      name: 'Visual Diff',
      status: px === 0 ? 'pass' : 'fail',
      summary: 'Headless Chrome screenshot',
      metric: `${px} px diff`,
    });
  }

  if (profile.db_post_state_diff) {
    const db = profile.db_post_state_diff;
    cards.push({
      id: 'db-state-diff',
      name: 'Database State',
      status: db.passed ? 'pass' : 'fail',
      summary: `${db.tables_checked} tables · ${db.engine}`,
      metric: db.tables_changed === 0 ? 'Rows match' : `${db.tables_changed} table(s) differ`,
    });
  }

  if (profile.invariants) {
    const inv = profile.invariants;
    cards.push({
      id: 'data-invariants',
      name: 'Data Invariants',
      status: inv.passed ? 'pass' : 'fail',
      summary: `${inv.total_rules} rule(s) checked`,
      metric: `${inv.passed_rules}/${inv.total_rules} passed`,
    });
  }

  if (profile.property_exploration) {
    const prop = profile.property_exploration;
    cards.push({
      id: 'property-explorer',
      name: 'API Properties',
      status: prop.passed ? 'pass' : 'fail',
      summary: `${prop.routes_explored} routes · ${prop.cases_executed} runs`,
      metric:
        prop.counterexamples.length === 0
          ? '0 edge-case bugs'
          : `${prop.counterexamples.length} minimal repro(s)`,
    });
  }

  if (profile.race_proof) {
    const race = profile.race_proof;
    cards.push({
      id: 'concurrency-proof',
      name: 'Concurrency',
      status: race.passed ? 'pass' : 'fail',
      summary: `${race.schedules_tested} schedules · ${race.concurrency}× parallel`,
      metric: race.anomalies.length === 0 ? 'No races' : `${race.anomalies.length} race(s) caught`,
    });
  }

  if (profile.diff_mutations) {
    const muts = profile.diff_mutations;
    cards.push({
      id: 'diff-mutations',
      name: 'Test Coverage (Mutations)',
      status: muts.passed ? 'pass' : 'fail',
      summary: `${muts.files_scanned} changed file(s)`,
      metric: `${muts.killed_mutants}/${muts.total_mutants} caught (${muts.mutation_score_pct.toFixed(0)}%)`,
    });
  }

  if (profile.browser_boundary_probe) {
    const bf = profile.browser_boundary_probe;
    cards.push({
      id: 'browser-boundaries',
      name: 'UI Edge Cases',
      status: bf.passed ? 'pass' : 'fail',
      summary: `${bf.routes_probed} routes · ${bf.mutations_tested} payloads`,
      metric: bf.findings.length === 0 ? 'Clean DOM' : `${bf.findings.length} UI leak(s)`,
    });
  }

  for (const step of profile.ci_steps) {
    const norm = step.status.toLowerCase();
    cards.push({
      id: `ci-${step.name}`,
      name: step.name,
      status: norm === 'failed' ? 'fail' : norm === 'skipped' ? 'warn' : 'pass',
      summary: step.detail ? step.detail.slice(0, 42) : 'Check',
      metric: `${step.status} · ${formatDurationMs(step.duration_ms)}`,
    });
  }

  return cards;
}

function buildFallbackTestSource(
  card: MeasureTestCard,
  profile: FeatureComparisonProfile | null
): TestSourceInspection {
  const matchedTarget = (profile?.discovery?.measured_test_targets ?? []).find(
    (t) => t.name === card.name || t.source_file === card.id
  );
  if (matchedTarget?.source_code) {
    return {
      test_id: card.id,
      test_name: matchedTarget.name,
      file_path: matchedTarget.source_file,
      start_line: 1,
      language: matchedTarget.language || 'text',
      source_code: matchedTarget.source_code,
      cli_command: matchedTarget.command.join(' ') || `forgeway compare`,
    };
  }
  const slug = card.id.toLowerCase().replace(/[^a-z0-9_-]/g, '_');
  const localScheme = `${['http', ':'].join('')}//`;
  const baseOrigin = profile?.baseline_workload.origin || `${localScheme}127.0.0.1:4101`;
  const candOrigin = profile?.candidate_workload.origin || `${localScheme}127.0.0.1:4102`;
  const cliCommand =
    card.id === 'build-speed' &&
    profile?.candidate_build?.command &&
    profile.candidate_build.command !== '(external)'
      ? profile.candidate_build.command
      : `forgeway profile compare --baseline-url ${baseOrigin} --candidate-url ${candOrigin}`;

  return {
    test_id: card.id,
    test_name: card.name,
    file_path: `checks/${slug}`,
    start_line: 1,
    language: 'sh',
    source_code: cliCommand,
    cli_command: cliCommand,
  };
}

function TestCodeReplayWorkbench({
  card,
  profile,
  activeForks,
  sessions,
  bearerToken,
  navigator,
  transport,
  onClose,
}: {
  card: MeasureTestCard;
  profile: FeatureComparisonProfile | null;
  activeForks: ForkHandle[];
  sessions: ReplayTimelineSession[];
  bearerToken?: string;
  navigator?: ConsoleNavigator;
  transport: ConsoleTransport;
  onClose: () => void;
}) {
  const [source, setSource] = useState<TestSourceInspection>(() =>
    buildFallbackTestSource(card, profile)
  );
  const [loadingSource, setLoadingSource] = useState(false);
  const [selectedForkId, setSelectedForkId] = useState<string>(activeForks[0]?.fork_id ?? '');
  const [selectedSessionId, setSelectedSessionId] = useState<string>(sessions[0]?.session_id ?? '');

  useEffect(() => {
    setSelectedForkId((prev) =>
      prev && activeForks.some((f) => f.fork_id === prev) ? prev : (activeForks[0]?.fork_id ?? '')
    );
  }, [activeForks]);

  useEffect(() => {
    setSelectedSessionId((prev) =>
      prev && sessions.some((s) => s.session_id === prev) ? prev : (sessions[0]?.session_id ?? '')
    );
  }, [sessions]);
  const [replaying, setReplaying] = useState(false);
  const [replayResult, setReplayResult] = useState<TestReplayResult | null>(null);
  const [replayError, setReplayError] = useState<string | null>(null);
  const replaySeqRef = useRef(0);
  const profileRef = useRef(profile);
  profileRef.current = profile;
  const profileId = profile?.profile_id ?? null;

  useEffect(() => {
    // Invalidate any in-flight replay when switching cards or unmounting.
    replaySeqRef.current += 1;
    setReplaying(false);
    setReplayResult(null);
    setReplayError(null);
    return () => {
      replaySeqRef.current += 1;
    };
  }, [card.id, card.name]);

  useEffect(() => {
    let cancelled = false;
    setLoadingSource(true);
    setSource(buildFallbackTestSource(card, profileRef.current));

    void transport
      .fetchTestSource({ testId: card.id, testName: card.name }, bearerToken)
      .then((res) => {
        if (!cancelled) setSource(res);
      })
      .catch(() => {
        // fallback already set
      })
      .finally(() => {
        if (!cancelled) setLoadingSource(false);
      });

    return () => {
      cancelled = true;
    };
  }, [card.id, card.name, profileId, bearerToken, transport]);

  const handleRunReplay = async () => {
    if (replaying) return;
    const seq = ++replaySeqRef.current;
    setReplaying(true);
    setReplayError(null);
    try {
      const res = await transport.replayTestOnFork(
        {
          test_id: card.id,
          test_name: card.name,
          fork_id: selectedForkId || null,
          session_id: selectedSessionId || null,
        },
        bearerToken
      );
      if (seq !== replaySeqRef.current) return;
      setReplayResult(res);
    } catch (err) {
      if (seq !== replaySeqRef.current) return;
      setReplayError(err instanceof Error ? err.message : String(err));
    } finally {
      if (seq === replaySeqRef.current) {
        setReplaying(false);
      }
    }
  };

  return (
    <div className="panel-card test-workbench-card" data-testid="test-code-replay-workbench">
      <div className="panel-card-header">
        <div className="meta-pills">
          <h4 className="panel-card-title">{card.name}</h4>
          <Badge
            label={card.status === 'pass' ? 'Passed' : card.status === 'warn' ? 'Warn' : 'Failed'}
            tone={card.status === 'pass' ? 'ok' : card.status === 'warn' ? 'warn' : 'err'}
          />
          {navigator?.openFile ? (
            <button
              type="button"
              className="file-link-btn"
              onClick={() => navigator.openFile!(source.file_path, source.start_line)}
            >
              {`${source.file_path}:${source.start_line}`}
            </button>
          ) : (
            <span className="muted-text mono">{`${source.file_path}:${source.start_line}`}</span>
          )}
        </div>
        <button type="button" className="btn-ghost-sm" onClick={onClose}>
          Close
        </button>
      </div>

      <div className="test-workbench-grid">
        <div className="test-code-pane">
          <div className="test-pane-head">
            <span className="muted-text mono">{loadingSource ? 'Loading…' : 'Source'}</span>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm mono"
                onClick={() => navigator.copyText(source.cli_command, 'command')}
              >
                Copy CLI
              </button>
            )}
          </div>
          <pre className="test-source-pre mono" data-testid="test-source-code">
            {source.source_code}
          </pre>
        </div>

        <div className="test-replay-pane">
          <div className="test-replay-controls">
            <label className="test-control-field">
              <span className="muted-text mono">Sandbox</span>
              <select
                aria-label="Target sandbox"
                value={selectedForkId}
                onChange={(e) => setSelectedForkId(e.target.value)}
              >
                {activeForks.length === 0 ? (
                  <option value="">Temporary sandbox</option>
                ) : (
                  activeForks.map((f) => (
                    <option key={f.fork_id} value={f.fork_id}>
                      {f.fork_id}
                    </option>
                  ))
                )}
              </select>
            </label>

            {sessions.length > 0 && (
              <label className="test-control-field">
                <span className="muted-text mono">Trace</span>
                <select
                  aria-label="Target trace"
                  value={selectedSessionId}
                  onChange={(e) => setSelectedSessionId(e.target.value)}
                >
                  {sessions.map((s) => (
                    <option key={s.session_id} value={s.session_id}>
                      {s.title}
                    </option>
                  ))}
                </select>
              </label>
            )}
          </div>

          <div className="test-replay-actions">
            <button
              type="button"
              className="btn-accent"
              data-testid="run-test-replay-btn"
              disabled={replaying}
              onClick={() => void handleRunReplay()}
            >
              {replaying ? 'Running…' : 'Re-run on Sandbox'}
            </button>
            {navigator && selectedSessionId && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'runs',
                    focusSessionId: selectedSessionId,
                    reason: `Trace for ${card.name}`,
                  })
                }
              >
                Open Trace →
              </button>
            )}
          </div>

          {replayError && (
            <div className="inline-callout inline-callout-err mono">{replayError}</div>
          )}

          {replayResult && (
            <div className="test-replay-result" data-testid="test-replay-result">
              <div className="test-replay-summary-row">
                <Badge
                  label={replayResult.passed ? 'Passed' : 'Failed'}
                  tone={replayResult.passed ? 'ok' : 'err'}
                />
                <span className="mono tabular">{`${replayResult.duration_ms}ms`}</span>
                {replayResult.fork_id && (
                  <span className="muted-text mono">{replayResult.fork_id}</span>
                )}
              </div>
              {replayResult.output_log && (
                <pre className="test-replay-log mono">{replayResult.output_log}</pre>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

function RunCheckPanel({
  bearerToken,
  transport,
  onCreated,
  onClose,
}: {
  bearerToken?: string;
  transport: ConsoleTransport;
  onCreated?: (resp: AutoMeasureResponse) => void;
  onClose?: () => void;
}) {
  const [featureName, setFeatureName] = useState('');
  const [baselineRef, setBaselineRef] = useState('main');
  const [candidateRef, setCandidateRef] = useState('HEAD');
  const [emulateTarget, setEmulateTarget] = useState('');
  const [rounds, setRounds] = useState(5);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (running) return;
    setRunning(true);
    setError(null);
    const req: AutoMeasureRequest = {
      feature_name: featureName.trim() || null,
      baseline_ref: baselineRef.trim() || null,
      candidate_ref: candidateRef.trim() || null,
      rounds: Number.isFinite(rounds) && rounds > 0 ? rounds : 5,
      emulate_target: emulateTarget.trim() || null,
    };
    try {
      const resp = await transport.runAutoMeasure(req, bearerToken);
      onCreated?.(resp);
      onClose?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="panel-card auto-measure-workbench" data-testid="auto-measure-workbench">
      <div className="panel-card-header">
        <h3 className="panel-card-title">Measure Change</h3>
        {onClose && (
          <button type="button" className="btn-ghost-sm" onClick={onClose}>
            Close
          </button>
        )}
      </div>

      <form className="auto-measure-form" onSubmit={(e) => void handleSubmit(e)}>
        <div className="auto-measure-grid">
          <label className="test-control-field">
            <span className="muted-text mono">Name</span>
            <input
              type="text"
              placeholder="auto from branch"
              value={featureName}
              onChange={(e) => setFeatureName(e.target.value)}
            />
          </label>
          <label className="test-control-field">
            <span className="muted-text mono">Base</span>
            <input
              type="text"
              value={baselineRef}
              onChange={(e) => setBaselineRef(e.target.value)}
            />
          </label>
          <label className="test-control-field">
            <span className="muted-text mono">Head</span>
            <input
              type="text"
              value={candidateRef}
              onChange={(e) => setCandidateRef(e.target.value)}
            />
          </label>
          <label className="test-control-field">
            <span className="muted-text mono">Target</span>
            <select
              aria-label="Target machine"
              value={emulateTarget}
              onChange={(e) => setEmulateTarget(e.target.value)}
            >
              <option value="">Host</option>
              <option value="aws-fargate-nano">0.5 vCPU · 512 MB</option>
              <option value="aws-t4g-micro">1 vCPU · 1 GB</option>
              <option value="aws-t4g-small">2 vCPU · 2 GB</option>
            </select>
          </label>
          <label className="test-control-field">
            <span className="muted-text mono">Rounds</span>
            <input
              type="number"
              min={1}
              max={50}
              value={rounds}
              onChange={(e) => setRounds(Number(e.target.value) || 5)}
            />
          </label>
        </div>

        <div className="auto-measure-actions">
          <button
            type="submit"
            className="btn-accent"
            data-testid="run-auto-measure-btn"
            disabled={running}
          >
            {running ? 'Measuring…' : 'Run Check'}
          </button>
        </div>

        {error && (
          <div className="inline-callout inline-callout-err mono" data-testid="auto-measure-error">
            {error}
          </div>
        )}
      </form>
    </div>
  );
}

export function FeatureProfileView({
  profiles,
  selectedProfileId,
  onSelectProfile,
  onProfileCreated,
  recentRuns = [],
  activeForks = [],
  replaySessions = [],
  bearerToken,
  navigator,
  transport: injectedTransport,
  intent,
}: FeatureProfileViewProps) {
  const transport = useMemo(
    () => injectedTransport ?? createHttpTransport(),
    [injectedTransport]
  );
  const [internalSelectedId, setInternalSelectedId] = useState<string | null>(
    profiles[0]?.profile_id ?? null
  );
  const [detailTab, setDetailTab] = useState<DetailTab>('checks');
  const [listFilter, setListFilter] = useState<'all' | 'pass' | 'attention'>('all');
  const [listSearch, setListSearch] = useState('');
  const [endpointFilter, setEndpointFilter] = useState<EndpointFilter>('all');
  const [endpointSearch, setEndpointSearch] = useState('');
  const [expandedEndpoints, setExpandedEndpoints] = useState<Record<string, boolean>>({});
  const [selectedTestCard, setSelectedTestCard] = useState<MeasureTestCard | null>(null);
  const [measureOpen, setMeasureOpen] = useState(false);
  const [exportingTests, setExportingTests] = useState(false);
  const [exportResult, setExportResult] = useState<ExportProfileTestsResponse | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);
  const exportSeqRef = useRef(0);

  const effectiveSelectedId = selectedProfileId ?? internalSelectedId;
  const profile = useMemo(() => {
    if (effectiveSelectedId) {
      const hit = profiles.find((p) => p.profile_id === effectiveSelectedId);
      if (hit) return hit;
    }
    return profiles[0] ?? null;
  }, [profiles, effectiveSelectedId]);

  const activeProfileId = profile?.profile_id ?? null;
  useEffect(() => {
    exportSeqRef.current += 1;
    setSelectedTestCard(null);
    setExportingTests(false);
    setExportResult(null);
    setExportError(null);
    return () => {
      exportSeqRef.current += 1;
    };
  }, [activeProfileId]);

  const handleSelectProfile = (id: string) => {
    setInternalSelectedId(id);
    onSelectProfile?.(id);
    setSelectedTestCard(null);
    setExportResult(null);
    setExportError(null);
  };

  useEffect(() => {
    if (!intent) return;
    if (intent.profileId) {
      handleSelectProfile(intent.profileId);
    }
    if (intent.focusSection === 'latency') {
      setDetailTab('metrics');
    } else if (intent.focusSection === 'endpoints') {
      setDetailTab('routes');
    } else if (intent.focusSection === 'sizing') {
      setDetailTab('sizing');
    } else if (intent.focusSection === 'tests') {
      setDetailTab('checks');
    }
    if (intent.endpointFilter) {
      setEndpointFilter(intent.endpointFilter);
      setDetailTab('routes');
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator]);

  const filteredProfiles = useMemo(() => {
    const q = listSearch.trim().toLowerCase();
    return profiles.filter((p) => {
      if (listFilter === 'pass' && p.delta.verdict !== 'ship_ready') return false;
      if (listFilter === 'attention' && p.delta.verdict === 'ship_ready') return false;
      if (!q) return true;
      return (
        p.feature_name.toLowerCase().includes(q) ||
        p.app_name.toLowerCase().includes(q) ||
        p.candidate_ref.toLowerCase().includes(q)
      );
    });
  }, [profiles, listFilter, listSearch]);

  const linkedRun = useMemo(
    () => (profile ? findMatchingRunForProfile(recentRuns, profile) : null),
    [profile, recentRuns]
  );

  const sessions = useMemo(
    () =>
      resolveReplaySessions({
        replaySessions,
        runs: recentRuns,
        profiles,
        activeForks,
      }),
    [replaySessions, recentRuns, profiles, activeForks]
  );

  const testCards = useMemo(
    () => (profile ? buildMeasureTests(profile, linkedRun) : []),
    [profile, linkedRun]
  );

  const classifiedEndpoints = useMemo<ClassifiedEndpoint[]>(() => {
    if (!profile) return [];
    const baseMap = new Map<string, EndpointLatencyStats>();
    for (const ep of profile.baseline_workload.endpoints) {
      baseMap.set(`${ep.method.toUpperCase()} ${ep.path}`, ep);
    }
    const seen = new Set<string>();
    const list: ClassifiedEndpoint[] = [];
    for (const ep of profile.candidate_workload.endpoints) {
      const k = `${ep.method.toUpperCase()} ${ep.path}`;
      seen.add(k);
      list.push(classifyEndpoint(ep, baseMap.get(k) ?? null));
    }
    for (const [k, base] of baseMap.entries()) {
      if (!seen.has(k)) {
        list.push(classifyEndpoint(null, base));
      }
    }
    return list;
  }, [profile]);

  const visibleEndpoints = useMemo(() => {
    const q = endpointSearch.trim().toLowerCase();
    return classifiedEndpoints.filter((item) => {
      if (endpointFilter !== 'all' && item.category !== endpointFilter) return false;
      if (!q) return true;
      return (
        item.key.toLowerCase().includes(q) ||
        (item.endpoint.json_diff_summary ?? '').toLowerCase().includes(q)
      );
    });
  }, [classifiedEndpoints, endpointFilter, endpointSearch]);

  const endpointCounts = useMemo(() => {
    const c = { all: classifiedEndpoints.length, added: 0, changed: 0, regressed: 0, removed: 0, identical: 0 };
    for (const item of classifiedEndpoints) c[item.category] += 1;
    return c;
  }, [classifiedEndpoints]);

  if (!profile) {
    return (
      <section aria-label="Changes" className="view-stack">
        <div className="compact-view-bar">
          <h2 className="compact-view-title">Changes</h2>
          <button
            type="button"
            className="btn-accent"
            onClick={() => setMeasureOpen((v) => !v)}
          >
            {measureOpen ? 'Close' : 'Run Check'}
          </button>
        </div>

        {measureOpen && (
          <RunCheckPanel
            bearerToken={bearerToken}
            transport={transport}
            onCreated={onProfileCreated}
            onClose={() => setMeasureOpen(false)}
          />
        )}

        <div className="panel-card empty-state-card">
          <div className="empty">No measured changes yet.</div>
          <div className="empty-cli-row">
            <code className="mono">forgeway compare</code>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => navigator.copyText('forgeway compare', 'CLI command')}
              >
                Copy
              </button>
            )}
          </div>
        </div>
      </section>
    );
  }

  const verdict = verdictDisplay(profile.delta.verdict);
  const passedCards = testCards.filter((c) => c.status === 'pass').length;
  const failedCards = testCards.filter((c) => c.status === 'fail').length;
  const candWl = profile.candidate_workload;
  const baseWl = profile.baseline_workload;

  const handleExportTests = async () => {
    if (exportingTests) return;
    const seq = ++exportSeqRef.current;
    setExportingTests(true);
    setExportError(null);
    try {
      const res = await transport.exportProfileTests({ profile_id: profile.profile_id }, bearerToken);
      if (seq !== exportSeqRef.current) return;
      setExportResult(res);
    } catch (err) {
      if (seq !== exportSeqRef.current) return;
      setExportResult(null);
      setExportError(err instanceof Error ? err.message : String(err));
    } finally {
      if (seq === exportSeqRef.current) {
        setExportingTests(false);
      }
    }
  };

  return (
    <section aria-label="Changes" className="view-stack">
      <div className="compact-view-bar">
        <div className="compact-view-title-group">
          <h2 className="compact-view-title">Changes</h2>
          <Badge label={`${profiles.length}`} tone="neutral" />
        </div>
        <button
          type="button"
          className="btn-accent"
          data-testid="toggle-auto-measure-btn"
          onClick={() => setMeasureOpen((v) => !v)}
        >
          {measureOpen ? 'Close' : 'Measure'}
        </button>
      </div>

      {measureOpen && (
        <RunCheckPanel
          bearerToken={bearerToken}
          transport={transport}
          onCreated={onProfileCreated}
          onClose={() => setMeasureOpen(false)}
        />
      )}

      <div className={profiles.length > 1 ? 'pr-hub-split' : 'view-stack'}>
        {profiles.length > 1 && (
          <aside className="panel-card pr-selector-pane" aria-label="Change list">
            <input
              type="search"
              className="explorer-search"
              aria-label="Filter changes"
              placeholder="Filter branches…"
              value={listSearch}
              onChange={(e) => setListSearch(e.target.value)}
            />
            <div className="filter-pills" role="group" aria-label="Filter by status">
              {(
                [
                  { id: 'all', label: 'All' },
                  { id: 'pass', label: 'Passed' },
                  { id: 'attention', label: 'Attention' },
                ] as const
              ).map((opt) => (
                <button
                  key={opt.id}
                  type="button"
                  className={`filter-pill ${listFilter === opt.id ? 'filter-pill-active' : ''}`}
                  aria-pressed={listFilter === opt.id}
                  onClick={() => setListFilter(opt.id)}
                >
                  {opt.label}
                </button>
              ))}
            </div>
            <div className="pr-selector-list" role="listbox" aria-label="Measured changes">
              {filteredProfiles.map((p) => {
                const v = verdictDisplay(p.delta.verdict);
                const isSelected = p.profile_id === profile.profile_id;
                return (
                  <button
                    key={p.profile_id}
                    type="button"
                    role="option"
                    aria-selected={isSelected}
                    className={`pr-selector-item ${isSelected ? 'pr-selector-item-active' : ''}`}
                    onClick={() => handleSelectProfile(p.profile_id)}
                  >
                    <div className="pr-selector-item-top">
                      <span className="pr-selector-name truncate-text">{p.feature_name}</span>
                      <Badge label={v.label} tone={v.tone} />
                    </div>
                    <div className="pr-selector-item-meta mono tabular">
                      <span>{p.candidate_ref}</span>
                      <span>{formatDurationMs(p.candidate_workload.p99_ms)}</span>
                    </div>
                  </button>
                );
              })}
            </div>
          </aside>
        )}

        <div className="pr-detail-pane view-stack">
          {/* Compact Change Header */}
          <div className="panel-card verdict-hero">
            <div className="verdict-hero-top">
              <div>
                <div className="verdict-title-row">
                  <h2 className="branch-hub-title">{profile.feature_name}</h2>
                  <Badge label={verdict.label} tone={verdict.tone} />
                </div>
                <div className="muted-text mono" style={{ fontSize: '0.8rem', marginTop: '0.25rem' }}>
                  {`${profile.baseline_ref} → ${profile.candidate_ref}`}
                  {profile.emulated_target ? ` · ${profile.emulated_target.preset_name}` : ''}
                </div>
              </div>
              <div className="meta-pills">
                {linkedRun && navigator && (
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    onClick={() =>
                      navigator.navigate({
                        tab: 'runs',
                        focusRunId: linkedRun.run_id,
                        reason: `Trace for ${profile.feature_name}`,
                      })
                    }
                  >
                    Trace →
                  </button>
                )}
                {navigator && (
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    onClick={() =>
                      navigator.copyText(buildPrReportMarkdown(profile), 'PR report')
                    }
                  >
                    Copy Report
                  </button>
                )}
                {navigator?.sendToAgent && (
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    data-testid="send-report-to-agent-btn"
                    onClick={() =>
                      navigator.sendToAgent!({
                        prompt: `Review Forgeway check results for ${profile.feature_name} (${profile.baseline_ref} -> ${profile.candidate_ref}) and address any regressions.`,
                        contextMarkdown: buildPrReportMarkdown(profile),
                        contextLabel: `Forgeway · ${profile.feature_name}`,
                      })
                    }
                  >
                    Send to Agent
                  </button>
                )}
              </div>
            </div>

            <div className="measure-delta-strip">
              <button
                type="button"
                className="delta-tile"
                onClick={() => setDetailTab('checks')}
              >
                <span className="delta-tile-label">Checks</span>
                <strong className="delta-tile-val tabular">{`${passedCards}/${testCards.length}`}</strong>
                <span className="muted-text">{failedCards > 0 ? `${failedCards} failed` : 'all passed'}</span>
              </button>

              <button
                type="button"
                className="delta-tile"
                onClick={() => setDetailTab('metrics')}
              >
                <span className="delta-tile-label">p99 Latency</span>
                <strong className="delta-tile-val tabular">{formatDurationMs(candWl.p99_ms)}</strong>
                <span className="muted-text tabular">{formatDeltaPct(profile.delta.p99_delta_pct)}</span>
              </button>

              <button
                type="button"
                className="delta-tile"
                onClick={() => setDetailTab('routes')}
              >
                <span className="delta-tile-label">Routes</span>
                <strong className="delta-tile-val tabular">{classifiedEndpoints.length}</strong>
                <span className="muted-text">
                  {profile.delta.endpoints_regressed > 0
                    ? `${profile.delta.endpoints_regressed} broken`
                    : `+${profile.delta.endpoints_added} / ${profile.delta.endpoints_changed} changed`}
                </span>
              </button>

              <button
                type="button"
                className="delta-tile"
                onClick={() => setDetailTab('sizing')}
              >
                <span className="delta-tile-label">Memory</span>
                <strong className="delta-tile-val tabular">
                  {candWl.peak_rss_mb > 0 ? `${candWl.peak_rss_mb.toFixed(0)} MB` : '—'}
                </strong>
                <span className="muted-text tabular">
                  {profile.fork_latency_ms != null ? `${profile.fork_latency_ms}ms clone` : formatRps(candWl.throughput_rps)}
                </span>
              </button>
            </div>
          </div>

          {/* PR Failure Report (shown whenever checks fail or PR needs attention) */}
          {(() => {
            const failedTargets = (profile.discovery?.measured_test_targets ?? []).filter(
              (t) => !t.passed
            );
            const reasons = profile.delta.failure_reasons ?? [];
            const showFailureReport =
              reasons.length > 0 ||
              failedTargets.length > 0 ||
              profile.delta.verdict === 'blocked_regression';
            if (!showFailureReport) return null;

            return (
              <div
                className="panel-card"
                data-testid="pr-failure-report"
                style={{ borderColor: 'rgba(255, 92, 102, 0.42)' }}
              >
                <div className="panel-card-header">
                  <div className="meta-pills">
                    <h3 className="panel-card-title">
                      {profile.delta.verdict === 'blocked_regression'
                        ? 'Why this PR failed'
                        : 'Needs attention'}
                    </h3>
                    {failedTargets.length > 0 && (
                      <Badge
                        label={`${failedTargets.length} ${failedTargets.length === 1 ? 'test' : 'tests'} failed`}
                        tone="err"
                      />
                    )}
                  </div>
                  {navigator?.sendToAgent && (
                    <button
                      type="button"
                      className="btn-accent"
                      data-testid="send-failure-to-agent-btn"
                      onClick={() =>
                        navigator.sendToAgent!({
                          prompt: `Fix the failing Forgeway verification checks on ${profile.feature_name} (${profile.candidate_ref}) and re-verify with compare_branch.`,
                          contextMarkdown: buildPrReportMarkdown(profile),
                          contextLabel: `Forgeway Failure · ${profile.feature_name}`,
                        })
                      }
                    >
                      Fix with Agent
                    </button>
                  )}
                </div>

                {reasons.length > 0 ? (
                  <ul className="receipt-reasons-list" style={{ marginTop: '0.4rem' }}>
                    {reasons.map((reason, idx) => (
                      <li key={idx} style={{ marginBottom: '0.3rem' }}>
                        {reason}
                      </li>
                    ))}
                  </ul>
                ) : (
                  <div className="muted-text" style={{ marginTop: '0.35rem' }}>
                    {profile.delta.summary}
                  </div>
                )}

                {failedTargets.length > 0 && (
                  <div className="view-stack" style={{ marginTop: '0.7rem', gap: '0.5rem' }}>
                    {failedTargets.map((t) => (
                      <div key={t.name} className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="mono strong">{`${t.name} (${t.source_file})`}</span>
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            onClick={() => {
                              setDetailTab('checks');
                              setSelectedTestCard({
                                id: t.source_file || t.name,
                                name: t.name,
                                status: 'fail',
                                summary: t.source_file,
                                metric:
                                  t.exit_code != null
                                    ? `exit ${t.exit_code}`
                                    : t.timed_out
                                      ? 'timed out'
                                      : 'failed',
                              });
                              scrollToElementId('measure-tests-section');
                            }}
                          >
                            Inspect →
                          </button>
                        </div>
                        {t.rationale && (
                          <div style={{ fontSize: '0.84rem', marginTop: '0.25rem' }}>
                            <strong>Why:</strong> {t.rationale}
                          </div>
                        )}
                        {t.measures && (
                          <div style={{ fontSize: '0.84rem', marginTop: '0.15rem' }}>
                            <strong>Measured:</strong> {t.measures}
                          </div>
                        )}
                        {t.failure_output && (
                          <pre className="test-replay-log mono" style={{ marginTop: '0.35rem' }}>
                            {t.failure_output}
                          </pre>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            );
          })()}

          {/* Clean Sub-Tabs */}
          <div className="branch-hub-lens-bar" role="tablist" aria-label="Change details">
            {(
              [
                { id: 'checks', label: 'Checks', count: testCards.length },
                { id: 'metrics', label: 'Metrics', count: null },
                { id: 'routes', label: 'Routes', count: classifiedEndpoints.length },
                { id: 'sizing', label: 'Sizing', count: profile.recommendations.length },
              ] as const
            ).map((tab) => (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={detailTab === tab.id}
                className={`branch-lens-tab ${detailTab === tab.id ? 'branch-lens-tab-active' : ''}`}
                onClick={() => setDetailTab(tab.id)}
              >
                <span>{tab.label}</span>
                {tab.count !== null && tab.count > 0 && (
                  <span className="pill-count mono tabular">{tab.count}</span>
                )}
              </button>
            ))}
          </div>

          {/* TAB 1: CHECKS */}
          {detailTab === 'checks' && (
            <div className="view-stack">
              <div className="panel-card" id="measure-tests-section">
                <div className="panel-card-header">
                  <h3 className="panel-card-title">Checks</h3>
                  <div className="meta-pills">
                    {profile.discovery && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        disabled={exportingTests}
                        onClick={() => void handleExportTests()}
                      >
                        {exportingTests ? 'Exporting…' : 'Export Tests'}
                      </button>
                    )}
                    <Badge
                      label={`${passedCards}/${testCards.length} passed`}
                      tone={failedCards > 0 ? 'err' : 'ok'}
                    />
                  </div>
                </div>

                {exportResult && (
                  <div className="inline-callout mono">
                    {`Exported to ${exportResult.target_dir}`}
                  </div>
                )}
                {exportError && (
                  <div className="inline-callout inline-callout-err" role="alert" data-testid="export-tests-error">
                    {exportError}
                  </div>
                )}

                <div className="measure-tests-grid">
                  {testCards.map((card) => {
                    const isSelected = selectedTestCard?.id === card.id;
                    return (
                      <button
                        key={card.id}
                        type="button"
                        className={`measure-test-card ${isSelected ? 'measure-test-card-active' : ''}`}
                        onClick={() =>
                          setSelectedTestCard((prev) => (prev?.id === card.id ? null : card))
                        }
                      >
                        <div className="measure-test-card-head">
                          <span className="strong">{card.name}</span>
                          <Badge
                            label={card.status === 'pass' ? 'Pass' : card.status === 'warn' ? 'Warn' : 'Fail'}
                            tone={card.status === 'pass' ? 'ok' : card.status === 'warn' ? 'warn' : 'err'}
                          />
                        </div>
                        <div className="muted-text" style={{ fontSize: '0.82rem' }}>
                          {card.summary}
                        </div>
                        <div className="mono tabular" style={{ fontSize: '0.8rem', marginTop: '0.35rem' }}>
                          {card.metric}
                        </div>
                      </button>
                    );
                  })}
                </div>
              </div>

              {selectedTestCard && (
                <TestCodeReplayWorkbench
                  card={selectedTestCard}
                  profile={profile}
                  activeForks={activeForks}
                  sessions={sessions}
                  bearerToken={bearerToken}
                  navigator={navigator}
                  transport={transport}
                  onClose={() => setSelectedTestCard(null)}
                />
              )}

              {(profile.db_post_state_diff ||
                profile.invariants ||
                profile.property_exploration ||
                profile.race_proof ||
                profile.diff_mutations ||
                profile.browser_boundary_probe ||
                (profile.prover_attestations && profile.prover_attestations.length > 0)) && (
                <div className="panel-card" data-testid="verification-proof-card">
                  <div className="panel-card-header">
                    <h3 className="panel-card-title">Deep Verification</h3>
                  </div>
                  <div className="view-stack" style={{ gap: '0.55rem' }}>
                    {profile.db_post_state_diff && (
                      <div className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="strong">Database Post-State</span>
                          <Badge
                            label={profile.db_post_state_diff.passed ? 'Pass' : 'Fail'}
                            tone={profile.db_post_state_diff.passed ? 'ok' : 'err'}
                          />
                        </div>
                        <div className="muted-text" style={{ fontSize: '0.84rem', marginTop: '0.2rem' }}>
                          {profile.db_post_state_diff.summary}
                        </div>
                      </div>
                    )}

                    {profile.invariants && (
                      <div className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="strong">Data Invariants</span>
                          <Badge
                            label={`${profile.invariants.passed_rules}/${profile.invariants.total_rules} passed`}
                            tone={profile.invariants.passed ? 'ok' : 'err'}
                          />
                        </div>
                        {profile.invariants.outcomes.map((o) => (
                          <div
                            key={o.name}
                            className="mono"
                            style={{ fontSize: '0.8rem', marginTop: '0.2rem' }}
                          >
                            {`${o.passed ? 'PASS' : 'FAIL'} · ${o.name} (${o.kind}): ${o.detail}`}
                          </div>
                        ))}
                      </div>
                    )}

                    {profile.property_exploration && (
                      <div className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="strong">API Property Explorer</span>
                          <Badge
                            label={profile.property_exploration.passed ? 'Pass' : 'Fail'}
                            tone={profile.property_exploration.passed ? 'ok' : 'err'}
                          />
                        </div>
                        <div className="muted-text" style={{ fontSize: '0.84rem', marginTop: '0.2rem' }}>
                          {profile.property_exploration.summary}
                        </div>
                        {profile.property_exploration.counterexamples.map((cex, idx) => (
                          <div key={`${cex.property}-${idx}`} style={{ marginTop: '0.35rem' }}>
                            <div style={{ fontSize: '0.83rem' }}>
                              <strong>{cex.property}</strong>
                              {` (shrunk ${cex.original_steps} → ${cex.shrunk_steps} step(s)): ${cex.explanation}`}
                            </div>
                            {cex.steps.length > 0 && (
                              <pre className="test-replay-log mono" style={{ marginTop: '0.25rem' }}>
                                {cex.steps
                                  .map(
                                    (s) =>
                                      `${s.method} ${s.path} → ${s.observed_status}${s.body ? `  ${s.body}` : ''}`
                                  )
                                  .join('\n')}
                              </pre>
                            )}
                          </div>
                        ))}
                      </div>
                    )}

                    {profile.race_proof && (
                      <div className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="strong">Concurrency & Isolation</span>
                          <Badge
                            label={profile.race_proof.passed ? 'Pass' : 'Fail'}
                            tone={profile.race_proof.passed ? 'ok' : 'err'}
                          />
                        </div>
                        <div className="muted-text" style={{ fontSize: '0.84rem', marginTop: '0.2rem' }}>
                          {profile.race_proof.summary}
                        </div>
                        {profile.race_proof.anomalies.map((anom, idx) => (
                          <div
                            key={`${anom.route}-${idx}`}
                            className="mono"
                            style={{ fontSize: '0.8rem', marginTop: '0.25rem' }}
                          >
                            {anom.explanation}
                          </div>
                        ))}
                      </div>
                    )}

                    {profile.diff_mutations && (
                      <div className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="strong">Changed-Line Mutation Coverage</span>
                          <Badge
                            label={`${profile.diff_mutations.mutation_score_pct.toFixed(0)}% caught`}
                            tone={profile.diff_mutations.passed ? 'ok' : 'err'}
                          />
                        </div>
                        <div className="muted-text" style={{ fontSize: '0.84rem', marginTop: '0.2rem' }}>
                          {profile.diff_mutations.summary}
                        </div>
                        {profile.diff_mutations.mutants
                          .filter((m) => !m.killed)
                          .slice(0, 6)
                          .map((m) => (
                            <pre
                              key={m.mutant_id}
                              className="test-replay-log mono"
                              style={{ marginTop: '0.25rem' }}
                            >
                              {`Uncovered branch at ${m.file}:${m.line} (${m.operator})\n- ${m.original_snippet}\n+ ${m.mutated_snippet}`}
                            </pre>
                          ))}
                      </div>
                    )}

                    {profile.browser_boundary_probe && (
                      <div className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="strong">UI Edge Cases</span>
                          <Badge
                            label={profile.browser_boundary_probe.passed ? 'Pass' : 'Fail'}
                            tone={profile.browser_boundary_probe.passed ? 'ok' : 'err'}
                          />
                        </div>
                        <div className="muted-text" style={{ fontSize: '0.84rem', marginTop: '0.2rem' }}>
                          {profile.browser_boundary_probe.summary}
                        </div>
                        {profile.browser_boundary_probe.findings.map((f, idx) => (
                          <div
                            key={`${f.route}-${f.mutation_kind}-${idx}`}
                            className="mono"
                            style={{ fontSize: '0.8rem', marginTop: '0.2rem' }}
                          >
                            {f.explanation}
                          </div>
                        ))}
                      </div>
                    )}

                    {profile.prover_attestations && profile.prover_attestations.length > 0 && (
                      <div className="diff-drawer">
                        <div className="meta-pills" style={{ justifyContent: 'space-between' }}>
                          <span className="strong">Sandboxed Test Suites</span>
                          <Badge
                            label={`${profile.prover_attestations.filter((a) => a.passed).length}/${profile.prover_attestations.length} passed`}
                            tone={profile.prover_attestations.every((a) => a.passed) ? 'ok' : 'err'}
                          />
                        </div>
                        {profile.prover_attestations.map((att) => (
                          <div
                            key={att.name}
                            className="mono"
                            style={{ fontSize: '0.8rem', marginTop: '0.2rem' }}
                          >
                            {`${att.passed ? 'PASS' : 'FAIL'} · ${att.name} (${att.kind}) · ${att.duration_ms}ms · sha256:${att.output_sha256.slice(0, 12)}`}
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              )}

              {profile.ci_steps.length > 0 && (
                <CiWaterfallChart
                  steps={profile.ci_steps}
                  navigator={navigator}
                  onSelectStage={(stageName) => {
                    const hit = testCards.find((c) => c.name === stageName);
                    if (hit) {
                      setSelectedTestCard(hit);
                      scrollToElementId('measure-tests-section');
                    }
                  }}
                />
              )}

              {profile.discovery && profile.discovery.changed_files.length > 0 && (
                <div className="panel-card">
                  <div className="panel-card-header">
                    <h3 className="panel-card-title">Changed Files</h3>
                    <Badge label={`${profile.discovery.changed_files.length}`} tone="neutral" />
                  </div>
                  <div className="table-wrap table-wrap-flush">
                    <table>
                      <thead>
                        <tr>
                          <th>File</th>
                          <th>Diff</th>
                        </tr>
                      </thead>
                      <tbody>
                        {profile.discovery.changed_files.slice(0, 12).map((f) => (
                          <tr key={f.path}>
                            <td className="mono">
                              {navigator?.openFile ? (
                                <button
                                  type="button"
                                  className="file-link-btn"
                                  onClick={() => navigator.openFile!(f.path)}
                                >
                                  {f.path}
                                </button>
                              ) : (
                                f.path
                              )}
                            </td>
                            <td className="mono tabular">{`+${f.added_lines} / -${f.deleted_lines}`}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              )}
            </div>
          )}

          {/* TAB 2: METRICS */}
          {detailTab === 'metrics' && (
            <div className="view-stack">
              <div className="panel-card">
                <div className="panel-card-header">
                  <h3 className="panel-card-title">Base vs. Change</h3>
                </div>
                <div className="table-wrap table-wrap-flush">
                  <table data-testid="metrics-comparison-table">
                    <thead>
                      <tr>
                        <th>Metric</th>
                        <th>Base</th>
                        <th>Change</th>
                        <th>Delta</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr>
                        <td>p50</td>
                        <td className="mono tabular">{formatDurationMs(baseWl.p50_ms)}</td>
                        <td className="mono tabular">{formatDurationMs(candWl.p50_ms)}</td>
                        <td className="mono tabular">{formatDeltaMs(profile.delta.p50_delta_ms)}</td>
                      </tr>
                      <tr>
                        <td>p95</td>
                        <td className="mono tabular">{formatDurationMs(baseWl.p95_ms)}</td>
                        <td className="mono tabular">{formatDurationMs(candWl.p95_ms)}</td>
                        <td className="mono tabular">{formatDeltaMs(profile.delta.p95_delta_ms)}</td>
                      </tr>
                      <tr>
                        <td>p99</td>
                        <td className="mono tabular">{formatDurationMs(baseWl.p99_ms)}</td>
                        <td className="mono tabular">{formatDurationMs(candWl.p99_ms)}</td>
                        <td className="mono tabular">
                          {`${formatDeltaMs(profile.delta.p99_delta_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)})`}
                        </td>
                      </tr>
                      <tr>
                        <td>Throughput</td>
                        <td className="mono tabular">{formatRps(baseWl.throughput_rps)}</td>
                        <td className="mono tabular">{formatRps(candWl.throughput_rps)}</td>
                        <td className="mono tabular">{formatDeltaPct(profile.delta.rps_delta_pct)}</td>
                      </tr>
                      <tr>
                        <td>Memory (RSS)</td>
                        <td className="mono tabular">{`${baseWl.peak_rss_mb.toFixed(1)} MB`}</td>
                        <td className="mono tabular">{`${candWl.peak_rss_mb.toFixed(1)} MB`}</td>
                        <td className="mono tabular">
                          {`${profile.delta.peak_rss_delta_mb >= 0 ? '+' : ''}${profile.delta.peak_rss_delta_mb.toFixed(1)} MB`}
                        </td>
                      </tr>
                      {(baseWl.sql_queries_total > 0 || candWl.sql_queries_total > 0) && (
                        <tr>
                          <td>SQL Queries</td>
                          <td className="mono tabular">{baseWl.sql_queries_total}</td>
                          <td className="mono tabular">{candWl.sql_queries_total}</td>
                          <td className="mono tabular">
                            {`${profile.delta.sql_queries_delta >= 0 ? '+' : ''}${profile.delta.sql_queries_delta}`}
                          </td>
                        </tr>
                      )}
                      {profile.candidate_build && (
                        <tr>
                          <td>Build</td>
                          <td className="mono tabular">
                            {profile.baseline_build ? formatDurationMs(profile.baseline_build.duration_ms) : '—'}
                          </td>
                          <td className="mono tabular">
                            {formatDurationMs(profile.candidate_build.duration_ms)}
                          </td>
                          <td className="mono tabular">
                            {formatDeltaMs(profile.delta.build_duration_delta_ms)}
                          </td>
                        </tr>
                      )}
                    </tbody>
                  </table>
                </div>
              </div>

              {candWl.p99_ms > 0 && (
                <LatencyComparisonChart
                  baseline={baseWl}
                  candidate={candWl}
                  baselineLabel={profile.baseline_ref}
                  candidateLabel={profile.candidate_ref}
                />
              )}

              {profile.statistical_comparison && (
                <div className="panel-card" data-testid="statistical-confidence-card">
                  <div className="panel-card-header">
                    <h3 className="panel-card-title">Speed Confidence</h3>
                    <Badge
                      label={`${(profile.statistical_comparison.confidence_level * 100).toFixed(0)}% CI · ${profile.statistical_comparison.abba_quartets_completed} paired rounds`}
                      tone={
                        profile.statistical_comparison.sprt_decision === 'reject_regression' ||
                        profile.statistical_comparison.sprt_decision === 'regressed'
                          ? 'err'
                          : profile.statistical_comparison.sprt_decision === 'indeterminate_noise'
                            ? 'neutral'
                            : 'ok'
                      }
                    />
                  </div>
                  <div className="muted-text" style={{ fontSize: '0.85rem', marginBottom: '0.55rem' }}>
                    {profile.statistical_comparison.summary}
                  </div>
                  <div className="table-wrap table-wrap-flush">
                    <table>
                      <thead>
                        <tr>
                          <th>Estimate</th>
                          <th>Shift</th>
                          <th>Confidence Range</th>
                        </tr>
                      </thead>
                      <tbody>
                        <tr>
                          <td>Median (p50) shift</td>
                          <td className="mono tabular">
                            {formatDeltaMs(profile.statistical_comparison.hodges_lehmann_p50_shift_ms)}
                          </td>
                          <td className="mono tabular">
                            {`[${formatDeltaMs(profile.statistical_comparison.p50_ci_low_ms)}, ${formatDeltaMs(profile.statistical_comparison.p50_ci_high_ms)}]`}
                          </td>
                        </tr>
                        <tr>
                          <td>Tail (p95) shift</td>
                          <td className="mono tabular">
                            {formatDeltaMs(profile.statistical_comparison.p95_shift_ms)}
                          </td>
                          <td className="mono tabular">
                            {`[${formatDeltaMs(profile.statistical_comparison.p95_ci_low_ms)}, ${formatDeltaMs(profile.statistical_comparison.p95_ci_high_ms)}]`}
                          </td>
                        </tr>
                      </tbody>
                    </table>
                  </div>
                </div>
              )}

              {profile.genai && (
                <div className="panel-card" data-testid="genai-delta-card">
                  <div className="panel-card-header">
                    <h3 className="panel-card-title">AI</h3>
                  </div>
                  <div className="table-wrap table-wrap-flush">
                    <table>
                      <thead>
                        <tr>
                          <th>Metric</th>
                          <th>Base</th>
                          <th>Change</th>
                          <th>Delta</th>
                        </tr>
                      </thead>
                      <tbody>
                        <tr>
                          <td>Cost/req</td>
                          <td className="mono tabular">{`$${profile.genai.base.cost_per_req_usd.toFixed(4)}`}</td>
                          <td className="mono tabular">{`$${profile.genai.candidate.cost_per_req_usd.toFixed(4)}`}</td>
                          <td className="mono tabular">{formatDeltaPct(profile.genai.cost_delta_pct)}</td>
                        </tr>
                        <tr>
                          <td>Tokens/req</td>
                          <td className="mono tabular">{Math.round(profile.genai.base.tokens_per_req)}</td>
                          <td className="mono tabular">{Math.round(profile.genai.candidate.tokens_per_req)}</td>
                          <td className="mono tabular">{formatDeltaPct(profile.genai.tokens_delta_pct)}</td>
                        </tr>
                        <tr>
                          <td>LLM p95</td>
                          <td className="mono tabular">{formatDurationMs(profile.genai.base.llm_p95_ms)}</td>
                          <td className="mono tabular">{formatDurationMs(profile.genai.candidate.llm_p95_ms)}</td>
                          <td className="mono tabular">{formatDeltaMs(profile.genai.llm_p95_delta_ms)}</td>
                        </tr>
                        {(profile.genai.base.handoffs > 0 || profile.genai.candidate.handoffs > 0) && (
                          <>
                            <tr>
                              <td>Handoff p95</td>
                              <td className="mono tabular">
                                {formatDurationMs(profile.genai.base.handoff_p95_ms)}
                              </td>
                              <td className="mono tabular">
                                {formatDurationMs(profile.genai.candidate.handoff_p95_ms)}
                              </td>
                              <td className="mono tabular">
                                {formatDeltaMs(profile.genai.handoff_p95_delta_ms)}
                              </td>
                            </tr>
                            <tr>
                              <td>Handoff OK</td>
                              <td className="mono tabular">
                                {`${(profile.genai.base.handoff_success_rate * 100).toFixed(1)}%`}
                              </td>
                              <td className="mono tabular">
                                {`${(profile.genai.candidate.handoff_success_rate * 100).toFixed(1)}%`}
                              </td>
                              <td className="mono tabular">
                                {`${profile.genai.handoff_success_delta >= 0 ? '+' : ''}${(profile.genai.handoff_success_delta * 100).toFixed(1)}pp`}
                              </td>
                            </tr>
                          </>
                        )}
                        {(profile.genai.base.guardrail_violations > 0 ||
                          profile.genai.candidate.guardrail_violations > 0) && (
                          <tr>
                            <td>Guardrails</td>
                            <td className="mono tabular">
                              {`${(profile.genai.base.guardrail_rate * 100).toFixed(1)}%`}
                            </td>
                            <td className="mono tabular">
                              {`${(profile.genai.candidate.guardrail_rate * 100).toFixed(1)}%`}
                            </td>
                            <td className="mono tabular">
                              {`${profile.genai.guardrail_rate_delta >= 0 ? '+' : ''}${(profile.genai.guardrail_rate_delta * 100).toFixed(1)}pp`}
                            </td>
                          </tr>
                        )}
                        {Object.entries(profile.genai.candidate.eval_scores ?? {}).map(([name, val]) => {
                          const baseVal = profile.genai?.base.eval_scores?.[name];
                          const dVal = profile.genai?.eval_deltas?.[name];
                          return (
                            <tr key={name}>
                              <td className="mono">{name}</td>
                              <td className="mono tabular">
                                {baseVal != null ? baseVal.toFixed(2) : '—'}
                              </td>
                              <td className="mono tabular">{val.toFixed(2)}</td>
                              <td className="mono tabular">
                                {dVal != null ? `${dVal >= 0 ? '+' : ''}${dVal.toFixed(2)}` : '—'}
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                </div>
              )}

              {profile.cpu_profile_delta &&
                (profile.cpu_profile_delta.top_regressed.length > 0 ||
                  profile.cpu_profile_delta.top_improved.length > 0) && (
                <div className="panel-card" data-testid="cpu-profile-delta-card">
                  <div className="panel-card-header">
                    <h3 className="panel-card-title">Hot Functions</h3>
                  </div>
                  <div className="table-wrap table-wrap-flush">
                    <table>
                      <thead>
                        <tr>
                          <th>Function</th>
                          <th>Base</th>
                          <th>Change</th>
                          <th>Delta</th>
                        </tr>
                      </thead>
                      <tbody>
                        {[
                          ...profile.cpu_profile_delta.top_regressed,
                          ...profile.cpu_profile_delta.top_improved,
                        ]
                          .slice(0, 10)
                          .map((fn, idx) => (
                            <tr key={`${fn.symbol}-${idx}`}>
                              <td className="mono strong">{fn.symbol}</td>
                              <td className="mono tabular">
                                {fn.baseline_self_ms != null ? `${fn.baseline_self_ms.toFixed(1)} ms` : '—'}
                              </td>
                              <td className="mono tabular">
                                {fn.candidate_self_ms != null ? `${fn.candidate_self_ms.toFixed(1)} ms` : `${fn.self_ms.toFixed(1)} ms`}
                              </td>
                              <td className="mono tabular">
                                {fn.delta_self_ms != null ? formatDeltaMs(fn.delta_self_ms) : '—'}
                              </td>
                            </tr>
                          ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              )}
            </div>
          )}

          {/* TAB 3: ROUTES */}
          {detailTab === 'routes' && (
            <div className="panel-card" data-testid="endpoint-diff-explorer">
              <div className="panel-card-header">
                <h3 className="panel-card-title">Routes</h3>
                <div className="meta-pills">
                  <div className="filter-pills" role="group" aria-label="Filter routes">
                    {(
                      [
                        { id: 'all', label: 'All', count: endpointCounts.all },
                        { id: 'added', label: 'Added', count: endpointCounts.added },
                        { id: 'changed', label: 'Changed', count: endpointCounts.changed },
                        { id: 'regressed', label: 'Slower', count: endpointCounts.regressed },
                        { id: 'removed', label: 'Removed', count: endpointCounts.removed },
                      ] as const
                    ).map((opt) => {
                      if (opt.id !== 'all' && opt.count === 0) return null;
                      return (
                        <button
                          key={opt.id}
                          type="button"
                          className={`filter-pill ${endpointFilter === opt.id ? 'filter-pill-active' : ''}`}
                          aria-pressed={endpointFilter === opt.id}
                          onClick={() => setEndpointFilter(opt.id)}
                        >
                          <span>{opt.label}</span>
                          <span className="pill-count mono tabular">{opt.count}</span>
                        </button>
                      );
                    })}
                  </div>
                  <input
                    type="search"
                    className="explorer-search"
                    aria-label="Filter routes"
                    placeholder="Filter path…"
                    value={endpointSearch}
                    onChange={(e) => setEndpointSearch(e.target.value)}
                  />
                </div>
              </div>

              {visibleEndpoints.length === 0 ? (
                <div className="empty">No matching routes.</div>
              ) : (
                <div className="table-wrap table-wrap-flush">
                  <table>
                    <thead>
                      <tr>
                        <th>Route</th>
                        <th>Diff</th>
                        <th>Status</th>
                        <th>Base p99</th>
                        <th>Change p99</th>
                        <th>Delta</th>
                      </tr>
                    </thead>
                    <tbody>
                      {visibleEndpoints.map((item) => {
                        const isExpanded = Boolean(expandedEndpoints[item.key]);
                        const hasDiff = Boolean(item.endpoint.json_diff_summary || item.endpoint.body_changed);
                        const baseStatus = item.endpoint.baseline_status ?? (item.baselineEndpoint ? pickPrimaryStatus(item.baselineEndpoint) : null);
                        const candStatus = item.endpoint.candidate_status ?? (item.candidateEndpoint ? pickPrimaryStatus(item.candidateEndpoint) : null);

                        return (
                          <Fragment key={item.key}>
                            <tr
                              className={hasDiff ? 'row-clickable' : ''}
                              onClick={() => {
                                if (!hasDiff) return;
                                setExpandedEndpoints((prev) => ({
                                  ...prev,
                                  [item.key]: !prev[item.key],
                                }));
                              }}
                            >
                              <td>
                                <span className={methodBadgeClass(item.endpoint.method)}>
                                  {item.endpoint.method.toUpperCase()}
                                </span>{' '}
                                <span className="mono">{item.endpoint.path}</span>
                              </td>
                              <td>
                                <Badge
                                  label={categoryLabel(item.category)}
                                  tone={categoryBadgeTone(item.category)}
                                />
                              </td>
                              <td className="mono tabular">
                                {baseStatus !== null && candStatus !== null && baseStatus !== candStatus
                                  ? `${baseStatus} → ${candStatus}`
                                  : candStatus ?? baseStatus ?? '—'}
                              </td>
                              <td className="mono tabular">
                                {item.baselineEndpoint ? formatDurationMs(item.baselineEndpoint.p99_ms) : '—'}
                              </td>
                              <td className="mono tabular">
                                {item.candidateEndpoint ? formatDurationMs(item.candidateEndpoint.p99_ms) : '—'}
                              </td>
                              <td className="mono tabular">
                                {item.p99DeltaMs !== null
                                  ? `${formatDeltaMs(item.p99DeltaMs)} (${formatDeltaPct(item.p99DeltaPct ?? 0)})`
                                  : '—'}
                              </td>
                            </tr>
                            {isExpanded && hasDiff && (
                              <tr className="diff-drawer-row">
                                <td colSpan={6}>
                                  <div className="diff-drawer mono">
                                    {item.endpoint.json_diff_summary || 'Response body changed.'}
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
              )}
            </div>
          )}

          {/* TAB 4: SIZING */}
          {detailTab === 'sizing' && (
            <div className="panel-card" data-testid="machine-sizing-table">
              <div className="panel-card-header">
                <h3 className="panel-card-title">Machine Sizing</h3>
                <span className="muted-text mono" style={{ fontSize: '0.78rem' }}>
                  {`${profile.hardware.cpu_model} · ${profile.hardware.physical_cores}c · ${formatRamGib(profile.hardware.total_ram_gib)} GiB`}
                </span>
              </div>
              {profile.recommendations.length === 0 ? (
                <div className="empty">No sizing recommendations for this change.</div>
              ) : (
                <div className="table-wrap table-wrap-flush">
                  <table>
                    <thead>
                      <tr>
                        <th>Tier</th>
                        <th>Traffic</th>
                        <th>Compute</th>
                        <th>Database</th>
                        <th>Est. p99</th>
                        <th>Headroom</th>
                      </tr>
                    </thead>
                    <tbody>
                      {profile.recommendations.map((tier) => (
                        <tr key={tier.tier_name}>
                          <td className="strong">{tier.tier_name}</td>
                          <td className="mono tabular">{`${formatNumber(tier.target_rpm)} rpm`}</td>
                          <td className="mono">
                            {`${tier.replicas}× ${tier.compute_instance} (${tier.compute_vcpus} vCPU, ${formatRamGib(tier.compute_ram_gib)} GiB)`}
                          </td>
                          <td className="mono">{tier.database_instance}</td>
                          <td className="mono tabular">{formatDurationMs(tier.projected_p99_ms)}</td>
                          <td className="mono tabular">{`${tier.headroom_pct.toFixed(0)}%`}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
