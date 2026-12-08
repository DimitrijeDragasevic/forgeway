import { useState } from 'react';
import { Badge, formatBackend, formatBytes } from '../formatters';
import type { ForkHandle } from '../types';
import { LiveForkTopologyGraph } from './TriForkGraph';

interface ForksViewProps {
  forks: ForkHandle[];
  onDestroyFork: (forkId: string) => void;
}

export function ForksView({ forks, onDestroyFork }: ForksViewProps) {
  const [confirmingForkId, setConfirmingForkId] = useState<string | null>(null);
  const [hoveredForkId, setHoveredForkId] = useState<string | null>(null);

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

  return (
    <section aria-label="System Forks">
      {forks.length > 0 && <LiveForkTopologyGraph forks={forks} />}

      {/* CoW Storage Savings Ratio & Clone Latency SVG Bars */}
      {forks.length > 0 && (
        <div className="panel-card" data-testid="cow-savings-chart">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">COW STORAGE EFFICIENCY &amp; CLONE LATENCY</span>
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

          <div className="svg-chart-wrap chart-interactive-host">
            <svg
              viewBox={`0 0 ${svgW} ${svgH}`}
              className="precision-svg"
              role="img"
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

                return (
                  <g
                    key={fork.fork_id}
                    className="svg-interactive-group"
                    tabIndex={0}
                    role="button"
                    aria-label={`${fork.fork_id}: ${(savingsRatio * 100).toFixed(1)}% CoW saved, ${fork.duration_ms}ms clone`}
                    onMouseEnter={() => setHoveredForkId(fork.fork_id)}
                    onFocus={() => setHoveredForkId(fork.fork_id)}
                  >
                    <rect
                      x={2}
                      y={rowTop}
                      width={svgW - 4}
                      height={rowH - 4}
                      rx={6}
                      className={isHovered ? 'svg-hover-band svg-hover-band-active' : 'svg-hover-band'}
                    />
                    <text x={padLeft - 10} y={rowTop + 21} textAnchor="end" className="svg-route-label">
                      {`COW // ${fork.fork_id.slice(0, 14)}`}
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
              </div>
            )}
          </div>
        </div>
      )}

      <div className="section-header">
        <h2 className="section-title">Active Copy-on-Write System Forks</h2>
      </div>
      <div className="table-wrap">
        {forks.length === 0 ? (
          <div className="empty">No active CoW system forks.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Fork ID</th>
                <th>CoW Backend</th>
                <th>Clone Latency</th>
                <th>Delta vs Logical</th>
                <th>DB Port</th>
                <th>Isolation &amp; Masking</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {forks.map((fork) => {
                const isConfirming = confirmingForkId === fork.fork_id;
                return (
                  <tr key={fork.fork_id}>
                    <td className="mono">{fork.fork_id}</td>
                    <td>
                      <Badge label={formatBackend(fork.backend_used)} />
                    </td>
                    <td className="mono tabular">{`${fork.duration_ms} ms`}</td>
                    <td className="mono tabular">
                      {`${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)}`}
                    </td>
                    <td className="mono tabular">{fork.db_port ?? '-'}</td>
                    <td>
                      <div className="meta-pills">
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
                      {isConfirming ? (
                        <div className="confirm-inline-group">
                          <button
                            type="button"
                            className="btn-danger"
                            onClick={() => {
                              setConfirmingForkId(null);
                              onDestroyFork(fork.fork_id);
                            }}
                          >
                            Confirm Destroy
                          </button>
                          <button
                            type="button"
                            className="btn-ghost-sm"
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
