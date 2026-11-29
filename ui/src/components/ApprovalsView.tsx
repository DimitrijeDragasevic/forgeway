import { useState } from 'react';
import { Badge, gateActionTone } from '../formatters';
import type { SignedChangeLogEntry } from '../types';

interface ApprovalsViewProps {
  changelog: SignedChangeLogEntry[];
  onSubmitApproval: (params: {
    repo: string;
    prNumber: number;
    commitSha: string;
    approved: boolean;
  }) => void;
}

export function ApprovalsView({ changelog, onSubmitApproval }: ApprovalsViewProps) {
  const [repo, setRepo] = useState('acme/payments');
  const [prNumber, setPrNumber] = useState('42');
  const [commitSha, setCommitSha] = useState('c0ffee42');

  const triggerSubmit = (approved: boolean) => {
    const parsedPr = Number.parseInt(prNumber, 10);
    onSubmitApproval({
      repo: repo.trim(),
      prNumber: Number.isNaN(parsedPr) ? 0 : parsedPr,
      commitSha: commitSha.trim(),
      approved,
    });
  };

  return (
    <section aria-label="Approvals and Change Log">
      <div className="card" style={{ marginBottom: '1.25rem' }}>
        <div className="section-header">
          <h2 className="section-title">
            Record Distinct Human PR Approval / Rejection
          </h2>
        </div>
        <div className="form-grid">
          <label className="field-label">
            Repository
            <input
              type="text"
              aria-label="Repository"
              value={repo}
              onChange={(e) => setRepo(e.target.value)}
            />
          </label>
          <label className="field-label">
            PR Number
            <input
              type="number"
              aria-label="PR Number"
              value={prNumber}
              onChange={(e) => setPrNumber(e.target.value)}
            />
          </label>
          <label className="field-label">
            Commit SHA
            <input
              type="text"
              aria-label="Commit SHA"
              value={commitSha}
              onChange={(e) => setCommitSha(e.target.value)}
            />
          </label>
        </div>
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
              </tr>
            </thead>
            <tbody>
              {changelog.map((entry) => {
                const repoPr = entry.pr_number
                  ? `${entry.repo}#${entry.pr_number}`
                  : entry.repo;
                return (
                  <tr key={entry.entry_id}>
                    <td className="mono">{entry.entry_id}</td>
                    <td className="mono">{repoPr}</td>
                    <td className="mono">{entry.commit_sha.slice(0, 12)}</td>
                    <td>
                      <div>{entry.what_changed}</div>
                      <div className="mono">{entry.why_changed}</div>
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
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
