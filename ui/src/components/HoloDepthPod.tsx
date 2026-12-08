import { useEffect, useState, type ReactNode } from 'react';

export type ConsoleDepthLevel = 1 | 2 | 3;

interface HoloDepthPodProps {
  id?: string;
  layer: 'L2' | 'L3';
  title: string;
  summary: string;
  metricBadge?: string;
  metricTone?: 'cyan' | 'gold' | 'emerald' | 'crimson';
  depthLevel: ConsoleDepthLevel;
  forceOpen?: boolean;
  testId?: string;
  children: ReactNode;
}

/**
 * Year-4033 Progressive Disclosure Pod.
 * Keeps the default L1 Bridge view concise and scannable while allowing instant
 * manual expansion or programmatic expansion via the HUD Depth Dial / deep links.
 */
export function HoloDepthPod({
  id,
  layer,
  title,
  summary,
  metricBadge,
  metricTone = 'cyan',
  depthLevel,
  forceOpen = false,
  testId,
  children,
}: HoloDepthPodProps) {
  const requiredDepth = layer === 'L2' ? 2 : 3;
  const [manualOverride, setManualOverride] = useState<boolean | null>(null);

  useEffect(() => {
    setManualOverride(null);
  }, [depthLevel]);

  useEffect(() => {
    if (forceOpen) {
      setManualOverride(true);
    }
  }, [forceOpen]);

  const isExpanded = manualOverride !== null ? manualOverride : depthLevel >= requiredDepth;

  return (
    <div
      id={id}
      className={`holo-depth-pod ${isExpanded ? 'holo-depth-pod-open' : 'holo-depth-pod-collapsed'}`}
      data-testid={testId}
      data-depth-layer={layer}
      data-expanded={isExpanded ? 'true' : 'false'}
    >
      <button
        type="button"
        className="holo-depth-trigger"
        aria-expanded={isExpanded}
        onClick={() => setManualOverride(!isExpanded)}
      >
        <div className="holo-depth-trigger-left">
          <span className={`holo-layer-chip holo-layer-${layer.toLowerCase()} mono`}>{layer}</span>
          <div className="holo-depth-trigger-copy">
            <span className="holo-depth-title">{title}</span>
            <span className="holo-depth-summary mono">{summary}</span>
          </div>
        </div>
        <div className="holo-depth-trigger-right">
          {metricBadge && (
            <span className={`holo-depth-badge holo-depth-badge-${metricTone} mono`}>
              {metricBadge}
            </span>
          )}
          <span className="holo-depth-action mono">
            {isExpanded ? 'CONDENSE ▴' : 'DIVE DEEPER ↘'}
          </span>
        </div>
      </button>

      <div className="holo-depth-body">
        <div className="holo-depth-body-inner">{children}</div>
      </div>
    </div>
  );
}
