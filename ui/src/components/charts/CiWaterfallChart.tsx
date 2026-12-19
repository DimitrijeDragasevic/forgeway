import { Badge, formatDurationMs } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { CiStepReport } from '../../types';

interface CiWaterfallChartProps {
  steps: CiStepReport[];
  navigator?: ConsoleNavigator;
  onSelectStage?: (stageName: string) => void;
}

export type GateStageCategory = 'Sandbox' | 'SQL' | 'Replay' | 'Check' | 'Build';

export function inferGateCategory(name: string, detail?: string | null): GateStageCategory {
  const hay = `${name} ${detail ?? ''}`.toLowerCase();
  if (/\b(replay|tri-fork|trifork|l7|traffic|http|browser)\b/.test(hay)) {
    return 'Replay';
  }
  if (/\b(sql|lock|migration|ddl|postgres|query)\b/.test(hay)) {
    return 'SQL';
  }
  if (/\b(cow|fork|clone|apfs|btrfs|zfs|reflink|snapshot)\b/.test(hay)) {
    return 'Sandbox';
  }
  if (/\b(schema|invariant|dsse|attest|receipt|council|contract|security|lint)\b/.test(hay)) {
    return 'Check';
  }
  return 'Build';
}

export function CiWaterfallChart({
  steps,
  navigator,
  onSelectStage,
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

  if (steps.length === 0) {
    return null;
  }

  return (
    <div className="panel-card" data-testid="ci-waterfall-chart">
      <div className="panel-card-header">
        <h3 className="panel-card-title">Steps</h3>
        <div className="meta-pills">
          <Badge
            label={`${passedCount}/${steps.length} passed`}
            tone={failedCount > 0 ? 'err' : 'ok'}
          />
          <Badge label={formatDurationMs(totalDuration)} tone="neutral" />
        </div>
      </div>

      <div className="waterfall-list" role="list" aria-label="Pipeline Steps">
        {timeline.map(
          (
            { step, sharePct, startPct, widthPct, category, isBottleneck },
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
                    <span className="waterfall-name">{step.name}</span>
                    <Badge label={step.status} tone={tone} />
                    <Badge label={category} tone="neutral" />
                    {isBottleneck && (
                      <Badge label={`Slowest · ${sharePct.toFixed(0)}%`} tone="warn" />
                    )}
                  </div>
                  {step.detail && (
                    <div className="waterfall-detail">
                      <span>{step.detail}</span>
                      {norm === 'failed' && navigator && (
                        <button
                          type="button"
                          className="copy-micro-btn"
                          style={{ marginLeft: '0.5rem' }}
                          onClick={() =>
                            navigator.copyText(`${step.name}: ${step.detail}`, step.name)
                          }
                        >
                          Copy
                        </button>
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

                <div className="waterfall-right-actions">
                  <span className="waterfall-duration mono tabular">
                    {formatDurationMs(step.duration_ms)}
                  </span>
                  {onSelectStage && (
                    <button
                      type="button"
                      className="btn-ghost-sm waterfall-code-btn"
                      aria-label={`Inspect ${step.name}`}
                      onClick={() => onSelectStage(step.name)}
                    >
                      Inspect
                    </button>
                  )}
                </div>
              </div>
            );
          }
        )}
      </div>
    </div>
  );
}
