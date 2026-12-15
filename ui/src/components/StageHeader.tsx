export interface StageMetric {
  label: string;
  value: string;
  sub?: string;
  tone?: 'gold' | 'cyan' | 'crimson' | 'ok';
}

export interface StageHeaderProps {
  title: string;
  subtitle?: string;
  tag?: string;
  metrics?: StageMetric[];
  alertMode?: boolean;
  testId?: string;
}

export function StageHeader({
  title,
  subtitle,
  tag,
  metrics = [],
  alertMode = false,
  testId,
}: StageHeaderProps) {
  return (
    <div
      className={`apple-stage-header ${alertMode ? 'apple-stage-header-alert' : ''}`}
      data-testid={testId}
    >
      <div className="apple-stage-copy">
        {tag && (
          <span
            className={`apple-stage-eyebrow mono ${
              alertMode ? 'apple-stage-eyebrow-alert' : ''
            }`}
          >
            {tag}
          </span>
        )}
        <h2 className="apple-stage-title">{title}</h2>
        {subtitle && <p className="view-guidance">{subtitle}</p>}
      </div>

      {metrics.length > 0 && (
        <div className="apple-stage-stats">
          {metrics.map((m, idx) => (
            <div
              key={idx}
              className={`apple-stat-pill apple-stat-pill-${m.tone ?? 'cyan'}`}
            >
              <span className="apple-stat-label">{m.label}</span>
              <strong className="apple-stat-value mono tabular">{m.value}</strong>
              {m.sub && <span className="apple-stat-sub mono tabular">{m.sub}</span>}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
