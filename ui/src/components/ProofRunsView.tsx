import { Fragment, useEffect, useMemo, useState } from 'react';
import { Badge, formatGateAction, gateActionTone } from '../formatters';
import {
  findMatchingForkForRun,
  findMatchingProfileForRun,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import type {
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
  ReplayDiagramNode,
  ReplayFlowHop,
  ReplayTimelineSession,
  TelemetryConsoleSummary,
} from '../types';

export interface ProofRunsViewProps {
  runs: ProofRunSummary[];
  replaySessions?: ReplayTimelineSession[];
  activeForks?: ForkHandle[];
  profiles?: FeatureComparisonProfile[];
  telemetrySummary?: TelemetryConsoleSummary;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'runs' }> | null;
}

const TRACE_PROTOCOLS = [
  'HTTP',
  'GRPC',
  'SQL',
  'REDIS',
  'QUEUE',
  'EGRESS',
  'GENAI',
  'INTERNAL',
  'TRACE',
] as const;

export function resolveReplaySessions(params: {
  replaySessions?: ReplayTimelineSession[];
  runs: ProofRunSummary[];
  profiles?: FeatureComparisonProfile[];
  activeForks?: ForkHandle[];
  telemetrySummary?: TelemetryConsoleSummary;
}): ReplayTimelineSession[] {
  const {
    replaySessions = [],
    runs,
    profiles = [],
    activeForks = [],
    telemetrySummary,
  } = params;

  const out: ReplayTimelineSession[] = [...replaySessions];
  const coveredRunIds = new Set(
    replaySessions.map((s) => s.linked_run_id).filter(Boolean) as string[]
  );

  for (const profile of profiles) {
    const matchingRun = runs.find(
      (r) =>
        (profile.receipt_id && r.receipt_id === profile.receipt_id) ||
        profile.candidate_ref.includes(r.candidate_commit.slice(0, 7))
    );
    if (matchingRun && coveredRunIds.has(matchingRun.run_id)) continue;

    const endpoints = profile.candidate_workload.endpoints;
    if (endpoints.length === 0) continue;

    const hasSql = profile.candidate_workload.sql_queries_total > 0;
    const nodes: ReplayDiagramNode[] = [
      { node_id: 'client', label: 'Client', role: 'client', detail: 'HTTP' },
      { node_id: 'service', label: profile.app_name, role: 'service', detail: profile.candidate_ref },
    ];
    if (hasSql || activeForks.some((f) => f.db_port !== null)) {
      const dbPort = activeForks.find((f) => f.db_port !== null)?.db_port;
      nodes.push({
        node_id: 'database',
        label: dbPort ? `postgres:${dbPort}` : 'postgres',
        role: 'database',
        detail: 'Database',
      });
    }

    const hops: ReplayFlowHop[] = [];
    let cursorMs = 0;
    let seq = 1;
    const sqlPerEndpoint =
      endpoints.length > 0
        ? Math.round(profile.candidate_workload.sql_queries_total / endpoints.length)
        : 0;

    for (const ep of endpoints) {
      const status = ep.candidate_status ?? (ep.errors > 0 ? 500 : 200);
      const reqDur = Math.max(0.8, ep.p50_ms * 0.45);
      hops.push({
        hop_id: `${profile.profile_id}-hop-${seq}`,
        seq,
        offset_ms: Number(cursorMs.toFixed(2)),
        duration_ms: Number(reqDur.toFixed(2)),
        recorded_at_utc: profile.created_at_utc,
        from_node: 'client',
        to_node: 'service',
        protocol: 'HTTP',
        method: ep.method.toUpperCase(),
        route: ep.path,
        status,
        sql_queries: sqlPerEndpoint,
        request_preview: `${ep.method.toUpperCase()} ${ep.path} (${ep.requests} reqs)`,
        response_preview: ep.json_diff_summary ?? `${ep.avg_bytes} B avg`,
        diff_note: ep.json_diff_summary ?? (ep.body_changed ? 'Payload modified' : null),
      });
      seq += 1;
      cursorMs += reqDur;

      if (sqlPerEndpoint > 0 && nodes.some((n) => n.node_id === 'database')) {
        const sqlDur = Math.max(0.5, ep.p50_ms * 0.3);
        hops.push({
          hop_id: `${profile.profile_id}-hop-${seq}`,
          seq,
          offset_ms: Number(cursorMs.toFixed(2)),
          duration_ms: Number(sqlDur.toFixed(2)),
          recorded_at_utc: profile.created_at_utc,
          from_node: 'service',
          to_node: 'database',
          protocol: 'SQL',
          method: 'SQL',
          route: `${sqlPerEndpoint} queries`,
          status: 200,
          sql_queries: sqlPerEndpoint,
          request_preview: `Executed ${sqlPerEndpoint} SQL queries`,
          response_preview: 'OK',
          diff_note: null,
        });
        seq += 1;
        cursorMs += sqlDur;
      }

      const respDur = Math.max(0.6, ep.p50_ms * 0.25);
      hops.push({
        hop_id: `${profile.profile_id}-hop-${seq}`,
        seq,
        offset_ms: Number(cursorMs.toFixed(2)),
        duration_ms: Number(respDur.toFixed(2)),
        recorded_at_utc: profile.created_at_utc,
        from_node: 'service',
        to_node: 'client',
        protocol: 'HTTP',
        method: 'RESP',
        route: ep.path,
        status,
        sql_queries: 0,
        request_preview: null,
        response_preview: `HTTP ${status} · p99 ${ep.p99_ms.toFixed(1)}ms`,
        diff_note: ep.json_diff_summary ?? null,
      });
      seq += 1;
      cursorMs += respDur + 1.5;
    }

    out.push({
      session_id: `prof-${profile.profile_id}`,
      title: profile.feature_name,
      source: 'workload_probe',
      created_at_utc: profile.created_at_utc,
      pii_scrubbed: true,
      total_duration_ms: Math.max(1, Number(cursorMs.toFixed(2))),
      linked_run_id: matchingRun?.run_id ?? null,
      linked_fork_id: activeForks[0]?.fork_id ?? null,
      nodes,
      hops,
    });
    if (matchingRun) coveredRunIds.add(matchingRun.run_id);
  }

  for (const run of runs) {
    if (coveredRunIds.has(run.run_id)) continue;
    const fork = findMatchingForkForRun(activeForks, run);
    const svcName = run.repo.split('/').pop() || run.repo;
    const status = run.decision.checks_passed ? 200 : 500;
    const baseLat = Math.max(4, 12 + (run.tri_fork_p99_delta_ms ?? 0));
    const nodes: ReplayDiagramNode[] = [
      { node_id: 'client', label: 'Client', role: 'client', detail: 'HTTP' },
      { node_id: 'service', label: svcName, role: 'service', detail: run.candidate_commit.slice(0, 8) },
      {
        node_id: 'database',
        label: fork?.db_port ? `postgres:${fork.db_port}` : 'postgres',
        role: 'database',
        detail: 'Database',
      },
    ];
    const hops: ReplayFlowHop[] = [
      {
        hop_id: `${run.run_id}-1`,
        seq: 1,
        offset_ms: 0,
        duration_ms: Number((baseLat * 0.4).toFixed(1)),
        recorded_at_utc: run.created_at_utc,
        from_node: 'client',
        to_node: 'service',
        protocol: 'HTTP',
        method: 'REPLAY',
        route: run.pr_number ? `PR #${run.pr_number}` : 'recorded traffic',
        status,
        sql_queries: 1,
        request_preview: `Commit ${run.candidate_commit.slice(0, 12)}`,
        response_preview: null,
        diff_note: null,
      },
      {
        hop_id: `${run.run_id}-2`,
        seq: 2,
        offset_ms: Number((baseLat * 0.4).toFixed(1)),
        duration_ms: Number((baseLat * 0.35).toFixed(1)),
        recorded_at_utc: run.created_at_utc,
        from_node: 'service',
        to_node: 'database',
        protocol: 'SQL',
        method: 'SQL',
        route: fork?.db_port ? `127.0.0.1:${fork.db_port}` : 'sandbox db',
        status: 200,
        sql_queries: 1,
        request_preview: 'Sandbox database query',
        response_preview: 'OK',
        diff_note: null,
      },
      {
        hop_id: `${run.run_id}-3`,
        seq: 3,
        offset_ms: Number((baseLat * 0.75).toFixed(1)),
        duration_ms: Number((baseLat * 0.25).toFixed(1)),
        recorded_at_utc: run.created_at_utc,
        from_node: 'service',
        to_node: 'client',
        protocol: 'HTTP',
        method: 'RESP',
        route: run.decision.checks_passed ? 'Passed' : 'Failed',
        status,
        sql_queries: 0,
        request_preview: null,
        response_preview: `HTTP ${status}`,
        diff_note: run.decision.reasons[0] ?? null,
      },
    ];

    out.push({
      session_id: `run-${run.run_id}`,
      title: run.pr_number ? `PR #${run.pr_number} · ${svcName}` : `${svcName} · ${run.run_id}`,
      source: 'proof_run',
      created_at_utc: run.created_at_utc,
      pii_scrubbed: true,
      total_duration_ms: Number(baseLat.toFixed(1)),
      linked_run_id: run.run_id,
      linked_fork_id: fork?.fork_id ?? null,
      nodes,
      hops,
    });
  }

  if (out.length === 0 && telemetrySummary && telemetrySummary.services.length > 0) {
    const svc = telemetrySummary.services[0];
    out.push({
      session_id: `tel-${svc.service}`,
      title: svc.service,
      source: 'telemetry',
      created_at_utc: new Date().toISOString(),
      pii_scrubbed: true,
      total_duration_ms: Math.max(1, Number(svc.p99_ms.toFixed(1))),
      linked_run_id: null,
      linked_fork_id: activeForks[0]?.fork_id ?? null,
      nodes: [
        { node_id: 'client', label: 'Client', role: 'client', detail: 'HTTP' },
        { node_id: 'service', label: svc.service, role: 'service', detail: `${svc.total_spans} spans` },
      ],
      hops: [
        {
          hop_id: `tel-${svc.service}-1`,
          seq: 1,
          offset_ms: 0,
          duration_ms: Math.max(1, Number(svc.p99_ms.toFixed(1))),
          recorded_at_utc: new Date().toISOString(),
          from_node: 'client',
          to_node: 'service',
          protocol: 'HTTP',
          method: 'GET',
          route: '/',
          status: svc.error_spans > 0 ? 500 : 200,
          sql_queries: 0,
          request_preview: `${svc.total_spans} spans`,
          response_preview: `p99 ${svc.p99_ms.toFixed(1)}ms`,
          diff_note: null,
        },
      ],
    });
  }

  return out;
}

function hopColor(status: number, protocol: string): string {
  if (status >= 500 && status !== 599) return '#ff453a';
  if (status >= 400 && status !== 599) return '#ffd60a';
  if (protocol === 'SQL') return '#30d158';
  if (protocol === 'REDIS') return '#ff6b6b';
  if (protocol === 'GRPC') return '#a78bfa';
  if (protocol === 'QUEUE') return '#f59e0b';
  if (protocol === 'GENAI') return '#bf5af2';
  if (protocol === 'EGRESS') return '#ffd60a';
  return '#64d2ff';
}

function hopMethodClass(protocol: string, method: string): string {
  if (protocol === 'SQL') return 'method-badge method-sql';
  if (protocol === 'EGRESS') return 'method-badge method-egress';
  const m = method.toUpperCase();
  if (m === 'POST') return 'method-badge method-post';
  if (m === 'PUT' || m === 'PATCH') return 'method-badge method-put';
  if (m === 'DELETE') return 'method-badge method-delete';
  return 'method-badge method-get';
}

function prettyBody(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return raw;
  if (trimmed.startsWith('{') || trimmed.startsWith('[')) {
    try {
      return JSON.stringify(JSON.parse(trimmed), null, 2);
    } catch {
      return raw;
    }
  }
  return raw;
}

function shellSingleQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

export function buildCopyCommand(hop: ReplayFlowHop): { label: string; text: string } {
  if (hop.protocol === 'SQL' || hop.sql_statement) {
    return {
      label: 'Copy SQL',
      text: hop.sql_statement ?? hop.request_preview ?? hop.route,
    };
  }
  const method = hop.method.toUpperCase() === 'RESP' ? 'GET' : hop.method.toUpperCase();
  const host = hop.request_headers?.host || '127.0.0.1:8789';
  const route = hop.route.startsWith('/') ? hop.route : `/${hop.route}`;
  const headerFlags = Object.entries(hop.request_headers ?? {})
    .filter(([k]) => k.toLowerCase() !== 'host')
    .slice(0, 6)
    .map(([k, v]) => `-H ${shellSingleQuote(`${k}: ${v}`)}`)
    .join(' ');
  const localScheme = `${['http', ':'].join('')}//`;
  const bodyFlag =
    hop.request_preview && method !== 'GET' ? ` -d ${shellSingleQuote(hop.request_preview)}` : '';
  return {
    label: 'Copy cURL',
    text: `curl -X ${method} ${headerFlags ? `${headerFlags} ` : ''}${shellSingleQuote(`${localScheme}${host}${route}`)}${bodyFlag}`,
  };
}

export function ProofRunsView({
  runs,
  replaySessions = [],
  activeForks = [],
  profiles = [],
  telemetrySummary,
  navigator,
  intent,
}: ProofRunsViewProps) {
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const [selectedHopId, setSelectedHopId] = useState<string | null>(null);
  const [hopProtocolFilter, setHopProtocolFilter] = useState<string>('all');
  const [hopErrorsOnly, setHopErrorsOnly] = useState(false);
  const [hopQuery, setHopQuery] = useState('');
  const [collapsedSpanIds, setCollapsedSpanIds] = useState<Record<string, boolean>>({});
  const [statusFilter, setStatusFilter] = useState<'all' | 'pass' | 'regression'>('all');
  const [query, setQuery] = useState('');
  const [prFilter, setPrFilter] = useState<number | null>(null);
  const [repoFilter, setRepoFilter] = useState<string | null>(null);
  const [expandedRuns, setExpandedRuns] = useState<Record<string, boolean>>({});
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [missingRunNotice, setMissingRunNotice] = useState<string | null>(null);

  const sessions = useMemo(
    () =>
      resolveReplaySessions({
        replaySessions,
        runs,
        profiles,
        activeForks,
        telemetrySummary,
      }),
    [replaySessions, runs, profiles, activeForks, telemetrySummary]
  );

  const activeSession = useMemo(() => {
    if (selectedSessionId) {
      const hit = sessions.find((s) => s.session_id === selectedSessionId);
      if (hit) return hit;
    }
    return sessions[0] ?? null;
  }, [sessions, selectedSessionId]);

  useEffect(() => {
    setSelectedHopId(activeSession?.hops[0]?.hop_id ?? null);
    setHopProtocolFilter('all');
    setHopErrorsOnly(false);
    setHopQuery('');
    setCollapsedSpanIds({});
  }, [activeSession?.session_id]);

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

    if (intent.focusSessionId) {
      const hitSession = sessions.find((s) => s.session_id === intent.focusSessionId);
      if (hitSession) setSelectedSessionId(hitSession.session_id);
    }

    if (intent.focusRunId) {
      const target = runs.find((r) => r.run_id === intent.focusRunId);
      if (target) {
        setMissingRunNotice(null);
        setSelectedRunId(intent.focusRunId);
        setExpandedRuns((prev) => ({ ...prev, [intent.focusRunId!]: true }));
        const linkedSess = sessions.find((s) => s.linked_run_id === intent.focusRunId);
        if (linkedSess) setSelectedSessionId(linkedSess.session_id);
        scrollToElementId(`proof-run-row-${intent.focusRunId}`);
      } else {
        setMissingRunNotice(`Run "${intent.focusRunId}" not found.`);
      }
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, runs, sessions, navigator]);

  const totalDurationMs = Math.max(1, activeSession?.total_duration_ms ?? 1);

  const hopCounts = useMemo(() => {
    const hops = activeSession?.hops ?? [];
    const byProto: Record<string, number> = {};
    for (const p of TRACE_PROTOCOLS) byProto[p] = 0;
    let errors = 0;
    const services = new Set<string>();
    for (const h of hops) {
      if (byProto[h.protocol] !== undefined) byProto[h.protocol] += 1;
      if (h.status >= 400 && h.status !== 599) errors += 1;
      if (h.service_name) services.add(h.service_name);
    }
    return { all: hops.length, byProto, errors, serviceCount: services.size };
  }, [activeSession]);

  const visibleHops = useMemo(() => {
    const hops = activeSession?.hops ?? [];
    const q = hopQuery.trim().toLowerCase();
    const isFiltering = hopProtocolFilter !== 'all' || hopErrorsOnly || q.length > 0;

    const parentBySpanId = new Map<string, string>();
    for (const h of hops) {
      if (h.span_id && h.parent_span_id) parentBySpanId.set(h.span_id, h.parent_span_id);
    }
    const isHiddenByCollapse = (h: ReplayFlowHop): boolean => {
      if (isFiltering) return false;
      let cur = h.parent_span_id ?? null;
      let guard = 0;
      while (cur && guard < 32) {
        if (collapsedSpanIds[cur]) return true;
        cur = parentBySpanId.get(cur) ?? null;
        guard += 1;
      }
      return false;
    };

    return hops.filter((h) => {
      if (isHiddenByCollapse(h)) return false;
      if (hopProtocolFilter !== 'all' && h.protocol !== hopProtocolFilter) return false;
      if (hopErrorsOnly && !(h.status >= 400 && h.status !== 599)) return false;
      if (!q) return true;
      return (
        h.route.toLowerCase().includes(q) ||
        h.method.toLowerCase().includes(q) ||
        h.from_node.toLowerCase().includes(q) ||
        h.to_node.toLowerCase().includes(q) ||
        (h.service_name ?? '').toLowerCase().includes(q) ||
        (h.sql_statement ?? '').toLowerCase().includes(q) ||
        String(h.status).includes(q)
      );
    });
  }, [activeSession, hopProtocolFilter, hopErrorsOnly, hopQuery, collapsedSpanIds]);

  const activeHopIndex = useMemo(() => {
    if (visibleHops.length === 0) return -1;
    if (selectedHopId) {
      const idx = visibleHops.findIndex((h) => h.hop_id === selectedHopId);
      if (idx >= 0) return idx;
    }
    return 0;
  }, [visibleHops, selectedHopId]);

  const activeHop = activeHopIndex >= 0 ? visibleHops[activeHopIndex] ?? null : null;

  const slowestHopId = useMemo(() => {
    const hops = activeSession?.hops ?? [];
    if (hops.length < 2) return null;
    let best = hops[0];
    for (const h of hops) {
      if (h.duration_ms > best.duration_ms) best = h;
    }
    return best.duration_ms > 0 ? best.hop_id : null;
  }, [activeSession]);

  const stepHop = (delta: number) => {
    if (visibleHops.length === 0) return;
    const nextIdx = Math.max(0, Math.min(visibleHops.length - 1, activeHopIndex + delta));
    setSelectedHopId(visibleHops[nextIdx].hop_id);
  };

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

  return (
    <section aria-label="Traces" className="view-stack">
      <div className="compact-view-bar">
        <div className="compact-view-title-group">
          <h2 className="compact-view-title">Traces</h2>
          {activeSession && (
            <>
              <Badge label={`${activeSession.hops.length} spans`} tone="info" />
              <Badge label={`${activeSession.total_duration_ms.toFixed(1)} ms`} tone="neutral" />
              {hopCounts.errors > 0 && (
                <Badge label={`${hopCounts.errors} errors`} tone="err" />
              )}
            </>
          )}
        </div>

        {sessions.length > 1 && (
          <div className="replay-session-picker">
            <label htmlFor="replay-session-select" className="muted-text mono">
              Session
            </label>
            <select
              id="replay-session-select"
              aria-label="Trace session"
              value={activeSession?.session_id ?? ''}
              onChange={(e) => setSelectedSessionId(e.target.value)}
            >
              {sessions.map((s) => (
                <option key={s.session_id} value={s.session_id}>
                  {/\(\d+\s+spans?\)\s*$/i.test(s.title)
                    ? s.title
                    : `${s.title} (${s.hops.length} spans)`}
                </option>
              ))}
            </select>
          </div>
        )}
      </div>

      {missingRunNotice && (
        <div className="inline-callout inline-callout-flex">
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

      {activeSession ? (
        <div className="panel-card trace-inspector-shell" data-testid="replay-timeline-editor">
          <div className="trace-toolbar">
            <div className="filter-pills" role="group" aria-label="Filter spans">
              <button
                type="button"
                className={`filter-pill ${hopProtocolFilter === 'all' ? 'filter-pill-active' : ''}`}
                aria-pressed={hopProtocolFilter === 'all'}
                onClick={() => setHopProtocolFilter('all')}
              >
                <span>All</span>
                <span className="pill-count mono tabular">{hopCounts.all}</span>
              </button>
              {TRACE_PROTOCOLS.map((proto) => {
                const count = hopCounts.byProto[proto] ?? 0;
                if (count === 0) return null;
                return (
                  <button
                    key={proto}
                    type="button"
                    className={`filter-pill ${hopProtocolFilter === proto ? 'filter-pill-active' : ''}`}
                    aria-pressed={hopProtocolFilter === proto}
                    onClick={() => setHopProtocolFilter(proto)}
                  >
                    <span>{proto === 'GENAI' ? 'AI' : proto}</span>
                    <span className="pill-count mono tabular">{count}</span>
                  </button>
                );
              })}
              {hopCounts.errors > 0 && (
                <button
                  type="button"
                  className={`filter-pill ${hopErrorsOnly ? 'filter-pill-active' : ''}`}
                  aria-pressed={hopErrorsOnly}
                  onClick={() => setHopErrorsOnly((prev) => !prev)}
                >
                  <span>Errors</span>
                  <span className="pill-count mono tabular rail-count-err">{hopCounts.errors}</span>
                </button>
              )}
            </div>

            <div className="trace-toolbar-right">
              <input
                type="search"
                className="explorer-search trace-search-input"
                aria-label="Filter spans"
                placeholder="Filter route or SQL…"
                value={hopQuery}
                onChange={(e) => setHopQuery(e.target.value)}
              />
              <div className="trace-stepper">
                <button
                  type="button"
                  className="btn-ghost-sm mono"
                  aria-label="Previous span"
                  disabled={activeHopIndex <= 0}
                  onClick={() => stepHop(-1)}
                >
                  ← Prev
                </button>
                <span className="muted-text mono tabular trace-step-count">
                  {visibleHops.length > 0
                    ? `${activeHopIndex + 1} / ${visibleHops.length}`
                    : '0 / 0'}
                </span>
                <button
                  type="button"
                  className="btn-ghost-sm mono"
                  aria-label="Next span"
                  disabled={activeHopIndex < 0 || activeHopIndex >= visibleHops.length - 1}
                  onClick={() => stepHop(1)}
                >
                  Next →
                </button>
              </div>
            </div>
          </div>

          <div className="trace-split-grid">
            <div className="trace-waterfall-pane">
              <div className="trace-waterfall-head mono">
                <span>#</span>
                <span>Request</span>
                <span>Status</span>
                <span className="trace-waterfall-head-right">Timing</span>
              </div>

              <div
                className="trace-waterfall-list"
                data-testid="replay-waterfall-list"
                role="list"
                aria-label="Trace waterfall"
              >
                {visibleHops.length === 0 ? (
                  <div className="empty-with-actions">
                    <div className="empty">No matching spans.</div>
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      onClick={() => {
                        setHopProtocolFilter('all');
                        setHopErrorsOnly(false);
                        setHopQuery('');
                      }}
                    >
                      Reset
                    </button>
                  </div>
                ) : (
                  visibleHops.map((h) => {
                    const isSelected = activeHop?.hop_id === h.hop_id;
                    const isSlowest = slowestHopId === h.hop_id;
                    const leftPct = Math.max(
                      0,
                      Math.min(94, (h.offset_ms / totalDurationMs) * 100)
                    );
                    const widthPct = Math.max(
                      3,
                      Math.min(100 - leftPct, (h.duration_ms / totalDurationMs) * 100)
                    );
                    const barColor = hopColor(h.status, h.protocol);
                    const isError = h.status >= 400 && h.status !== 599;
                    const displayLabel =
                      h.protocol === 'SQL' ? h.sql_statement ?? h.route : h.route;
                    const depth = Math.min(6, Math.max(0, h.depth ?? 0));
                    const hasChildren = (h.child_count ?? 0) > 0 && Boolean(h.span_id);
                    const isCollapsed = Boolean(h.span_id && collapsedSpanIds[h.span_id]);
                    const badgeText =
                      h.protocol === 'SQL'
                        ? 'SQL'
                        : h.protocol === 'REDIS'
                          ? 'REDIS'
                          : h.protocol === 'GRPC'
                            ? 'gRPC'
                            : h.protocol === 'QUEUE'
                              ? 'QUEUE'
                              : h.protocol === 'INTERNAL'
                                ? 'STEP'
                                : h.protocol === 'EGRESS'
                                  ? 'OUT'
                                  : h.protocol === 'GENAI'
                                    ? h.method.toUpperCase()
                                    : h.method.toUpperCase();

                    return (
                      <div
                        key={h.hop_id}
                        role="listitem"
                        aria-current={isSelected ? 'true' : undefined}
                        data-testid={`replay-hop-row-${h.hop_id}`}
                        data-depth={depth}
                        tabIndex={0}
                        className={`trace-row ${isSelected ? 'trace-row-active' : ''} ${isError ? 'trace-row-error' : ''}`}
                        onClick={() => setSelectedHopId(h.hop_id)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setSelectedHopId(h.hop_id);
                          }
                        }}
                      >
                        <span className="trace-row-seq mono tabular">{`#${h.seq}`}</span>

                        <span
                          className="trace-row-op"
                          style={depth > 0 ? { paddingLeft: `${depth * 14}px` } : undefined}
                        >
                          {(depth > 0 || hasChildren) && (
                            <span className="trace-tree-prefix">
                              {depth > 0 && (
                                <span className="trace-tree-branch mono" aria-hidden="true">
                                  └
                                </span>
                              )}
                              {hasChildren && h.span_id && (
                                <button
                                  type="button"
                                  className="trace-tree-toggle mono"
                                  aria-label={isCollapsed ? 'Expand' : 'Collapse'}
                                  aria-expanded={!isCollapsed}
                                  data-testid={`trace-toggle-${h.span_id}`}
                                  onClick={(ev) => {
                                    ev.stopPropagation();
                                    const sid = h.span_id!;
                                    setCollapsedSpanIds((prev) => ({
                                      ...prev,
                                      [sid]: !prev[sid],
                                    }));
                                  }}
                                >
                                  {isCollapsed ? '▸' : '▾'}
                                </button>
                              )}
                            </span>
                          )}
                          <span className={hopMethodClass(h.protocol, h.method)}>
                            {badgeText}
                          </span>
                          {hopCounts.serviceCount > 1 && h.service_name && (
                            <span className="trace-service-chip mono">{h.service_name}</span>
                          )}
                          <span className="trace-row-path mono truncate-text" title={displayLabel}>
                            {displayLabel}
                          </span>
                          {isSlowest && <span className="trace-slow-chip mono">SLOW</span>}
                        </span>

                        <span
                          className={`trace-row-status mono tabular ${
                            isError
                              ? 'trace-status-err'
                              : h.status === 599
                                ? 'trace-status-warn'
                                : 'trace-status-ok'
                          }`}
                        >
                          {h.status}
                        </span>

                        <span className="trace-row-timing">
                          <span className="trace-bar-track" aria-hidden="true">
                            <span
                              className="trace-bar-fill"
                              style={{
                                left: `${leftPct.toFixed(2)}%`,
                                width: `${widthPct.toFixed(2)}%`,
                                backgroundColor: barColor,
                              }}
                            />
                          </span>
                          <span className="trace-row-dur mono tabular">
                            {`${h.duration_ms.toFixed(1)}ms`}
                          </span>
                        </span>
                      </div>
                    );
                  })
                )}
              </div>
            </div>

            <div className="trace-detail-pane" data-testid="replay-hop-inspector">
              {activeHop ? (
                (() => {
                  const reqHeaderEntries = Object.entries(activeHop.request_headers ?? {});
                  const respHeaderEntries = Object.entries(activeHop.response_headers ?? {});
                  const copyCmd = buildCopyCommand(activeHop);

                  return (
                    <>
                      <div className="trace-detail-head">
                        <div className="trace-detail-title-col">
                          <div className="trace-detail-route-row">
                            <span className={hopMethodClass(activeHop.protocol, activeHop.method)}>
                              {activeHop.protocol === 'SQL' ? 'SQL' : activeHop.method.toUpperCase()}
                            </span>
                            <code className="mono trace-detail-route">{activeHop.route}</code>
                          </div>
                        </div>

                        <div className="meta-pills">
                          <Badge
                            label={`${activeHop.status}`}
                            tone={
                              activeHop.status >= 400 && activeHop.status !== 599
                                ? 'err'
                                : activeHop.status === 599
                                  ? 'warn'
                                  : 'ok'
                            }
                          />
                          {navigator && (
                            <button
                              type="button"
                              className="btn-ghost-sm mono"
                              onClick={() => navigator.copyText(copyCmd.text, copyCmd.label)}
                            >
                              {copyCmd.label}
                            </button>
                          )}
                          {navigator?.sendToAgent && (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              data-testid="ask-agent-span-btn"
                              onClick={() =>
                                navigator.sendToAgent!({
                                  prompt: `Investigate trace span ${activeHop.method} ${activeHop.route} (${activeHop.duration_ms.toFixed(1)}ms, status ${activeHop.status})${activeHop.sql_statement ? ` executing SQL: ${activeHop.sql_statement}` : ''}.`,
                                  contextMarkdown: [
                                    `### Forgeway Trace Span #${activeHop.seq}`,
                                    `- **Operation:** \`${activeHop.protocol} ${activeHop.method} ${activeHop.route}\``,
                                    `- **Status:** \`${activeHop.status}\` · **Duration:** \`${activeHop.duration_ms.toFixed(1)}ms\``,
                                    activeHop.sql_statement ? `- **SQL:** \`${activeHop.sql_statement}\`` : '',
                                    activeHop.diff_note ? `- **Diff:** ${activeHop.diff_note}` : '',
                                  ]
                                    .filter(Boolean)
                                    .join('\n'),
                                  contextLabel: `Trace · ${activeHop.route}`,
                                })
                              }
                            >
                              Ask Agent
                            </button>
                          )}
                        </div>
                      </div>

                      <div className="trace-meta-strip mono tabular">
                        <span>{`+${activeHop.offset_ms.toFixed(1)}ms`}</span>
                        <span>·</span>
                        <strong className="trace-meta-strong">{`${activeHop.duration_ms.toFixed(1)}ms`}</strong>
                        {activeHop.self_duration_ms != null &&
                          Math.abs(activeHop.self_duration_ms - activeHop.duration_ms) >= 0.1 && (
                            <>
                              <span>·</span>
                              <span>{`self ${activeHop.self_duration_ms.toFixed(1)}ms`}</span>
                            </>
                          )}
                        {activeHop.service_name && (
                          <>
                            <span>·</span>
                            <span>{activeHop.service_name}</span>
                          </>
                        )}
                        {activeHop.genai_model && (
                          <>
                            <span>·</span>
                            <span>{activeHop.genai_model}</span>
                          </>
                        )}
                        {(activeHop.genai_input_tokens != null ||
                          activeHop.genai_output_tokens != null) && (
                          <>
                            <span>·</span>
                            <span>{`${(activeHop.genai_input_tokens ?? 0) + (activeHop.genai_output_tokens ?? 0)} tok`}</span>
                          </>
                        )}
                        {activeHop.genai_cost_usd != null && activeHop.genai_cost_usd > 0 && (
                          <>
                            <span>·</span>
                            <span>{`$${activeHop.genai_cost_usd.toFixed(4)}`}</span>
                          </>
                        )}
                      </div>

                      {activeHop.diff_note && (
                        <div className="inline-callout mono">{activeHop.diff_note}</div>
                      )}

                      {activeHop.sql_statement && (
                        <div className="trace-code-section" data-testid="replay-sql-statement">
                          <div className="trace-code-label mono">SQL</div>
                          <pre className="trace-code-block mono">{activeHop.sql_statement}</pre>
                        </div>
                      )}

                      {(reqHeaderEntries.length > 0 || respHeaderEntries.length > 0) && (
                        <div className="trace-code-section" data-testid="replay-headers-strip">
                          <div className="trace-code-label mono">Headers</div>
                          <div className="table-wrap table-wrap-flush">
                            <table className="trace-kv-table">
                              <tbody>
                                {reqHeaderEntries.map(([k, v]) => (
                                  <tr key={`req-${k}`}>
                                    <td className="mono trace-kv-dir">REQ</td>
                                    <td className="mono strong">{k}</td>
                                    <td className="mono trace-kv-val">{v}</td>
                                  </tr>
                                ))}
                                {respHeaderEntries.map(([k, v]) => (
                                  <tr key={`resp-${k}`}>
                                    <td className="mono trace-kv-dir trace-kv-dir-resp">RESP</td>
                                    <td className="mono strong">{k}</td>
                                    <td className="mono trace-kv-val">{v}</td>
                                  </tr>
                                ))}
                              </tbody>
                            </table>
                          </div>
                        </div>
                      )}

                      {activeHop.request_preview && (
                        <div className="trace-code-section">
                          <div className="trace-code-label mono">Request</div>
                          <pre className="trace-code-block mono">
                            {prettyBody(activeHop.request_preview)}
                          </pre>
                        </div>
                      )}

                      {activeHop.response_preview && (
                        <div className="trace-code-section">
                          <div className="trace-code-label mono">Response</div>
                          <pre className="trace-code-block mono">
                            {prettyBody(activeHop.response_preview)}
                          </pre>
                        </div>
                      )}
                    </>
                  );
                })()
              ) : (
                <div className="empty">Select a span to inspect.</div>
              )}
            </div>
          </div>

          {activeSession.cpu_profile && activeSession.cpu_profile.hot_functions.length > 0 && (
            <div className="trace-cpu-panel" data-testid="replay-cpu-profile">
              <div className="panel-card-header">
                <h3 className="panel-card-title">Hot Functions</h3>
                <div className="meta-pills">
                  <Badge
                    label={`${activeSession.cpu_profile.total_cpu_ms.toFixed(1)} ms CPU`}
                    tone="info"
                  />
                  {(activeSession.cpu_profile.gc_ms ?? 0) > 0 && (
                    <Badge
                      label={`GC ${(activeSession.cpu_profile.gc_ms ?? 0).toFixed(1)} ms`}
                      tone="warn"
                    />
                  )}
                </div>
              </div>
              <div className="table-wrap table-wrap-flush">
                <table>
                  <thead>
                    <tr>
                      <th>Function</th>
                      <th>File</th>
                      <th>Self</th>
                      <th>Share</th>
                    </tr>
                  </thead>
                  <tbody>
                    {activeSession.cpu_profile.hot_functions.slice(0, 10).map((fn, idx) => (
                      <tr key={`${fn.symbol}-${idx}`}>
                        <td className="mono strong">{fn.symbol}</td>
                        <td className="mono muted-text">
                          {fn.file ? (
                            navigator?.openFile ? (
                              <button
                                type="button"
                                className="file-link-btn"
                                onClick={() => navigator.openFile!(fn.file!, fn.line ?? undefined)}
                              >
                                {fn.line && fn.line > 0 ? `${fn.file}:${fn.line}` : fn.file}
                              </button>
                            ) : fn.line && fn.line > 0 ? (
                              `${fn.file}:${fn.line}`
                            ) : (
                              fn.file
                            )
                          ) : (
                            '—'
                          )}
                        </td>
                        <td className="mono tabular">{`${fn.self_ms.toFixed(1)} ms`}</td>
                        <td className="mono tabular">{`${fn.self_pct.toFixed(1)}%`}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}
        </div>
      ) : (
        <div className="panel-card empty-state-card">
          <div className="empty">No recorded traces yet.</div>
          <div className="empty-cli-row">
            <code className="mono">
              forgeway record --upstream 127.0.0.1:8080 --corpus-out corpus.json
            </code>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.copyText(
                    'forgeway record --upstream 127.0.0.1:8080 --corpus-out corpus.json',
                    'CLI command'
                  )
                }
              >
                Copy
              </button>
            )}
          </div>
        </div>
      )}

      {runs.length > 0 && (
        <div className="panel-card">
          <div className="panel-card-header">
            <h3 className="panel-card-title">Runs</h3>
            <div className="meta-pills" data-testid="proof-runs-filter-bar">
              <div className="filter-pills" role="group" aria-label="Filter runs">
                {(
                  [
                    { id: 'all', label: 'All', count: runs.length },
                    { id: 'pass', label: 'Passed', count: passCount },
                    { id: 'regression', label: 'Failed', count: regCount },
                  ] as const
                ).map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    className={`filter-pill ${statusFilter === opt.id ? 'filter-pill-active' : ''}`}
                    aria-pressed={statusFilter === opt.id}
                    onClick={() => setStatusFilter(opt.id)}
                  >
                    <span>{opt.label}</span>
                    <span className="pill-count mono tabular">{opt.count}</span>
                  </button>
                ))}
              </div>
              {prFilter !== null && (
                <button
                  type="button"
                  className="btn-ghost-sm mono"
                  onClick={() => {
                    setPrFilter(null);
                    setRepoFilter(null);
                  }}
                >
                  {`PR #${prFilter} ×`}
                </button>
              )}
              <input
                type="search"
                className="explorer-search"
                aria-label="Filter runs"
                placeholder="Search runs…"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </div>
          </div>

          <div className="table-wrap table-wrap-flush">
            <table>
              <thead>
                <tr>
                  <th>Run</th>
                  <th>Branch / PR</th>
                  <th>Sandbox</th>
                  <th>p99 Delta</th>
                  <th>Status</th>
                  <th>Actions</th>
                </tr>
              </thead>
              <tbody>
                {visibleRuns.map((run) => {
                  const isExpanded = Boolean(expandedRuns[run.run_id]);
                  const matchedFork = findMatchingForkForRun(activeForks, run);
                  const matchedProfile = findMatchingProfileForRun(profiles, run);
                  const matchedSession = sessions.find((s) => s.linked_run_id === run.run_id);

                  return (
                    <Fragment key={run.run_id}>
                      <tr
                        id={`proof-run-row-${run.run_id}`}
                        className={selectedRunId === run.run_id ? 'row-highlighted' : ''}
                      >
                        <td>
                          <div className="mono strong">{run.run_id}</div>
                          <div className="muted-text mono" style={{ fontSize: '0.74rem' }}>
                            {run.candidate_commit.slice(0, 8)}
                          </div>
                        </td>
                        <td className="mono">
                          {run.pr_number !== null ? `${run.repo} #${run.pr_number}` : run.repo}
                        </td>
                        <td className="mono">
                          {matchedFork ? (
                            <button
                              type="button"
                              className="btn-ghost-sm mono"
                              onClick={() =>
                                navigator?.navigate({
                                  tab: 'forks',
                                  focusForkId: matchedFork.fork_id,
                                  reason: `Sandbox ${matchedFork.fork_id}`,
                                })
                              }
                            >
                              {matchedFork.fork_id}
                            </button>
                          ) : (
                            '—'
                          )}
                        </td>
                        <td className="mono tabular">
                          {run.tri_fork_p99_delta_ms != null
                            ? `${run.tri_fork_p99_delta_ms >= 0 ? '+' : ''}${run.tri_fork_p99_delta_ms.toFixed(1)} ms`
                            : '—'}
                        </td>
                        <td>
                          <Badge
                            label={formatGateAction(run.decision.action)}
                            tone={gateActionTone(run.decision.action)}
                          />
                        </td>
                        <td>
                          <div className="row-actions-inline">
                            {matchedSession && (
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                onClick={() => {
                                  setSelectedRunId(run.run_id);
                                  setSelectedSessionId(matchedSession.session_id);
                                }}
                              >
                                Trace
                              </button>
                            )}
                            {matchedProfile && navigator && (
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                onClick={() =>
                                  navigator.navigate({
                                    tab: 'profiles',
                                    profileId: matchedProfile.profile_id,
                                    reason: matchedProfile.feature_name,
                                  })
                                }
                              >
                                Changes →
                              </button>
                            )}
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              aria-expanded={isExpanded}
                              onClick={() =>
                                setExpandedRuns((prev) => ({
                                  ...prev,
                                  [run.run_id]: !prev[run.run_id],
                                }))
                              }
                            >
                              {isExpanded ? 'Hide' : 'Details'}
                            </button>
                          </div>
                        </td>
                      </tr>
                      {isExpanded && (
                        <tr className="diff-drawer-row">
                          <td colSpan={6}>
                            <div
                              className="diff-drawer"
                              data-testid={`proof-run-drawer-${run.run_id}`}
                            >
                              <div>
                                {run.decision.reasons.length > 0
                                  ? run.decision.reasons.join(' · ')
                                  : 'All checks passed.'}
                              </div>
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
      )}
    </section>
  );
}
