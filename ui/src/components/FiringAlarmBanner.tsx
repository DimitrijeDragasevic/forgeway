import type { ActiveAlarm } from '../types';

interface FiringAlarmBannerProps {
  alarms: ActiveAlarm[];
  audibleEnabled: boolean;
  onToggleAudible: () => void;
  onAcknowledge: (alarmId: string) => void;
}

export function FiringAlarmBanner({
  alarms,
  audibleEnabled,
  onToggleAudible,
  onAcknowledge,
}: FiringAlarmBannerProps) {
  const firing = alarms.filter((a) => a.state === 'firing');
  if (firing.length === 0) {
    return null;
  }

  return (
    <div id="active-alarm-banner" className="alarm-banner" role="alert">
      {firing.map((alarm) => {
        const errPct = `${(alarm.error_rate * 100).toFixed(2)}%`;
        const p99 = `${alarm.p99_ms.toFixed(1)}ms`;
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
                onClick={() => onAcknowledge(alarm.alarm_id)}
              >
                Acknowledge
              </button>
            </div>
          </div>
        );
      })}
    </div>
  );
}
