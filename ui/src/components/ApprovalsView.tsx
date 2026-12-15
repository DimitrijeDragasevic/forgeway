import { Fragment, useEffect, useId, useMemo, useState } from 'react';
import {
  Badge,
  formatDeltaMs,
  gateActionTone,
  riskTone,
  verdictDisplay,
} from '../formatters';
import {
  extractPrNumberFromForkId,
  findMatchingForkForRun,
  findMatchingProfileForRun,
  scrollToElementId,
  type ApprovalPrefill,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildRunsGraphLineage } from '../prLineage';
import type {
  AwsLiveDeploymentOverview,
  ConsolePrApproval,
  ControlJob,
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
  SignedChangeLogEntry,
} from '../types';
import { GraphContextStrip } from './GraphContextStrip';

type ApprovalSubmitResult = { ok: boolean; error?: string } | boolean | void;

export interface ApprovalsViewProps {
  projectName?: string;
  changelog: SignedChangeLogEntry[];
  prApprovals?: ConsolePrApproval[];
  queuedJobs?: ControlJob[];
  recentRuns?: ProofRunSummary[];
  activeForks?: ForkHandle[];
  profiles?: FeatureComparisonProfile[];
  awsLive?: AwsLiveDeploymentOverview | null;
  actor?: string;
  onSubmitApproval: (params: {
    repo: string;
    prNumber: number;
    commitSha: string;
    approved: boolean;
  }) => Promise<ApprovalSubmitResult> | ApprovalSubmitResult;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'approvals' }> | null;
}

type CouncilFilter = 'all' | 'pass' | 'block';
type PrReviewFilter = 'all' | 'needs_review' | 'approved' | 'blocked';

export interface ProjectPrItem {
  prNumber: number;
  repo: string;
  commitSha: string;
  summary: string;
  reviewStatus: 'needs_review' | 'approved' | 'blocked';
  updatedAtUtc: string;
  fork: ForkHandle | null;
  run: ProofRunSummary | null;
  profile: FeatureComparisonProfile | null;
  changelogEntry: SignedChangeLogEntry | null;
  approval: ConsolePrApproval | null;
  job: ControlJob | null;
}

export function aggregateProjectPrs(params: {
  projectName?: string;
  recentRuns: ProofRunSummary[];
  activeForks: ForkHandle[];
  changelog: SignedChangeLogEntry[];
  prApprovals: ConsolePrApproval[];
  queuedJobs: ControlJob[];
  profiles: FeatureComparisonProfile[];
  activePrefill: ApprovalPrefill | null;
}): { defaultRepo: string; items: ProjectPrItem[] } {
  const {
    projectName,
    recentRuns,
    activeForks,
    changelog,
    prApprovals,
    queuedJobs,
    profiles,
    activePrefill,
  } = params;

  const defaultRepo =
    activePrefill?.repo?.trim() ||
    recentRuns.find((r) => r.repo.trim())?.repo.trim() ||
    prApprovals.find((a) => a.repo.trim())?.repo.trim() ||
    changelog.find((c) => c.repo.trim())?.repo.trim() ||
    queuedJobs.find((j) => j.repo.trim())?.repo.trim() ||
    projectName?.trim() ||
    'local-project';

  const prNumbers = new Set<number>();
  for (const r of recentRuns) {
    if (r.pr_number !== null && r.pr_number > 0) prNumbers.add(r.pr_number);
  }
  for (const f of activeForks) {
    const pr = extractPrNumberFromForkId(f.fork_id);
    if (pr !== null) prNumbers.add(pr);
  }
  for (const c of changelog) {
    if (c.pr_number !== null && c.pr_number > 0) prNumbers.add(c.pr_number);
  }
  for (const a of prApprovals) {
    if (a.pr_number > 0) prNumbers.add(a.pr_number);
  }
  for (const j of queuedJobs) {
    if (j.pr_number !== null && j.pr_number > 0) prNumbers.add(j.pr_number);
  }
  if (activePrefill && activePrefill.prNumber > 0) {
    prNumbers.add(activePrefill.prNumber);
  }

  const items: ProjectPrItem[] = [];

  for (const prNumber of prNumbers) {
    const runsForPr = recentRuns
      .filter((r) => r.pr_number === prNumber)
      .slice()
      .sort((a, b) => b.created_at_utc.localeCompare(a.created_at_utc));
    const latestRun = runsForPr[0] ?? null;

    const fork =
      activeForks.find((f) => extractPrNumberFromForkId(f.fork_id) === prNumber) ??
      (latestRun ? findMatchingForkForRun(activeForks, latestRun) : null);

    const changelogForPr = changelog
      .filter((c) => c.pr_number === prNumber)
      .slice()
      .sort((a, b) => b.created_at_utc.localeCompare(a.created_at_utc));
    const latestChangelog = changelogForPr[0] ?? null;

    const approvalsForPr = prApprovals
      .filter((a) => a.pr_number === prNumber)
      .slice()
      .sort((a, b) => b.recorded_at_utc.localeCompare(a.recorded_at_utc));
    let latestApproval: ConsolePrApproval | null = approvalsForPr[0] ?? null;

    // Synthesize human sign-off from console changelog entry when pr_approvals array is not explicitly populated
    if (
      !latestApproval &&
      latestChangelog &&
      latestChangelog.approval_source === 'console' &&
      latestChangelog.approved_by &&
      latestChangelog.approved_by !== 'none'
    ) {
      const isRejected =
        latestChangelog.gate_action === 'blocked_failed_checks' ||
        latestChangelog.gate_action === 'blocked_self_approval' ||
        /^rejected\b/i.test(latestChangelog.what_changed);
      latestApproval = {
        repo: latestChangelog.repo,
        pr_number: prNumber,
        commit_sha: latestChangelog.commit_sha,
        actor_handle: latestChangelog.approved_by,
        approved: !isRejected,
        source: latestChangelog.approval_source,
        recorded_at_utc: latestChangelog.created_at_utc,
      };
    }

    const jobsForPr = queuedJobs
      .filter((j) => j.pr_number === prNumber)
      .slice()
      .sort((a, b) => b.updated_at_utc.localeCompare(a.updated_at_utc));
    const latestJob = jobsForPr[0] ?? null;

    const prefillForPr = activePrefill?.prNumber === prNumber ? activePrefill : null;

    const repo =
      prefillForPr?.repo?.trim() ||
      latestRun?.repo ||
      latestApproval?.repo ||
      latestChangelog?.repo ||
      latestJob?.repo ||
      defaultRepo;

    const commitSha =
      prefillForPr?.commitSha?.trim() ||
      latestRun?.candidate_commit ||
      latestApproval?.commit_sha ||
      latestChangelog?.commit_sha ||
      latestJob?.commit_sha ||
      (fork ? `fork-${fork.fork_id}` : `pr-${prNumber}-head`);

    let profile: FeatureComparisonProfile | null = latestRun
      ? findMatchingProfileForRun(profiles, latestRun)
      : null;
    if (!profile && commitSha.length >= 6) {
      const shortSha = commitSha.slice(0, 7).toLowerCase();
      profile =
        profiles.find((p) => p.candidate_ref.toLowerCase().includes(shortSha)) ?? null;
    }
    if (!profile && profiles.length === 1 && prNumbers.size === 1) {
      profile = profiles[0];
    }

    const summary =
      (profile ? `${profile.app_name} · ${profile.feature_name}` : '') ||
      prefillForPr?.sourceLabel ||
      (latestRun ? `Run ${latestRun.run_id} · ${latestRun.decision.action}` : '') ||
      (latestJob ? `Job ${latestJob.job_id} (${latestJob.status})` : '') ||
      (fork ? `CoW twin ${fork.fork_id}` : `${repo} #${prNumber}`);

    const updatedAtUtc =
      [
        latestApproval?.recorded_at_utc,
        latestChangelog?.created_at_utc,
        latestRun?.created_at_utc,
        latestJob?.updated_at_utc,
        fork?.created_at_utc,
      ]
        .filter((ts): ts is string => Boolean(ts))
        .sort((a, b) => b.localeCompare(a))[0] ?? '';

    let reviewStatus: 'needs_review' | 'approved' | 'blocked' = 'needs_review';
    if (latestApproval) {
      reviewStatus = latestApproval.approved ? 'approved' : 'blocked';
    } else if (
      (latestRun &&
        (!latestRun.decision.checks_passed ||
          latestRun.decision.action.startsWith('blocked_'))) ||
      (latestChangelog &&
        (!latestChangelog.ai_council_passed ||
          latestChangelog.gate_action.startsWith('blocked_')))
    ) {
      reviewStatus = 'blocked';
    } else if (
      latestRun?.decision.distinct_approver_satisfied &&
      latestRun.decision.action === 'auto_merge_allowed'
    ) {
      reviewStatus = 'approved';
    }

    items.push({
      prNumber,
      repo,
      commitSha,
      summary,
      reviewStatus,
      updatedAtUtc,
      fork,
      run: latestRun,
      profile,
      changelogEntry: latestChangelog,
      approval: latestApproval,
      job: latestJob,
    });
  }

  items.sort((a, b) => b.prNumber - a.prNumber);
  return { defaultRepo, items };
}

export function ApprovalsView({
  projectName,
  changelog,
  prApprovals = [],
  queuedJobs = [],
  recentRuns = [],
  activeForks = [],
  profiles = [],
  awsLive,
  actor = 'console-operator',
  onSubmitApproval,
  navigator,
  intent,
}: ApprovalsViewProps) {
  const [selectedPrNumber, setSelectedPrNumber] = useState<number | null>(null);
  const [prFilter, setPrFilter] = useState<PrReviewFilter>('all');
  const [prSearch, setPrSearch] = useState('');
  const [customPrOpen, setCustomPrOpen] = useState(false);
  const [customPrNumber, setCustomPrNumber] = useState('');
  const [customCommitSha, setCustomCommitSha] = useState('');
  const [activePrefill, setActivePrefill] = useState<ApprovalPrefill | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [lastSubmitted, setLastSubmitted] = useState<{
    repo: string;
    prNumber: number;
    approved: boolean;
  } | null>(null);
  const [validationError, setValidationError] = useState<string | null>(null);
  const [councilFilter, setCouncilFilter] = useState<CouncilFilter>('all');
  const [changelogQuery, setChangelogQuery] = useState('');
  const [expandedEntries, setExpandedEntries] = useState<Record<string, boolean>>({});
  const councilClipId = `council-clip-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;

  useEffect(() => {
    if (!intent) return;
    if (intent.prefill) {
      setActivePrefill(intent.prefill);
      setSelectedPrNumber(intent.prefill.prNumber);
      setPrFilter('all');
      setPrSearch('');
      setValidationError(null);
      setSubmitError(null);
    }
    if (intent.councilFilter) {
      setCouncilFilter(intent.councilFilter);
    }
    if (intent.focusEntryId) {
      setExpandedEntries((prev) => ({ ...prev, [intent.focusEntryId!]: true }));
      scrollToElementId(`changelog-row-${intent.focusEntryId}`);
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator]);

  const { defaultRepo, items: projectPrs } = useMemo(
    () =>
      aggregateProjectPrs({
        projectName,
        recentRuns,
        activeForks,
        changelog,
        prApprovals,
        queuedJobs,
        profiles,
        activePrefill,
      }),
    [
      projectName,
      recentRuns,
      activeForks,
      changelog,
      prApprovals,
      queuedJobs,
      profiles,
      activePrefill,
    ]
  );

  const prCounts = useMemo(() => {
    const counts: Record<PrReviewFilter, number> = {
      all: projectPrs.length,
      needs_review: 0,
      approved: 0,
      blocked: 0,
    };
    for (const item of projectPrs) {
      counts[item.reviewStatus] += 1;
    }
    return counts;
  }, [projectPrs]);

  const visiblePrs = useMemo(() => {
    const q = prSearch.trim().toLowerCase();
    return projectPrs.filter((item) => {
      if (prFilter !== 'all' && item.reviewStatus !== prFilter) return false;
      if (!q) return true;
      return (
        String(item.prNumber).includes(q) ||
        `#${item.prNumber}`.includes(q) ||
        item.commitSha.toLowerCase().includes(q) ||
        item.summary.toLowerCase().includes(q) ||
        (item.fork?.fork_id.toLowerCase().includes(q) ?? false)
      );
    });
  }, [projectPrs, prFilter, prSearch]);

  const selectedPr = useMemo(() => {
    if (selectedPrNumber !== null) {
      const hit = projectPrs.find((p) => p.prNumber === selectedPrNumber);
      if (hit) return hit;
    }
    return visiblePrs[0] ?? projectPrs[0] ?? null;
  }, [projectPrs, visiblePrs, selectedPrNumber]);

  const boundProjectRepo =
    selectedPr?.repo ||
    recentRuns[0]?.repo ||
    prApprovals[0]?.repo ||
    changelog[0]?.repo ||
    queuedJobs[0]?.repo ||
    defaultRepo;

  const submitForPr = async (params: {
    repo: string;
    prNumberRaw: number;
    commitShaRaw: string;
    approved: boolean;
    fromCustomDrawer?: boolean;
  }) => {
    if (submitting) return;
    const cleanRepo = params.repo.trim() || boundProjectRepo;
    const cleanSha = params.commitShaRaw.trim();
    const cleanActor = actor.trim();
    const parsedPr = params.prNumberRaw;

    const missing: string[] = [];
    if (!Number.isFinite(parsedPr) || parsedPr <= 0) missing.push('PR Number (> 0)');
    if (!cleanSha) missing.push('Commit SHA');
    if (!cleanActor) missing.push('Operator handle');

    if (missing.length > 0) {
      setValidationError(`Required fields invalid or missing: ${missing.join(', ')}.`);
      return;
    }

    setValidationError(null);
    setSubmitError(null);
    setSubmitting(true);
    try {
      const result = await onSubmitApproval({
        repo: cleanRepo,
        prNumber: parsedPr,
        commitSha: cleanSha,
        approved: params.approved,
      });
      if (result === false) {
        setLastSubmitted(null);
        setSubmitError('Approval request failed. Check your Bearer token and server status.');
        return;
      }
      if (result && typeof result === 'object' && result.ok === false) {
        setLastSubmitted(null);
        setSubmitError(result.error || 'Approval request failed.');
        return;
      }
      setLastSubmitted({ repo: cleanRepo, prNumber: parsedPr, approved: params.approved });
      setSelectedPrNumber(parsedPr);
      if (params.fromCustomDrawer) {
        setCustomPrOpen(false);
        setCustomPrNumber('');
        setCustomCommitSha('');
      }
    } catch (err) {
      setLastSubmitted(null);
      setSubmitError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  };

  const councilPassed = changelog.filter((e) => e.ai_council_passed).length;
  const councilBlocked = changelog.length - councilPassed;
  const councilTotal = Math.max(1, changelog.length);
  const passPct = changelog.length > 0 ? (councilPassed / councilTotal) * 100 : 0;

  const visibleChangelog = useMemo(() => {
    const q = changelogQuery.trim().toLowerCase();
    return changelog.filter((entry) => {
      if (councilFilter === 'pass' && !entry.ai_council_passed) return false;
      if (councilFilter === 'block' && entry.ai_council_passed) return false;
      if (!q) return true;
      return (
        entry.entry_id.toLowerCase().includes(q) ||
        entry.repo.toLowerCase().includes(q) ||
        entry.what_changed.toLowerCase().includes(q) ||
        entry.why_changed.toLowerCase().includes(q) ||
        entry.approved_by.toLowerCase().includes(q) ||
        String(entry.pr_number ?? '').includes(q)
      );
    });
  }, [changelog, councilFilter, changelogQuery]);

  const governanceLineage = useMemo(
    () =>
      buildRunsGraphLineage(
        recentRuns,
        selectedPr?.run ?? recentRuns[0] ?? null,
        activeForks,
        profiles,
        awsLive
      ),
    [recentRuns, selectedPr, activeForks, profiles, awsLive]
  );

  return (
    <section aria-label="Approvals and Change Log" className="view-stack">
      {/* Compact Project-Bound View Header */}
      <div className="compact-view-bar">
        <div className="compact-view-title-group">
          <div className="compact-view-heading-stack">
            <h2 className="compact-view-title">Approvals</h2>
            <p className="view-guidance">
              Select a PR to review its checks and CoW evidence, then sign off or reject before merge.
            </p>
          </div>
          <Badge label={boundProjectRepo} tone="info" />
          <Badge label={`${projectPrs.length} PRs`} tone="neutral" />
          {prCounts.needs_review > 0 && (
            <Badge label={`${prCounts.needs_review} awaiting review`} tone="warn" />
          )}
          <Badge label={`${changelog.length} signed ledger`} tone="ok" />
        </div>

        <div className="meta-pills">
          <span className="muted-text mono">{`Reviewer: ${actor || 'unset'}`}</span>
          <button
            type="button"
            className={`btn-ghost-sm mono ${customPrOpen ? 'filter-pill-active' : ''}`}
            data-testid="toggle-custom-pr-btn"
            aria-expanded={customPrOpen}
            onClick={() => {
              setCustomPrOpen((prev) => !prev);
              setValidationError(null);
              setSubmitError(null);
            }}
          >
            {customPrOpen ? 'Close Unlisted PR' : '+ Sign Off Unlisted PR #'}
          </button>
        </div>
      </div>

      {/* Optional Project-Bound Unlisted PR Drawer (No org/repo input — auto-bound to project) */}
      {customPrOpen && (
        <div className="panel-card custom-pr-drawer" data-testid="custom-pr-drawer">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">{`BOUND TO PROJECT • ${boundProjectRepo}`}</span>
              <h3 className="panel-card-title">Sign Off Unlisted Project PR</h3>
            </div>
            <Badge label={boundProjectRepo} tone="info" />
          </div>

          <div className="form-grid">
            <label className="field-label">
              PR Number
              <input
                type="number"
                min={1}
                aria-label="PR Number"
                placeholder="e.g. 144"
                value={customPrNumber}
                onChange={(e) => {
                  setCustomPrNumber(e.target.value);
                  if (validationError) setValidationError(null);
                  if (submitError) setSubmitError(null);
                }}
              />
            </label>
            <label className="field-label">
              Commit SHA
              <input
                type="text"
                aria-label="Commit SHA"
                placeholder="commit sha"
                value={customCommitSha}
                onChange={(e) => {
                  setCustomCommitSha(e.target.value);
                  if (validationError) setValidationError(null);
                  if (submitError) setSubmitError(null);
                }}
              />
            </label>
          </div>

          <div className="controls">
            <button
              type="button"
              className="btn-ok"
              data-testid="approve-custom-pr-btn"
              disabled={submitting}
              onClick={() =>
                void submitForPr({
                  repo: boundProjectRepo,
                  prNumberRaw: Number.parseInt(customPrNumber.trim(), 10),
                  commitShaRaw: customCommitSha,
                  approved: true,
                  fromCustomDrawer: true,
                })
              }
            >
              {submitting
                ? 'Submitting...'
                : customPrNumber.trim()
                  ? `Approve PR #${customPrNumber.trim()}`
                  : 'Approve Unlisted PR'}
            </button>
            <button
              type="button"
              className="btn-danger"
              data-testid="reject-custom-pr-btn"
              disabled={submitting}
              onClick={() =>
                void submitForPr({
                  repo: boundProjectRepo,
                  prNumberRaw: Number.parseInt(customPrNumber.trim(), 10),
                  commitShaRaw: customCommitSha,
                  approved: false,
                  fromCustomDrawer: true,
                })
              }
            >
              {submitting
                ? 'Submitting...'
                : customPrNumber.trim()
                  ? `Reject PR #${customPrNumber.trim()}`
                  : 'Reject Unlisted PR'}
            </button>
          </div>
        </div>
      )}

      {validationError && (
        <div
          className="validation-error mono"
          aria-live="polite"
          data-testid="approval-validation-error"
        >
          {validationError}
        </div>
      )}

      {submitError && (
        <div
          className="validation-error mono"
          role="alert"
          data-testid="approval-submit-error"
        >
          {`Approval submission failed: ${submitError}`}
        </div>
      )}

      {lastSubmitted && !submitError && (
        <div className="journey-action-bar" data-testid="approval-next-steps">
          <span className="journey-action-label">
            {`Submitted ${lastSubmitted.approved ? 'Approval' : 'Rejection'} for ${lastSubmitted.repo}#${lastSubmitted.prNumber}`}
          </span>
          <div className="journey-action-buttons">
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => scrollToElementId('approvals-changelog-section')}
            >
              Inspect in Change Log ↓
            </button>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'runs',
                    prNumber: lastSubmitted.prNumber,
                    repo: lastSubmitted.repo,
                    reason: `Approvals → Proof Runs for ${lastSubmitted.repo}#${lastSubmitted.prNumber}`,
                  })
                }
              >
                View Proof Runs →
              </button>
            )}
          </div>
        </div>
      )}

      {/* 2-Column Project Pull Requests Workbench */}
      <div className="pr-approvals-workbench">
        {/* Left Column: Discovered Project Pull Requests */}
        <div className="panel-card pr-list-pane" data-testid="project-pr-list">
          <div className="pr-list-toolbar">
            <div className="filter-pills" role="group" aria-label="Filter project pull requests">
              {(
                [
                  { id: 'all', label: 'All' },
                  { id: 'needs_review', label: 'Needs Review' },
                  { id: 'approved', label: 'Approved' },
                  { id: 'blocked', label: 'Blocked' },
                ] as const
              ).map((pill) => (
                <button
                  key={pill.id}
                  type="button"
                  className={`filter-pill ${prFilter === pill.id ? 'filter-pill-active' : ''}`}
                  aria-pressed={prFilter === pill.id}
                  onClick={() => setPrFilter(pill.id)}
                >
                  <span>{pill.label}</span>
                  <span className="pill-count mono tabular">{prCounts[pill.id]}</span>
                </button>
              ))}
            </div>

            <input
              type="search"
              className="explorer-search"
              aria-label="Filter project PRs"
              placeholder="Filter PR # or commit…"
              value={prSearch}
              onChange={(e) => setPrSearch(e.target.value)}
            />
          </div>

          {projectPrs.length === 0 ? (
            <div className="empty-with-actions">
              <div className="empty">
                No pull requests discovered yet from forks, proof runs, or ledger.
              </div>
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => setCustomPrOpen(true)}
              >
                + Sign Off Unlisted PR #
              </button>
            </div>
          ) : visiblePrs.length === 0 ? (
            <div className="empty-with-actions">
              <div className="empty">No project PRs match the active filter.</div>
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  setPrFilter('all');
                  setPrSearch('');
                }}
              >
                Reset PR Filter
              </button>
            </div>
          ) : (
            <div className="pr-cards-stack" role="list" aria-label="Project Pull Requests">
              {visiblePrs.map((item) => {
                const isSelected = selectedPr?.prNumber === item.prNumber;
                const statusBadge =
                  item.reviewStatus === 'approved'
                    ? { label: 'Approved', tone: 'ok' as const }
                    : item.reviewStatus === 'blocked'
                      ? { label: 'Blocked', tone: 'err' as const }
                      : { label: 'Needs Review', tone: 'warn' as const };

                return (
                  <button
                    key={item.prNumber}
                    type="button"
                    role="listitem"
                    aria-pressed={isSelected}
                    data-testid={`project-pr-card-${item.prNumber}`}
                    className={`pr-explorer-card ${isSelected ? 'pr-explorer-card-selected' : ''}`}
                    onClick={() => {
                      setSelectedPrNumber(item.prNumber);
                      setValidationError(null);
                      setSubmitError(null);
                    }}
                  >
                    <div className="pr-explorer-card-top">
                      <div className="meta-pills">
                        <span className="mono strong">{`PR #${item.prNumber}`}</span>
                        <code className="mono muted-text">{item.commitSha.slice(0, 10)}</code>
                      </div>
                      <Badge label={statusBadge.label} tone={statusBadge.tone} />
                    </div>
                    <div className="pr-explorer-card-summary">{item.summary}</div>
                    <div className="pr-explorer-card-foot mono tabular">
                      {item.fork ? (
                        <span>
                          {`${item.fork.fork_id}${item.fork.db_port ? ` · :${item.fork.db_port}` : ''}`}
                        </span>
                      ) : (
                        <span className="muted-text">{item.repo}</span>
                      )}
                      {item.run && (
                        <span>
                          {item.run.decision.checks_passed
                            ? `PASS · ${item.run.decision.computed_risk} risk`
                            : `FAIL · ${item.run.decision.computed_risk} risk`}
                        </span>
                      )}
                    </div>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {/* Right Column: Selected PR 360° Inspector & 1-Click Sign-Off */}
        <div className="panel-card pr-inspector-pane" data-testid="selected-pr-inspector">
          {activePrefill && (
            <div
              className="inline-callout inline-callout-flex"
              data-testid="approval-prefill-context"
            >
              <div>
                <span className="strong">
                  {`Reviewing ${activePrefill.repo}#${activePrefill.prNumber}`}
                </span>
                {activePrefill.sourceLabel && (
                  <span className="muted-text mono">{` • loaded from ${activePrefill.sourceLabel}`}</span>
                )}
              </div>
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => setActivePrefill(null)}
              >
                Dismiss Context
              </button>
            </div>
          )}

          {selectedPr ? (() => {
            const receiptId =
              selectedPr.run?.receipt_id ??
              selectedPr.changelogEntry?.receipt_id ??
              selectedPr.profile?.receipt_id ??
              null;
            const signOffBadge = selectedPr.approval
              ? selectedPr.approval.approved
                ? {
                    label: `Approved by ${selectedPr.approval.actor_handle}`,
                    tone: 'ok' as const,
                  }
                : {
                    label: `Rejected by ${selectedPr.approval.actor_handle}`,
                    tone: 'err' as const,
                  }
              : { label: 'Awaiting Sign-Off', tone: 'warn' as const };

            const councilPassedFlag = selectedPr.changelogEntry
              ? selectedPr.changelogEntry.ai_council_passed
              : selectedPr.run
                ? selectedPr.run.decision.checks_passed
                : null;
            const councilTone =
              councilPassedFlag === null ? 'neutral' : councilPassedFlag ? 'ok' : 'err';
            const councilVote =
              councilPassedFlag === null ? 'PENDING' : councilPassedFlag ? 'PASS' : 'BLOCK';
            const profileVerdict = selectedPr.profile
              ? verdictDisplay(selectedPr.profile.delta.verdict)
              : null;

            return (
              <>
                <div className="pr-inspector-header">
                  <div>
                    <div className="meta-pills">
                      <h3 className="pr-inspector-title mono">{`PR #${selectedPr.prNumber}`}</h3>
                      <code className="mono">{selectedPr.commitSha.slice(0, 12)}</code>
                      <Badge label={signOffBadge.label} tone={signOffBadge.tone} />
                    </div>
                    <p className="panel-card-subtitle">{selectedPr.summary}</p>
                  </div>

                  <div className="controls">
                    <button
                      type="button"
                      className="btn-ok"
                      disabled={submitting}
                      onClick={() =>
                        void submitForPr({
                          repo: selectedPr.repo,
                          prNumberRaw: selectedPr.prNumber,
                          commitShaRaw: selectedPr.commitSha,
                          approved: true,
                        })
                      }
                    >
                      {submitting ? 'Submitting...' : `Approve PR #${selectedPr.prNumber}`}
                    </button>
                    <button
                      type="button"
                      className="btn-danger"
                      disabled={submitting}
                      onClick={() =>
                        void submitForPr({
                          repo: selectedPr.repo,
                          prNumberRaw: selectedPr.prNumber,
                          commitShaRaw: selectedPr.commitSha,
                          approved: false,
                        })
                      }
                    >
                      {submitting ? 'Submitting...' : `Reject PR #${selectedPr.prNumber}`}
                    </button>
                  </div>
                </div>

                {/* 4 Compact PR Evidence Cards */}
                <div className="pr-evidence-grid" data-testid="pr-evidence-grid">
                  {/* 1. Fork & DB Twin */}
                  <div className="pr-evidence-card">
                    <div className="pr-evidence-head">
                      <span className="eyebrow-tag">1 · FORK &amp; DB TWIN</span>
                      {selectedPr.fork ? (
                        <Badge
                          label={selectedPr.fork.network_sealed ? 'Sealed 599' : 'Unsealed'}
                          tone={selectedPr.fork.network_sealed ? 'ok' : 'warn'}
                        />
                      ) : (
                        <Badge label="No Active Fork" tone="neutral" />
                      )}
                    </div>
                    <div className="pr-evidence-body mono tabular">
                      <div className="strong">
                        {selectedPr.fork ? selectedPr.fork.fork_id : 'Ephemeral / Reclaimed'}
                      </div>
                      <div className="muted-text">
                        {selectedPr.fork
                          ? `${selectedPr.fork.backend_used} · ${selectedPr.fork.db_port ? `PostgreSQL :${selectedPr.fork.db_port}` : 'CoW FS'}`
                          : 'No live CoW twin attached'}
                      </div>
                    </div>
                    {navigator && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.navigate({
                            tab: 'forks',
                            focusForkId: selectedPr.fork?.fork_id,
                            reason: `PR #${selectedPr.prNumber} → Fork`,
                          })
                        }
                      >
                        Open Fork →
                      </button>
                    )}
                  </div>

                  {/* 2. Replay & Gate Verdict */}
                  <div className="pr-evidence-card">
                    <div className="pr-evidence-head">
                      <span className="eyebrow-tag">2 · REPLAY &amp; GATE VERDICT</span>
                      {selectedPr.run ? (
                        <Badge
                          label={selectedPr.run.decision.computed_risk.toUpperCase()}
                          tone={riskTone(selectedPr.run.decision.computed_risk)}
                        />
                      ) : (
                        <Badge label="Pending Run" tone="neutral" />
                      )}
                    </div>
                    <div className="pr-evidence-body mono tabular">
                      <div className="strong">
                        {selectedPr.run?.decision.action ??
                          selectedPr.changelogEntry?.gate_action ??
                          'await_proof_run'}
                      </div>
                      <div className="muted-text">
                        {selectedPr.run
                          ? `p99 Δ ${selectedPr.run.tri_fork_p99_delta_ms != null ? `${selectedPr.run.tri_fork_p99_delta_ms >= 0 ? '+' : ''}${selectedPr.run.tri_fork_p99_delta_ms.toFixed(1)}ms` : '—'} · UI ${selectedPr.run.browser_diff_pixels != null ? `${selectedPr.run.browser_diff_pixels} px` : '—'}`
                          : 'No recorded Tri-Fork run yet'}
                      </div>
                    </div>
                    {navigator && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.navigate({
                            tab: 'runs',
                            focusRunId: selectedPr.run?.run_id,
                            prNumber: selectedPr.prNumber,
                            repo: selectedPr.repo,
                            reason: `PR #${selectedPr.prNumber} → Replay`,
                          })
                        }
                      >
                        Open Replay →
                      </button>
                    )}
                  </div>

                  {/* 3. Measure Profile */}
                  <div className="pr-evidence-card">
                    <div className="pr-evidence-head">
                      <span className="eyebrow-tag">3 · MEASURE PROFILE</span>
                      {profileVerdict ? (
                        <Badge label={profileVerdict.label} tone={profileVerdict.tone} />
                      ) : (
                        <Badge label="Unprofiled" tone="neutral" />
                      )}
                    </div>
                    <div className="pr-evidence-body mono tabular">
                      <div className="strong">
                        {selectedPr.profile
                          ? `Build ${formatDeltaMs(selectedPr.profile.delta.build_duration_delta_ms)} · RSS ${selectedPr.profile.delta.peak_rss_delta_mb >= 0 ? '+' : ''}${selectedPr.profile.delta.peak_rss_delta_mb.toFixed(1)} MB`
                          : 'No A/B benchmark attached'}
                      </div>
                      <div className="muted-text">
                        {selectedPr.profile
                          ? `${selectedPr.profile.hardware.cpu_model} (${selectedPr.profile.hardware.physical_cores}c)`
                          : 'Run makefast profile compare'}
                      </div>
                    </div>
                    {navigator && (
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.navigate({
                            tab: 'profiles',
                            profileId: selectedPr.profile?.profile_id,
                            reason: `PR #${selectedPr.prNumber} → Measure`,
                          })
                        }
                      >
                        Open Measure →
                      </button>
                    )}
                  </div>

                  {/* 4. AI Council & DSSE Receipt */}
                  <div className="pr-evidence-card">
                    <div className="pr-evidence-head">
                      <span className="eyebrow-tag">4 · AI COUNCIL &amp; DSSE</span>
                      <Badge
                        label={receiptId ? 'DSSE Signed' : 'Unsigned'}
                        tone={receiptId ? 'ok' : 'neutral'}
                      />
                    </div>
                    <div className="pr-evidence-body">
                      <div className="meta-pills">
                        <Badge label={`Sec: ${councilVote}`} tone={councilTone} />
                        <Badge label={`Corr: ${councilVote}`} tone={councilTone} />
                        <Badge label={`Infra: ${councilVote}`} tone={councilTone} />
                      </div>
                      <div className="muted-text mono" style={{ marginTop: 4 }}>
                        {receiptId ? `Receipt ${receiptId}` : 'Awaiting Ed25519 receipt'}
                      </div>
                    </div>
                    {receiptId && navigator && (
                      <button
                        type="button"
                        className="btn-ghost-sm mono"
                        onClick={() =>
                          navigator.openReceipt(receiptId, `PR #${selectedPr.prNumber}`)
                        }
                      >
                        Inspect Receipt
                      </button>
                    )}
                  </div>
                </div>
              </>
            );
          })() : (
            <div className="empty-with-actions">
              <div className="empty">
                Select a pull request on the left or sign off an unlisted project PR #.
              </div>
              <button
                type="button"
                className="btn-accent"
                onClick={() => setCustomPrOpen(true)}
              >
                + Sign Off Unlisted PR #
              </button>
            </div>
          )}
        </div>
      </div>

      {/* AI Council Pass / Block Visual Summary Bar */}
      {changelog.length > 0 && (
        <div className="panel-card" data-testid="ai-council-summary-bar">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">AI COUNCIL &amp; HUMAN GOVERNANCE (CLICK TO FILTER)</span>
              <h3 className="panel-card-title">Signed Change-Log Verdict Split</h3>
            </div>
            <div className="meta-pills">
              <Badge label={`${councilPassed} COUNCIL PASS (${passPct.toFixed(0)}%)`} tone="ok" />
              <Badge
                label={`${councilBlocked} COUNCIL BLOCK`}
                tone={councilBlocked > 0 ? 'err' : 'neutral'}
              />
            </div>
          </div>

          <GraphContextStrip lineage={governanceLineage} navigator={navigator} compact />

          <svg
            viewBox="0 0 640 22"
            className="dist-bar-svg"
            role="group"
            aria-label={`AI council summary: ${councilPassed} passed, ${councilBlocked} blocked`}
          >
            <clipPath id={councilClipId}>
              <rect x="0" y="3" width="640" height="16" rx="5" />
            </clipPath>
            <g clipPath={`url(#${councilClipId})`}>
              <rect
                x="0"
                y="3"
                width={(councilPassed / councilTotal) * 640}
                height="16"
                role="button"
                tabIndex={councilPassed > 0 ? 0 : -1}
                aria-label={`Filter Council Pass entries (${councilPassed})`}
                aria-pressed={councilFilter === 'pass'}
                className="svg-bar-ok svg-clickable"
                onClick={() =>
                  setCouncilFilter((prev) => (prev === 'pass' ? 'all' : 'pass'))
                }
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setCouncilFilter((prev) => (prev === 'pass' ? 'all' : 'pass'));
                  }
                }}
              >
                <title>{`Council Pass: ${councilPassed} (click to filter)`}</title>
              </rect>
              <rect
                x={(councilPassed / councilTotal) * 640}
                y="3"
                width={(councilBlocked / councilTotal) * 640}
                height="16"
                role="button"
                tabIndex={councilBlocked > 0 ? 0 : -1}
                aria-label={`Filter Council Block entries (${councilBlocked})`}
                aria-pressed={councilFilter === 'block'}
                className="svg-bar-regressed svg-clickable"
                onClick={() =>
                  setCouncilFilter((prev) => (prev === 'block' ? 'all' : 'block'))
                }
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setCouncilFilter((prev) => (prev === 'block' ? 'all' : 'block'));
                  }
                }}
              >
                <title>{`Council Block: ${councilBlocked} (click to filter)`}</title>
              </rect>
            </g>
          </svg>
        </div>
      )}

      <div id="approvals-changelog-section" className="section-header">
        <h2 className="section-title">Ed25519-Signed Change Log</h2>
      </div>

      {changelog.length > 0 && (
        <div className="explorer-toolbar" data-testid="changelog-filter-bar">
          <div className="filter-pills" role="group" aria-label="Filter change log by AI council verdict">
            <button
              type="button"
              className={`filter-pill ${councilFilter === 'all' ? 'filter-pill-active' : ''}`}
              aria-pressed={councilFilter === 'all'}
              onClick={() => setCouncilFilter('all')}
            >
              <span>All Entries</span>
              <span className="pill-count mono tabular">{changelog.length}</span>
            </button>
            <button
              type="button"
              className={`filter-pill ${councilFilter === 'pass' ? 'filter-pill-active' : ''}`}
              aria-pressed={councilFilter === 'pass'}
              onClick={() => setCouncilFilter('pass')}
            >
              <span>Council Pass</span>
              <span className="pill-count mono tabular">{councilPassed}</span>
            </button>
            <button
              type="button"
              className={`filter-pill ${councilFilter === 'block' ? 'filter-pill-active' : ''}`}
              aria-pressed={councilFilter === 'block'}
              onClick={() => setCouncilFilter('block')}
            >
              <span>Council Block</span>
              <span className="pill-count mono tabular">{councilBlocked}</span>
            </button>
          </div>
          <input
            type="search"
            className="explorer-search"
            aria-label="Search change log"
            placeholder="Search repo, PR, approver, or change..."
            value={changelogQuery}
            onChange={(e) => setChangelogQuery(e.target.value)}
          />
        </div>
      )}

      <div className="table-wrap">
        {changelog.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No signed change-log entries.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'runs',
                      reason: 'Change Log → Proof Runs',
                    })
                  }
                >
                  Inspect Proof Runs →
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'profiles',
                      reason: 'Change Log → Measure',
                    })
                  }
                >
                  Open Measure →
                </button>
              </div>
            )}
          </div>
        ) : visibleChangelog.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No change-log entries match the current filter.</div>
            <div className="empty-actions">
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  setCouncilFilter('all');
                  setChangelogQuery('');
                }}
              >
                Reset Filters
              </button>
            </div>
          </div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Entry ID</th>
                <th>Repo / PR</th>
                <th>Commit</th>
                <th>What &amp; Why Changed</th>
                <th>AI Council</th>
                <th>Approved By</th>
                <th>Gate Action</th>
                <th>Ed25519 Sig</th>
                <th>Proof</th>
              </tr>
            </thead>
            <tbody>
              {visibleChangelog.map((entry) => {
                const repoPr = entry.pr_number
                  ? `${entry.repo}#${entry.pr_number}`
                  : entry.repo;
                const isExpanded = Boolean(expandedEntries[entry.entry_id]);
                return (
                  <Fragment key={entry.entry_id}>
                    <tr id={`changelog-row-${entry.entry_id}`} className={isExpanded ? 'row-highlighted' : ''}>
                      <td className="mono">{entry.entry_id}</td>
                      <td className="mono">{repoPr}</td>
                      <td className="mono">{entry.commit_sha.slice(0, 12)}</td>
                      <td>
                        <div>{entry.what_changed}</div>
                        <div className="mono muted-text">{entry.why_changed}</div>
                      </td>
                      <td>
                        <Badge
                          label={entry.ai_council_passed ? 'COUNCIL PASS' : 'COUNCIL BLOCK'}
                          tone={entry.ai_council_passed ? 'ok' : 'err'}
                        />
                      </td>
                      <td className="mono">
                        {`${entry.approved_by} (${entry.approval_source})`}
                      </td>
                      <td>
                        <Badge
                          label={entry.gate_action}
                          tone={gateActionTone(entry.gate_action)}
                        />
                      </td>
                      <td className="mono">{`${entry.signature_hex.slice(0, 16)}...`}</td>
                      <td>
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          aria-expanded={isExpanded}
                          onClick={() =>
                            setExpandedEntries((prev) => ({
                              ...prev,
                              [entry.entry_id]: !prev[entry.entry_id],
                            }))
                          }
                        >
                          {isExpanded ? 'Hide Proof' : 'Inspect'}
                        </button>
                      </td>
                    </tr>
                    {isExpanded && (
                      <tr className="diff-drawer-row">
                        <td colSpan={9}>
                          <div className="diff-drawer" data-testid={`changelog-detail-${entry.entry_id}`}>
                            <span className="diff-drawer-label">Cryptographic Attestation &amp; Checks Ran</span>
                            <div className="meta-pills">
                              {entry.checks_ran.map((chk) => (
                                <Badge key={chk} label={chk} tone="info" />
                              ))}
                              {entry.receipt_id &&
                                (navigator ? (
                                  <button
                                    type="button"
                                    className="pill-btn-reset"
                                    onClick={() =>
                                      navigator.openReceipt(
                                        entry.receipt_id!,
                                        `Change Log ${entry.entry_id}`
                                      )
                                    }
                                  >
                                    <Badge label={`Receipt: ${entry.receipt_id}`} tone="ok" />
                                  </button>
                                ) : (
                                  <Badge label={`Receipt: ${entry.receipt_id}`} tone="ok" />
                                ))}
                            </div>
                            <div className="mono">
                              {`Payload SHA-256: ${entry.payload_sha256}`}
                            </div>
                            <div className="mono">
                              {`Key ID: ${entry.key_id} • Signature: ${entry.signature_hex}`}
                            </div>
                            {navigator && (
                              <div className="journey-action-bar" style={{ marginTop: '0.6rem' }}>
                                <span className="journey-action-label">Verify &amp; Follow Up</span>
                                <div className="journey-action-buttons">
                                  {entry.receipt_id && (
                                    <button
                                      type="button"
                                      className="btn-accent"
                                      onClick={() =>
                                        navigator.openReceipt(
                                          entry.receipt_id!,
                                          `Change Log ${entry.entry_id}`
                                        )
                                      }
                                    >
                                      Inspect DSSE Receipt
                                    </button>
                                  )}
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.navigate({
                                        tab: 'runs',
                                        prNumber: entry.pr_number ?? undefined,
                                        repo: entry.pr_number ? entry.repo : undefined,
                                        searchQuery: entry.pr_number
                                          ? undefined
                                          : entry.commit_sha.slice(0, 10),
                                        reason: `Change Log ${entry.entry_id} → Proof Runs`,
                                      })
                                    }
                                  >
                                    View Proof Run →
                                  </button>
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.copyText(
                                        entry.payload_sha256,
                                        `Payload SHA-256 (${entry.entry_id})`
                                      )
                                    }
                                  >
                                    Copy SHA-256
                                  </button>
                                  <button
                                    type="button"
                                    className="btn-ghost-sm"
                                    onClick={() =>
                                      navigator.copyText(
                                        entry.signature_hex,
                                        `Ed25519 Signature (${entry.entry_id})`
                                      )
                                    }
                                  >
                                    Copy Signature
                                  </button>
                                </div>
                              </div>
                            )}
                          </div>
                        </td>
                      </tr>
                    )}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
