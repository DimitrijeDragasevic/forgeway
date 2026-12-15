import { Fragment, useEffect, useMemo, useState } from 'react';
import { Badge, formatAlertSource, formatReproStatus, riskTone } from '../formatters';
import {
  buildServiceErrorRatePromql,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildIncidentsGraphLineage } from '../prLineage';
import type { ActiveAlarm, AlarmState, ForkHandle, IncidentReport, RiskLevel } from '../types';
import { GraphContextStrip } from './GraphContextStrip';
import { StageHeader } from './StageHeader';

interface AlarmsViewProps {
  alarms: ActiveAlarm[];
  incidents: IncidentReport[];
  activeForks?: ForkHandle[];
  audibleEnabled: boolean;
  onToggleAudible: () => void;
  onAcknowledge: (alarmId: string) => Promise<boolean | void> | void;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'alarms' }> | null;
}

export function AlarmsView({
  alarms,
  incidents,
  activeForks,
  audibleEnabled,
  onToggleAudible,
  onAcknowledge,
  navigator,
  intent,
}: AlarmsViewProps) {
  const [stateFilter, setStateFilter] = useState<'all' | AlarmState>('all');
  const [severityFilter, setSeverityFilter] = useState<'all' | RiskLevel>('all');
  const [serviceFilter, setServiceFilter] = useState<string>('');
  const [expandedIncidents, setExpandedIncidents] = useState<Record<string, boolean>>({});
  const [hoveredIncidentId, setHoveredIncidentId] = useState<string | null>(null);
  const [ackingIds, setAckingIds] = useState<Record<string, boolean>>({});

  useEffect(() => {
    if (alarms.length === 0) {
      setStateFilter('all');
      setSeverityFilter('all');
      setServiceFilter('');
    }
  }, [alarms.length]);

  useEffect(() => {
    if (!intent) return;
    if (intent.stateFilter !== undefined) {
      setStateFilter(intent.stateFilter);
    }
    if (intent.severityFilter !== undefined) {
      setSeverityFilter(intent.severityFilter);
    }
    if (intent.serviceFilter !== undefined) {
      setServiceFilter(intent.serviceFilter);
    }
    if (intent.focusIncidentId) {
      setExpandedIncidents((prev) => ({ ...prev, [intent.focusIncidentId!]: true }));
      scrollToElementId(`incident-row-${intent.focusIncidentId}`);
    } else if (intent.focusSection === 'incidents') {
      scrollToElementId('alarms-incidents-section');
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator]);

  const handleAckClick = async (alarmId: string) => {
    if (ackingIds[alarmId]) return;
    setAckingIds((prev) => ({ ...prev, [alarmId]: true }));
    try {
      await onAcknowledge(alarmId);
    } finally {
      setAckingIds((prev) => {
        const next = { ...prev };
        delete next[alarmId];
        return next;
      });
    }
  };

  const visibleAlarms = useMemo(() => {
    const svcNeedle = serviceFilter.trim().toLowerCase();
    return alarms.filter((a) => {
      if (stateFilter !== 'all' && a.state !== stateFilter) return false;
      if (severityFilter !== 'all' && a.severity !== severityFilter) return false;
      if (svcNeedle && !a.service.toLowerCase().includes(svcNeedle)) return false;
      return true;
    });
  }, [alarms, stateFilter, severityFilter, serviceFilter]);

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
    const items: Array<{
      key: RiskLevel;
      label: string;
      count: number;
      cls: string;
    }> = [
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
  const incidentsLineage = useMemo(
    () => buildIncidentsGraphLineage(incidents, hoveredIncident, activeForks ?? [], alarms),
    [incidents, hoveredIncident, activeForks, alarms]
  );

  const focusIncident = (incidentId: string) => {
    setExpandedIncidents((prev) => ({ ...prev, [incidentId]: true }));
    scrollToElementId(`incident-row-${incidentId}`);
  };

  return (
    <section aria-label="Alarms and On-Call">
      <StageHeader
        tag="INFRASTRUCTURE · ALARMS"
        title={
          stateCounts.firing > 0
            ? `${stateCounts.firing} Firing SLO ${stateCounts.firing === 1 ? 'Alarm' : 'Alarms'}`
            : 'All Service SLOs Healthy'
        }
        subtitle="Acknowledge active SLO breaches, jump into PromQL triage, or inspect reproduced incident forks."
        alertMode={stateCounts.firing > 0}
        metrics={[
          {
            label: 'Firing',
            value: String(stateCounts.firing),
            sub: stateCounts.firing > 0 ? 'needs ack' : 'healthy',
            tone: stateCounts.firing > 0 ? 'crimson' : 'cyan',
          },
          {
            label: 'Acknowledged',
            value: String(stateCounts.acknowledged),
            sub: `${stateCounts.resolved} resolved`,
            tone: 'gold',
          },
          {
            label: 'Incidents',
            value: String(incidents.length),
            sub: 'auto-repro',
            tone: 'cyan',
          },
        ]}
      />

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
                <div className="eyebrow-tag">SEVERITY DISTRIBUTION (CLICK TO FILTER)</div>
                <h3 className="panel-card-title">Active Alarm Severity Breakdown</h3>
              </div>
              <div className="meta-pills">
                {severityDistribution
                  .filter((seg) => seg.count > 0)
                  .map((seg) => (
                    <button
                      key={seg.key}
                      type="button"
                      aria-pressed={severityFilter === seg.key}
                      className={`legend-filter-btn mono tabular ${severityFilter === seg.key ? 'legend-filter-active' : ''}`}
                      onClick={() =>
                        setSeverityFilter((prev) => (prev === seg.key ? 'all' : seg.key))
                      }
                    >
                      {`${seg.label}: ${seg.count}`}
                    </button>
                  ))}
              </div>
            </div>
            <GraphContextStrip lineage={incidentsLineage} navigator={navigator} compact />
            <svg
              viewBox="0 0 400 18"
              className="dist-bar-svg"
              role="group"
              aria-label={`Alarm severity distribution across ${alarms.length} alarms`}
            >
              <rect x={0} y={2} width={400} height={14} rx={4} className="svg-track-bg" />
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
                    role="button"
                    tabIndex={0}
                    aria-label={`Filter ${seg.label} severity alarms (${seg.count})`}
                    aria-pressed={severityFilter === seg.key}
                    className={`${seg.cls} svg-clickable`}
                    onClick={() =>
                      setSeverityFilter((prev) => (prev === seg.key ? 'all' : seg.key))
                    }
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        setSeverityFilter((prev) => (prev === seg.key ? 'all' : seg.key));
                      }
                    }}
                  >
                    <title>{`${seg.label}: ${seg.count} (click to filter)`}</title>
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

            <div className="meta-pills">
              {serviceFilter && (
                <button
                  type="button"
                  className="filter-pill filter-pill-active mono"
                  onClick={() => setServiceFilter('')}
                >
                  {`Service: ${serviceFilter} ×`}
                </button>
              )}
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
          </div>
        </>
      )}

      <div className="table-wrap">
        {alarms.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No active SLO alarms.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'observability',
                      reason: 'Alarms Clear → Live PromQL Explorer',
                    })
                  }
                >
                  Open Live PromQL Explorer →
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'runs',
                      reason: 'Alarms Clear → Recent Proof Runs',
                    })
                  }
                >
                  Inspect Proof Runs →
                </button>
              </div>
            )}
          </div>
        ) : visibleAlarms.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No alarms match the current filter.</div>
            <div className="empty-actions">
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  setStateFilter('all');
                  setSeverityFilter('all');
                  setServiceFilter('');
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
                const matchingIncident = incidents.find(
                  (inc) =>
                    inc.alert.service === alarm.service &&
                    (!alarm.failing_route ||
                      !inc.alert.failing_route ||
                      inc.alert.failing_route === alarm.failing_route)
                );
                const isAcking = Boolean(ackingIds[alarm.alarm_id]);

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
                      <div className="row-actions-inline">
                        {alarm.state === 'firing' ? (
                          <button
                            type="button"
                            className="btn-danger"
                            disabled={isAcking}
                            onClick={() => void handleAckClick(alarm.alarm_id)}
                          >
                            {isAcking ? 'Acknowledging...' : 'Acknowledge'}
                          </button>
                        ) : alarm.state === 'resolved' ? (
                          <Badge label="Resolved" tone="ok" />
                        ) : (
                          <span className="mono">
                            {`Acked by ${alarm.acknowledged_by ?? '-'}`}
                          </span>
                        )}
                        {navigator && (
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            onClick={() =>
                              navigator.navigate({
                                tab: 'observability',
                                service: alarm.service,
                                promqlQuery: buildServiceErrorRatePromql(alarm.service, '5m'),
                                unitHint: '%',
                                autoRun: true,
                                reason: `Alarm ${alarm.alarm_id} (${alarm.service}) → Live PromQL`,
                              })
                            }
                          >
                            PromQL →
                          </button>
                        )}
                        {matchingIncident && (
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            onClick={() => focusIncident(matchingIncident.incident_id)}
                          >
                            Repro ↓
                          </button>
                        )}
                      </div>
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
              <span className="eyebrow-tag">AUTO-REPRO 5XX REDUCTION PROOF (CLICK TO INSPECT)</span>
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

          <GraphContextStrip lineage={incidentsLineage} navigator={navigator} compact />

          <div className="svg-chart-wrap chart-interactive-host">
            <svg
              viewBox={`0 0 ${incSvgW} ${incSvgH}`}
              className="precision-svg"
              role="group"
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
                const isExpanded = Boolean(expandedIncidents[inc.incident_id]);

                return (
                  <g
                    key={inc.incident_id}
                    className="svg-interactive-group"
                    tabIndex={0}
                    role="button"
                    aria-label={`${inc.incident_id}: ${inc.before_5xx_count} to ${afterVal ?? '?'} 5xx`}
                    aria-pressed={isExpanded}
                    onMouseEnter={() => setHoveredIncidentId(inc.incident_id)}
                    onFocus={() => setHoveredIncidentId(inc.incident_id)}
                    onBlur={() =>
                      setHoveredIncidentId((prev) => (prev === inc.incident_id ? null : prev))
                    }
                    onClick={() => focusIncident(inc.incident_id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        focusIncident(inc.incident_id);
                      }
                    }}
                  >
                    <rect
                      x={2}
                      y={rowTop}
                      width={incSvgW - 4}
                      height={incRowH - 4}
                      rx={6}
                      className={
                        isExpanded
                          ? 'svg-hover-band svg-hover-band-selected'
                          : isHovered
                            ? 'svg-hover-band svg-hover-band-active'
                            : 'svg-hover-band'
                      }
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

            <div className="chart-tooltip-slot">
              {hoveredIncident ? (
                <div className="chart-tooltip-bar mono tabular">
                  <span className="chart-tooltip-title">{hoveredIncident.incident_id}</span>
                  <span>{hoveredIncident.alert.title}</span>
                  <span className="delta-ok">
                    {`5xx: ${hoveredIncident.before_5xx_count} → ${hoveredIncident.after_5xx_count ?? '?'}`}
                  </span>
                  <span className="muted-text">Click to expand repro ↓</span>
                </div>
              ) : (
                <div className="chart-tooltip-idle mono">
                  Hover or click any incident bar to inspect 5xx reduction details
                </div>
              )}
            </div>
          </div>
        </div>
      )}

      <div id="alarms-incidents-section" className="section-header">
        <h2 className="section-title">Incident Crash Reproductions</h2>
      </div>
      <div className="table-wrap">
        {incidents.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No recorded incidents.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'forks',
                      reason: 'Incidents → Inspect CoW Forks',
                    })
                  }
                >
                  Inspect CoW Forks →
                </button>
              </div>
            )}
          </div>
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
                const reproForkActive =
                  !activeForks ||
                  Boolean(
                    inc.repro_fork_id &&
                      activeForks.some((f) => f.fork_id === inc.repro_fork_id)
                  );

                return (
                  <Fragment key={inc.incident_id}>
                    <tr id={`incident-row-${inc.incident_id}`} className={isExpanded ? 'row-highlighted' : ''}>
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
                            {navigator && (
                              <div className="journey-action-bar" style={{ marginTop: '0.6rem' }}>
                                <span className="journey-action-label">Continue Resolution</span>
                                <div className="journey-action-buttons">
                                  {inc.repro_fork_id && reproForkActive && (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.navigate({
                                          tab: 'forks',
                                          focusForkId: inc.repro_fork_id!,
                                          reason: `Incident ${inc.incident_id} → Repro Fork ${inc.repro_fork_id}`,
                                        })
                                      }
                                    >
                                      {`Inspect Repro Fork (${inc.repro_fork_id}) →`}
                                    </button>
                                  )}
                                  {inc.repro_fork_id && !reproForkActive && (
                                    <Badge
                                      label={`Repro Fork Reclaimed (${inc.repro_fork_id})`}
                                      tone="neutral"
                                    />
                                  )}
                                  {inc.receipt_id && (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.openReceipt(
                                          inc.receipt_id!,
                                          `Incident ${inc.incident_id}`
                                        )
                                      }
                                    >
                                      Inspect DSSE Receipt
                                    </button>
                                  )}
                                  {inc.proven_fix_commit && (
                                    <button
                                      type="button"
                                      className="btn-accent"
                                      onClick={() =>
                                        navigator.navigate({
                                          tab: 'runs',
                                          searchQuery: inc.proven_fix_commit!.slice(0, 8),
                                          reason: `Incident ${inc.incident_id} → Fix Commit ${inc.proven_fix_commit!.slice(0, 8)}`,
                                        })
                                      }
                                    >
                                      View Fix Proof Run →
                                    </button>
                                  )}
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.navigate({
                                        tab: 'observability',
                                        service: inc.alert.service,
                                        promqlQuery: buildServiceErrorRatePromql(
                                          inc.alert.service,
                                          '5m'
                                        ),
                                        unitHint: '%',
                                        autoRun: true,
                                        reason: `Incident ${inc.incident_id} → ${inc.alert.service} PromQL`,
                                      })
                                    }
                                  >
                                    Query Service in PromQL →
                                  </button>
                                  {inc.pr_body_markdown && (
                                    <button
                                      type="button"
                                      className="btn-ghost-sm"
                                      onClick={() =>
                                        navigator.copyText(
                                          inc.pr_body_markdown!,
                                          `Auto-Fix PR Body (${inc.incident_id})`
                                        )
                                      }
                                    >
                                      Copy PR Markdown
                                    </button>
                                  )}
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
