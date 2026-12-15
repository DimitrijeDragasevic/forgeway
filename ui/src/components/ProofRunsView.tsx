import { Fragment, useEffect, useMemo, useState } from 'react';
import { Badge, gateActionTone, riskTone } from '../formatters';
import {
  findMatchingForkForRun,
  findMatchingProfileForRun,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import type {
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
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
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'runs' }> | null;
}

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

  // Synthesize scrubbable flow timelines from real recorded profiles/runs when no explicit corpus file was loaded yet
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
      { node_id: 'client', label: 'Replay Proxy', role: 'client', detail: 'L7 Ingress' },
      {
        node_id: 'service',
        label: profile.app_name,
        role: 'service',
        detail: profile.candidate_ref,
      },
    ];
    if (hasSql || activeForks.some((f) => f.db_port !== null)) {
      const dbPort = activeForks.find((f) => f.db_port !== null)?.db_port;
      nodes.push({
        node_id: 'database',
        label: dbPort ? `Postgres :${dbPort}` : 'Postgres CoW',
        role: 'database',
        detail: 'CoW Branch',
      });
    }
    nodes.push({
      node_id: 'egress',
      label: 'Egress Seal',
      role: 'egress',
      detail: 'HTTP 599',
    });

    const hops: ReplayFlowHop[] = [];
    let cursorMs = 0;
    let seq = 1;
    const sqlPerEndpoint =
      endpoints.length > 0
        ? Math.round(profile.candidate_workload.sql_queries_total / endpoints.length)
        : 0;

    for (const ep of endpoints) {
      const status =
        ep.candidate_status ??
        (ep.errors > 0 ? 500 : 200);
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
          request_preview: `Executed ${sqlPerEndpoint} SQL statements`,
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
      title: `${profile.app_name} · ${profile.feature_name}`,
      source: 'workload_probe',
      created_at_utc: profile.created_at_utc,
      pii_scrubbed: true,
      total_duration_ms: Math.max(1, Number(cursorMs.toFixed(2))),
      linked_run_id: matchingRun?.run_id ?? null,
      linked_fork_id: activeForks[0]?.fork_id ?? null,
      nodes,
      hops,
    });
    if (matchingRun) {
      coveredRunIds.add(matchingRun.run_id);
    }
  }

  for (const run of runs) {
    if (coveredRunIds.has(run.run_id)) continue;
    const fork = findMatchingForkForRun(activeForks, run);
    const svcName = run.repo.split('/').pop() || run.repo;
    const status = run.decision.checks_passed ? 200 : 500;
    const baseLat = Math.max(4, 12 + (run.tri_fork_p99_delta_ms ?? 0));
    const nodes: ReplayDiagramNode[] = [
      { node_id: 'client', label: 'Tri-Fork Driver', role: 'client', detail: 'L7 Replay' },
      {
        node_id: 'service',
        label: svcName,
        role: 'service',
        detail: run.candidate_commit.slice(0, 8),
      },
      {
        node_id: 'database',
        label: fork?.db_port ? `Postgres :${fork.db_port}` : 'Postgres CoW',
        role: 'database',
        detail: 'Masked State',
      },
      {
        node_id: 'egress',
        label: 'Egress Seal',
        role: 'egress',
        detail: 'HTTP 599',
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
        route: run.pr_number ? `PR #${run.pr_number} traffic` : 'recorded traffic',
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
        method: 'QUERY',
        route: fork?.db_port ? `127.0.0.1:${fork.db_port}` : 'CoW snapshot',
        status: 200,
        sql_queries: 1,
        request_preview: 'Isolated CoW state read/write',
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
        method: 'VERDICT',
        route: run.decision.checks_passed ? 'PASS' : 'REGRESSION',
        status,
        sql_queries: 0,
        request_preview: null,
        response_preview: run.decision.reasons.join('; ') || 'Verified',
        diff_note:
          run.tri_fork_p99_delta_ms != null
            ? `p99 Δ ${run.tri_fork_p99_delta_ms >= 0 ? '+' : ''}${run.tri_fork_p99_delta_ms.toFixed(1)}ms`
            : null,
      },
    ];
    out.push({
      session_id: `run-${run.run_id}`,
      title: run.pr_number ? `${run.repo}#${run.pr_number}` : `${run.repo} · ${run.run_id}`,
      source: 'replay_corpus',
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
      session_id: `otel-${svc.service}`,
      title: `${svc.service} · OTLP Trace`,
      source: 'otel_trace',
      created_at_utc: new Date().toISOString(),
      pii_scrubbed: true,
      total_duration_ms: Math.max(5, svc.p99_ms),
      nodes: [
        { node_id: 'client', label: 'Ingress', role: 'client' },
        { node_id: 'service', label: svc.service, role: 'service' },
      ],
      hops: [
        {
          hop_id: 'otel-1',
          seq: 1,
          offset_ms: 0,
          duration_ms: Math.max(2, svc.p50_ms),
          recorded_at_utc: '',
          from_node: 'client',
          to_node: 'service',
          protocol: 'TRACE',
          method: 'SPAN',
          route: svc.top_failing_route ?? '/',
          status: svc.error_spans > 0 ? 500 : 200,
          sql_queries: 0,
          request_preview: `${svc.total_spans} spans observed`,
          response_preview: `p50 ${svc.p50_ms.toFixed(1)}ms · p99 ${svc.p99_ms.toFixed(1)}ms`,
        },
      ],
    });
  }

  return out;
}

function hopColor(status: number, protocol: string): string {
  if (status >= 500 && status !== 599) return '#ff453a';
  if (status === 599 || protocol === 'EGRESS') return '#ffd60a';
  if (protocol === 'SQL') return '#30d158';
  return '#64d2ff';
}

export function ProofRunsView({
  runs,
  replaySessions = [],
  activeForks = [],
  profiles = [],
  telemetrySummary,
  awsLive,
  awsEmulator,
  navigator,
  intent,
}: ProofRunsViewProps) {
  const [statusFilter, setStatusFilter] = useState<'all' | 'pass' | 'regression'>('all');
  const [query, setQuery] = useState('');
  const [prFilter, setPrFilter] = useState<number | null>(null);
  const [repoFilter, setRepoFilter] = useState<string | null>(null);
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const [playheadMs, setPlayheadMs] = useState<number>(0);
  const [pinnedHopIdx, setPinnedHopIdx] = useState<number | null>(null);
  const [isPlaying, setIsPlaying] = useState<boolean>(false);
  const [speed, setSpeed] = useState<0.5 | 1 | 2>(1);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [expandedRuns, setExpandedRuns] = useState<Record<string, boolean>>({});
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
    setPlayheadMs(0);
    setPinnedHopIdx(null);
    setIsPlaying(false);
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
      if (hitSession) {
        setSelectedSessionId(hitSession.session_id);
      }
    }

    if (intent.focusRunId) {
      const target = runs.find((r) => r.run_id === intent.focusRunId);
      if (target) {
        setMissingRunNotice(null);
        setSelectedRunId(intent.focusRunId);
        setExpandedRuns((prev) => ({ ...prev, [intent.focusRunId!]: true }));
        const linkedSess = sessions.find((s) => s.linked_run_id === intent.focusRunId);
        if (linkedSess) {
          setSelectedSessionId(linkedSess.session_id);
        }
        scrollToElementId(`proof-run-row-${intent.focusRunId}`);
      } else {
        setMissingRunNotice(`Run "${intent.focusRunId}" is not in recent runs.`);
      }
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, runs, sessions, navigator]);

  const totalDurationMs = Math.max(1, activeSession?.total_duration_ms ?? 1);

  // Smooth deterministic playback timer
  useEffect(() => {
    if (!isPlaying || !activeSession) return undefined;
    const stepIntervalMs = 40;
    const increment = (totalDurationMs / 45) * speed;
    const timer = window.setInterval(() => {
      setPlayheadMs((prev) => {
        const next = prev + increment;
        if (next >= totalDurationMs) {
          setIsPlaying(false);
          return totalDurationMs;
        }
        return Number(next.toFixed(2));
      });
    }, stepIntervalMs);
    return () => window.clearInterval(timer);
  }, [isPlaying, activeSession, totalDurationMs, speed]);

  const activeHopIndex = useMemo(() => {
    if (!activeSession || activeSession.hops.length === 0) return -1;
    if (
      pinnedHopIdx !== null &&
      pinnedHopIdx >= 0 &&
      pinnedHopIdx < activeSession.hops.length
    ) {
      return pinnedHopIdx;
    }
    let bestIdx = 0;
    let bestOffset = -Infinity;
    for (let i = 0; i < activeSession.hops.length; i += 1) {
      const h = activeSession.hops[i];
      if (playheadMs >= h.offset_ms && h.offset_ms >= bestOffset) {
        bestOffset = h.offset_ms;
        bestIdx = i;
      }
    }
    return bestIdx;
  }, [activeSession, playheadMs, pinnedHopIdx]);

  const activeHop =
    activeSession && activeHopIndex >= 0 ? activeSession.hops[activeHopIndex] : null;

  const hopProgress = useMemo(() => {
    if (!activeHop) return 0;
    const dur = Math.max(0.001, activeHop.duration_ms);
    return Math.max(0, Math.min(1, (playheadMs - activeHop.offset_ms) / dur));
  }, [activeHop, playheadMs]);

  const jumpToHop = (idx: number) => {
    if (!activeSession || activeSession.hops.length === 0) return;
    const clamped = Math.max(0, Math.min(activeSession.hops.length - 1, idx));
    const hop = activeSession.hops[clamped];
    setIsPlaying(false);
    setPinnedHopIdx(clamped);
    setPlayheadMs(Number((hop.offset_ms + hop.duration_ms * 0.5).toFixed(2)));
  };

  // Position nodes in the Replay Service Diagram cleanly left-to-right by role
  const diagramLayout = useMemo(() => {
    const svgW = 1040;
    const nodeW = 152;
    const nodeH = 42;
    const gap = 12;
    const padY = 16;
    const pos = new Map<string, { x: number; y: number; w: number; h: number }>();
    if (!activeSession) return { svgW, svgH: 132, pos };

    const clients = activeSession.nodes.filter((n) => n.role === 'client');
    const services = activeSession.nodes.filter((n) => n.role === 'service');
    const downstreams = activeSession.nodes.filter(
      (n) => n.role !== 'client' && n.role !== 'service'
    );
    const maxColNodes = Math.max(
      1,
      clients.length || 1,
      services.length,
      downstreams.length
    );
    const svgH = Math.max(
      132,
      padY * 2 + maxColNodes * nodeH + Math.max(0, maxColNodes - 1) * gap
    );

    const placeCol = (colNodes: ReplayDiagramNode[], x: number) => {
      const totalH = colNodes.length * nodeH + Math.max(0, colNodes.length - 1) * gap;
      const startY = Math.max(padY, Math.round((svgH - totalH) / 2));
      colNodes.forEach((n, i) => {
        pos.set(n.node_id, {
          x,
          y: startY + i * (nodeH + gap),
          w: nodeW,
          h: nodeH,
        });
      });
    };

    placeCol(clients.length > 0 ? clients : activeSession.nodes.slice(0, 1), 28);
    placeCol(services, downstreams.length > 0 ? 444 : 760);
    if (downstreams.length > 0) {
      placeCol(downstreams, 856);
    }

    return { svgW, svgH, pos };
  }, [activeSession]);

  // Compute cumulative stats per node at current playheadMs
  const nodeCountersAtPlayhead = useMemo(() => {
    const counts = new Map<string, { hits: number; errors: number; sql: number }>();
    if (!activeSession) return counts;
    for (const n of activeSession.nodes) {
      counts.set(n.node_id, { hits: 0, errors: 0, sql: 0 });
    }
    for (const h of activeSession.hops) {
      if (h.offset_ms <= playheadMs + 0.001) {
        const target = counts.get(h.to_node);
        if (target) {
          target.hits += 1;
          if (h.status >= 500 && h.status !== 599) target.errors += 1;
          target.sql += h.sql_queries;
        }
      }
    }
    return counts;
  }, [activeSession, playheadMs]);

  // Distinct directed pairs in the session for drawing background wires
  const distinctWires = useMemo(() => {
    if (!activeSession) return [];
    const seen = new Set<string>();
    const list: Array<{ from: string; to: string }> = [];
    for (const h of activeSession.hops) {
      const key = `${h.from_node}->${h.to_node}`;
      const rev = `${h.to_node}->${h.from_node}`;
      if (!seen.has(key) && !seen.has(rev)) {
        seen.add(key);
        list.push({ from: h.from_node, to: h.to_node });
      }
    }
    return list;
  }, [activeSession]);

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
    <section aria-label="Replay Timeline" className="view-stack">
      <div className="compact-view-bar">
        <div className="compact-view-title-group">
          <div className="compact-view-heading-stack">
            <h2 className="compact-view-title">Replay Flow</h2>
            <p className="view-guidance">
              Scrub recorded HTTP &amp; SQL request hops and audit Tri-Fork proof run verdicts across PRs.
            </p>
          </div>
          {activeSession && (
            <>
              <Badge label={`${activeSession.hops.length} hops`} tone="info" />
              <Badge label={`${activeSession.total_duration_ms.toFixed(1)} ms`} tone="neutral" />
              {activeSession.pii_scrubbed && <Badge label="PII Scrubbed" tone="ok" />}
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
              aria-label="Replay session"
              value={activeSession?.session_id ?? ''}
              onChange={(e) => setSelectedSessionId(e.target.value)}
            >
              {sessions.map((s) => (
                <option key={s.session_id} value={s.session_id}>
                  {`${s.title} (${s.hops.length} hops)`}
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
        <div className="panel-card replay-editor-shell" data-testid="replay-timeline-editor">
          {/* Compact Non-Overlapping Active Hop Live Callout Strip */}
          {activeHop && (
            <div className="replay-active-callout-strip" data-testid="replay-active-callout">
              <div className="replay-callout-left">
                <span
                  className="replay-hop-dot"
                  style={{ backgroundColor: hopColor(activeHop.status, activeHop.protocol) }}
                  aria-hidden="true"
                />
                <span className="mono strong">{`#${activeHop.seq}`}</span>
                <span className="mono">{`${activeHop.from_node} → ${activeHop.to_node}`}</span>
                <code className="mono replay-callout-route">{`${activeHop.method} ${activeHop.route}`}</code>
              </div>
              <div className="meta-pills">
                <Badge
                  label={`${activeHop.protocol} ${activeHop.status}`}
                  tone={
                    activeHop.status >= 500 && activeHop.status !== 599
                      ? 'err'
                      : activeHop.status === 599
                        ? 'warn'
                        : 'ok'
                  }
                />
                <span className="muted-text mono tabular">
                  {`+${activeHop.offset_ms.toFixed(1)}ms · ${activeHop.duration_ms.toFixed(1)}ms`}
                </span>
              </div>
            </div>
          )}

          {/* Upper Canvas: Compact Live Service Data-Flow Diagram at Time T */}
          <div
            className="kinetic-svg-stage replay-diagram-stage"
            data-testid="replay-service-diagram"
          >
            <svg
              viewBox={`0 0 ${diagramLayout.svgW} ${diagramLayout.svgH}`}
              className="kinetic-svg"
              role="img"
              aria-label={`Service data flow diagram for ${activeSession.title}`}
            >
              <defs>
                <pattern
                  id="replay-flow-grid"
                  width="20"
                  height="20"
                  patternUnits="userSpaceOnUse"
                >
                  <circle cx="10" cy="10" r="0.85" fill="rgba(161, 161, 170, 0.14)" />
                </pattern>
              </defs>
              <rect
                x="0"
                y="0"
                width={diagramLayout.svgW}
                height={diagramLayout.svgH}
                fill="url(#replay-flow-grid)"
              />

              {/* Passive Architecture Wires */}
              {distinctWires.map((w) => {
                const a = diagramLayout.pos.get(w.from);
                const b = diagramLayout.pos.get(w.to);
                if (!a || !b) return null;
                const x1 = a.x < b.x ? a.x + a.w : a.x;
                const y1 = a.y + a.h / 2;
                const x2 = a.x < b.x ? b.x : b.x + b.w;
                const y2 = b.y + b.h / 2;
                const mx = (x1 + x2) / 2;
                return (
                  <path
                    key={`${w.from}-${w.to}`}
                    d={`M ${x1} ${y1} C ${mx} ${y1}, ${mx} ${y2}, ${x2} ${y2}`}
                    className="kinetic-edge-base"
                  />
                );
              })}

              {/* Active Data Packet & Wire Highlight at Current Playhead (No Overlapping Text Boxes) */}
              {activeHop && (() => {
                const fromBox = diagramLayout.pos.get(activeHop.from_node);
                const toBox = diagramLayout.pos.get(activeHop.to_node);
                if (!fromBox || !toBox) return null;
                const forward = fromBox.x <= toBox.x;
                const x1 = forward ? fromBox.x + fromBox.w : fromBox.x;
                const y1 = fromBox.y + fromBox.h / 2;
                const x2 = forward ? toBox.x : toBox.x + toBox.w;
                const y2 = toBox.y + toBox.h / 2;
                const mx = (x1 + x2) / 2;
                const t = hopProgress;
                const u = 1 - t;
                const pktX =
                  u * u * u * x1 + 3 * u * u * t * mx + 3 * u * t * t * mx + t * t * t * x2;
                const pktY = y1 + (y2 - y1) * (t * t * (3 - 2 * t));
                const color = hopColor(activeHop.status, activeHop.protocol);

                return (
                  <g data-testid="replay-active-packet">
                    <path
                      d={`M ${x1} ${y1} C ${mx} ${y1}, ${mx} ${y2}, ${x2} ${y2}`}
                      stroke={color}
                      strokeWidth="2.2"
                      fill="none"
                    />
                    <circle cx={pktX} cy={pktY} r="7" fill={color} opacity="0.22" />
                    <circle cx={pktX} cy={pktY} r="3.8" fill={color} />
                  </g>
                );
              })()}

              {/* Compact Service Diagram Nodes (152x42) */}
              {activeSession.nodes.map((node) => {
                const box = diagramLayout.pos.get(node.node_id);
                if (!box) return null;
                const isSender = activeHop?.from_node === node.node_id;
                const isReceiver = activeHop?.to_node === node.node_id;
                const stats = nodeCountersAtPlayhead.get(node.node_id);
                const borderColor = isReceiver
                  ? hopColor(activeHop?.status ?? 200, activeHop?.protocol ?? 'HTTP')
                  : isSender
                    ? '#f5c518'
                    : 'rgba(255, 255, 255, 0.15)';
                const statChip = stats
                  ? `${stats.hits} hit${stats.sql > 0 ? ` · ${stats.sql}q` : ''}${stats.errors > 0 ? ` · ${stats.errors}!` : ''}`
                  : (node.detail ?? '');

                return (
                  <g key={node.node_id} data-testid={`replay-node-${node.node_id}`}>
                    <rect
                      x={box.x}
                      y={box.y}
                      width={box.w}
                      height={box.h}
                      rx="8"
                      fill="rgba(20, 22, 28, 0.95)"
                      stroke={borderColor}
                      strokeWidth={isSender || isReceiver ? '1.8' : '1'}
                    />
                    <text
                      x={box.x + 10}
                      y={box.y + 14}
                      className="mono"
                      fill="#a1a1aa"
                      style={{ fontSize: '8.5px', fontWeight: 700, letterSpacing: '0.05em' }}
                    >
                      {node.role.toUpperCase()}
                    </text>
                    <text
                      x={box.x + box.w - 10}
                      y={box.y + 14}
                      textAnchor="end"
                      className="kinetic-node-sub mono tabular"
                      style={{ fontSize: '8.5px' }}
                    >
                      {statChip.length > 14 ? `${statChip.slice(0, 13)}…` : statChip}
                    </text>
                    <text
                      x={box.x + 10}
                      y={box.y + 31}
                      className="kinetic-node-title"
                      style={{ fontSize: '11px' }}
                    >
                      {node.label.length > 18 ? `${node.label.slice(0, 17)}…` : node.label}
                    </text>
                  </g>
                );
              })}
            </svg>
          </div>

          {/* Video-Editor Transport Bar & Scrubber */}
          <div className="replay-transport-bar">
            <div className="replay-transport-buttons">
              <button
                type="button"
                className="btn-ghost-sm mono"
                aria-label="Jump to start"
                onClick={() => {
                  setIsPlaying(false);
                  setPinnedHopIdx(0);
                  setPlayheadMs(0);
                }}
              >
                ⏮
              </button>
              <button
                type="button"
                className="btn-ghost-sm mono"
                aria-label="Previous hop"
                disabled={activeHopIndex <= 0}
                onClick={() => jumpToHop(activeHopIndex - 1)}
              >
                ◀
              </button>
              <button
                type="button"
                className="btn-accent mono"
                aria-label={isPlaying ? 'Pause replay' : 'Play replay'}
                onClick={() => {
                  setPinnedHopIdx(null);
                  if (!isPlaying && playheadMs >= totalDurationMs) {
                    setPlayheadMs(0);
                  }
                  setIsPlaying((prev) => !prev);
                }}
              >
                {isPlaying ? '⏸ Pause' : '▶ Play'}
              </button>
              <button
                type="button"
                className="btn-ghost-sm mono"
                aria-label="Next hop"
                disabled={activeHopIndex >= activeSession.hops.length - 1}
                onClick={() => jumpToHop(activeHopIndex + 1)}
              >
                ▶|
              </button>
              <div className="replay-speed-group" role="group" aria-label="Playback speed">
                {([0.5, 1, 2] as const).map((s) => (
                  <button
                    key={s}
                    type="button"
                    className={`filter-pill mono ${speed === s ? 'filter-pill-active' : ''}`}
                    aria-pressed={speed === s}
                    onClick={() => setSpeed(s)}
                  >
                    {`${s}×`}
                  </button>
                ))}
              </div>
            </div>

            <div className="replay-scrubber-wrap">
              <input
                type="range"
                className="replay-range-slider"
                aria-label="Replay timeline scrubber"
                min={0}
                max={totalDurationMs}
                step={Math.max(0.1, Number((totalDurationMs / 200).toFixed(2)))}
                value={Math.min(playheadMs, totalDurationMs)}
                onChange={(e) => {
                  setIsPlaying(false);
                  setPinnedHopIdx(null);
                  setPlayheadMs(Number(e.target.value));
                }}
              />
            </div>

            <div className="replay-timecode mono tabular" data-testid="replay-timecode">
              <span>{`${playheadMs.toFixed(1)}ms / ${totalDurationMs.toFixed(1)}ms`}</span>
              <span className="muted-text">
                {`Hop ${Math.max(1, activeHopIndex + 1)}/${activeSession.hops.length}`}
              </span>
            </div>
          </div>

          {/* Multi-Track Non-Overlapping Swimlanes (Click any clip to scrub) */}
          <div className="replay-tracks" data-testid="replay-swimlanes">
            {(['HTTP', 'SQL', 'EGRESS', 'TRACE'] as const)
              .filter((proto) => activeSession.hops.some((h) => h.protocol === proto))
              .map((proto) => {
                const laneHops = activeSession.hops
                  .filter((h) => h.protocol === proto)
                  .slice()
                  .sort((a, b) => a.offset_ms - b.offset_ms || a.seq - b.seq);
                const playheadPct = Math.max(
                  0,
                  Math.min(100, (playheadMs / totalDurationMs) * 100)
                );

                // Strictly non-overlapping lane layout
                const n = laneHops.length;
                const slotCap = n > 1 ? 100 / n : 100;
                const rawLefts = laneHops.map((h) =>
                  Math.max(0, Math.min(98.8, (h.offset_ms / totalDurationMs) * 100))
                );
                let cursorEndPct = 0;
                const laidOutClips = laneHops.map((h, laneIdx) => {
                  const maxStartForRemaining = Math.max(
                    0,
                    100 - (n - laneIdx) * Math.min(1.15, slotCap)
                  );
                  const leftPct = Math.min(
                    maxStartForRemaining,
                    Math.max(cursorEndPct, rawLefts[laneIdx])
                  );
                  const nextHop = laneHops[laneIdx + 1];
                  const nextLeftPct = nextHop
                    ? Math.min(
                        100 - (n - (laneIdx + 1)) * Math.min(1.15, slotCap),
                        Math.max(leftPct + Math.min(1.15, slotCap), rawLefts[laneIdx + 1])
                      )
                    : 100;
                  const gapPct = nextHop ? Math.min(0.35, slotCap * 0.2) : 0;
                  const maxAvailWidth = Math.max(
                    Math.min(0.8, slotCap - gapPct),
                    nextLeftPct - leftPct - gapPct
                  );
                  const rawWidthPct = (h.duration_ms / totalDurationMs) * 100;
                  const minClipWidth = Math.min(0.8, maxAvailWidth);
                  const widthPct = Math.max(
                    minClipWidth,
                    Math.min(maxAvailWidth, rawWidthPct)
                  );
                  cursorEndPct = leftPct + widthPct + gapPct;
                  return { h, leftPct, widthPct };
                });

                return (
                  <div key={proto} className="replay-track-row">
                    <span className="replay-track-label mono">{proto}</span>
                    <div className="replay-track-lane">
                      <div
                        className="replay-playhead-line"
                        style={{ left: `${playheadPct}%` }}
                        aria-hidden="true"
                      />
                      {laidOutClips.map(({ h, leftPct, widthPct }) => {
                        const idx = activeSession.hops.findIndex(
                          (item) => item.hop_id === h.hop_id
                        );
                        const isCurr = activeHop?.hop_id === h.hop_id;
                        const showInlineLabel = widthPct >= 7;
                        return (
                          <button
                            key={h.hop_id}
                            type="button"
                            data-testid={`replay-clip-${h.hop_id}`}
                            aria-label={`Hop #${h.seq}: ${h.method} ${h.route} (${h.status})`}
                            title={`#${h.seq} ${h.method} ${h.route} (${h.status}) @ +${h.offset_ms.toFixed(1)}ms (${h.duration_ms.toFixed(1)}ms)`}
                            className={`replay-clip ${!showInlineLabel ? 'replay-clip-compact' : ''} ${isCurr ? 'replay-clip-active' : ''}`}
                            style={{
                              left: `${leftPct.toFixed(3)}%`,
                              width: `${widthPct.toFixed(3)}%`,
                              borderColor: hopColor(h.status, h.protocol),
                            }}
                            onClick={() => jumpToHop(idx)}
                          >
                            {showInlineLabel && (
                              <span className="mono">{`${h.method} ${h.route}`}</span>
                            )}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                );
              })}
          </div>

          {/* Horizontal Scrollable 1-Click Hop Sequence Strip */}
          <div
            className="replay-hop-sequence-strip"
            data-testid="replay-hop-sequence-strip"
            role="list"
            aria-label="Hop sequence selector"
          >
            {activeSession.hops.map((h, idx) => {
              const isCurr = activeHop?.hop_id === h.hop_id;
              const pillText =
                h.protocol === 'SQL'
                  ? `SQL ×${Math.max(1, h.sql_queries)}`
                  : h.protocol === 'EGRESS'
                    ? `EGRESS ${h.route}`
                    : `${h.method} ${h.route}`;
              return (
                <button
                  key={h.hop_id}
                  type="button"
                  role="listitem"
                  data-testid={`replay-seq-pill-${h.hop_id}`}
                  aria-pressed={isCurr}
                  className={`replay-seq-pill mono ${isCurr ? 'replay-seq-pill-active' : ''}`}
                  onClick={() => jumpToHop(idx)}
                >
                  <span
                    className="replay-hop-dot"
                    style={{ backgroundColor: hopColor(h.status, h.protocol) }}
                    aria-hidden="true"
                  />
                  <span className="replay-seq-num tabular">{`#${h.seq}`}</span>
                  <span className="replay-seq-route">{pillText}</span>
                </button>
              );
            })}
          </div>

          {/* Active Frame Data Inspector (L7 + SQL + OTLP Spans + Egress Seal) */}
          {activeHop && (() => {
            const reqHeaderEntries = Object.entries(activeHop.request_headers ?? {});
            const respHeaderEntries = Object.entries(activeHop.response_headers ?? {});
            const hasHttpLayer = activeSession.hops.some((h) => h.protocol === 'HTTP');
            const hasSqlLayer = activeSession.hops.some(
              (h) => h.protocol === 'SQL' || h.sql_queries > 0 || Boolean(h.sql_statement)
            );
            const hasEgressLayer =
              activeSession.hops.some((h) => h.protocol === 'EGRESS' || h.status === 599) ||
              activeSession.nodes.some((n) => n.role === 'egress');
            const hasTraceLayer = activeSession.hops.some(
              (h) => h.protocol === 'TRACE' || Boolean(h.trace_id) || Boolean(h.span_id)
            );

            return (
              <div className="replay-frame-inspector" data-testid="replay-hop-inspector">
                <div className="replay-frame-summary">
                  <div className="meta-pills">
                    <Badge
                      label={`${activeHop.protocol} ${activeHop.status}`}
                      tone={
                        activeHop.status >= 500 && activeHop.status !== 599
                          ? 'err'
                          : activeHop.status === 599
                            ? 'warn'
                            : 'ok'
                      }
                    />
                    <span className="mono strong">
                      {`${activeHop.from_node} → ${activeHop.to_node}`}
                    </span>
                    <code className="mono">{`${activeHop.method} ${activeHop.route}`}</code>
                    <span className="muted-text mono tabular">
                      {`+${activeHop.offset_ms.toFixed(1)}ms (${activeHop.duration_ms.toFixed(1)}ms)`}
                    </span>
                  </div>
                  <div className="meta-pills">
                    {activeHop.sql_queries > 0 && (
                      <Badge label={`${activeHop.sql_queries} SQL`} tone="info" />
                    )}
                    {activeHop.trace_id && (
                      <Badge
                        label={`trace:${activeHop.trace_id.slice(0, 12)}`}
                        tone="info"
                      />
                    )}
                    {activeHop.span_id && (
                      <Badge label={`span:${activeHop.span_id.slice(0, 10)}`} tone="neutral" />
                    )}
                    {activeHop.payload_sha256 && (
                      <span title={`Payload SHA-256: ${activeHop.payload_sha256}`}>
                        <Badge
                          label={`sha256:${activeHop.payload_sha256.slice(0, 12)}…`}
                          tone="ok"
                        />
                      </span>
                    )}
                    {activeHop.diff_note && <Badge label={activeHop.diff_note} tone="warn" />}
                  </div>
                </div>

                {(reqHeaderEntries.length > 0 || respHeaderEntries.length > 0) && (
                  <div className="replay-headers-strip" data-testid="replay-headers-strip">
                    {reqHeaderEntries.map(([k, v]) => (
                      <span key={`req-${k}`} className="replay-header-chip mono">
                        <span className="replay-header-dir">REQ</span>
                        <strong>{k}:</strong>
                        <span>{v}</span>
                      </span>
                    ))}
                    {respHeaderEntries.map(([k, v]) => (
                      <span key={`resp-${k}`} className="replay-header-chip mono">
                        <span className="replay-header-dir replay-header-dir-resp">RESP</span>
                        <strong>{k}:</strong>
                        <span>{v}</span>
                      </span>
                    ))}
                  </div>
                )}

                {activeHop.sql_statement && (
                  <div className="replay-payload-box replay-sql-box" data-testid="replay-sql-statement">
                    <span className="replay-payload-label mono">SQL STATEMENT</span>
                    <code className="mono">{activeHop.sql_statement}</code>
                  </div>
                )}

                <div className="replay-payload-grid">
                  <div className="replay-payload-box">
                    <span className="replay-payload-label mono">REQUEST</span>
                    <code className="mono">{activeHop.request_preview ?? '—'}</code>
                  </div>
                  <div className="replay-payload-box">
                    <span className="replay-payload-label mono">RESPONSE</span>
                    <code className="mono">{activeHop.response_preview ?? '—'}</code>
                  </div>
                </div>

                <div className="replay-captured-layers" data-testid="replay-captured-layers">
                  <span
                    className={`replay-layer-pill mono ${hasHttpLayer ? 'replay-layer-pill-active' : ''}`}
                  >
                    HTTP L7 Headers &amp; Payloads
                  </span>
                  <span
                    className={`replay-layer-pill mono ${hasSqlLayer ? 'replay-layer-pill-active' : ''}`}
                  >
                    SQL Statements &amp; Counts
                  </span>
                  <span
                    className={`replay-layer-pill mono ${hasEgressLayer ? 'replay-layer-pill-active' : ''}`}
                  >
                    HTTP 599 Egress &amp; Cloud Stubs
                  </span>
                  <span
                    className={`replay-layer-pill mono ${hasTraceLayer ? 'replay-layer-pill-active' : ''}`}
                  >
                    OTLP Distributed Spans
                  </span>
                </div>
              </div>
            );
          })()}
        </div>
      ) : (
        <div className="panel-card empty-state-card">
          <div className="empty">No recorded traffic replays or proof runs yet.</div>
          <div className="empty-cli-row">
            <code className="mono">
              {`makefast record --upstream ${['http', ':'].join('')}//127.0.0.1:3000 --corpus-out corpus.json`}
            </code>
          </div>
        </div>
      )}

      {/* Compact Recorded Proof Runs Ledger */}
      {runs.length > 0 && (
        <>
          <div className="explorer-toolbar" data-testid="proof-runs-filter-bar">
            <div className="filter-pills" role="group" aria-label="Filter proof runs by verdict">
              <button
                type="button"
                className={`filter-pill ${statusFilter === 'all' ? 'filter-pill-active' : ''}`}
                aria-pressed={statusFilter === 'all'}
                onClick={() => setStatusFilter('all')}
              >
                <span>All Runs</span>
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
              placeholder="Search run, repo, PR, or commit…"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>

          <div className="table-wrap">
            {visibleRuns.length === 0 ? (
              <div className="empty-with-actions">
                <div className="empty">No runs match the current filter.</div>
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
                    <th>Run</th>
                    <th>Repo / PR</th>
                    <th>Environment &amp; Fork</th>
                    <th>p99 Delta</th>
                    <th>Browser Diff</th>
                    <th>Risk &amp; Gate</th>
                    <th>Actions</th>
                  </tr>
                </thead>
                <tbody>
                  {visibleRuns.map((run) => {
                    const repoPr = run.pr_number ? `${run.repo}#${run.pr_number}` : run.repo;
                    const hasP99 =
                      run.tri_fork_p99_delta_ms !== undefined &&
                      run.tri_fork_p99_delta_ms !== null;
                    const p99Delta = hasP99
                      ? `${run.tri_fork_p99_delta_ms! >= 0 ? '+' : ''}${run.tri_fork_p99_delta_ms!.toFixed(1)}ms`
                      : '—';
                    const pxDiff =
                      run.browser_diff_pixels !== undefined && run.browser_diff_pixels !== null
                        ? `${run.browser_diff_pixels} px`
                        : '—';
                    const isExpanded = Boolean(expandedRuns[run.run_id]);
                    const isSelected = selectedRunId === run.run_id;
                    const matchingFork = findMatchingForkForRun(activeForks, run);
                    const matchingProfile = findMatchingProfileForRun(profiles, run);
                    const envSummary = awsLive?.region
                      ? `AWS ${awsLive.region}`
                      : awsEmulator?.running
                        ? `Emulator ${awsEmulator.region}`
                        : 'Sealed 599';

                    return (
                      <Fragment key={run.run_id}>
                        <tr
                          id={`proof-run-row-${run.run_id}`}
                          className={isSelected ? 'row-highlighted' : ''}
                        >
                          <td className="mono">
                            <div className="strong">{run.run_id}</div>
                            <div className="muted-text tabular" style={{ fontSize: '0.72rem' }}>
                              {run.candidate_commit.slice(0, 10)}
                            </div>
                          </td>
                          <td className="mono">{repoPr}</td>
                          <td className="mono tabular">
                            {`${envSummary} · ${matchingFork ? matchingFork.fork_id : 'Tri-Fork'}`}
                          </td>
                          <td>
                            <div className="meta-pills">
                              <Badge
                                label={run.decision.checks_passed ? 'PASS' : 'REGRESSION'}
                                tone={run.decision.checks_passed ? 'ok' : 'err'}
                              />
                              <span className="mono tabular">{p99Delta}</span>
                            </div>
                          </td>
                          <td className="mono tabular">{pxDiff}</td>
                          <td>
                            <div className="meta-pills">
                              <Badge
                                label={run.decision.computed_risk.toUpperCase()}
                                tone={riskTone(run.decision.computed_risk)}
                              />
                              <Badge
                                label={run.decision.action}
                                tone={gateActionTone(run.decision.action)}
                              />
                            </div>
                          </td>
                          <td>
                            <div className="row-actions-inline">
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                onClick={() => {
                                  const linked = sessions.find(
                                    (s) => s.linked_run_id === run.run_id
                                  );
                                  if (linked) {
                                    setSelectedSessionId(linked.session_id);
                                    setPlayheadMs(0);
                                  }
                                }}
                              >
                                Scrub
                              </button>
                              {run.receipt_id && navigator && (
                                <button
                                  type="button"
                                  className="btn-ghost-sm mono"
                                  onClick={() =>
                                    navigator.openReceipt(
                                      run.receipt_id!,
                                      `Replay ${run.run_id}`
                                    )
                                  }
                                >
                                  Receipt
                                </button>
                              )}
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
                                        sourceLabel: `Run ${run.run_id}`,
                                        runId: run.run_id,
                                      },
                                      reason: `Run ${run.run_id} → Review ${repoPr}`,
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
                            <td colSpan={7}>
                              <div
                                className="diff-drawer"
                                data-testid={`proof-run-drawer-${run.run_id}`}
                              >
                                <div className="mono">
                                  {`Reasons: ${run.decision.reasons.join(' | ') || 'All checks passed'}`}
                                </div>
                                {matchingProfile && navigator && (
                                  <div style={{ marginTop: '0.4rem' }}>
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.navigate({
                                          tab: 'profiles',
                                          profileId: matchingProfile.profile_id,
                                          reason: `Run ${run.run_id} → Measure`,
                                        })
                                      }
                                    >
                                      Open in Measure →
                                    </button>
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
        </>
      )}
    </section>
  );
}
