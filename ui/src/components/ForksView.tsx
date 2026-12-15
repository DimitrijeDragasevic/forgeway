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
  AwsLiveDeploymentOverview,
  FeatureComparisonProfile,
  ForkHandle,
  ForkObjectEdge,
  ForkObjectKind,
  ForkObjectNode,
  ForkTopologyGraph,
  IncidentReport,
  ProofRunSummary,
  TelemetryConsoleSummary,
} from '../types';

export interface ForksViewProps {
  forks: ForkHandle[];
  forkTopology?: ForkTopologyGraph | null;
  telemetrySummary?: TelemetryConsoleSummary;
  profiles?: FeatureComparisonProfile[];
  incidents?: IncidentReport[];
  recentRuns?: ProofRunSummary[];
  awsLive?: AwsLiveDeploymentOverview | null;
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
    label: 'SOURCE',
    color: '#a1a1aa',
    fill: 'rgba(161, 161, 170, 0.14)',
    column: 0,
  },
  cow_volume: {
    label: 'COW VOLUME',
    color: '#f5c518',
    fill: 'rgba(245, 197, 24, 0.14)',
    column: 1,
  },
  service: {
    label: 'SERVICE',
    color: '#64d2ff',
    fill: 'rgba(100, 210, 255, 0.14)',
    column: 1,
  },
  database: {
    label: 'DATABASE',
    color: '#30d158',
    fill: 'rgba(48, 209, 88, 0.14)',
    column: 2,
  },
  egress_seal: {
    label: 'EGRESS SEAL',
    color: '#ffd60a',
    fill: 'rgba(255, 214, 10, 0.13)',
    column: 2,
  },
  cloud_dependency: {
    label: 'CLOUD DEP',
    color: '#bf5af2',
    fill: 'rgba(191, 90, 242, 0.14)',
    column: 2,
  },
};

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
  awsLive?: AwsLiveDeploymentOverview | null;
}): ForkTopologyGraph {
  const {
    forks,
    forkTopology,
    telemetrySummary,
    profiles = [],
    recentRuns = [],
    awsEmulator,
    awsLive,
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
    const srcKey = fork.source_dir || '/golden';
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
        status: 'golden',
        endpoint_or_path: srcKey,
        metadata: {
          path: srcKey,
          cloned_forks: String(childCount),
          logical_footprint: formatBytes(fork.logical_bytes),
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
        fork_dir: fork.fork_dir,
        source_dir: fork.source_dir,
        backend: formatBackend(fork.backend_used),
        clone_time: `${fork.duration_ms} ms`,
        physical_delta: formatBytes(fork.physical_delta_bytes),
        logical_size: formatBytes(fork.logical_bytes),
        cow_saved: `${savingsPct.toFixed(1)}%`,
        ...(prNum !== null ? { pull_request: `#${prNum}` } : {}),
        ...(fork.masking
          ? {
              masked_fields: String(fork.masking.fields_masked),
              secrets_scrubbed: String(fork.masking.secrets_scrubbed),
            }
          : {}),
      },
    });
    edges.push({
      from_id: srcNodeId,
      to_id: volId,
      relation: `CoW ${fork.duration_ms}ms`,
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
      status: fork.network_sealed ? 'sealed' : 'live',
      endpoint_or_path: fork.fork_dir,
      metadata: {
        runtime_mount: fork.fork_dir,
        isolation: fork.network_sealed ? 'Network Sealed (HTTP 599)' : 'Unsealed',
        clock_offset: `${fork.virtual_time_offset_sec}s`,
        ...(svcMetric
          ? {
              spans: String(svcMetric.total_spans),
              p99_latency: `${svcMetric.p99_ms.toFixed(1)} ms`,
            }
          : {}),
      },
    });
    edges.push({
      from_id: volId,
      to_id: svcId,
      relation: 'mounts',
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
          engine: 'PostgreSQL (CoW Twin)',
          port: String(fork.db_port),
          connect_cmd: `psql -h 127.0.0.1 -p ${fork.db_port}`,
          masked_fields: String(fork.masking?.fields_masked ?? 0),
          ...(fork.masking && fork.masking.seeded_accounts.length > 0
            ? { seeded_accounts: fork.masking.seeded_accounts.join(', ') }
            : {}),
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
      name: fork.egress_stub_endpoint ? `standin (${fork.egress_stub_endpoint})` : 'egress-seal',
      kind: 'egress_seal',
      parent_id: svcId,
      source_label: primarySvcName,
      status: fork.network_sealed ? 'HTTP 599' : 'open',
      endpoint_or_path: fork.egress_stub_endpoint ?? 'sealed',
      metadata: {
        mode: fork.network_sealed ? 'Sealed (HTTP 599)' : 'Open egress',
        stub_endpoint: fork.egress_stub_endpoint ?? 'none',
      },
    });
    edges.push({
      from_id: svcId,
      to_id: sealId,
      relation: 'egress',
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
      name: `${emu.service.toUpperCase()} Emulator`,
      kind: 'cloud_dependency',
      parent_id: firstSvcNode?.object_id ?? null,
      source_label: awsEmulator?.endpoint ?? '127.0.0.1:4566',
      status: `${emu.resources} res · ${emu.requests} reqs`,
      endpoint_or_path: awsEmulator?.endpoint ?? '127.0.0.1:4566',
      metadata: {
        provider: 'Local AWS Emulator',
        endpoint: awsEmulator?.endpoint ?? '127.0.0.1:4566',
        region: awsEmulator?.region ?? 'local',
        resources: String(emu.resources),
        requests: String(emu.requests),
        detail: emu.detail,
      },
    });
    if (firstSvcNode) {
      edges.push({
        from_id: firstSvcNode.object_id,
        to_id: depId,
        relation: 'emulated',
      });
    }
  }

  if (activeEmuServices.length === 0 && awsLive?.region && firstSvcNode) {
    const cloudId = `cloud:live:${awsLive.region}`;
    nodes.push({
      object_id: cloudId,
      fork_id: firstSvcNode.fork_id ?? null,
      name: `AWS ${awsLive.region}`,
      kind: 'cloud_dependency',
      parent_id: firstSvcNode.object_id,
      source_label: awsLive.architecture,
      status: awsLive.lambda_function_name ?? awsLive.architecture,
      endpoint_or_path: awsLive.live_url ?? null,
      metadata: {
        region: awsLive.region,
        architecture: awsLive.architecture,
        ...(awsLive.lambda_function_name ? { lambda: awsLive.lambda_function_name } : {}),
        ...(awsLive.s3_assets_bucket ? { s3_bucket: awsLive.s3_assets_bucket } : {}),
      },
    });
    edges.push({
      from_id: firstSvcNode.object_id,
      to_id: cloudId,
      relation: 'cloud',
    });
  }

  return { nodes, edges };
}

export function ForksView({
  forks,
  forkTopology = null,
  telemetrySummary,
  profiles = [],
  incidents = [],
  recentRuns = [],
  awsLive,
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
        setMissingForkNotice(`Fork "${intent.focusForkId}" is no longer active.`);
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
        awsLive,
      }),
    [forks, forkTopology, telemetrySummary, profiles, recentRuns, awsEmulator, awsLive]
  );

  const filteredGraph = useMemo(() => {
    const allowedNodes = fullGraph.nodes.filter((node) => {
      if (
        forkFilter !== 'all' &&
        node.fork_id &&
        node.fork_id !== forkFilter
      ) {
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

  // Compute deterministic 3-column layout positions for the SVG object visualizer
  const layout = useMemo(() => {
    const cols: [ForkObjectNode[], ForkObjectNode[], ForkObjectNode[]] = [[], [], []];
    for (const node of filteredGraph.nodes) {
      const c = KIND_META[node.kind]?.column ?? 1;
      cols[c].push(node);
    }
    const maxRows = Math.max(1, cols[0].length, cols[1].length, cols[2].length);
    const nodeW = 224;
    const nodeH = 68;
    const rowGap = 20;
    const padTop = 28;
    const padBottom = 28;
    const svgW = 860;
    const svgH = Math.max(240, padTop + maxRows * nodeH + Math.max(0, maxRows - 1) * rowGap + padBottom);
    const colXs = [28, 318, 608];

    const posMap = new Map<string, { x: number; y: number; w: number; h: number }>();
    cols.forEach((colNodes, colIdx) => {
      const totalH =
        colNodes.length * nodeH + Math.max(0, colNodes.length - 1) * rowGap;
      const startY = Math.max(padTop, Math.round((svgH - totalH) / 2));
      colNodes.forEach((node, rowIdx) => {
        posMap.set(node.object_id, {
          x: colXs[colIdx],
          y: startY + rowIdx * (nodeH + rowGap),
          w: nodeW,
          h: nodeH,
        });
      });
    });

    return { svgW, svgH, posMap };
  }, [filteredGraph.nodes]);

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
    { id: 'all', label: 'All Objects' },
    { id: 'service', label: 'Services' },
    { id: 'cow_volume', label: 'CoW Volumes' },
    { id: 'database', label: 'Databases' },
    { id: 'egress_seal', label: 'Egress' },
    { id: 'cloud_dependency', label: 'Cloud' },
  ];

  return (
    <section aria-label="Fork Topology" className="view-stack">
      <div className="compact-view-bar">
        <div className="compact-view-title-group">
          <div className="compact-view-heading-stack">
            <h2 className="compact-view-title">Fork Topology</h2>
            <p className="view-guidance">
              Inspect isolated CoW sandboxes, attached PostgreSQL twins, and egress seals—or safely tear down idle forks.
            </p>
          </div>
          <Badge
            label={`${fullGraph.nodes.length} ${fullGraph.nodes.length === 1 ? 'object' : 'objects'}`}
            tone="info"
          />
          {forks.length > 0 && (
            <>
              <Badge label={`${aggregateSavingsPct.toFixed(1)}% CoW saved`} tone="ok" />
              <Badge
                label={`${Math.min(...forks.map((f) => f.duration_ms))}ms fastest clone`}
                tone="neutral"
              />
            </>
          )}
        </div>

        {forks.length > 0 && (
          <div className="filter-pills" role="group" aria-label="Filter forked objects by type">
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
        <div className="filter-pills" role="group" aria-label="Filter by fork instance">
          <button
            type="button"
            className={`filter-pill ${forkFilter === 'all' ? 'filter-pill-active' : ''}`}
            aria-pressed={forkFilter === 'all'}
            onClick={() => setForkFilter('all')}
          >
            {`All Forks (${forks.length})`}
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
          <div className="empty">No active CoW system forks.</div>
          <div className="empty-cli-row">
            <code className="mono">makefast fork create --id dev-twin</code>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.copyText('makefast fork create --id dev-twin', 'Fork CLI Command')
                }
              >
                Copy CLI
              </button>
            )}
          </div>
        </div>
      ) : (
        <div className="visualizer-split-grid">
          {/* Interactive Object Topology Visualizer */}
          <div className="panel-card visualizer-canvas-card" data-testid="fork-object-visualizer">
            <div className="visualizer-col-headers mono">
              <span>SOURCE</span>
              <span>FORKED COMPUTE &amp; STORAGE</span>
              <span>STATE &amp; DEPENDENCIES</span>
            </div>

            <div className="kinetic-svg-stage">
              <svg
                viewBox={`0 0 ${layout.svgW} ${layout.svgH}`}
                className="kinetic-svg"
                role="group"
                aria-label="Interactive forked system object visualizer"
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

                {/* Directed Lineage & Dependency Edges */}
                {filteredGraph.edges.map((edge) => {
                  const fromPos = layout.posMap.get(edge.from_id);
                  const toPos = layout.posMap.get(edge.to_id);
                  if (!fromPos || !toPos) return null;

                  const sameCol = fromPos.x === toPos.x;
                  const x1 = sameCol ? fromPos.x + fromPos.w / 2 : fromPos.x + fromPos.w;
                  const y1 = sameCol ? fromPos.y + fromPos.h : fromPos.y + fromPos.h / 2;
                  const x2 = sameCol ? toPos.x + toPos.w / 2 : toPos.x;
                  const y2 = sameCol ? toPos.y : toPos.y + toPos.h / 2;
                  const midX = (x1 + x2) / 2;
                  const d = sameCol
                    ? `M ${x1} ${y1} L ${x2} ${y2}`
                    : `M ${x1} ${y1} C ${midX} ${y1}, ${midX} ${y2}, ${x2} ${y2}`;
                  const isHighlighted =
                    activeObject &&
                    (edge.from_id === activeObject.object_id ||
                      edge.to_id === activeObject.object_id);

                  return (
                    <g key={`${edge.from_id}->${edge.to_id}`} pointerEvents="none">
                      <path
                        d={d}
                        className={isHighlighted ? 'kinetic-edge-accent' : 'kinetic-edge-base'}
                      />
                      {!sameCol && (
                        <text
                          x={midX}
                          y={(y1 + y2) / 2 - 5}
                          textAnchor="middle"
                          className="svg-axis-label mono"
                        >
                          {edge.relation}
                        </text>
                      )}
                    </g>
                  );
                })}

                {/* Interactive Forked Object Cards (Zero SVG group-opacity buffers for flicker-free Retina hover) */}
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
                        style={{ fontSize: '9.5px', fontWeight: 700, letterSpacing: '0.05em' }}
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

          {/* Attached Object Data Inspector (Height-locked to canvas row for zero hover reflow) */}
          <aside className="panel-card object-inspector-card" data-testid="fork-object-inspector">
            <div className="object-inspector-scroll">
              {activeObject ? (
                <>
                  <div className="inspector-head">
                    <div>
                      <span className="eyebrow-tag">
                        {KIND_META[activeObject.kind]?.label ?? activeObject.kind.toUpperCase()}
                      </span>
                      <h3 className="panel-card-title mono">{activeObject.name}</h3>
                    </div>
                    <Badge label={activeObject.status} tone="ok" />
                  </div>

                  <div className="inspector-lineage-row mono">
                    <span className="muted-text">Parent:</span>
                    <span className="truncate-text" title={activeObject.source_label}>
                      {activeObject.source_label}
                    </span>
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
                          navigator.copyText(
                            activeObject.endpoint_or_path!,
                            `${activeObject.name} endpoint`
                          )
                        }
                      >
                        Copy Endpoint / Path
                      </button>
                    )}
                    {navigator && activeForkHandle?.db_port != null && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.copyText(
                            `psql -h 127.0.0.1 -p ${activeForkHandle.db_port}`,
                            `psql (${activeForkHandle.fork_id})`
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
                            reason: `Fork ${activeObject.name} → Replay`,
                          })
                        }
                      >
                        Open Replay →
                      </button>
                    )}
                    {navigator && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.navigate({
                            tab: 'profiles',
                            reason: `Fork ${activeObject.name} → Measure`,
                          })
                        }
                      >
                        Open Measure →
                      </button>
                    )}
                  </div>
                </>
              ) : (
                <div className="empty">Select any object node to inspect attached data.</div>
              )}
            </div>
          </aside>
        </div>
      )}

      {/* Compact Fork Instances Table */}
      {forks.length > 0 && (
        <div className="table-wrap" id="forks-active-table">
          <table>
            <thead>
              <tr>
                <th>Fork</th>
                <th>Backend</th>
                <th>Clone</th>
                <th>Delta / Logical</th>
                <th>Database</th>
                <th>Isolation</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {forks.map((fork) => {
                const isConfirming = confirmingForkId === fork.fork_id;
                const isDestroying = destroyingForkId === fork.fork_id;
                const isExpanded = Boolean(expandedForks[fork.fork_id]);
                const prNum = extractPrNumberFromForkId(fork.fork_id);
                const linkedIncident = incidents.find((i) => i.repro_fork_id === fork.fork_id);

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
                        {fork.db_port ? `PostgreSQL :${fork.db_port}` : '—'}
                      </td>
                      <td>
                        <div className="meta-pills">
                          {prNum !== null && <Badge label={`PR #${prNum}`} tone="info" />}
                          <Badge
                            label={fork.network_sealed ? 'Sealed 599' : 'Unsealed'}
                            tone={fork.network_sealed ? 'ok' : 'warn'}
                          />
                          {fork.masking && (
                            <Badge label={`${fork.masking.fields_masked} masked`} tone="ok" />
                          )}
                        </div>
                      </td>
                      <td>
                        <div className="row-actions-inline">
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
                            {isExpanded ? 'Hide' : 'Inspect'}
                          </button>
                          {isConfirming ? (
                            <div className="confirm-inline-group">
                              <button
                                type="button"
                                className="btn-danger"
                                disabled={isDestroying}
                                onClick={() => void handleConfirmDestroy(fork.fork_id)}
                              >
                                {isDestroying ? 'Destroying…' : 'Confirm Destroy'}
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
                              Destroy Fork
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
                              {`Source: ${fork.source_dir} → Fork: ${fork.fork_dir} • Egress: ${fork.egress_stub_endpoint ?? 'sealed'} • Clock: ${fork.virtual_time_offset_sec}s`}
                            </div>
                            {linkedIncident && navigator && (
                              <div style={{ marginTop: '0.4rem' }}>
                                <button
                                  type="button"
                                  className="btn-ghost-sm"
                                  onClick={() =>
                                    navigator.navigate({
                                      tab: 'alarms',
                                      focusIncidentId: linkedIncident.incident_id,
                                      focusSection: 'incidents',
                                      reason: `Fork ${fork.fork_id} → Incident ${linkedIncident.incident_id}`,
                                    })
                                  }
                                >
                                  {`Incident ${linkedIncident.incident_id} →`}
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
        </div>
      )}
    </section>
  );
}
