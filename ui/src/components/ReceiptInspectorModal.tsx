import { useEffect, useRef, useState } from 'react';
import { Badge, gateActionTone, riskTone } from '../formatters';
import {
  findReceiptConnections,
  type ConsoleNavigator,
} from '../navigation';
import type { ConsoleExtendedSnapshot } from '../types';

interface ReceiptInspectorModalProps {
  receiptId: string | null;
  sourceLabel?: string;
  data: ConsoleExtendedSnapshot;
  navigator: ConsoleNavigator;
  onClose: () => void;
}

export function ReceiptInspectorModal({
  receiptId,
  sourceLabel,
  data,
  navigator,
  onClose,
}: ReceiptInspectorModalProps) {
  const closeBtnRef = useRef<HTMLButtonElement | null>(null);
  const triggerRef = useRef<HTMLElement | null>(null);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  useEffect(() => {
    if (!receiptId) return;
    triggerRef.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setCopiedField(null);
    const focusTimer = window.setTimeout(() => closeBtnRef.current?.focus(), 0);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.clearTimeout(focusTimer);
      window.removeEventListener('keydown', onKey);
      triggerRef.current?.focus();
    };
  }, [receiptId, onClose]);

  if (!receiptId) {
    return null;
  }

  const { receipt, run, profile, changelogEntry, incident } = findReceiptConnections(
    data,
    receiptId
  );

  const hasConnectedLinks = Boolean(run || profile || changelogEntry || incident);

  const handleCopy = (fieldKey: string, text: string, label: string) => {
    navigator.copyText(text, label);
    setCopiedField(fieldKey);
    window.setTimeout(() => {
      setCopiedField((prev) => (prev === fieldKey ? null : prev));
    }, 1800);
  };

  return (
    <div
      className="cmd-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="DSSE Ed25519 Receipt Inspector"
      data-testid="dsse-receipt-modal"
      onClick={onClose}
    >
      <div className="receipt-modal" onClick={(e) => e.stopPropagation()}>
        <div className="panel-card-header">
          <div className="receipt-header-brand" style={{ minWidth: 0 }}>
            <svg
              viewBox="0 0 36 36"
              width="32"
              height="32"
              className={`crystal-seal ${
                receipt || profile?.receipt_verified
                  ? 'crystal-seal-verified'
                  : 'crystal-seal-unverified'
              }`}
              aria-hidden="true"
            >
              <polygon
                points="18,2 32,10 32,26 18,34 4,26 4,10"
                fill="var(--surface-0)"
                stroke="var(--accent)"
                strokeWidth="1.6"
              />
              <polygon
                points="18,6 25,18 18,30 11,18"
                fill={
                  receipt || profile?.receipt_verified ? 'var(--psionic)' : 'var(--accent-rose)'
                }
              />
              <polygon points="18,6 25,18 18,18" fill="#ffffff" opacity="0.45" />
            </svg>
            <div style={{ minWidth: 0 }}>
              <span className="eyebrow-tag">
                {sourceLabel
                  ? `ED25519 DSSE CRYSTAL SEAL • ${sourceLabel.toUpperCase()}`
                  : 'ED25519 DSSE CRYSTAL SEAL'}
              </span>
              <h3 className="panel-card-title mono">{receiptId}</h3>
            </div>
          </div>
          <div className="meta-pills">
            {receipt && (
              <>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    handleCopy('sha', receipt.statement_sha256, `SHA-256 (${receipt.receipt_id})`)
                  }
                >
                  {copiedField === 'sha' ? 'Copied SHA-256 ✓' : 'Copy SHA-256'}
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    handleCopy(
                      'json',
                      JSON.stringify(receipt, null, 2),
                      `DSSE JSON (${receipt.receipt_id})`
                    )
                  }
                >
                  {copiedField === 'json' ? 'Copied JSON ✓' : 'Copy DSSE JSON'}
                </button>
              </>
            )}
            <button
              ref={closeBtnRef}
              type="button"
              className="btn-ghost-sm"
              onClick={onClose}
            >
              Close
            </button>
          </div>
        </div>

        {receipt ? (
          <>
            <div className="receipt-kv-list">
              <div className="tier-spec-cell">
                <span className="tier-spec-label">Payload SHA-256</span>
                <span className="kv-val mono">{receipt.statement_sha256}</span>
              </div>
              <div className="tier-spec-cell">
                <span className="tier-spec-label">DSSE Payload Type</span>
                <span className="kv-val mono">{receipt.envelope.payload_type}</span>
              </div>
              <div className="tier-spec-cell">
                <span className="tier-spec-label">Ed25519 Signature Key ID</span>
                <span className="kv-val mono">
                  {receipt.envelope.signatures[0]?.keyid ?? '—'}
                </span>
              </div>
              <div className="tier-spec-cell">
                <span className="tier-spec-label">Signature (Base64)</span>
                <span className="kv-val mono">
                  {receipt.envelope.signatures[0]?.sig_base64 ?? '—'}
                </span>
              </div>
            </div>

            {receipt.compliance_controls.length > 0 && (
              <div className="meta-pills" style={{ marginBottom: '0.85rem' }}>
                {receipt.compliance_controls.map((ctrl) => (
                  <Badge key={ctrl} label={ctrl} tone="ok" />
                ))}
              </div>
            )}

            <div className="receipt-decision-box">
              <div className="meta-pills" style={{ marginBottom: '0.5rem' }}>
                <Badge
                  label={`ACTION: ${receipt.decision.action}`}
                  tone={gateActionTone(receipt.decision.action)}
                />
                <Badge
                  label={`RISK: ${receipt.decision.computed_risk.toUpperCase()}`}
                  tone={riskTone(receipt.decision.computed_risk)}
                />
                <Badge
                  label={`MODE: ${receipt.decision.effective_mode.toUpperCase()}`}
                  tone="info"
                />
              </div>
              <div className="tier-spec-label">Decision Reasons</div>
              {receipt.decision.reasons.length === 0 ? (
                <div className="muted-text mono">No blocking reasons recorded.</div>
              ) : (
                <ul className="receipt-reasons-list">
                  {receipt.decision.reasons.map((reason, i) => (
                    <li key={i} className="mono">
                      {reason}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </>
        ) : (
          <div className="receipt-decision-box">
            <div className="tier-spec-label">Attestation Reference</div>
            <p className="muted-text" style={{ margin: '0.35rem 0 0.65rem' }}>
              Receipt <code className="mono">{receiptId}</code> is referenced by this record. Full
              DSSE envelope bytes will populate here once synced into recent audit receipts.
            </p>
            <div className="meta-pills">
              <Badge
                label={`Verifying Key: ${
                  data.snapshot.public_key_hex
                    ? `${data.snapshot.public_key_hex.slice(0, 16)}...`
                    : 'pending'
                }`}
                tone="info"
              />
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => handleCopy('id', receiptId, 'Receipt ID')}
              >
                {copiedField === 'id' ? 'Copied ID ✓' : 'Copy Receipt ID'}
              </button>
            </div>
          </div>
        )}

        {/* Forward Journey Actions from Receipt */}
        <div className="journey-action-bar" style={{ marginTop: '1rem' }}>
          <span className="journey-action-label">Continue Journey</span>
          <div className="journey-action-buttons">
            {run && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  onClose();
                  navigator.navigate({
                    tab: 'runs',
                    focusRunId: run.run_id,
                    searchQuery: run.run_id,
                    reason: `Receipt ${receiptId} → Proof Run ${run.run_id}`,
                  });
                }}
              >
                {`Open Proof Run ${run.run_id} →`}
              </button>
            )}
            {run && run.pr_number !== null && (
              <button
                type="button"
                className="btn-accent"
                onClick={() => {
                  onClose();
                  navigator.navigate({
                    tab: 'approvals',
                    prefill: {
                      repo: run.repo,
                      prNumber: run.pr_number!,
                      commitSha: run.candidate_commit,
                      sourceLabel: `Receipt ${receiptId}`,
                      runId: run.run_id,
                    },
                    reason: `Receipt ${receiptId} → Review ${run.repo}#${run.pr_number}`,
                  });
                }}
              >
                {`Review PR #${run.pr_number} →`}
              </button>
            )}
            {profile && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  onClose();
                  navigator.navigate({
                    tab: 'profiles',
                    profileId: profile.profile_id,
                    reason: `Receipt ${receiptId} → Feature Lab (${profile.app_name})`,
                  });
                }}
              >
                {`Open Feature Lab (${profile.app_name}) →`}
              </button>
            )}
            {changelogEntry && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  onClose();
                  navigator.navigate({
                    tab: 'approvals',
                    focusEntryId: changelogEntry.entry_id,
                    reason: `Receipt ${receiptId} → Change Log ${changelogEntry.entry_id}`,
                  });
                }}
              >
                {`View Change Log (${changelogEntry.entry_id}) →`}
              </button>
            )}
            {incident && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  onClose();
                  navigator.navigate({
                    tab: 'alarms',
                    focusIncidentId: incident.incident_id,
                    focusSection: 'incidents',
                    reason: `Receipt ${receiptId} → Incident ${incident.incident_id}`,
                  });
                }}
              >
                {`View Incident ${incident.incident_id} →`}
              </button>
            )}
            {!hasConnectedLinks && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => {
                  onClose();
                  navigator.navigate({
                    tab: 'overview',
                    highlightSection: 'receipts',
                    reason: 'Viewing Audit Receipts Ledger',
                  });
                }}
              >
                Open Audit Receipts Ledger →
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
