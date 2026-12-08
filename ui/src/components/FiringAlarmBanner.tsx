import { useState } from 'react';
import { buildServiceErrorRatePromql, type ConsoleNavigator } from '../navigation';
import type { ActiveAlarm } from '../types';

interface FiringAlarmBannerProps {
  alarms: ActiveAlarm[];
  audibleEnabled: boolean;
  onToggleAudible: () => void;
  onAcknowledge: (alarmId: string) => Promise<boolean | void> | void;
  navigator?: ConsoleNavigator;
}

export function FiringAlarmBanner({
  alarms,
  audibleEnabled,
  onToggleAudible,
  onAcknowledge,
  navigator,
}: FiringAlarmBannerProps) {
  const [ackingIds, setAckingIds] = useState<Record<string, boolean>>({});
  const firing = alarms.filter((a) => a.state === 'firing');
  if (firing.length === 0) {
    return null;
  }

  const handleAck = async (alarmId: string) => {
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

  return (
    <div id="active-alarm-banner" className="alarm-banner" role="alert">
      {firing.map((alarm) => {
        const errPct = `${(alarm.error_rate * 100).toFixed(2)}%`;
        const p99 = `${alarm.p99_ms.toFixed(1)}ms`;
        const isAcking = Boolean(ackingIds[alarm.alarm_id]);
        return (
          <div key={alarm.alarm_id} className="alarm-banner-row">
            <div>
              <span className="alarm-banner-title">
                {`[ALARM FIRING] ${alarm.service} (${alarm.alarm_id}): `}
              </span>
              <span>
                {`${alarm.title} — error_rate=${errPct}, p99=${p99}`}
              </span>
            </div>
            <div className="controls">
              {navigator && (
                <>
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    onClick={() =>
                      navigator.navigate({
                        tab: 'alarms',
                        stateFilter: 'firing',
                        serviceFilter: alarm.service,
                        focusSection: 'alarms',
                        reason: `Investigating firing alarm ${alarm.alarm_id} (${alarm.service})`,
                      })
                    }
                  >
                    Open Alarms →
                  </button>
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
                        reason: `PromQL triage for firing alarm ${alarm.alarm_id} (${alarm.service})`,
                      })
                    }
                  >
                    Query in PromQL →
                  </button>
                </>
              )}
              <button
                type="button"
                onClick={onToggleAudible}
                aria-pressed={audibleEnabled}
              >
                {audibleEnabled ? 'Audible Alert: ON' : 'Audible Alert: OFF'}
              </button>
              <button
                type="button"
                className="btn-danger"
                disabled={isAcking}
                onClick={() => void handleAck(alarm.alarm_id)}
              >
                {isAcking ? 'Acknowledging...' : 'Acknowledge'}
              </button>
            </div>
          </div>
        );
      })}
    </div>
  );
}
