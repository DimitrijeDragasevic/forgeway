import { Fragment, useEffect, useMemo, useState } from 'react';
import { Badge, formatBackend, formatBytes } from '../formatters';
import {
  extractPrNumberFromForkId,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildForksGraphLineage } from '../prLineage';
import type {
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  ForkHandle,
  IncidentReport,
  ProofRunSummary,
} from '../types';
import { GraphContextStrip } from './GraphContextStrip';
import { ProtossRelicDeck } from './ProtossRelicDeck';
import { LiveForkTopologyGraph } from './TriForkGraph';

interface ForksViewProps {
  forks: ForkHandle[];
  incidents?: IncidentReport[];
  recentRuns?: ProofRunSummary[];
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  onDestroyFork: (forkId: string) => Promise<boolean | void> | void;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'forks' }> | null;
}

export function ForksView({
  forks,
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
  const [hoveredForkId, setHoveredForkId] = useState<string | null>(null);
  const [selectedForkId, setSelectedForkId] = useState<string | null>(forks[0]?.fork_id ?? null);
  const [expandedForks, setExpandedForks] = useState<Record<string, boolean>>({});
  const [missingForkNotice, setMissingForkNotice] = useState<string | null>(null);

  // Reconcile orphaned UI state whenever active forks change via destroy or live SSE
  useEffect(() => {
    const validIds = new Set(forks.map((f) => f.fork_id));
    setConfirmingForkId((prev) => (prev && validIds.has(prev) ? prev : null));
    setHoveredForkId((prev) => (prev && validIds.has(prev) ? prev : null));
    setExpandedForks((prev) => {
      const next: Record<string, boolean> = {};
      let changed = false;
      for (const [k, v] of Object.entries(prev)) {
        if (validIds.has(k) && v) {
          next[k] = true;
        } else {
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [forks]);

  useEffect(() => {
    if (!intent) return;
    if (intent.focusForkId) {
      const exists = forks.some((f) => f.fork_id === intent.focusForkId);
      if (exists) {
        setMissingForkNotice(null);
        setSelectedForkId(intent.focusForkId);
        setExpandedForks((prev) => ({ ...prev, [intent.focusForkId!]: true }));
        scrollToElementId(`fork-row-${intent.focusForkId}`);
      } else {
        setMissingForkNotice(
          `Fork "${intent.focusForkId}" is no longer active (destroyed or reclaimed).`
        );
      }
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, forks, navigator]);

  const effectiveSelectedForkId =
    selectedForkId && forks.some((f) => f.fork_id === selectedForkId)
      ? selectedForkId
      : forks[0]?.fork_id ?? null;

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

  const maxCloneMs = Math.max(1, ...forks.map((f) => f.duration_ms));
  const totalLogical = forks.reduce((acc, f) => acc + Math.max(0, f.logical_bytes), 0);
  const totalPhysical = forks.reduce((acc, f) => acc + Math.max(0, f.physical_delta_bytes), 0);
  const aggregateSavingsPct =
    totalLogical > 0 ? Math.max(0, (1 - totalPhysical / totalLogical) * 100) : 0;

  const svgW = 740;
  const rowH = 38;
  const padLeft = 152;
  const padRight = 136;
  const plotW = svgW - padLeft - padRight;
  const svgH = Math.max(64, forks.length * rowH + 20);
  const hoveredFork = forks.find((f) => f.fork_id === hoveredForkId) ?? null;
  const focusedFork = useMemo(
    () => hoveredFork ?? forks.find((f) => f.fork_id === effectiveSelectedForkId) ?? null,
    [hoveredFork, forks, effectiveSelectedForkId]
  );
  const forksLineage = useMemo(
    () => buildForksGraphLineage(forks, focusedFork, recentRuns, awsLive, awsEmulator),
    [forks, focusedFork, recentRuns, awsLive, awsEmulator]
  );

  const focusForkRow = (forkId: string) => {
    setSelectedForkId(forkId);
    setExpandedForks((prev) => ({ ...prev, [forkId]: true }));
    scrollToElementId(`fork-row-${forkId}`);
  };

  const sealedForkCount = forks.filter((f) => f.network_sealed).length;

  return (
    <section aria-label="System Forks">
      <ProtossRelicDeck
        archetype="forks"
        imageSrc="/holo/protoss-cow-stasis-cell.jpg"
        eyebrow="1 · FORK · COPY-ON-WRITE STATE TWINS"
        title={`${forks.length} Active Copy-on-Write Twins`}
        subtitle="Sub-second APFS, Btrfs, ZFS & PostgreSQL clones with PII masking and HTTP 599 egress isolation"
        metrics={[
          {
            label: 'Active Twins',
            value: String(forks.length),
            sub: `${sealedForkCount} sealed`,
            tone: 'cyan',
          },
          {
            label: 'CoW Savings',
            value: `${aggregateSavingsPct.toFixed(1)}%`,
            sub: formatBytes(totalPhysical),
            tone: 'gold',
          },
          {
            label: 'Fastest Clone',
            value: forks.length > 0 ? `${Math.min(...forks.map((f) => f.duration_ms))}ms` : '—',
            sub: 'clone latency',
            tone: 'cyan',
          },
        ]}
      />

      {missingForkNotice && (
        <div
          className="inline-callout inline-callout-flex"
          data-testid="missing-fork-notice"
          style={{ marginBottom: '0.85rem' }}
        >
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

      {forks.length > 0 && (
        <LiveForkTopologyGraph
          forks={forks}
          selectedForkId={effectiveSelectedForkId}
          onSelectFork={(id) => setSelectedForkId(id)}
          onFocusForkTable={focusForkRow}
          navigator={navigator}
        />
      )}

      {/* CoW Storage Savings Ratio & Clone Latency SVG Bars */}
      {forks.length > 0 && (
        <div className="panel-card" data-testid="cow-savings-chart">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">COW STORAGE EFFICIENCY &amp; CLONE LATENCY (CLICK TO INSPECT)</span>
              <h3 className="panel-card-title">Physical Delta vs. Logical Snapshot Footprint</h3>
              <p className="panel-card-subtitle">
                Copy-on-Write storage deduplication ratio and clone provisioning latency per active fork
              </p>
            </div>
            <div className="meta-pills">
              <Badge label={`${aggregateSavingsPct.toFixed(2)}% CoW space saved`} tone="ok" />
              <Badge
                label={`${formatBytes(totalPhysical)} physical / ${formatBytes(totalLogical)} logical`}
                tone="info"
              />
            </div>
          </div>

          <GraphContextStrip lineage={forksLineage} navigator={navigator} compact />

          <div className="svg-chart-wrap chart-interactive-host">
            <svg
              viewBox={`0 0 ${svgW} ${svgH}`}
              className="precision-svg"
              role="group"
              aria-label="Copy-on-Write storage savings ratio and clone latency per active fork"
              onMouseLeave={() => setHoveredForkId(null)}
            >
              {forks.map((fork, idx) => {
                const rowTop = 10 + idx * rowH;
                const savingsRatio =
                  fork.logical_bytes > 0
                    ? Math.max(0, Math.min(1, 1 - fork.physical_delta_bytes / fork.logical_bytes))
                    : 0;
                const savingsW = Math.max(4, savingsRatio * plotW);
                const latencyW = Math.max(4, (fork.duration_ms / maxCloneMs) * plotW);
                const isHovered = hoveredForkId === fork.fork_id;
                const isSelected = effectiveSelectedForkId === fork.fork_id;

                return (
                  <g
                    key={fork.fork_id}
                    className="svg-interactive-group"
                    tabIndex={0}
                    role="button"
                    aria-label={`${fork.fork_id}: ${(savingsRatio * 100).toFixed(1)}% CoW saved, ${fork.duration_ms}ms clone`}
                    aria-pressed={isSelected}
                    onMouseEnter={() => setHoveredForkId(fork.fork_id)}
                    onFocus={() => setHoveredForkId(fork.fork_id)}
                    onBlur={() =>
                      setHoveredForkId((prev) => (prev === fork.fork_id ? null : prev))
                    }
                    onClick={() => focusForkRow(fork.fork_id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        focusForkRow(fork.fork_id);
                      }
                    }}
                  >
                    <rect
                      x={2}
                      y={rowTop}
                      width={svgW - 4}
                      height={rowH - 4}
                      rx={6}
                      className={
                        isSelected
                          ? 'svg-hover-band svg-hover-band-selected'
                          : isHovered
                            ? 'svg-hover-band svg-hover-band-active'
                            : 'svg-hover-band'
                      }
                    />
                    <text x={padLeft - 10} y={rowTop + 21} textAnchor="end" className="svg-route-label">
                      {`↳ ${fork.fork_id.slice(0, 16)}`}
                    </text>
                    <rect x={padLeft} y={rowTop + 6} width={plotW} height={9} rx={3} className="svg-track-bg" />
                    <rect x={padLeft} y={rowTop + 6} width={savingsW} height={9} rx={3} className="svg-bar-ok">
                      <title>{`CoW Storage Saved: ${(savingsRatio * 100).toFixed(2)}%`}</title>
                    </rect>
                    <rect x={padLeft} y={rowTop + 19} width={plotW} height={9} rx={3} className="svg-track-bg" />
                    <rect x={padLeft} y={rowTop + 19} width={latencyW} height={9} rx={3} className="svg-bar-candidate">
                      <title>{`Clone Latency: ${fork.duration_ms}ms`}</title>
                    </rect>
                    <text x={svgW - 8} y={rowTop + 21} textAnchor="end" className="svg-axis-label tabular">
                      {`${(savingsRatio * 100).toFixed(1)}% • ${fork.duration_ms}ms`}
                    </text>
                  </g>
                );
              })}
            </svg>

            {hoveredFork && (
              <div className="chart-tooltip-bar mono tabular">
                <span className="chart-tooltip-title">{hoveredFork.fork_id}</span>
                <span>{`Delta: ${formatBytes(hoveredFork.physical_delta_bytes)}`}</span>
                <span>{`Logical: ${formatBytes(hoveredFork.logical_bytes)}`}</span>
                <span className="delta-ok">{`Clone: ${hoveredFork.duration_ms}ms (${formatBackend(hoveredFork.backend_used)})`}</span>
                <span className="muted-text">Click to inspect ↓</span>
              </div>
            )}
          </div>
        </div>
      )}

      <div id="forks-active-table" className="section-header">
        <h2 className="section-title">Active Copy-on-Write System Forks</h2>
      </div>
      <div className="table-wrap">
        {forks.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No active CoW system forks.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'profiles',
                      reason: 'System Forks → Feature Lab',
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
                      tab: 'runs',
                      reason: 'System Forks → Proof Runs',
                    })
                  }
                >
                  Inspect Proof Runs →
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'aws',
                      reason: 'System Forks → AWS Emulator',
                    })
                  }
                >
                  Check AWS Emulator →
                </button>
              </div>
            )}
          </div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Fork ID</th>
                <th>CoW Backend</th>
                <th>Clone Latency</th>
                <th>Delta vs Logical</th>
                <th>Database</th>
                <th>PR, Environment &amp; Masking</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {forks.map((fork) => {
                const isConfirming = confirmingForkId === fork.fork_id;
                const isDestroying = destroyingForkId === fork.fork_id;
                const isExpanded = Boolean(expandedForks[fork.fork_id]);
                const isSelected = effectiveSelectedForkId === fork.fork_id;
                const prNum = extractPrNumberFromForkId(fork.fork_id);
                const linkedIncident = incidents.find((i) => i.repro_fork_id === fork.fork_id);

                return (
                  <Fragment key={fork.fork_id}>
                    <tr
                      id={`fork-row-${fork.fork_id}`}
                      className={isSelected ? 'row-highlighted' : ''}
                    >
                      <td className="mono">{fork.fork_id}</td>
                      <td>
                        <Badge label={formatBackend(fork.backend_used)} />
                      </td>
                      <td className="mono tabular">{`${fork.duration_ms} ms`}</td>
                      <td className="mono tabular">
                        {`${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)}`}
                      </td>
                      <td className="mono tabular">
                        {fork.db_port ? `PostgreSQL :${fork.db_port}` : '-'}
                      </td>
                      <td>
                        <div className="meta-pills">
                          {prNum !== null && <Badge label={`PR #${prNum}`} tone="info" />}
                          <Badge
                            label={fork.network_sealed ? 'Network Sealed' : 'Unsealed'}
                            tone={fork.network_sealed ? 'ok' : 'err'}
                          />
                          {fork.masking && (
                            <Badge
                              label={`Masked ${fork.masking.fields_masked} fields`}
                              tone="ok"
                            />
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
                              setSelectedForkId(fork.fork_id);
                              setExpandedForks((prev) => ({
                                ...prev,
                                [fork.fork_id]: !prev[fork.fork_id],
                              }));
                            }}
                          >
                            {isExpanded ? 'Hide Details' : 'Inspect'}
                          </button>
                          {isConfirming ? (
                            <div className="confirm-inline-group">
                              <button
                                type="button"
                                className="btn-danger"
                                disabled={isDestroying}
                                onClick={() => void handleConfirmDestroy(fork.fork_id)}
                              >
                                {isDestroying ? 'Destroying...' : 'Confirm Destroy'}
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
                            <span className="diff-drawer-label">Fork Isolation, Paths &amp; Shadow Masking</span>
                            <div className="mono">
                              {`Source: ${fork.source_dir} • Fork Dir: ${fork.fork_dir}`}
                            </div>
                            <div className="mono">
                              {`Created: ${fork.created_at_utc} • Egress Stub: ${fork.egress_stub_endpoint ?? 'sealed'} • Virtual Time Offset: ${fork.virtual_time_offset_sec}s`}
                            </div>
                            {fork.masking && (
                              <div className="mono">
                                {`Masking: ${fork.masking.files_scanned} files scanned, ${fork.masking.fields_masked} fields masked, ${fork.masking.secrets_scrubbed} secrets scrubbed${fork.masking.seeded_accounts.length > 0 ? ` • Seeded: ${fork.masking.seeded_accounts.join(', ')}` : ''}`}
                              </div>
                            )}
                            {navigator && (
                              <div className="journey-action-bar" style={{ marginTop: '0.6rem' }}>
                                <span className="journey-action-label">Continue From Fork</span>
                                <div className="journey-action-buttons">
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.copyText(fork.fork_dir, `Fork Path (${fork.fork_id})`)
                                    }
                                  >
                                    Copy Fork Path
                                  </button>
                                  {fork.db_port !== null && (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.copyText(
                                          `psql -h 127.0.0.1 -p ${fork.db_port}`,
                                          `DB Connect (${fork.fork_id})`
                                        )
                                      }
                                    >
                                      {`Copy psql :${fork.db_port}`}
                                    </button>
                                  )}
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.navigate({
                                        tab: 'runs',
                                        prNumber: prNum ?? undefined,
                                        reason: `Fork ${fork.fork_id} → ${prNum !== null ? `PR #${prNum} Proof Runs` : 'Proof Runs'}`,
                                      })
                                    }
                                  >
                                    {prNum !== null ? `PR #${prNum} Proof Runs →` : 'View Proof Runs →'}
                                  </button>
                                  {linkedIncident && (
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
                                      {`View Incident ${linkedIncident.incident_id} →`}
                                    </button>
                                  )}
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.navigate({
                                        tab: 'profiles',
                                        reason: `Fork ${fork.fork_id} → Feature Lab`,
                                      })
                                    }
                                  >
                                    Open Feature Lab →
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
