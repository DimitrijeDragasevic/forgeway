import { formatDeltaPct } from '../formatters';
import { extractPrNumberFromForkId, sortProfilesNewestFirst } from '../navigation';
import type { ConsoleExtendedSnapshot, ConsoleTabId } from '../types';

export interface PipelineOverviewStripProps {
  data: ConsoleExtendedSnapshot;
  activeTab: ConsoleTabId;
  onSelectTab: (tab: ConsoleTabId) => void;
}

/**
 * Condensed 3-segment horizontal Apple glass ribbon summarizing Makefast's
 * concrete developer workflow:
 * 1 · Fork (Environments & DBs) → 2 · Replay (PR Traffic Tests) → 3 · Measure (PR vs. Base Diff)
 */
export function PipelineOverviewStrip({
  data,
  activeTab,
  onSelectTab,
}: PipelineOverviewStripProps) {
  const forks = data.snapshot.active_forks;
  const forksCount = forks.length;
  const dbForksCount = forks.filter((f) => f.db_port !== null).length;
  const runs = data.snapshot.recent_runs;
  const runsCount = runs.length;
  const passCount = runs.filter((r) => r.decision.checks_passed).length;

  const prNums = [
    ...new Set(
      [
        ...runs.map((r) => (r.pr_number ? `#${r.pr_number}` : null)),
        ...forks.map((f) => {
          const n = extractPrNumberFromForkId(f.fork_id);
          return n ? `#${n}` : null;
        }),
      ].filter(Boolean)
    ),
  ];

  const envLabel = data.aws_live?.region
    ? `AWS ${data.aws_live.region}`
    : data.aws_emulator?.running
      ? `AWS Emulator :4566`
      : `${(data.snapshot.cloud ?? 'local').toUpperCase()} env`;

  const sortedProfiles = sortProfilesNewestFirst(data.feature_profiles);
  const profilesCount = sortedProfiles.length;
  const latestProfile = sortedProfiles[0] ?? null;
  const latestDeltaSummary = latestProfile
    ? ` • ${latestProfile.candidate_ref} P99 ${formatDeltaPct(latestProfile.delta.p99_delta_pct)}`
    : ' • compare PR vs. main';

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
          <span className="pipeline-strip-role">Environments &amp; DB Clones</span>
        </div>
        <span className="pipeline-strip-meta mono tabular">
          {`${forksCount} CoW forks • ${dbForksCount} Postgres DBs • ${envLabel}`}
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
          <span className="pipeline-strip-role">PR Traffic Tests</span>
        </div>
        <span className="pipeline-strip-meta mono tabular">
          {prNums.length > 0
            ? `PR ${prNums.slice(0, 3).join(', ')} • ${passCount}/${runsCount} passed (HTTP 599)`
            : `${runsCount} PR runs • ${passCount} passed in sealed env`}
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
          <span className="pipeline-strip-role">PR vs. Base Empirical Diff</span>
        </div>
        <span className="pipeline-strip-meta mono tabular">
          {`${profilesCount} PR benchmarks${latestDeltaSummary}`}
        </span>
      </button>
    </div>
  );
}
