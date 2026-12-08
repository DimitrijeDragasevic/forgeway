import { useEffect, useId, useState } from 'react';
import {
  Badge,
  formatDeltaPct,
  formatDurationMs,
  gateActionTone,
  riskTone,
  verdictDisplay,
} from '../formatters';
import type { ConsoleExtendedSnapshot, SignedAuditReceipt } from '../types';

interface OverviewViewProps {
  data: ConsoleExtendedSnapshot;
  onOpenFeatureLab?: (profileId: string) => void;
}

export function OverviewView({ data, onOpenFeatureLab }: OverviewViewProps) {
  const { snapshot, active_alarms } = data;
  const [selectedReceipt, setSelectedReceipt] = useState<SignedAuditReceipt | null>(null);
  const clipBase = useId().replace(/[^a-zA-Z0-9_-]/g, '');

  useEffect(() => {
    if (!selectedReceipt) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setSelectedReceipt(null);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [selectedReceipt]);

  const firingCount = active_alarms.filter((a) => a.state === 'firing').length;
  const ackedCount = active_alarms.filter((a) => a.state === 'acknowledged').length;
  const resolvedCount = active_alarms.filter((a) => a.state === 'resolved').length;
  const latestProfile = data.feature_profiles?.[0] ?? null;

  const passedRuns = snapshot.recent_runs.filter((r) => r.decision.checks_passed).length;
  const blockedRuns = snapshot.recent_runs.length - passedRuns;
  const totalRuns = Math.max(1, snapshot.recent_runs.length);

  const succeededJobs = snapshot.queued_jobs.filter((j) => j.status === 'succeeded').length;
  const runningJobs = snapshot.queued_jobs.filter(
    (j) => j.status === 'running' || j.status === 'pending'
  ).length;
  const failedJobs = snapshot.queued_jobs.filter((j) => j.status === 'failed').length;
  const totalJobs = Math.max(1, snapshot.queued_jobs.length);

  const totalAlarms = Math.max(1, active_alarms.length);

  const svgW = 360;

  return (
    <section aria-label="Fleet Overview">
      {latestProfile && (
        <div className="spotlight-banner">
          <div className="spotlight-left">
            <span className="eyebrow-tag">LATEST FEATURE LAB PROFILE</span>
            <div className="spotlight-title">
              <span>{`${latestProfile.app_name} / ${latestProfile.feature_name}`}</span>
              <Badge
                label={verdictDisplay(latestProfile.delta.verdict).label}
                tone={verdictDisplay(latestProfile.delta.verdict).tone}
              />
            </div>
            <div className="spotlight-metrics mono tabular">
              {`p99 ${formatDurationMs(latestProfile.candidate_workload.p99_ms)} (${formatDeltaPct(latestProfile.delta.p99_delta_pct)}) • ${latestProfile.baseline_ref} → ${latestProfile.candidate_ref}`}
            </div>
          </div>
          {onOpenFeatureLab && (
            <button
              type="button"
              className="btn-accent"
              onClick={() => onOpenFeatureLab(latestProfile.profile_id)}
            >
              Open Feature Lab
            </button>
          )}
        </div>
      )}

      <div className="kpi-grid">
        <div className="card">
          <div className="kpi-label">Active Forks</div>
          <div className="kpi-value tabular">{snapshot.active_forks.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Proof Runs</div>
          <div className="kpi-value tabular">{snapshot.recent_runs.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Firing Alarms</div>
          <div className={`kpi-value tabular ${firingCount > 0 ? 'kpi-danger' : ''}`}>
            {firingCount}
          </div>
        </div>
        <div className="card">
          <div className="kpi-label">Incidents</div>
          <div className="kpi-value tabular">{snapshot.recent_incidents.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Queued VPC Jobs</div>
          <div className="kpi-value tabular">{snapshot.queued_jobs.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Signed Audit Receipts</div>
          <div className="kpi-value tabular">{snapshot.recent_receipts.length}</div>
        </div>
      </div>

      {/* Fleet Verdict & Health Distribution SVG Bars */}
      <div className="panel-card" data-testid="fleet-health-distribution">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">FLEET HEALTH &amp; VERDICT DISTRIBUTION</span>
            <h2 className="panel-card-title">Proof Gate Verdicts, Alarm States &amp; VPC Queue Health</h2>
          </div>
          <div className="meta-pills">
            <Badge label={`${passedRuns}/${snapshot.recent_runs.length} proofs green`} tone={blockedRuns > 0 ? 'warn' : 'ok'} />
            <Badge label={`${firingCount} firing alarms`} tone={firingCount > 0 ? 'err' : 'ok'} />
          </div>
        </div>

        <div className="fleet-dist-grid">
          <div className="fleet-dist-item">
            <div className="hw-bar-head">
              <span className="hw-label">Proof Gate Verdicts</span>
              <span className="hw-metric mono tabular">{`${passedRuns} pass • ${blockedRuns} blocked`}</span>
            </div>
            <svg viewBox={`0 0 ${svgW} 18`} className="dist-bar-svg" role="img" aria-label="Proof gate verdict distribution">
              <clipPath id={`clip-runs-${clipBase}`}>
                <rect x="0" y="2" width={svgW} height="14" rx="5" />
              </clipPath>
              <g clipPath={`url(#clip-runs-${clipBase})`}>
                <rect x="0" y="2" width={svgW} height="14" className="svg-track-bg" />
                {snapshot.recent_runs.length > 0 && (
                  <>
                    <rect
                      x="0"
                      y="2"
                      width={(passedRuns / totalRuns) * svgW}
                      height="14"
                      className="svg-bar-ok"
                    >
                      <title>{`Passed: ${passedRuns}`}</title>
                    </rect>
                    <rect
                      x={(passedRuns / totalRuns) * svgW}
                      y="2"
                      width={(blockedRuns / totalRuns) * svgW}
                      height="14"
                      className="svg-bar-regressed"
                    >
                      <title>{`Blocked: ${blockedRuns}`}</title>
                    </rect>
                  </>
                )}
              </g>
            </svg>
          </div>

          <div className="fleet-dist-item">
            <div className="hw-bar-head">
              <span className="hw-label">SLO Alarm Posture</span>
              <span className="hw-metric mono tabular">
                {`${firingCount} firing • ${ackedCount} acked • ${resolvedCount} resolved`}
              </span>
            </div>
            <svg viewBox={`0 0 ${svgW} 18`} className="dist-bar-svg" role="img" aria-label="SLO alarm posture distribution">
              <clipPath id={`clip-alarms-${clipBase}`}>
                <rect x="0" y="2" width={svgW} height="14" rx="5" />
              </clipPath>
              <g clipPath={`url(#clip-alarms-${clipBase})`}>
                <rect x="0" y="2" width={svgW} height="14" className="svg-track-bg" />
                {active_alarms.length > 0 && (
                  <>
                    <rect
                      x="0"
                      y="2"
                      width={(firingCount / totalAlarms) * svgW}
                      height="14"
                      className="svg-bar-regressed"
                    >
                      <title>{`Firing: ${firingCount}`}</title>
                    </rect>
                    <rect
                      x={(firingCount / totalAlarms) * svgW}
                      y="2"
                      width={(ackedCount / totalAlarms) * svgW}
                      height="14"
                      className="svg-bar-warn"
                    >
                      <title>{`Acknowledged: ${ackedCount}`}</title>
                    </rect>
                    <rect
                      x={((firingCount + ackedCount) / totalAlarms) * svgW}
                      y="2"
                      width={(resolvedCount / totalAlarms) * svgW}
                      height="14"
                      className="svg-bar-ok"
                    >
                      <title>{`Resolved: ${resolvedCount}`}</title>
                    </rect>
                  </>
                )}
              </g>
            </svg>
          </div>

          <div className="fleet-dist-item">
            <div className="hw-bar-head">
              <span className="hw-label">VPC Worker Jobs</span>
              <span className="hw-metric mono tabular">
                {`${succeededJobs} ok • ${runningJobs} active • ${failedJobs} failed`}
              </span>
            </div>
            <svg viewBox={`0 0 ${svgW} 18`} className="dist-bar-svg" role="img" aria-label="VPC worker job status distribution">
              <clipPath id={`clip-jobs-${clipBase}`}>
                <rect x="0" y="2" width={svgW} height="14" rx="5" />
              </clipPath>
              <g clipPath={`url(#clip-jobs-${clipBase})`}>
                <rect x="0" y="2" width={svgW} height="14" className="svg-track-bg" />
                {snapshot.queued_jobs.length > 0 && (
                  <>
                    <rect
                      x="0"
                      y="2"
                      width={(succeededJobs / totalJobs) * svgW}
                      height="14"
                      className="svg-bar-ok"
                    >
                      <title>{`Succeeded: ${succeededJobs}`}</title>
                    </rect>
                    <rect
                      x={(succeededJobs / totalJobs) * svgW}
                      y="2"
                      width={(runningJobs / totalJobs) * svgW}
                      height="14"
                      className="svg-bar-candidate"
                    >
                      <title>{`Active/Pending: ${runningJobs}`}</title>
                    </rect>
                    <rect
                      x={((succeededJobs + runningJobs) / totalJobs) * svgW}
                      y="2"
                      width={(failedJobs / totalJobs) * svgW}
                      height="14"
                      className="svg-bar-regressed"
                    >
                      <title>{`Failed: ${failedJobs}`}</title>
                    </rect>
                  </>
                )}
              </g>
            </svg>
          </div>
        </div>
      </div>

      <div className="kv-grid">
        <div className="card">
          <div className="kv-key">Project &amp; Approval Mode</div>
          <div className="kv-val">
            {`${snapshot.project_name} (${snapshot.approval_mode.toUpperCase()})`}
          </div>
        </div>
        <div className="card">
          <div className="kv-key">Cloud Target</div>
          <div className="kv-val">
            <Badge
              label={(snapshot.cloud ?? 'local').toUpperCase()}
              tone={snapshot.cloud ? 'info' : 'ok'}
            />
          </div>
        </div>
        <div className="card">
          <div className="kv-key">Ed25519 Verifying Key</div>
          <div className="kv-val">{snapshot.public_key_hex || '—'}</div>
        </div>
      </div>

      <div className="section-header">
        <h2 className="section-title">Queued VPC Control Plane Jobs</h2>
      </div>
      <div className="table-wrap">
        {snapshot.queued_jobs.length === 0 ? (
          <div className="empty">No queued VPC control jobs.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Job ID</th>
                <th>Kind</th>
                <th>Status</th>
                <th>Repo / PR</th>
                <th>Commit</th>
                <th>Worker</th>
                <th>Attempts</th>
              </tr>
            </thead>
            <tbody>
              {snapshot.queued_jobs.map((job) => {
                const repoPr = job.pr_number ? `${job.repo}#${job.pr_number}` : job.repo;
                const tone =
                  job.status === 'succeeded'
                    ? 'ok'
                    : job.status === 'failed'
                      ? 'err'
                      : 'warn';
                return (
                  <tr key={job.job_id}>
                    <td className="mono">{job.job_id}</td>
                    <td className="mono">{job.kind}</td>
                    <td>
                      <Badge label={job.status.toUpperCase()} tone={tone} />
                    </td>
                    <td className="mono">{repoPr}</td>
                    <td className="mono">{job.commit_sha.slice(0, 12)}</td>
                    <td className="mono">{job.worker_id ?? '—'}</td>
                    <td className="mono tabular">{job.attempts}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>

      <div className="section-header">
        <h2 className="section-title">Signed DSSE Audit Receipts</h2>
      </div>
      <div className="table-wrap">
        {snapshot.recent_receipts.length === 0 ? (
          <div className="empty">No signed DSSE audit receipts.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Receipt ID</th>
                <th>Statement SHA-256</th>
                <th>Compliance Controls</th>
                <th>Gate Verdict</th>
                <th>Created At</th>
                <th>Inspect</th>
              </tr>
            </thead>
            <tbody>
              {snapshot.recent_receipts.map((rcpt) => (
                <tr key={rcpt.receipt_id}>
                  <td className="mono">{rcpt.receipt_id}</td>
                  <td className="mono">{rcpt.statement_sha256.slice(0, 24)}</td>
                  <td>
                    <div className="meta-pills">
                      {rcpt.compliance_controls.map((ctrl) => (
                        <Badge key={ctrl} label={ctrl} tone="ok" />
                      ))}
                    </div>
                  </td>
                  <td>
                    <Badge
                      label={rcpt.decision.action}
                      tone={gateActionTone(rcpt.decision.action)}
                    />
                  </td>
                  <td className="mono tabular">{rcpt.created_at_utc}</td>
                  <td>
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      onClick={() => setSelectedReceipt(rcpt)}
                    >
                      Inspect DSSE
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      {/* DSSE Ed25519 Receipt Inspector Modal */}
      {selectedReceipt && (
        <div
          className="cmd-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="DSSE Ed25519 Receipt Inspector"
          data-testid="dsse-receipt-modal"
          onClick={() => setSelectedReceipt(null)}
        >
          <div className="receipt-modal" onClick={(e) => e.stopPropagation()}>
            <div className="panel-card-header">
              <div>
                <span className="eyebrow-tag">ED25519 DSSE ATTESTATION RECEIPT</span>
                <h3 className="panel-card-title mono">{selectedReceipt.receipt_id}</h3>
              </div>
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => setSelectedReceipt(null)}
              >
                Close
              </button>
            </div>

            <div className="receipt-kv-list">
              <div className="tier-spec-cell">
                <span className="tier-spec-label">Payload SHA-256</span>
                <span className="kv-val mono">{selectedReceipt.statement_sha256}</span>
              </div>
              <div className="tier-spec-cell">
                <span className="tier-spec-label">DSSE Payload Type</span>
                <span className="kv-val mono">{selectedReceipt.envelope.payload_type}</span>
              </div>
              <div className="tier-spec-cell">
                <span className="tier-spec-label">Ed25519 Signature Key ID</span>
                <span className="kv-val mono">
                  {selectedReceipt.envelope.signatures[0]?.keyid ?? '—'}
                </span>
              </div>
              <div className="tier-spec-cell">
                <span className="tier-spec-label">Signature (Base64)</span>
                <span className="kv-val mono">
                  {selectedReceipt.envelope.signatures[0]?.sig_base64 ?? '—'}
                </span>
              </div>
            </div>

            <div className="receipt-decision-box">
              <div className="meta-pills" style={{ marginBottom: '0.5rem' }}>
                <Badge
                  label={`ACTION: ${selectedReceipt.decision.action}`}
                  tone={gateActionTone(selectedReceipt.decision.action)}
                />
                <Badge
                  label={`RISK: ${selectedReceipt.decision.computed_risk.toUpperCase()}`}
                  tone={riskTone(selectedReceipt.decision.computed_risk)}
                />
                <Badge
                  label={`MODE: ${selectedReceipt.decision.effective_mode.toUpperCase()}`}
                  tone="info"
                />
              </div>
              <div className="tier-spec-label">Decision Reasons</div>
              {selectedReceipt.decision.reasons.length === 0 ? (
                <div className="muted-text mono">No blocking reasons recorded.</div>
              ) : (
                <ul className="receipt-reasons-list">
                  {selectedReceipt.decision.reasons.map((reason, i) => (
                    <li key={i} className="mono">
                      {reason}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
