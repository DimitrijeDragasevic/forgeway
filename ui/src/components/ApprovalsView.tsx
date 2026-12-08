import { Fragment, useId, useState } from 'react';
import { Badge, gateActionTone } from '../formatters';
import type { ProofRunSummary, SignedChangeLogEntry } from '../types';

interface ApprovalsViewProps {
  changelog: SignedChangeLogEntry[];
  recentRuns?: ProofRunSummary[];
  actor?: string;
  onSubmitApproval: (params: {
    repo: string;
    prNumber: number;
    commitSha: string;
    approved: boolean;
  }) => void;
}

export function ApprovalsView({
  changelog,
  recentRuns = [],
  actor = 'console-operator',
  onSubmitApproval,
}: ApprovalsViewProps) {
  const [repo, setRepo] = useState('');
  const [prNumber, setPrNumber] = useState('');
  const [commitSha, setCommitSha] = useState('');
  const [validationError, setValidationError] = useState<string | null>(null);
  const [expandedEntries, setExpandedEntries] = useState<Record<string, boolean>>({});
  const councilClipId = `council-clip-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;

  const triggerSubmit = (approved: boolean) => {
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
    onSubmitApproval({
      repo: cleanRepo,
      prNumber: parsedPr,
      commitSha: cleanSha,
      approved,
    });
  };

  const pendingCandidates = recentRuns.filter((r) => r.pr_number !== null).slice(0, 4);
  const councilPassed = changelog.filter((e) => e.ai_council_passed).length;
  const councilBlocked = changelog.length - councilPassed;
  const councilTotal = Math.max(1, changelog.length);
  const passPct = changelog.length > 0 ? (councilPassed / councilTotal) * 100 : 0;

  return (
    <section aria-label="Approvals and Change Log">
      <div className="panel-card" style={{ marginBottom: '1.25rem' }}>
        <div className="section-header">
          <h2 className="section-title">
            Record Distinct Human PR Approval / Rejection
          </h2>
        </div>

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
                  setValidationError(null);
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

        <div className="controls">
          <button
            type="button"
            className="btn-ok"
            onClick={() => triggerSubmit(true)}
          >
            Approve PR
          </button>
          <button
            type="button"
            className="btn-danger"
            onClick={() => triggerSubmit(false)}
          >
            Reject PR
          </button>
        </div>
      </div>

      {/* AI Council Pass / Block Visual Summary Bar */}
      {changelog.length > 0 && (
        <div className="panel-card" data-testid="ai-council-summary-bar">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">AI COUNCIL &amp; HUMAN GOVERNANCE</span>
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

          <svg
            viewBox="0 0 640 22"
            className="dist-bar-svg"
            role="img"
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
                className="svg-bar-ok"
              >
                <title>{`Council Pass: ${councilPassed}`}</title>
              </rect>
              <rect
                x={(councilPassed / councilTotal) * 640}
                y="3"
                width={(councilBlocked / councilTotal) * 640}
                height="16"
                className="svg-bar-regressed"
              >
                <title>{`Council Block: ${councilBlocked}`}</title>
              </rect>
            </g>
          </svg>
        </div>
      )}

      <div className="section-header">
        <h2 className="section-title">Ed25519-Signed Change Log</h2>
      </div>
      <div className="table-wrap">
        {changelog.length === 0 ? (
          <div className="empty">No signed change-log entries.</div>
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
              {changelog.map((entry) => {
                const repoPr = entry.pr_number
                  ? `${entry.repo}#${entry.pr_number}`
                  : entry.repo;
                const isExpanded = Boolean(expandedEntries[entry.entry_id]);
                return (
                  <Fragment key={entry.entry_id}>
                    <tr>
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
                              {entry.receipt_id && (
                                <Badge label={`Receipt: ${entry.receipt_id}`} tone="ok" />
                              )}
                            </div>
                            <div className="mono">
                              {`Payload SHA-256: ${entry.payload_sha256}`}
                            </div>
                            <div className="mono">
                              {`Key ID: ${entry.key_id} • Signature: ${entry.signature_hex}`}
                            </div>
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
