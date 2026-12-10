import { Fragment, useEffect, useId, useMemo, useState } from 'react';
import { Badge, gateActionTone } from '../formatters';
import {
  scrollToElementId,
  type ApprovalPrefill,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildRunsGraphLineage } from '../prLineage';
import type {
  AwsLiveDeploymentOverview,
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
  SignedChangeLogEntry,
} from '../types';
import { GraphContextStrip } from './GraphContextStrip';
import { ProtossRelicDeck } from './ProtossRelicDeck';

type ApprovalSubmitResult = { ok: boolean; error?: string } | boolean | void;

interface ApprovalsViewProps {
  changelog: SignedChangeLogEntry[];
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

export function ApprovalsView({
  changelog,
  recentRuns = [],
  activeForks = [],
  profiles = [],
  awsLive,
  actor = 'console-operator',
  onSubmitApproval,
  navigator,
  intent,
}: ApprovalsViewProps) {
  const [repo, setRepo] = useState('');
  const [prNumber, setPrNumber] = useState('');
  const [commitSha, setCommitSha] = useState('');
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
      setRepo(intent.prefill.repo);
      setPrNumber(String(intent.prefill.prNumber));
      setCommitSha(intent.prefill.commitSha);
      setActivePrefill(intent.prefill);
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

  const triggerSubmit = async (approved: boolean) => {
    if (submitting) return;
    const cleanRepo = repo.trim();
    const cleanSha = commitSha.trim();
    const cleanActor = actor.trim();
    const parsedPr = Number.parseInt(prNumber.trim(), 10);

    const missing: string[] = [];
    if (!cleanRepo) missing.push('Repository');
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
        approved,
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
      setLastSubmitted({ repo: cleanRepo, prNumber: parsedPr, approved });
    } catch (err) {
      setLastSubmitted(null);
      setSubmitError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  };

  const pendingCandidates = recentRuns.filter((r) => r.pr_number !== null).slice(0, 4);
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

  const linkedRun = activePrefill?.runId
    ? recentRuns.find((r) => r.run_id === activePrefill.runId) ?? null
    : null;
  const governanceLineage = useMemo(
    () =>
      buildRunsGraphLineage(
        recentRuns,
        linkedRun ?? recentRuns[0] ?? null,
        activeForks,
        profiles,
        awsLive
      ),
    [recentRuns, linkedRun, activeForks, profiles, awsLive]
  );

  return (
    <section aria-label="Approvals and Change Log">
      <ProtossRelicDeck
        archetype="approvals"
        imageSrc="/holo/protoss-council-tribunal.jpg"
        eyebrow="2 · REPLAY · RELEASE GATE & DSSE AUDIT"
        title="Release Gate & Signed Change Ledger"
        subtitle="3-role AI Review Council consensus paired with distinct human Ed25519 PR sign-off"
        metrics={[
          {
            label: 'Signed Ledger',
            value: String(changelog.length),
            sub: 'Ed25519 DSSE',
            tone: 'gold',
          },
          {
            label: 'Council Pass',
            value: `${passPct.toFixed(0)}%`,
            sub: `${councilPassed}/${changelog.length} passed`,
            tone: 'cyan',
          },
          {
            label: 'Operator',
            value: actor || 'operator',
            sub: 'authenticated',
            tone: 'gold',
          },
        ]}
      />

      <div className="panel-card" style={{ marginBottom: '1.25rem' }}>
        <div className="section-header">
          <h2 className="section-title">
            Record Distinct Human PR Approval / Rejection
          </h2>
        </div>

        {activePrefill && (
          <div className="inline-callout inline-callout-flex" data-testid="approval-prefill-context" style={{ marginBottom: '0.85rem' }}>
            <div>
              <span className="strong">
                {`Reviewing ${activePrefill.repo}#${activePrefill.prNumber}`}
              </span>
              {activePrefill.sourceLabel && (
                <span className="muted-text mono">{` • loaded from ${activePrefill.sourceLabel}`}</span>
              )}
              {linkedRun && (
                <span className="mono">{` • checks: ${linkedRun.decision.checks_passed ? 'passing' : 'failed'} (${linkedRun.decision.computed_risk} risk)`}</span>
              )}
            </div>
            <div className="meta-pills">
              {navigator && linkedRun && (
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'runs',
                      focusRunId: linkedRun.run_id,
                      searchQuery: linkedRun.run_id,
                      reason: `Approvals → Proof Run ${linkedRun.run_id}`,
                    })
                  }
                >
                  View Proof Run →
                </button>
              )}
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => setActivePrefill(null)}
              >
                Dismiss Context
              </button>
            </div>
          </div>
        )}

        {pendingCandidates.length > 0 && (
          <div className="quick-fill-bar">
            <span className="quick-fill-label">Populate from recent proof run:</span>
            {pendingCandidates.map((run) => (
              <button
                key={run.run_id}
                type="button"
                className="btn-ghost-sm mono"
                onClick={() => {
                  setRepo(run.repo);
                  setPrNumber(String(run.pr_number ?? ''));
                  setCommitSha(run.candidate_commit);
                  setActivePrefill({
                    repo: run.repo,
                    prNumber: run.pr_number!,
                    commitSha: run.candidate_commit,
                    sourceLabel: `Proof Run ${run.run_id}`,
                    runId: run.run_id,
                  });
                  setValidationError(null);
                  setSubmitError(null);
                }}
              >
                {`${run.repo}#${run.pr_number}`}
              </button>
            ))}
          </div>
        )}

        <div className="form-grid">
          <label className="field-label">
            Repository
            <input
              type="text"
              aria-label="Repository"
              placeholder="org/repo"
              value={repo}
              onChange={(e) => {
                setRepo(e.target.value);
                if (validationError) setValidationError(null);
                if (submitError) setSubmitError(null);
              }}
            />
          </label>
          <label className="field-label">
            PR Number
            <input
              type="number"
              min={1}
              aria-label="PR Number"
              placeholder="e.g. 42"
              value={prNumber}
              onChange={(e) => {
                setPrNumber(e.target.value);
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
              value={commitSha}
              onChange={(e) => {
                setCommitSha(e.target.value);
                if (validationError) setValidationError(null);
                if (submitError) setSubmitError(null);
              }}
            />
          </label>
        </div>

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

        <div className="controls">
          <button
            type="button"
            className="btn-ok"
            disabled={submitting}
            onClick={() => void triggerSubmit(true)}
          >
            {submitting ? 'Submitting...' : 'Approve PR'}
          </button>
          <button
            type="button"
            className="btn-danger"
            disabled={submitting}
            onClick={() => void triggerSubmit(false)}
          >
            {submitting ? 'Submitting...' : 'Reject PR'}
          </button>
          {(repo || prNumber || commitSha) && (
            <button
              type="button"
              className="btn-ghost-sm"
              disabled={submitting}
              onClick={() => {
                setRepo('');
                setPrNumber('');
                setCommitSha('');
                setActivePrefill(null);
                setValidationError(null);
                setSubmitError(null);
                setLastSubmitted(null);
              }}
            >
              Clear Form
            </button>
          )}
        </div>

        {lastSubmitted && !submitError && (
          <div className="journey-action-bar" style={{ marginTop: '0.85rem' }} data-testid="approval-next-steps">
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
                      reason: 'Change Log → Feature Lab',
                    })
                  }
                >
                  Open Feature Lab →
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
