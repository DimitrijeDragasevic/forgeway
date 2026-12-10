import { Badge, formatDurationMs } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { CiStepReport } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface CiWaterfallChartProps {
  steps: CiStepReport[];
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
}

export function CiWaterfallChart({ steps, lineage, navigator }: CiWaterfallChartProps) {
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

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}

      {steps.length === 0 ? (
        <div className="empty-with-actions">
          <div className="empty">No CI pipeline steps recorded for this profile.</div>
          {navigator && (
            <div className="empty-actions">
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'runs',
                    reason: 'CI Waterfall → Inspect Proof Runs',
                  })
                }
              >
                Inspect Proof Runs →
              </button>
            </div>
          )}
        </div>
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
                  {step.detail && (
                    <div className="waterfall-detail">
                      <span>{step.detail}</span>
                      {norm === 'failed' && navigator && (
                        <span className="row-actions-inline" style={{ marginLeft: '0.5rem' }}>
                          <button
                            type="button"
                            className="copy-micro-btn"
                            onClick={() =>
                              navigator.copyText(
                                `${step.name}: ${step.detail}`,
                                `CI Failure (${step.name})`
                              )
                            }
                          >
                            Copy Error
                          </button>
                          <button
                            type="button"
                            className="copy-micro-btn"
                            onClick={() =>
                              navigator.navigate({
                                tab: 'runs',
                                statusFilter: 'regression',
                                reason: `Failed CI Step (${step.name}) → Proof Runs`,
                              })
                            }
                          >
                            Proof Runs →
                          </button>
                        </span>
                      )}
                    </div>
                  )}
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
