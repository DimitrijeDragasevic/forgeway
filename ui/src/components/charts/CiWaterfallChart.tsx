import { Badge, formatDurationMs } from '../../formatters';
import type { CiStepReport } from '../../types';

interface CiWaterfallChartProps {
  steps: CiStepReport[];
}

export function CiWaterfallChart({ steps }: CiWaterfallChartProps) {
  const totalDuration = steps.reduce((acc, s) => acc + Math.max(0, s.duration_ms), 0);
  const safeTotal = Math.max(1, totalDuration);
  const passedCount = steps.filter((s) => s.status.toLowerCase() === 'passed').length;
  const failedCount = steps.filter((s) => s.status.toLowerCase() === 'failed').length;

  let cumulative = 0;
  const timeline = steps.map((step) => {
    const startPct = (cumulative / safeTotal) * 100;
    const widthPct = Math.max(2, (Math.max(0, step.duration_ms) / safeTotal) * 100);
    cumulative += Math.max(0, step.duration_ms);
    return { step, startPct, widthPct: Math.min(100 - startPct, widthPct) };
  });

  return (
    <div className="panel-card" data-testid="ci-waterfall-chart">
      <div className="panel-card-header">
        <div>
          <h3 className="panel-card-title">CI Pipeline Verification Waterfall</h3>
          <p className="panel-card-subtitle">
            Sequential step execution timings, exit status, and proof diagnostics
          </p>
        </div>
        <div className="meta-pills">
          <Badge label={`${passedCount}/${steps.length} passed`} tone={failedCount > 0 ? 'err' : 'ok'} />
          <Badge label={`Total ${formatDurationMs(totalDuration)}`} tone="neutral" />
        </div>
      </div>

      {steps.length === 0 ? (
        <div className="empty">No CI pipeline steps recorded for this profile.</div>
      ) : (
        <div className="waterfall-list" role="list" aria-label="CI Pipeline Steps">
          {timeline.map(({ step, startPct, widthPct }, index) => {
            const norm = step.status.toLowerCase();
            const tone = norm === 'passed' ? 'ok' : norm === 'failed' ? 'err' : 'neutral';
            const fillClass =
              norm === 'passed'
                ? 'waterfall-fill-ok'
                : norm === 'failed'
                  ? 'waterfall-fill-err'
                  : 'waterfall-fill-skip';

            return (
              <div key={`${step.name}-${index}`} className="waterfall-row" role="listitem">
                <div className="waterfall-meta">
                  <div className="waterfall-name-line">
                    <span className="waterfall-index mono tabular">
                      {String(index + 1).padStart(2, '0')}
                    </span>
                    <span className="waterfall-name">{step.name}</span>
                    <Badge label={step.status.toUpperCase()} tone={tone} />
                  </div>
                  {step.detail && <div className="waterfall-detail">{step.detail}</div>}
                </div>

                <div className="waterfall-track-col">
                  <div className="waterfall-track" aria-hidden="true">
                    <div
                      className={`waterfall-bar ${fillClass}`}
                      style={{
                        left: `${startPct.toFixed(1)}%`,
                        width: `${widthPct.toFixed(1)}%`,
                      }}
                    />
                  </div>
                </div>

                <div className="waterfall-duration mono tabular">
                  {formatDurationMs(step.duration_ms)}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
