import { Fragment, useMemo, useState } from 'react';
import { Badge, formatAlertSource, formatReproStatus, riskTone } from '../formatters';
import type { ActiveAlarm, AlarmState, IncidentReport, RiskLevel } from '../types';

interface AlarmsViewProps {
  alarms: ActiveAlarm[];
  incidents: IncidentReport[];
  audibleEnabled: boolean;
  onToggleAudible: () => void;
  onAcknowledge: (alarmId: string) => void;
}

export function AlarmsView({
  alarms,
  incidents,
  audibleEnabled,
  onToggleAudible,
  onAcknowledge,
}: AlarmsViewProps) {
  const [stateFilter, setStateFilter] = useState<'all' | AlarmState>('all');
  const [severityFilter, setSeverityFilter] = useState<'all' | RiskLevel>('all');
  const [expandedIncidents, setExpandedIncidents] = useState<Record<string, boolean>>({});
  const [hoveredIncidentId, setHoveredIncidentId] = useState<string | null>(null);

  const visibleAlarms = useMemo(() => {
    return alarms.filter((a) => {
      if (stateFilter !== 'all' && a.state !== stateFilter) return false;
      if (severityFilter !== 'all' && a.severity !== severityFilter) return false;
      return true;
    });
  }, [alarms, stateFilter, severityFilter]);

  const stateCounts = useMemo(() => {
    return {
      all: alarms.length,
      firing: alarms.filter((a) => a.state === 'firing').length,
      acknowledged: alarms.filter((a) => a.state === 'acknowledged').length,
      resolved: alarms.filter((a) => a.state === 'resolved').length,
    };
  }, [alarms]);

  const severityDistribution = useMemo(() => {
    const total = Math.max(1, alarms.length);
    const items = [
      {
        key: 'critical',
        label: 'Critical',
        count: alarms.filter((a) => a.severity === 'critical').length,
        cls: 'svg-bar-err',
      },
      {
        key: 'high',
        label: 'High',
        count: alarms.filter((a) => a.severity === 'high').length,
        cls: 'svg-bar-warn',
      },
      {
        key: 'medium',
        label: 'Medium',
        count: alarms.filter((a) => a.severity === 'medium').length,
        cls: 'svg-bar-cand',
      },
      {
        key: 'low',
        label: 'Low',
        count: alarms.filter((a) => a.severity === 'low').length,
        cls: 'svg-bar-ok',
      },
    ];
    let offset = 0;
    return items.map((item) => {
      const width = (item.count / total) * 400;
      const seg = { ...item, x: offset, width };
      offset += width;
      return seg;
    });
  }, [alarms]);

  const maxIncident5xx = Math.max(
    1,
    ...incidents.flatMap((inc) => [inc.before_5xx_count, inc.after_5xx_count ?? 0])
  );
  const incSvgW = 720;
  const incRowH = 40;
  const incPadLeft = 178;
  const incPadRight = 96;
  const incPlotW = incSvgW - incPadLeft - incPadRight;
  const incSvgH = Math.max(64, incidents.length * incRowH + 24);
  const hoveredIncident = incidents.find((i) => i.incident_id === hoveredIncidentId) ?? null;

  return (
    <section aria-label="Alarms and On-Call">
      <div className="section-header">
        <h2 className="section-title">Active SLO Alarms &amp; On-Call Escalation</h2>
        <button
          type="button"
          className={audibleEnabled ? 'btn-accent' : ''}
          onClick={onToggleAudible}
          aria-pressed={audibleEnabled}
        >
          {audibleEnabled ? 'WebAudio Alert Enabled' : 'Enable WebAudio Alert'}
        </button>
      </div>

      {/* State & Severity Filter Toolbar */}
      {alarms.length > 0 && (
        <>
          <div className="panel-card" style={{ marginBottom: 14 }} data-testid="alarms-severity-chart">
            <div className="panel-card-header" style={{ marginBottom: 8 }}>
              <div>
                <div className="eyebrow-tag">SEVERITY DISTRIBUTION</div>
                <h3 className="panel-title">Active Alarm Severity Breakdown</h3>
              </div>
              <div className="legend-row">
                {severityDistribution
                  .filter((seg) => seg.count > 0)
                  .map((seg) => (
                    <span key={seg.key} className="legend-item mono tabular">
                      {`${seg.label}: ${seg.count}`}
                    </span>
                  ))}
              </div>
            </div>
            <svg
              viewBox="0 0 400 18"
              className="dist-bar-svg"
              role="img"
              aria-label={`Alarm severity distribution across ${alarms.length} alarms`}
            >
              <rect x={0} y={2} width={400} height={14} rx={4} className="svg-bar-track" />
              {severityDistribution
                .filter((seg) => seg.width > 0)
                .map((seg) => (
                  <rect
                    key={seg.key}
                    x={seg.x}
                    y={2}
                    width={seg.width}
                    height={14}
                    rx={3}
                    className={seg.cls}
                  >
                    <title>{`${seg.label}: ${seg.count}`}</title>
                  </rect>
                ))}
            </svg>
          </div>

          <div className="explorer-toolbar" data-testid="alarms-filter-toolbar">
          <div className="filter-pills" role="group" aria-label="Filter alarms by state">
            {(
              [
                { id: 'all', label: 'All States' },
                { id: 'firing', label: 'Firing' },
                { id: 'acknowledged', label: 'Acknowledged' },
                { id: 'resolved', label: 'Resolved' },
              ] as const
            ).map((opt) => (
              <button
                key={opt.id}
                type="button"
                className={`filter-pill ${stateFilter === opt.id ? 'filter-pill-active' : ''}`}
                aria-pressed={stateFilter === opt.id}
                onClick={() => setStateFilter(opt.id)}
              >
                <span>{opt.label}</span>
                <span className="pill-count mono tabular">{stateCounts[opt.id]}</span>
              </button>
            ))}
          </div>

          <select
            aria-label="Filter alarms by severity"
            value={severityFilter}
            onChange={(e) => setSeverityFilter(e.target.value as 'all' | RiskLevel)}
          >
            <option value="all">All Severities</option>
            <option value="critical">Critical</option>
            <option value="high">High</option>
            <option value="medium">Medium</option>
            <option value="low">Low</option>
          </select>
        </div>
        </>
      )}

      <div className="table-wrap">
        {alarms.length === 0 ? (
          <div className="empty">No active SLO alarms.</div>
        ) : visibleAlarms.length === 0 ? (
          <div className="empty">No alarms match the current filter.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Alarm ID</th>
                <th>Service</th>
                <th>Severity</th>
                <th>State</th>
                <th>Title &amp; Route</th>
                <th>Error Rate / p99</th>
                <th>On-Call / Escalation</th>
                <th>Action</th>
              </tr>
            </thead>
            <tbody>
              {visibleAlarms.map((alarm) => {
                const stateTone =
                  alarm.state === 'firing'
                    ? 'err'
                    : alarm.state === 'acknowledged'
                      ? 'warn'
                      : 'ok';
                return (
                  <tr key={alarm.alarm_id}>
                    <td className="mono">{alarm.alarm_id}</td>
                    <td className="mono">{alarm.service}</td>
                    <td>
                      <Badge
                        label={alarm.severity.toUpperCase()}
                        tone={riskTone(alarm.severity)}
                      />
                    </td>
                    <td>
                      <Badge label={alarm.state.toUpperCase()} tone={stateTone} />
                    </td>
                    <td>
                      <div>{alarm.title}</div>
                      {alarm.failing_route && (
                        <div className="mono">{alarm.failing_route}</div>
                      )}
                    </td>
                    <td className="mono tabular">
                      {`${(alarm.error_rate * 100).toFixed(2)}% / ${alarm.p99_ms.toFixed(1)}ms`}
                    </td>
                    <td className="mono">
                      {`${alarm.assigned_oncall ?? 'unassigned'} (L${alarm.escalation_level})`}
                    </td>
                    <td>
                      {alarm.state === 'firing' ? (
                        <button
                          type="button"
                          className="btn-danger"
                          onClick={() => onAcknowledge(alarm.alarm_id)}
                        >
                          Acknowledge
                        </button>
                      ) : alarm.state === 'resolved' ? (
                        <Badge label="Resolved" tone="ok" />
                      ) : (
                        <span className="mono">
                          {`Acked by ${alarm.acknowledged_by ?? '-'}`}
                        </span>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>

      {/* Incident 5xx Before -> After Reduction SVG Chart */}
      {incidents.length > 0 && (
        <div className="panel-card" data-testid="incident-reduction-chart">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">AUTO-REPRO 5XX REDUCTION PROOF</span>
              <h3 className="panel-card-title">Incident 5xx Count: Before vs. After Fix</h3>
            </div>
            <div className="chart-legend">
              <span className="legend-item">
                <span className="legend-swatch swatch-err" aria-hidden="true" />
                Before 5xx
              </span>
              <span className="legend-item">
                <span className="legend-swatch swatch-emerald" aria-hidden="true" />
                After Fix 5xx
              </span>
            </div>
          </div>

          <div className="svg-chart-wrap chart-interactive-host">
            <svg
              viewBox={`0 0 ${incSvgW} ${incSvgH}`}
              className="precision-svg"
              role="img"
              aria-label="Incident 5xx reduction comparison before and after proven fix"
              onMouseLeave={() => setHoveredIncidentId(null)}
            >
              {incidents.map((inc, idx) => {
                const rowTop = 10 + idx * incRowH;
                const beforeW = Math.max(4, (inc.before_5xx_count / maxIncident5xx) * incPlotW);
                const afterVal = inc.after_5xx_count;
                const afterW =
                  afterVal != null
                    ? afterVal > 0
                      ? Math.max(4, (afterVal / maxIncident5xx) * incPlotW)
                      : 3
                    : 0;
                const reductionPct =
                  afterVal != null && inc.before_5xx_count > 0
                    ? Math.round(((inc.before_5xx_count - afterVal) / inc.before_5xx_count) * 100)
                    : null;
                const isHovered = hoveredIncidentId === inc.incident_id;

                return (
                  <g
                    key={inc.incident_id}
                    className="svg-interactive-group"
                    tabIndex={0}
                    role="button"
                    aria-label={`${inc.incident_id}: ${inc.before_5xx_count} to ${afterVal ?? '?'} 5xx`}
                    onMouseEnter={() => setHoveredIncidentId(inc.incident_id)}
                    onFocus={() => setHoveredIncidentId(inc.incident_id)}
                  >
                    <rect
                      x={2}
                      y={rowTop}
                      width={incSvgW - 4}
                      height={incRowH - 4}
                      rx={6}
                      className={isHovered ? 'svg-hover-band svg-hover-band-active' : 'svg-hover-band'}
                    />
                    <text x={incPadLeft - 10} y={rowTop + 22} textAnchor="end" className="svg-route-label">
                      {`${inc.incident_id} (${inc.alert.service.slice(0, 12)})`}
                    </text>
                    <rect x={incPadLeft} y={rowTop + 6} width={beforeW} height={10} rx={3} className="svg-bar-regressed">
                      <title>{`Before fix: ${inc.before_5xx_count} 5xx responses`}</title>
                    </rect>
                    {afterVal != null && (
                      <rect
                        x={incPadLeft}
                        y={rowTop + 20}
                        width={afterW}
                        height={10}
                        rx={3}
                        className={afterVal === 0 ? 'svg-bar-ok' : 'svg-bar-warn'}
                      >
                        <title>{`After fix: ${afterVal} 5xx responses`}</title>
                      </rect>
                    )}
                    <text
                      x={incSvgW - 8}
                      y={rowTop + 22}
                      textAnchor="end"
                      className={`svg-delta-label tabular ${reductionPct === 100 ? 'svg-delta-ok' : 'svg-delta-warn'}`}
                    >
                      {reductionPct != null ? `-${reductionPct}% 5xx` : `${inc.before_5xx_count} → ?`}
                    </text>
                  </g>
                );
              })}
            </svg>

            {hoveredIncident && (
              <div className="chart-tooltip-bar mono tabular">
                <span className="chart-tooltip-title">{hoveredIncident.incident_id}</span>
                <span>{hoveredIncident.alert.title}</span>
                <span className="delta-ok">
                  {`5xx: ${hoveredIncident.before_5xx_count} → ${hoveredIncident.after_5xx_count ?? '?'}`}
                </span>
              </div>
            )}
          </div>
        </div>
      )}

      <div className="section-header">
        <h2 className="section-title">Incident Crash Reproductions</h2>
      </div>
      <div className="table-wrap">
        {incidents.length === 0 ? (
          <div className="empty">No recorded incidents.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Incident ID</th>
                <th>Source</th>
                <th>Service &amp; Title</th>
                <th>Snapshot</th>
                <th>5xx (Before -&gt; After)</th>
                <th>Status</th>
                <th>Fix / Repro Fork</th>
                <th>Details</th>
              </tr>
            </thead>
            <tbody>
              {incidents.map((inc) => {
                const statusLabel = formatReproStatus(inc.status);
                const tone =
                  statusLabel === 'FixProven'
                    ? 'ok'
                    : statusLabel === 'Reproduced'
                      ? 'warn'
                      : 'err';
                const afterCount = inc.after_5xx_count ?? '?';
                const isExpanded = Boolean(expandedIncidents[inc.incident_id]);
                return (
                  <Fragment key={inc.incident_id}>
                    <tr>
                      <td className="mono">{inc.incident_id}</td>
                      <td>
                        <Badge label={formatAlertSource(inc.alert.source)} />
                      </td>
                      <td>
                        <div>{inc.alert.title}</div>
                        <div className="mono">{inc.alert.service}</div>
                      </td>
                      <td className="mono">{inc.selected_snapshot_id ?? '-'}</td>
                      <td className="mono tabular">{`${inc.before_5xx_count} -> ${afterCount}`}</td>
                      <td>
                        <Badge label={statusLabel} tone={tone} />
                      </td>
                      <td className="mono">
                        {inc.proven_fix_commit ?? inc.repro_fork_id ?? '-'}
                      </td>
                      <td>
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          aria-expanded={isExpanded}
                          onClick={() =>
                            setExpandedIncidents((prev) => ({
                              ...prev,
                              [inc.incident_id]: !prev[inc.incident_id],
                            }))
                          }
                        >
                          {isExpanded ? 'Hide Repro' : 'Inspect Repro'}
                        </button>
                      </td>
                    </tr>
                    {isExpanded && (
                      <tr className="diff-drawer-row">
                        <td colSpan={8}>
                          <div className="diff-drawer" data-testid={`incident-drawer-${inc.incident_id}`}>
                            <span className="diff-drawer-label">Incident Repro &amp; Auto-Fix PR Details</span>
                            <div className="mono">
                              {`Route: ${inc.alert.failing_route ?? '—'} • Repro Fork: ${inc.repro_fork_id ?? '—'} • Receipt: ${inc.receipt_id ?? '—'}`}
                            </div>
                            <div className="mono">
                              {`Failing Exchanges: ${inc.failing_exchange_ids.join(', ') || '—'}`}
                            </div>
                            {inc.pr_title && (
                              <div className="mono strong">{`PR: ${inc.pr_title}`}</div>
                            )}
                            {inc.pr_body_markdown && (
                              <pre className="code-preview">{inc.pr_body_markdown}</pre>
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
