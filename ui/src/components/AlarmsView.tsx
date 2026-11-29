import { Badge, formatAlertSource, formatReproStatus, riskTone } from '../formatters';
import type { ActiveAlarm, IncidentReport } from '../types';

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

      <div className="table-wrap">
        {alarms.length === 0 ? (
          <div className="empty">No active SLO alarms.</div>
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
              {alarms.map((alarm) => {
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
                    <td className="mono">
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
                return (
                  <tr key={inc.incident_id}>
                    <td className="mono">{inc.incident_id}</td>
                    <td>
                      <Badge label={formatAlertSource(inc.alert.source)} />
                    </td>
                    <td>
                      <div>{inc.alert.title}</div>
                      <div className="mono">{inc.alert.service}</div>
                    </td>
                    <td className="mono">{inc.selected_snapshot_id ?? '-'}</td>
                    <td className="mono">{`${inc.before_5xx_count} -> ${afterCount}`}</td>
                    <td>
                      <Badge label={statusLabel} tone={tone} />
                    </td>
                    <td className="mono">
                      {inc.proven_fix_commit ?? inc.repro_fork_id ?? '-'}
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
