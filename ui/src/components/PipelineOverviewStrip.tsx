import { formatDeltaPct } from '../formatters';
import { sortProfilesNewestFirst } from '../navigation';
import type { ConsoleExtendedSnapshot, ConsoleTabId } from '../types';

export interface PipelineOverviewStripProps {
  data: ConsoleExtendedSnapshot;
  activeTab: ConsoleTabId;
  onSelectTab: (tab: ConsoleTabId) => void;
}

/**
 * Condensed 3-segment horizontal Apple glass ribbon (44–52px height)
 * summarizing Makefast's live 1 · Fork → 2 · Replay → 3 · Measure workflow at a glance.
 */
export function PipelineOverviewStrip({
  data,
  activeTab,
  onSelectTab,
}: PipelineOverviewStripProps) {
  const forksCount = data.snapshot.active_forks.length;
  const runsCount = data.snapshot.recent_runs.length;
  const passCount = data.snapshot.recent_runs.filter((r) => r.decision.checks_passed).length;

  const sortedProfiles = sortProfilesNewestFirst(data.feature_profiles);
  const profilesCount = sortedProfiles.length;
  const latestProfile = sortedProfiles[0] ?? null;
  const latestDeltaSummary = latestProfile
    ? ` • P99 ${formatDeltaPct(latestProfile.delta.p99_delta_pct)}`
    : ' • awaiting capture';

  const isForkActive = activeTab === 'forks' || activeTab === 'aws';
  const isReplayActive = activeTab === 'runs' || activeTab === 'approvals';
  const isMeasureActive = activeTab === 'profiles';

  return (
    <div
      className="pipeline-overview-strip"
      data-testid="pipeline-overview-strip"
      aria-label="Empirical Workflow Summary"
    >
      <button
        type="button"
        className={`pipeline-strip-seg ${isForkActive ? 'pipeline-strip-seg-active' : ''}`}
        aria-current={isForkActive ? 'step' : undefined}
        onClick={() => onSelectTab('forks')}
      >
        <div className="pipeline-strip-top">
          <span className="pipeline-strip-step mono">1 · Fork</span>
          <span className="pipeline-strip-role">Clone State</span>
        </div>
        <span className="pipeline-strip-meta mono tabular">
          {`${forksCount} CoW twins • sub-second clone & HTTP 599 seal`}
        </span>
      </button>

      <span className="pipeline-strip-arrow" aria-hidden="true">
        ›
      </span>

      <button
        type="button"
        className={`pipeline-strip-seg ${isReplayActive ? 'pipeline-strip-seg-active' : ''}`}
        aria-current={isReplayActive ? 'step' : undefined}
        onClick={() => onSelectTab('runs')}
      >
        <div className="pipeline-strip-top">
          <span className="pipeline-strip-step mono">2 · Replay</span>
          <span className="pipeline-strip-role">Prove Deterministically</span>
        </div>
        <span className="pipeline-strip-meta mono tabular">
          {`${runsCount} Tri-Fork replays • ${passCount} verified`}
        </span>
      </button>

      <span className="pipeline-strip-arrow" aria-hidden="true">
        ›
      </span>

      <button
        type="button"
        className={`pipeline-strip-seg ${isMeasureActive ? 'pipeline-strip-seg-active' : ''}`}
        aria-current={isMeasureActive ? 'step' : undefined}
        onClick={() => onSelectTab('profiles')}
      >
        <div className="pipeline-strip-top">
          <span className="pipeline-strip-step mono">3 · Measure</span>
          <span className="pipeline-strip-role">Empirical Delta</span>
        </div>
        <span className="pipeline-strip-meta mono tabular">
          {`${profilesCount} A/B profiles${latestDeltaSummary}`}
        </span>
      </button>
    </div>
  );
}
