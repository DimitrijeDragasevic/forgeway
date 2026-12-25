import { Fragment, useEffect, useMemo, useState } from 'react';
import { Badge, formatBackend, formatBytes } from '../formatters';
import {
  extractPrNumberFromForkId,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import type {
  AwsEmulatorStatus,
  FeatureComparisonProfile,
  ForkHandle,
  ForkObjectEdge,
  ForkObjectKind,
  ForkObjectNode,
  ForkTopologyGraph,
  ProofRunSummary,
  TelemetryConsoleSummary,
} from '../types';

export interface ForksViewProps {
  forks: ForkHandle[];
  forkTopology?: ForkTopologyGraph | null;
  telemetrySummary?: TelemetryConsoleSummary;
  profiles?: FeatureComparisonProfile[];
  recentRuns?: ProofRunSummary[];
  awsEmulator?: AwsEmulatorStatus | null;
  onDestroyFork: (forkId: string) => Promise<boolean | void> | void;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'forks' }> | null;
}

type ObjectKindFilter = 'all' | ForkObjectKind;

const KIND_META: Record<
  ForkObjectKind,
  { label: string; color: string; fill: string; column: 0 | 1 | 2 }
> = {
  source_snapshot: {
    label: 'Snapshot',
    color: '#a1a1aa',
    fill: 'rgba(161, 161, 170, 0.14)',
    column: 0,
  },
  cow_volume: {
    label: 'Sandbox',
    color: '#f5c518',
    fill: 'rgba(245, 197, 24, 0.14)',
    column: 1,
  },
  service: {
    label: 'App',
    color: '#64d2ff',
    fill: 'rgba(100, 210, 255, 0.14)',
    column: 1,
  },
  database: {
    label: 'Database',
    color: '#30d158',
    fill: 'rgba(48, 209, 88, 0.14)',
    column: 2,
  },
  egress_seal: {
    label: 'Network',
    color: '#ffd60a',
    fill: 'rgba(255, 214, 10, 0.13)',
    column: 2,
  },
  cloud_dependency: {
    label: 'Local AWS',
    color: '#bf5af2',
    fill: 'rgba(191, 90, 242, 0.14)',
    column: 2,
  },
};

export interface ForkEdgeLayout {
  key: string;
  edge: ForkObjectEdge;
  d: string;
  sameCol: boolean;
  pill: {
    x: number;
    y: number;
    w: number;
    h: number;
    labelX: number;
    labelY: number;
    text: string;
  } | null;
}

export interface ForkGraphLayout {
  svgW: number;
  svgH: number;
  colXs: readonly [number, number, number];
  nodeW: number;
  nodeH: number;
  posMap: Map<string, { x: number; y: number; w: number; h: number; col: 0 | 1 | 2 }>;
  edgeLayouts: ForkEdgeLayout[];
}

export function computeForkGraphLayout(graph: ForkTopologyGraph): ForkGraphLayout {
  const cols: [ForkObjectNode[], ForkObjectNode[], ForkObjectNode[]] = [[], [], []];
  for (const node of graph.nodes) {
    const c = KIND_META[node.kind]?.column ?? 1;
    cols[c].push(node);
  }
  const maxRows = Math.max(1, cols[0].length, cols[1].length, cols[2].length);
  const nodeW = 220;
  const nodeH = 68;
  const rowGap = 22;
  const padTop = 38;
  const padBottom = 26;
  const svgW = 900;
  // Two symmetric 92px inter-column gutters: [248..340] (center 294) and [560..652] (center 606)
  const colXs = [28, 340, 652] as const;
  const gutterCenters = [294, 606] as const;

  const baseSvgH = Math.max(
    236,
    padTop + maxRows * nodeH + Math.max(0, maxRows - 1) * rowGap + padBottom
  );

  const posMap = new Map<
    string,
    { x: number; y: number; w: number; h: number; col: 0 | 1 | 2 }
  >();
  cols.forEach((colNodes, colIdx) => {
    const totalH =
      colNodes.length * nodeH + Math.max(0, colNodes.length - 1) * rowGap;
    const startY = Math.max(padTop, Math.round((baseSvgH - totalH) / 2));
    colNodes.forEach((node, rowIdx) => {
      posMap.set(node.object_id, {
        x: colXs[colIdx],
        y: startY + rowIdx * (nodeH + rowGap),
        w: nodeW,
        h: nodeH,
        col: colIdx as 0 | 1 | 2,
      });
    });
  });

  interface PendingEdgePill {
    edgeIdx: number;
    gutterIdx: 0 | 1;
    labelX: number;
    desiredLabelY: number;
    pillW: number;
    pillH: number;
    text: string;
  }

  const rawEdges: Array<{
    key: string;
    edge: ForkObjectEdge;
    d: string;
    sameCol: boolean;
    pendingPill: PendingEdgePill | null;
  }> = [];

  const gutterPills: [PendingEdgePill[], PendingEdgePill[]] = [[], []];

  graph.edges.forEach((edge, edgeIdx) => {
    const fromPos = posMap.get(edge.from_id);
    const toPos = posMap.get(edge.to_id);
    if (!fromPos || !toPos) return;

    const sameCol = fromPos.col === toPos.col;
    const forward = toPos.col >= fromPos.col;
    const x1 = sameCol
      ? fromPos.x + fromPos.w / 2
      : forward
        ? fromPos.x + fromPos.w
        : fromPos.x;
    const y1 = sameCol
      ? fromPos.y <= toPos.y
        ? fromPos.y + fromPos.h
        : fromPos.y
      : fromPos.y + fromPos.h / 2;
    const x2 = sameCol
      ? toPos.x + toPos.w / 2
      : forward
        ? toPos.x
        : toPos.x + toPos.w;
    const y2 = sameCol
      ? fromPos.y <= toPos.y
        ? toPos.y
        : toPos.y + toPos.h
      : toPos.y + toPos.h / 2;
    const midX = (x1 + x2) / 2;
    const d = sameCol
      ? `M ${x1} ${y1} L ${x2} ${y2}`
      : `M ${x1} ${y1} C ${midX} ${y1}, ${midX} ${y2}, ${x2} ${y2}`;

    let pendingPill: PendingEdgePill | null = null;
    if (!sameCol) {
      const gutterIdx: 0 | 1 = forward
        ? (Math.max(0, toPos.col - 1) as 0 | 1)
        : (Math.min(1, toPos.col) as 0 | 1);
      const labelX = gutterCenters[gutterIdx];
      const text =
        edge.relation.length > 10 ? `${edge.relation.slice(0, 9)}…` : edge.relation;
      // Bounded to <= 76px inside a 92px gutter -> >= 8px horizontal clearance from nodes on both sides
      const pillW = Math.min(76, Math.max(32, text.length * 6.2 + 10));
      const pillH = 14;
      const desiredLabelY = y1 * 0.18 + y2 * 0.82 + 3;
      pendingPill = {
        edgeIdx,
        gutterIdx,
        labelX,
        desiredLabelY,
        pillW,
        pillH,
        text,
      };
      gutterPills[gutterIdx].push(pendingPill);
    }

    rawEdges.push({
      key: `${edge.from_id}->${edge.to_id}#${edgeIdx}`,
      edge,
      d,
      sameCol,
      pendingPill,
    });
  });

  // 1D vertical interval separation pass per inter-column gutter:
  // Every pill spans [labelY - 10, labelY + 4] (height 14px). Enforcing labelY >= 38
  // keeps pillTop >= 28 (strictly below column headers at y=20), and minStep = 18px
  // guarantees >= 4px vertical separation between any two pills in the same gutter.
  const solvedLabelY = new Map<number, number>();
  let maxPillBottom = 0;
  const minLabelY = 38;
  const minStep = 18;

  for (const pills of gutterPills) {
    if (pills.length === 0) continue;
    pills.sort((a, b) => a.desiredLabelY - b.desiredLabelY || a.edgeIdx - b.edgeIdx);
    const ys = pills.map((p) => Math.max(minLabelY, p.desiredLabelY));
    for (let i = 1; i < ys.length; i++) {
      if (ys[i] < ys[i - 1] + minStep) {
        ys[i] = ys[i - 1] + minStep;
      }
    }
    const maxAllowedInBase = baseSvgH - 18;
    if (ys[ys.length - 1] > maxAllowedInBase) {
      const overflow = ys[ys.length - 1] - maxAllowedInBase;
      const availableTopSlack = Math.max(0, ys[0] - minLabelY);
      const shiftUp = Math.min(overflow, availableTopSlack);
      if (shiftUp > 0) {
        for (let i = 0; i < ys.length; i++) {
          ys[i] -= shiftUp;
        }
      }
    }
    for (let i = 0; i < pills.length; i++) {
      solvedLabelY.set(pills[i].edgeIdx, ys[i]);
      maxPillBottom = Math.max(maxPillBottom, ys[i] + 4);
    }
  }

  const svgH = Math.max(baseSvgH, Math.ceil(maxPillBottom + 18));

  const edgeLayouts: ForkEdgeLayout[] = rawEdges.map((item) => {
    if (!item.pendingPill) {
      return {
        key: item.key,
        edge: item.edge,
        d: item.d,
        sameCol: item.sameCol,
        pill: null,
      };
    }
    const p = item.pendingPill;
    const labelY = solvedLabelY.get(p.edgeIdx) ?? Math.max(minLabelY, p.desiredLabelY);
    return {
      key: item.key,
      edge: item.edge,
      d: item.d,
      sameCol: item.sameCol,
      pill: {
        x: p.labelX - p.pillW / 2,
        y: labelY - 10,
        w: p.pillW,
        h: p.pillH,
        labelX: p.labelX,
        labelY,
        text: p.text,
      },
    };
  });

  return { svgW, svgH, colXs, nodeW, nodeH, posMap, edgeLayouts };
}

function shortPathName(raw: string): string {
  const parts = raw.replace(/\/+$/, '').split('/').filter(Boolean);
  if (parts.length === 0) return raw || 'root';
  if (parts.length === 1) return parts[0];
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
}

export function buildForkObjectGraph(params: {
  forks: ForkHandle[];
  forkTopology?: ForkTopologyGraph | null;
  telemetrySummary?: TelemetryConsoleSummary;
  profiles?: FeatureComparisonProfile[];
  recentRuns?: ProofRunSummary[];
  awsEmulator?: AwsEmulatorStatus | null;
}): ForkTopologyGraph {
  const {
    forks,
    forkTopology,
    telemetrySummary,
    profiles = [],
    recentRuns = [],
    awsEmulator,
  } = params;

  if (forkTopology && forkTopology.nodes.length > 0) {
    return forkTopology;
  }

  const nodes: ForkObjectNode[] = [];
  const edges: ForkObjectEdge[] = [];
  if (forks.length === 0) {
    return { nodes, edges };
  }

  const sourceMap = new Map<string, string>();
  const serviceNames = [
    ...new Set([
      ...(telemetrySummary?.services.map((s) => s.service) ?? []),
      ...profiles.map((p) => p.app_name),
      ...recentRuns.map((r) => r.repo.split('/').pop() ?? r.repo),
    ].filter(Boolean)),
  ];

  for (const fork of forks) {
    const srcKey = fork.source_dir || '/snapshot';
    let srcNodeId = sourceMap.get(srcKey);
    if (!srcNodeId) {
      srcNodeId = `src:${srcKey}`;
      sourceMap.set(srcKey, srcNodeId);
      const childCount = forks.filter((f) => f.source_dir === srcKey).length;
      nodes.push({
        object_id: srcNodeId,
        fork_id: null,
        name: shortPathName(srcKey),
        kind: 'source_snapshot',
        parent_id: null,
        source_label: srcKey,
        status: `${childCount} ${childCount === 1 ? 'clone' : 'clones'}`,
        endpoint_or_path: srcKey,
        metadata: {
          path: srcKey,
          clones: String(childCount),
          size: formatBytes(fork.logical_bytes),
        },
      });
    }

    const savingsPct =
      fork.logical_bytes > 0
        ? Math.max(0, (1 - fork.physical_delta_bytes / fork.logical_bytes) * 100)
        : 0;
    const prNum = extractPrNumberFromForkId(fork.fork_id);
    const volId = `vol:${fork.fork_id}`;

    nodes.push({
      object_id: volId,
      fork_id: fork.fork_id,
      name: fork.fork_id,
      kind: 'cow_volume',
      parent_id: srcNodeId,
      source_label: shortPathName(srcKey),
      status: `${formatBackend(fork.backend_used)} · ${fork.duration_ms}ms`,
      endpoint_or_path: fork.fork_dir,
      metadata: {
        directory: fork.fork_dir,
        source: fork.source_dir,
        storage: formatBackend(fork.backend_used),
        clone_time: `${fork.duration_ms} ms`,
        disk_used: `${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)}`,
        disk_saved: `${savingsPct.toFixed(1)}%`,
        ...(prNum !== null ? { pull_request: `#${prNum}` } : {}),
        ...(fork.masking
          ? {
              masked_fields: String(fork.masking.fields_masked),
              scrubbed_secrets: String(fork.masking.secrets_scrubbed),
            }
          : {}),
      },
    });
    edges.push({
      from_id: srcNodeId,
      to_id: volId,
      relation: `${fork.duration_ms}ms`,
    });

    const primarySvcName = serviceNames[0] ?? `${shortPathName(srcKey)}-app`;
    const svcMetric = telemetrySummary?.services.find((s) => s.service === primarySvcName);
    const svcId = `svc:${fork.fork_id}`;
    nodes.push({
      object_id: svcId,
      fork_id: fork.fork_id,
      name: primarySvcName,
      kind: 'service',
      parent_id: volId,
      source_label: fork.fork_id,
      status: fork.network_sealed ? 'offline' : 'open',
      endpoint_or_path: fork.fork_dir,
      metadata: {
        directory: fork.fork_dir,
        network: fork.network_sealed ? 'Isolated (offline)' : 'Open',
        clock_offset: `${fork.virtual_time_offset_sec}s`,
        ...(svcMetric ? { p99_latency: `${svcMetric.p99_ms.toFixed(1)} ms` } : {}),
      },
    });
    edges.push({
      from_id: volId,
      to_id: svcId,
      relation: 'runs',
    });

    if (fork.db_port !== null) {
      const dbId = `db:${fork.fork_id}`;
      nodes.push({
        object_id: dbId,
        fork_id: fork.fork_id,
        name: `postgres:${fork.db_port}`,
        kind: 'database',
        parent_id: volId,
        source_label: fork.fork_id,
        status: `127.0.0.1:${fork.db_port}`,
        endpoint_or_path: `psql -h 127.0.0.1 -p ${fork.db_port}`,
        metadata: {
          engine: 'PostgreSQL',
          port: String(fork.db_port),
          connect: `psql -h 127.0.0.1 -p ${fork.db_port}`,
          masked_fields: String(fork.masking?.fields_masked ?? 0),
        },
      });
      edges.push({
        from_id: svcId,
        to_id: dbId,
        relation: `:${fork.db_port}`,
      });
    }

    const sealId = `seal:${fork.fork_id}`;
    nodes.push({
      object_id: sealId,
      fork_id: fork.fork_id,
      name: fork.egress_stub_endpoint ? 'Local Stub' : 'Offline',
      kind: 'egress_seal',
      parent_id: svcId,
      source_label: primarySvcName,
      status: fork.network_sealed ? 'blocked' : 'open',
      endpoint_or_path: fork.egress_stub_endpoint ?? 'isolated',
      metadata: {
        network: fork.network_sealed ? 'External calls blocked' : 'External calls open',
        stub_url: fork.egress_stub_endpoint ?? 'none',
      },
    });
    edges.push({
      from_id: svcId,
      to_id: sealId,
      relation: 'outbound',
    });
  }

  const activeEmuServices =
    awsEmulator?.services.filter((s) => s.resources > 0 || s.requests > 0).slice(0, 4) ?? [];
  const firstSvcNode = nodes.find((n) => n.kind === 'service');

  for (const emu of activeEmuServices) {
    const depId = `cloud:emu:${emu.service.toLowerCase()}`;
    nodes.push({
      object_id: depId,
      fork_id: firstSvcNode?.fork_id ?? null,
      name: emu.service.toUpperCase(),
      kind: 'cloud_dependency',
      parent_id: firstSvcNode?.object_id ?? null,
      source_label: awsEmulator?.endpoint ?? '127.0.0.1:4566',
      status: `${emu.resources} items · ${emu.requests} calls`,
      endpoint_or_path: awsEmulator?.endpoint ?? '127.0.0.1:4566',
      metadata: {
        endpoint: awsEmulator?.endpoint ?? '127.0.0.1:4566',
        region: awsEmulator?.region ?? 'local',
        items: String(emu.resources),
        calls: String(emu.requests),
        detail: emu.detail,
      },
    });
    if (firstSvcNode) {
      edges.push({
        from_id: firstSvcNode.object_id,
        to_id: depId,
        relation: 'local',
      });
    }
  }

  return { nodes, edges };
}

export function ForksView({
  forks,
  forkTopology = null,
  telemetrySummary,
  profiles = [],
  recentRuns = [],
  awsEmulator,
  onDestroyFork,
  navigator,
  intent,
}: ForksViewProps) {
  const [confirmingForkId, setConfirmingForkId] = useState<string | null>(null);
  const [destroyingForkId, setDestroyingForkId] = useState<string | null>(null);
  const [forkFilter, setForkFilter] = useState<string>('all');
  const [kindFilter, setKindFilter] = useState<ObjectKindFilter>('all');
  const [selectedObjectId, setSelectedObjectId] = useState<string | null>(null);
  const [hoveredObjectId, setHoveredObjectId] = useState<string | null>(null);
  const [expandedForks, setExpandedForks] = useState<Record<string, boolean>>({});
  const [missingForkNotice, setMissingForkNotice] = useState<string | null>(null);

  useEffect(() => {
    const validIds = new Set(forks.map((f) => f.fork_id));
    setConfirmingForkId((prev) => (prev && validIds.has(prev) ? prev : null));
    if (forkFilter !== 'all' && !validIds.has(forkFilter)) {
      setForkFilter('all');
    }
  }, [forks, forkFilter]);

  useEffect(() => {
    if (!intent) return;
    if (intent.focusForkId) {
      const exists = forks.some((f) => f.fork_id === intent.focusForkId);
      if (exists) {
        setMissingForkNotice(null);
        setForkFilter(intent.focusForkId);
        setSelectedObjectId(`vol:${intent.focusForkId}`);
        setExpandedForks((prev) => ({ ...prev, [intent.focusForkId!]: true }));
        scrollToElementId(`fork-row-${intent.focusForkId}`);
      } else {
        setMissingForkNotice(`Sandbox "${intent.focusForkId}" is no longer running.`);
      }
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, forks, navigator]);

  const fullGraph = useMemo(
    () =>
      buildForkObjectGraph({
        forks,
        forkTopology,
        telemetrySummary,
        profiles,
        recentRuns,
        awsEmulator,
      }),
    [forks, forkTopology, telemetrySummary, profiles, recentRuns, awsEmulator]
  );

  const filteredGraph = useMemo(() => {
    const allowedNodes = fullGraph.nodes.filter((node) => {
      if (forkFilter !== 'all' && node.fork_id && node.fork_id !== forkFilter) {
        return false;
      }
      if (kindFilter !== 'all' && node.kind !== kindFilter) {
        return false;
      }
      return true;
    });
    const idSet = new Set(allowedNodes.map((n) => n.object_id));
    const allowedEdges = fullGraph.edges.filter(
      (e) => idSet.has(e.from_id) && idSet.has(e.to_id)
    );
    return { nodes: allowedNodes, edges: allowedEdges };
  }, [fullGraph, forkFilter, kindFilter]);

  const activeObject = useMemo(() => {
    const targetId = hoveredObjectId ?? selectedObjectId;
    if (targetId) {
      const hit = filteredGraph.nodes.find((n) => n.object_id === targetId);
      if (hit) return hit;
    }
    return (
      filteredGraph.nodes.find((n) => n.kind === 'cow_volume') ??
      filteredGraph.nodes[0] ??
      null
    );
  }, [filteredGraph.nodes, hoveredObjectId, selectedObjectId]);

  const activeForkHandle = useMemo(() => {
    if (activeObject?.fork_id) {
      return forks.find((f) => f.fork_id === activeObject.fork_id) ?? null;
    }
    return forks[0] ?? null;
  }, [activeObject, forks]);

  const handleConfirmDestroy = async (forkId: string) => {
    if (destroyingForkId) return;
    setDestroyingForkId(forkId);
    try {
      await onDestroyFork(forkId);
    } finally {
      setDestroyingForkId(null);
      setConfirmingForkId(null);
    }
  };

  const layout = useMemo(
    () => computeForkGraphLayout(filteredGraph),
    [filteredGraph]
  );

  const totalLogical = forks.reduce((acc, f) => acc + Math.max(0, f.logical_bytes), 0);
  const totalPhysical = forks.reduce((acc, f) => acc + Math.max(0, f.physical_delta_bytes), 0);
  const aggregateSavingsPct =
    totalLogical > 0 ? Math.max(0, (1 - totalPhysical / totalLogical) * 100) : 0;

  const connectedObjectIds = useMemo(() => {
    const set = new Set<string>();
    if (!activeObject) return set;
    set.add(activeObject.object_id);
    for (const edge of filteredGraph.edges) {
      if (edge.from_id === activeObject.object_id) set.add(edge.to_id);
      if (edge.to_id === activeObject.object_id) set.add(edge.from_id);
    }
    return set;
  }, [activeObject, filteredGraph.edges]);

  const kindOptions: Array<{ id: ObjectKindFilter; label: string }> = [
    { id: 'all', label: 'All' },
    { id: 'cow_volume', label: 'Sandboxes' },
    { id: 'service', label: 'Apps' },
    { id: 'database', label: 'Databases' },
    { id: 'egress_seal', label: 'Network' },
    { id: 'cloud_dependency', label: 'Local AWS' },
  ];

  return (
    <section aria-label="Sandboxes" className="view-stack">
      <div className="compact-view-bar">
        <div className="compact-view-title-group">
          <h2 className="compact-view-title">Sandboxes</h2>
          {forks.length > 0 && (
            <>
              <Badge label={`${forks.length} active`} tone="info" />
              <Badge label={`${aggregateSavingsPct.toFixed(1)}% disk saved`} tone="ok" />
              <Badge
                label={`${Math.min(...forks.map((f) => f.duration_ms))}ms fastest`}
                tone="neutral"
              />
            </>
          )}
        </div>

        {forks.length > 0 && (
          <div className="filter-pills" role="group" aria-label="Filter by type">
            {kindOptions.map((opt) => {
              const count =
                opt.id === 'all'
                  ? fullGraph.nodes.length
                  : fullGraph.nodes.filter((n) => n.kind === opt.id).length;
              if (opt.id !== 'all' && count === 0) return null;
              return (
                <button
                  key={opt.id}
                  type="button"
                  className={`filter-pill ${kindFilter === opt.id ? 'filter-pill-active' : ''}`}
                  aria-pressed={kindFilter === opt.id}
                  onClick={() => setKindFilter(opt.id)}
                >
                  <span>{opt.label}</span>
                  <span className="pill-count mono tabular">{count}</span>
                </button>
              );
            })}
          </div>
        )}
      </div>

      {forks.length > 1 && (
        <div className="filter-pills" role="group" aria-label="Filter by sandbox">
          <button
            type="button"
            className={`filter-pill ${forkFilter === 'all' ? 'filter-pill-active' : ''}`}
            aria-pressed={forkFilter === 'all'}
            onClick={() => setForkFilter('all')}
          >
            {`All (${forks.length})`}
          </button>
          {forks.map((f) => (
            <button
              key={f.fork_id}
              type="button"
              className={`filter-pill mono ${forkFilter === f.fork_id ? 'filter-pill-active' : ''}`}
              aria-pressed={forkFilter === f.fork_id}
              onClick={() => setForkFilter(f.fork_id)}
            >
              {f.fork_id}
            </button>
          ))}
        </div>
      )}

      {missingForkNotice && (
        <div className="inline-callout inline-callout-flex" data-testid="missing-fork-notice">
          <span className="mono">{missingForkNotice}</span>
          <button
            type="button"
            className="btn-ghost-sm"
            onClick={() => setMissingForkNotice(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {forks.length === 0 && fullGraph.nodes.length === 0 ? (
        <div className="panel-card empty-state-card">
          <div className="empty">No active sandboxes.</div>
          <div className="empty-cli-row">
            <code className="mono">forgeway fork create dev-twin</code>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.copyText('forgeway fork create dev-twin', 'CLI command')
                }
              >
                Copy
              </button>
            )}
          </div>
        </div>
      ) : (
        <div className="visualizer-split-grid">
          <div className="panel-card visualizer-canvas-card" data-testid="fork-object-visualizer">
            <div className="kinetic-svg-stage">
              <svg
                viewBox={`0 0 ${layout.svgW} ${layout.svgH}`}
                className="kinetic-svg"
                role="group"
                aria-label="Sandbox map"
                onMouseLeave={() => setHoveredObjectId(null)}
              >
                <defs>
                  <pattern
                    id="fork-obj-grid"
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
                  width={layout.svgW}
                  height={layout.svgH}
                  fill="url(#fork-obj-grid)"
                />

                <g aria-hidden="true" pointerEvents="none">
                  <text x={layout.colXs[0]} y={20} className="svg-col-header mono">
                    SNAPSHOT
                  </text>
                  <text x={layout.colXs[1]} y={20} className="svg-col-header mono">
                    SANDBOX
                  </text>
                  <text x={layout.colXs[2]} y={20} className="svg-col-header mono">
                    SERVICES
                  </text>
                </g>

                {layout.edgeLayouts.map((edgeItem) => {
                  const isHighlighted =
                    activeObject &&
                    (edgeItem.edge.from_id === activeObject.object_id ||
                      edgeItem.edge.to_id === activeObject.object_id);

                  return (
                    <g key={edgeItem.key} pointerEvents="none">
                      <path
                        d={edgeItem.d}
                        className={isHighlighted ? 'kinetic-edge-accent' : 'kinetic-edge-base'}
                      />
                      {edgeItem.pill && (
                        <g data-testid="fork-edge-pill">
                          <rect
                            x={edgeItem.pill.x}
                            y={edgeItem.pill.y}
                            width={edgeItem.pill.w}
                            height={edgeItem.pill.h}
                            rx={4}
                            fill="rgba(11, 16, 19, 0.92)"
                            stroke="rgba(255, 255, 255, 0.08)"
                            strokeWidth="0.8"
                          />
                          <text
                            x={edgeItem.pill.labelX}
                            y={edgeItem.pill.labelY}
                            textAnchor="middle"
                            className="svg-axis-label mono"
                          >
                            {edgeItem.pill.text}
                          </text>
                        </g>
                      )}
                    </g>
                  );
                })}

                {filteredGraph.nodes.map((node) => {
                  const pos = layout.posMap.get(node.object_id);
                  if (!pos) return null;
                  const meta = KIND_META[node.kind] ?? KIND_META.service;
                  const isActive = activeObject?.object_id === node.object_id;
                  const isConnected = connectedObjectIds.has(node.object_id);
                  const isDimmed = Boolean(activeObject && !isConnected);

                  return (
                    <g
                      key={node.object_id}
                      role="button"
                      tabIndex={0}
                      data-testid={`fork-object-node-${node.object_id}`}
                      aria-label={`${meta.label} ${node.name}`}
                      aria-pressed={isActive}
                      className={`svg-interactive-group ${isActive ? 'kinetic-node-selected' : ''}`}
                      onClick={() => setSelectedObjectId(node.object_id)}
                      onMouseEnter={() => setHoveredObjectId(node.object_id)}
                      onMouseLeave={() =>
                        setHoveredObjectId((prev) => (prev === node.object_id ? null : prev))
                      }
                      onFocus={() => setHoveredObjectId(node.object_id)}
                      onBlur={() =>
                        setHoveredObjectId((prev) => (prev === node.object_id ? null : prev))
                      }
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setSelectedObjectId(node.object_id);
                        }
                      }}
                    >
                      <rect
                        x={pos.x}
                        y={pos.y}
                        width={pos.w}
                        height={pos.h}
                        rx="10"
                        pointerEvents="all"
                        fill={isDimmed ? 'rgba(17, 18, 23, 0.72)' : 'rgba(22, 24, 31, 0.96)'}
                        stroke={
                          isActive
                            ? meta.color
                            : isDimmed
                              ? 'rgba(255, 255, 255, 0.08)'
                              : 'rgba(255, 255, 255, 0.16)'
                        }
                        strokeWidth={isActive ? '1.8' : '1'}
                      />
                      <rect
                        x={pos.x + 10}
                        y={pos.y + 10}
                        width={Math.min(104, meta.label.length * 7.4 + 14)}
                        height="16"
                        rx="4"
                        fill={meta.fill}
                        pointerEvents="none"
                      />
                      <text
                        x={pos.x + 17}
                        y={pos.y + 21}
                        fill={meta.color}
                        fillOpacity={isDimmed ? 0.65 : 1}
                        style={{ fontSize: '9.5px', fontWeight: 700, letterSpacing: '0.04em' }}
                        className="mono"
                        pointerEvents="none"
                      >
                        {meta.label}
                      </text>
                      <circle
                        cx={pos.x + pos.w - 14}
                        cy={pos.y + 18}
                        r="3.5"
                        fill={node.status.includes('open') ? '#ffd60a' : '#30d158'}
                        fillOpacity={isDimmed ? 0.55 : 1}
                        pointerEvents="none"
                      />
                      <text
                        x={pos.x + 12}
                        y={pos.y + 42}
                        className="kinetic-node-title"
                        fillOpacity={isDimmed ? 0.62 : 1}
                        pointerEvents="none"
                      >
                        {node.name.length > 23 ? `${node.name.slice(0, 22)}…` : node.name}
                      </text>
                      <text
                        x={pos.x + 12}
                        y={pos.y + 58}
                        className="kinetic-node-sub mono tabular"
                        fillOpacity={isDimmed ? 0.55 : 1}
                        pointerEvents="none"
                      >
                        {node.status.length > 29 ? `${node.status.slice(0, 28)}…` : node.status}
                      </text>
                    </g>
                  );
                })}
              </svg>
            </div>
          </div>

          <aside className="panel-card object-inspector-card" data-testid="fork-object-inspector">
            <div className="object-inspector-scroll">
              {activeObject ? (
                <>
                  <div className="inspector-head">
                    <div>
                      <span className="muted-text mono" style={{ fontSize: '0.72rem' }}>
                        {KIND_META[activeObject.kind]?.label ?? activeObject.kind}
                      </span>
                      <h3 className="panel-card-title mono">{activeObject.name}</h3>
                    </div>
                    <Badge label={activeObject.status} tone="ok" />
                  </div>

                  <dl className="inspector-kv-list">
                    {Object.entries(activeObject.metadata).map(([k, v]) => (
                      <div key={k} className="inspector-kv-row">
                        <dt>{k.replace(/_/g, ' ')}</dt>
                        <dd className="mono tabular" title={v}>
                          {v}
                        </dd>
                      </div>
                    ))}
                  </dl>

                  <div className="inspector-actions">
                    {navigator && activeObject.endpoint_or_path && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.copyText(activeObject.endpoint_or_path!, activeObject.name)
                        }
                      >
                        Copy Path
                      </button>
                    )}
                    {navigator && activeForkHandle?.db_port != null && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.copyText(
                            `psql -h 127.0.0.1 -p ${activeForkHandle.db_port}`,
                            `psql :${activeForkHandle.db_port}`
                          )
                        }
                      >
                        {`Copy psql :${activeForkHandle.db_port}`}
                      </button>
                    )}
                    {navigator && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.navigate({
                            tab: 'runs',
                            prNumber: activeForkHandle
                              ? (extractPrNumberFromForkId(activeForkHandle.fork_id) ?? undefined)
                              : undefined,
                            reason: `Traces for ${activeObject.name}`,
                          })
                        }
                      >
                        Traces →
                      </button>
                    )}
                    {navigator && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.navigate({
                            tab: 'profiles',
                            reason: `Changes for ${activeObject.name}`,
                          })
                        }
                      >
                        Changes →
                      </button>
                    )}
                  </div>
                </>
              ) : (
                <div className="empty">Select an item to inspect.</div>
              )}
            </div>
          </aside>
        </div>
      )}

      {forks.length > 0 && (
        <div className="table-wrap" id="forks-active-table">
          <table>
            <thead>
              <tr>
                <th>Name</th>
                <th>Storage</th>
                <th>Clone</th>
                <th>Disk</th>
                <th>Database</th>
                <th>Network</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {forks.map((fork) => {
                const isConfirming = confirmingForkId === fork.fork_id;
                const isDestroying = destroyingForkId === fork.fork_id;
                const isExpanded = Boolean(expandedForks[fork.fork_id]);
                const prNum = extractPrNumberFromForkId(fork.fork_id);

                return (
                  <Fragment key={fork.fork_id}>
                    <tr
                      id={`fork-row-${fork.fork_id}`}
                      className={activeForkHandle?.fork_id === fork.fork_id ? 'row-highlighted' : ''}
                    >
                      <td className="mono strong">{fork.fork_id}</td>
                      <td>
                        <Badge label={formatBackend(fork.backend_used)} />
                      </td>
                      <td className="mono tabular">{`${fork.duration_ms} ms`}</td>
                      <td className="mono tabular">
                        {`${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)}`}
                      </td>
                      <td className="mono tabular">
                        {fork.db_port ? `postgres :${fork.db_port}` : '—'}
                      </td>
                      <td>
                        <div className="meta-pills">
                          {prNum !== null && <Badge label={`PR #${prNum}`} tone="info" />}
                          <Badge
                            label={fork.network_sealed ? 'Offline' : 'Open'}
                            tone={fork.network_sealed ? 'ok' : 'warn'}
                          />
                          {fork.masking && fork.masking.fields_masked > 0 && (
                            <Badge label={`${fork.masking.fields_masked} masked`} tone="ok" />
                          )}
                        </div>
                      </td>
                      <td>
                        <div className="row-actions-inline">
                          {navigator && fork.db_port !== null && (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() =>
                                navigator.copyText(
                                  `psql -h 127.0.0.1 -p ${fork.db_port}`,
                                  `psql :${fork.db_port}`
                                )
                              }
                            >
                              Copy psql
                            </button>
                          )}
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            aria-expanded={isExpanded}
                            onClick={() => {
                              setSelectedObjectId(`vol:${fork.fork_id}`);
                              setExpandedForks((prev) => ({
                                ...prev,
                                [fork.fork_id]: !prev[fork.fork_id],
                              }));
                            }}
                          >
                            {isExpanded ? 'Hide' : 'Details'}
                          </button>
                          {isConfirming ? (
                            <div className="confirm-inline-group">
                              <button
                                type="button"
                                className="btn-danger"
                                disabled={isDestroying}
                                onClick={() => void handleConfirmDestroy(fork.fork_id)}
                              >
                                {isDestroying ? 'Removing…' : 'Confirm'}
                              </button>
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                disabled={isDestroying}
                                onClick={() => setConfirmingForkId(null)}
                              >
                                Cancel
                              </button>
                            </div>
                          ) : (
                            <button
                              type="button"
                              className="btn-danger"
                              onClick={() => setConfirmingForkId(fork.fork_id)}
                            >
                              Destroy
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                    {isExpanded && (
                      <tr className="diff-drawer-row">
                        <td colSpan={7}>
                          <div className="diff-drawer" data-testid={`fork-drawer-${fork.fork_id}`}>
                            <div className="mono">
                              {`${fork.source_dir} → ${fork.fork_dir} · Stub: ${fork.egress_stub_endpoint ?? 'none'} · Clock: ${fork.virtual_time_offset_sec}s`}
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
      )}
    </section>
  );
}
