import { useEffect, useState, type ReactNode } from 'react';

export type ConsoleDepthLevel = 1 | 2 | 3;

export interface HoloDepthPodProps {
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
 * Apple Inspector Disclosure Card.
 * Keeps the primary L1 workspace focused and scannable while offering instant
 * manual disclosure or programmatic expansion via the Telemetry Depth Dial / deep links.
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
          <span className={`holo-layer-chip holo-layer-${layer.toLowerCase()} mono`}>
            {layer}
          </span>
          <div className="holo-depth-trigger-copy">
            <span className="holo-depth-title">{title}</span>
            <span className="holo-depth-summary">{summary}</span>
          </div>
        </div>
        <div className="holo-depth-trigger-right">
          {metricBadge && (
            <span className={`holo-depth-badge holo-depth-badge-${metricTone} mono tabular`}>
              {metricBadge}
            </span>
          )}
          <span className="holo-depth-action">
            <span className="holo-depth-action-label">
              {isExpanded ? 'Collapse' : 'Expand'}
            </span>
            <svg
              viewBox="0 0 16 16"
              width="14"
              height="14"
              className={`holo-depth-chevron ${isExpanded ? 'holo-depth-chevron-open' : ''}`}
              aria-hidden="true"
            >
              <path
                d="M6 3.75 10.25 8 6 12.25"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.65"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </span>
        </div>
      </button>

      <div className="holo-depth-body">
        <div className="holo-depth-body-inner">{children}</div>
      </div>
    </div>
  );
}
