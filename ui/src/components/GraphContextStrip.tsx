import type { ConsoleNavigator } from '../navigation';
import type { GraphLineageContext } from '../prLineage';

interface GraphContextStripProps {
  lineage: GraphLineageContext;
  navigator?: ConsoleNavigator;
  compact?: boolean;
}

/**
 * Universal 4-pillar developer context strip embedded inside every graph:
 * explicitly shows WHICH PR was tested, against WHICH ENVIRONMENT,
 * against WHICH FORK, and against WHAT DATABASE.
 */
export function GraphContextStrip({
  lineage,
  navigator,
  compact = false,
}: GraphContextStripProps) {
  const canOpenPr = Boolean(navigator && (lineage.runId || lineage.profileId));
  const canOpenFork = Boolean(navigator);

  return (
    <div
      className={`graph-context-strip ${compact ? 'graph-context-strip-compact' : ''}`}
      data-testid="graph-context-strip"
      aria-label="Graph PR, Environment, Fork, and Database Context"
    >
      <div className="graph-ctx-cell">
        <span className="graph-ctx-tag graph-ctx-tag-pr mono">PR</span>
        {canOpenPr ? (
          <button
            type="button"
            className="graph-ctx-link mono tabular"
            title={lineage.pr}
            onClick={() => {
              if (!navigator) return;
              if (lineage.runId) {
                navigator.navigate({
                  tab: 'runs',
                  focusRunId: lineage.runId,
                  reason: `Graph PR Context → ${lineage.pr}`,
                });
              } else if (lineage.profileId) {
                navigator.navigate({
                  tab: 'profiles',
                  profileId: lineage.profileId,
                  reason: `Graph PR Context → ${lineage.pr}`,
                });
              }
            }}
          >
            {lineage.pr}
          </button>
        ) : (
          <span className="graph-ctx-val mono tabular" title={lineage.pr}>
            {lineage.pr}
          </span>
        )}
      </div>

      <div className="graph-ctx-cell">
        <span className="graph-ctx-tag graph-ctx-tag-env mono">ENV</span>
        <span className="graph-ctx-val mono tabular" title={lineage.environment}>
          {lineage.environment}
        </span>
      </div>

      <div className="graph-ctx-cell">
        <span className="graph-ctx-tag graph-ctx-tag-fork mono">FORK</span>
        {canOpenFork ? (
          <button
            type="button"
            className="graph-ctx-link mono tabular"
            title={lineage.fork}
            onClick={() =>
              navigator?.navigate({
                tab: 'forks',
                focusForkId: lineage.forkId ?? undefined,
                reason: `Graph Fork Context → ${lineage.fork}`,
              })
            }
          >
            {lineage.fork}
          </button>
        ) : (
          <span className="graph-ctx-val mono tabular" title={lineage.fork}>
            {lineage.fork}
          </span>
        )}
      </div>

      <div className="graph-ctx-cell">
        <span className="graph-ctx-tag graph-ctx-tag-db mono">DB</span>
        <span className="graph-ctx-val mono tabular" title={lineage.database}>
          {lineage.database}
        </span>
      </div>
    </div>
  );
}
