import { Badge, formatDurationMs } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { CiStepReport } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface CiWaterfallChartProps {
  steps: CiStepReport[];
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
  onSelectStage?: (stageName: string) => void;
  onOptimizePipeline?: () => void;
}

export type GateStageCategory =
  | 'CoW Clone'
  | 'SQL Lock Lint'
  | 'L7 Tri-Fork Replay'
  | 'Schema / Invariant'
  | 'Build / Test';

export function inferGateCategory(name: string, detail?: string | null): GateStageCategory {
  const hay = `${name} ${detail ?? ''}`.toLowerCase();
  if (/\b(replay|tri-fork|trifork|l7|traffic|http|browser)\b/.test(hay)) {
    return 'L7 Tri-Fork Replay';
  }
  if (/\b(sql|lock|migration|ddl|postgres|query)\b/.test(hay)) {
    return 'SQL Lock Lint';
  }
  if (/\b(cow|fork|clone|apfs|btrfs|zfs|reflink|snapshot)\b/.test(hay)) {
    return 'CoW Clone';
  }
  if (/\b(schema|invariant|dsse|attest|attestation|receipt|council|contract|security|lint)\b/.test(hay)) {
    return 'Schema / Invariant';
  }
  return 'Build / Test';
}

export function CiWaterfallChart({
  steps,
  lineage,
  navigator,
  onSelectStage,
  onOptimizePipeline,
}: CiWaterfallChartProps) {
  const totalDuration = steps.reduce((acc, s) => acc + Math.max(0, s.duration_ms), 0);
  const safeTotal = Math.max(1, totalDuration);
  const passedCount = steps.filter((s) => s.status.toLowerCase() === 'passed').length;
  const failedCount = steps.filter((s) => s.status.toLowerCase() === 'failed').length;

  let bottleneckIdx = -1;
  if (steps.length >= 2 && totalDuration > 0) {
    let bestDur = -1;
    steps.forEach((s, idx) => {
      if (s.duration_ms > bestDur) {
        bestDur = s.duration_ms;
        bottleneckIdx = idx;
      }
    });
  }

  let cumulative = 0;
  const timeline = steps.map((step, index) => {
    const dur = Math.max(0, step.duration_ms);
    const startMs = cumulative;
    const endMs = cumulative + dur;
    const startPct = (startMs / safeTotal) * 100;
    const sharePct = totalDuration > 0 ? (dur / safeTotal) * 100 : 0;
    const widthPct = Math.max(2, sharePct);
    cumulative = endMs;
    return {
      step,
      startMs,
      endMs,
      sharePct,
      startPct,
      widthPct: Math.min(100 - startPct, widthPct),
      category: inferGateCategory(step.name, step.detail),
      isBottleneck: index === bottleneckIdx,
    };
  });

  return (
    <div className="panel-card" data-testid="ci-waterfall-chart">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">CRITICAL-PATH &amp; GATE ANALYZER</span>
          <h3 className="panel-card-title">Pipeline Critical-Path &amp; Gate Breakdown</h3>
          <p className="panel-card-subtitle">
            Cumulative execution window, bottleneck share, gate classification, and 1-click fork replay
          </p>
        </div>
        <div className="meta-pills">
          <Badge
            label={`${passedCount}/${steps.length} passed`}
            tone={failedCount > 0 ? 'err' : 'ok'}
          />
          <Badge label={`Total ${formatDurationMs(totalDuration)}`} tone="neutral" />
          {onOptimizePipeline && (
            <button
              type="button"
              className="btn-ghost-sm"
              data-testid="open-ci-optimizer-btn"
              onClick={onOptimizePipeline}
            >
              ⚡ Optimize Pipeline
            </button>
          )}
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
          {timeline.map(
            (
              { step, startMs, endMs, sharePct, startPct, widthPct, category, isBottleneck },
              index
            ) => {
              const norm = step.status.toLowerCase();
              const tone = norm === 'passed' ? 'ok' : norm === 'failed' ? 'err' : 'neutral';
              const fillClass =
                norm === 'passed'
                  ? isBottleneck
                    ? 'waterfall-fill-bottleneck'
                    : 'waterfall-fill-ok'
                  : norm === 'failed'
                    ? 'waterfall-fill-err'
                    : 'waterfall-fill-skip';

              return (
                <div
                  key={`${step.name}-${index}`}
                  className={`waterfall-row ${isBottleneck ? 'waterfall-row-bottleneck' : ''}`}
                  role="listitem"
                >
                  <div className="waterfall-meta">
                    <div className="waterfall-name-line">
                      <span className="waterfall-index mono tabular">
                        {String(index + 1).padStart(2, '0')}
                      </span>
                      <span className="waterfall-name">{step.name}</span>
                      <Badge label={step.status.toUpperCase()} tone={tone} />
                      <Badge label={category} tone="info" />
                      {isBottleneck && (
                        <Badge
                          label={`Bottleneck · ${sharePct.toFixed(0)}%`}
                          tone="warn"
                        />
                      )}
                    </div>
                    <div className="waterfall-detail">
                      <span className="mono tabular">
                        {`${formatDurationMs(startMs)} → ${formatDurationMs(endMs)} (${sharePct.toFixed(1)}%)`}
                      </span>
                      {step.detail && <span>{` · ${step.detail}`}</span>}
                      {norm === 'failed' && navigator && (
                        <span className="row-actions-inline" style={{ marginLeft: '0.5rem' }}>
                          <button
                            type="button"
                            className="copy-micro-btn"
                            onClick={() =>
                              navigator.copyText(
                                `${step.name}: ${step.detail ?? 'failed'}`,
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

                  <div className="waterfall-right-actions">
                    <span className="waterfall-duration mono tabular">
                      {formatDurationMs(step.duration_ms)}
                    </span>
                    <button
                      type="button"
                      className="btn-ghost-sm mono waterfall-code-btn"
                      aria-label={`Code & Replay for ${step.name}`}
                      onClick={() => onSelectStage?.(step.name)}
                    >
                      Code &amp; Replay
                    </button>
                  </div>
                </div>
              );
            }
          )}
        </div>
      )}
    </div>
  );
}
