import { Badge, gateActionTone } from '../formatters';
import type { ConsoleExtendedSnapshot } from '../types';

interface OverviewViewProps {
  data: ConsoleExtendedSnapshot;
}

export function OverviewView({ data }: OverviewViewProps) {
  const { snapshot, active_alarms } = data;
  const firingCount = active_alarms.filter((a) => a.state === 'firing').length;

  return (
    <section aria-label="Fleet Overview">
      <div className="kpi-grid">
        <div className="card">
          <div className="kpi-label">Active Forks</div>
          <div className="kpi-value">{snapshot.active_forks.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Proof Runs</div>
          <div className="kpi-value">{snapshot.recent_runs.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Firing Alarms</div>
          <div className="kpi-value">{firingCount}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Incidents</div>
          <div className="kpi-value">{snapshot.recent_incidents.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Queued VPC Jobs</div>
          <div className="kpi-value">{snapshot.queued_jobs.length}</div>
        </div>
        <div className="card">
          <div className="kpi-label">Signed Audit Receipts</div>
          <div className="kpi-value">{snapshot.recent_receipts.length}</div>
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
          <div className="kv-val">{snapshot.public_key_hex || '-'}</div>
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
                    <td className="mono">{job.worker_id ?? '-'}</td>
                    <td className="mono">{job.attempts}</td>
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
                  <td className="mono">{rcpt.created_at_utc}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
