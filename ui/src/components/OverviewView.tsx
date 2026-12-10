import { useEffect, useId, useMemo, useState } from 'react';
import {
  Badge,
  formatDeltaPct,
  formatDurationMs,
  gateActionTone,
  riskTone,
  verdictDisplay,
} from '../formatters';
import {
  findReceiptConnections,
  scrollToElementId,
  sortProfilesNewestFirst,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildFleetGraphLineage } from '../prLineage';
import type { ConsoleExtendedSnapshot, SignedAuditReceipt } from '../types';
import { GraphContextStrip } from './GraphContextStrip';
import { ProtossRelicDeck } from './ProtossRelicDeck';
import { PrTestMatrix } from './PrTestMatrix';

interface OverviewViewProps {
  data: ConsoleExtendedSnapshot;
  onOpenFeatureLab?: (profileId: string) => void;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'overview' }> | null;
}

type JobFilterKind = 'all' | 'succeeded' | 'active' | 'failed';

export function OverviewView({
  data,
  onOpenFeatureLab,
  navigator,
  intent,
}: OverviewViewProps) {
  const { snapshot, active_alarms } = data;
  const [selectedReceipt, setSelectedReceipt] = useState<SignedAuditReceipt | null>(null);
  const [jobStatusFilter, setJobStatusFilter] = useState<JobFilterKind>('all');
  const clipBase = useId().replace(/[^a-zA-Z0-9_-]/g, '');

  useEffect(() => {
    if (!intent) return;
    if (intent.jobStatusFilter) {
      setJobStatusFilter(intent.jobStatusFilter);
    }
    if (intent.highlightSection === 'jobs') {
      scrollToElementId('overview-vpc-jobs');
    } else if (intent.highlightSection === 'receipts') {
      scrollToElementId('overview-audit-receipts');
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator]);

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
  const latestProfile = useMemo(
    () => sortProfilesNewestFirst(data.feature_profiles)[0] ?? null,
    [data.feature_profiles]
  );
  const fleetLineage = useMemo(() => buildFleetGraphLineage(data), [data]);

  const passedRuns = snapshot.recent_runs.filter((r) => r.decision.checks_passed).length;
  const blockedRuns = snapshot.recent_runs.length - passedRuns;
  const totalRuns = Math.max(1, snapshot.recent_runs.length);

  const succeededJobs = snapshot.queued_jobs.filter((j) => j.status === 'succeeded').length;
  const runningJobs = snapshot.queued_jobs.filter(
    (j) => j.status === 'running' || j.status === 'pending'
  ).length;
  const failedJobs = snapshot.queued_jobs.filter((j) => j.status === 'failed').length;
  const totalJobs = Math.max(1, snapshot.queued_jobs.length);

  const visibleJobs = useMemo(() => {
    return snapshot.queued_jobs.filter((j) => {
      if (jobStatusFilter === 'all') return true;
      if (jobStatusFilter === 'active') {
        return j.status === 'running' || j.status === 'pending';
      }
      return j.status === jobStatusFilter;
    });
  }, [snapshot.queued_jobs, jobStatusFilter]);

  const totalAlarms = Math.max(1, active_alarms.length);
  const svgW = 360;

  const openReceiptDetails = (rcpt: SignedAuditReceipt) => {
    if (navigator) {
      navigator.openReceipt(rcpt.receipt_id, 'Fleet Overview');
    } else {
      setSelectedReceipt(rcpt);
    }
  };

  return (
    <section aria-label="Fleet Overview">
      <ProtossRelicDeck
        archetype="overview"
        imageSrc="/holo/protoss-fleet-holosphere.jpg"
        eyebrow="OPERATIONS · FLEET OVERVIEW"
        title={`${snapshot.project_name} — Fleet Summary`}
        subtitle="Live Copy-on-Write twins, deterministic proof runs, SLO posture, and VPC worker queue"
        alertMode={firingCount > 0}
        metrics={[
          {
            label: 'CoW Forks',
            value: String(snapshot.active_forks.length),
            sub: 'network-sealed',
            tone: 'cyan',
          },
          {
            label: 'Proof Runs',
            value: `${passedRuns}/${snapshot.recent_runs.length}`,
            sub: blockedRuns > 0 ? `${blockedRuns} blocked` : 'all verified',
            tone: blockedRuns > 0 ? 'crimson' : 'gold',
          },
          {
            label: 'SLO Posture',
            value: firingCount > 0 ? `${firingCount} firing` : 'healthy',
            sub: `${active_alarms.length} tracked`,
            tone: firingCount > 0 ? 'crimson' : 'cyan',
          },
          {
            label: 'VPC Queue',
            value: String(snapshot.queued_jobs.length),
            sub: `${runningJobs} active`,
            tone: 'gold',
          },
        ]}
      />

      <PrTestMatrix
        data={data}
        navigator={navigator}
        activeProfileId={latestProfile?.profile_id ?? null}
        onSelectProfile={onOpenFeatureLab}
      />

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
          <div className="meta-pills">
            {onOpenFeatureLab && (
              <button
                type="button"
                className="btn-accent"
                onClick={() => onOpenFeatureLab(latestProfile.profile_id)}
              >
                Open Feature Lab
              </button>
            )}
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'profiles',
                    profileId: latestProfile.profile_id,
                    focusSection: 'cost',
                    reason: 'Fleet Overview → AWS Cost Studio',
                  })
                }
              >
                AWS Cost Studio →
              </button>
            )}
          </div>
        </div>
      )}

      <div className="kpi-grid">
        <button
          type="button"
          className="card card-interactive"
          onClick={() =>
            navigator?.navigate({
              tab: 'forks',
              reason: `Inspecting ${snapshot.active_forks.length} active CoW forks`,
            })
          }
        >
          <div className="kpi-head-row">
            <div className="kpi-label">Active Forks</div>
            <span className="kpi-arrow" aria-hidden="true">→</span>
          </div>
          <div className="kpi-value tabular">{snapshot.active_forks.length}</div>
        </button>

        <button
          type="button"
          className="card card-interactive"
          onClick={() =>
            navigator?.navigate({
              tab: 'runs',
              reason: `Reviewing ${snapshot.recent_runs.length} recent proof runs`,
            })
          }
        >
          <div className="kpi-head-row">
            <div className="kpi-label">Proof Runs</div>
            <span className="kpi-arrow" aria-hidden="true">→</span>
          </div>
          <div className="kpi-value tabular">{snapshot.recent_runs.length}</div>
        </button>

        <button
          type="button"
          className="card card-interactive"
          onClick={() =>
            navigator?.navigate({
              tab: 'alarms',
              stateFilter: firingCount > 0 ? 'firing' : 'all',
              focusSection: 'alarms',
              reason:
                firingCount > 0
                  ? `Triaging ${firingCount} firing SLO alarms`
                  : 'Inspecting Alarms & On-Call',
            })
          }
        >
          <div className="kpi-head-row">
            <div className="kpi-label">Firing Alarms</div>
            <span className="kpi-arrow" aria-hidden="true">→</span>
          </div>
          <div className={`kpi-value tabular ${firingCount > 0 ? 'kpi-danger' : ''}`}>
            {firingCount}
          </div>
        </button>

        <button
          type="button"
          className="card card-interactive"
          onClick={() =>
            navigator?.navigate({
              tab: 'alarms',
              focusSection: 'incidents',
              reason: `Inspecting ${snapshot.recent_incidents.length} incident reproductions`,
            })
          }
        >
          <div className="kpi-head-row">
            <div className="kpi-label">Incidents</div>
            <span className="kpi-arrow" aria-hidden="true">→</span>
          </div>
          <div className="kpi-value tabular">{snapshot.recent_incidents.length}</div>
        </button>

        <button
          type="button"
          className="card card-interactive"
          onClick={() => {
            setJobStatusFilter('all');
            scrollToElementId('overview-vpc-jobs');
          }}
        >
          <div className="kpi-head-row">
            <div className="kpi-label">Queued VPC Jobs</div>
            <span className="kpi-arrow" aria-hidden="true">↓</span>
          </div>
          <div className="kpi-value tabular">{snapshot.queued_jobs.length}</div>
        </button>

        <button
          type="button"
          className="card card-interactive"
          onClick={() => scrollToElementId('overview-audit-receipts')}
        >
          <div className="kpi-head-row">
            <div className="kpi-label">Verified Test Proofs</div>
            <span className="kpi-arrow" aria-hidden="true">↓</span>
          </div>
          <div className="kpi-value tabular">{snapshot.recent_receipts.length}</div>
        </button>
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

        <GraphContextStrip lineage={fleetLineage} navigator={navigator} compact />

        <div className="fleet-dist-grid">
          <div className="fleet-dist-item">
            <div className="hw-bar-head">
              <span className="hw-label">Proof Gate Verdicts</span>
              <span className="hw-metric mono tabular">{`${passedRuns} pass • ${blockedRuns} blocked`}</span>
            </div>
            <svg viewBox={`0 0 ${svgW} 18`} className="dist-bar-svg" role="group" aria-label="Proof gate verdict distribution">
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
                      role={navigator ? 'button' : undefined}
                      tabIndex={navigator && passedRuns > 0 ? 0 : undefined}
                      aria-label={`Filter ${passedRuns} passing proof runs`}
                      className={navigator ? 'svg-bar-ok svg-clickable' : 'svg-bar-ok'}
                      onClick={() =>
                        navigator?.navigate({
                          tab: 'runs',
                          statusFilter: 'pass',
                          reason: 'Fleet Health → Passing Proof Runs',
                        })
                      }
                      onKeyDown={(e) => {
                        if (navigator && (e.key === 'Enter' || e.key === ' ')) {
                          e.preventDefault();
                          navigator.navigate({
                            tab: 'runs',
                            statusFilter: 'pass',
                            reason: 'Fleet Health → Passing Proof Runs',
                          });
                        }
                      }}
                    >
                      <title>{`Passed: ${passedRuns} (click to filter)`}</title>
                    </rect>
                    <rect
                      x={(passedRuns / totalRuns) * svgW}
                      y="2"
                      width={(blockedRuns / totalRuns) * svgW}
                      height="14"
                      role={navigator ? 'button' : undefined}
                      tabIndex={navigator && blockedRuns > 0 ? 0 : undefined}
                      aria-label={`Filter ${blockedRuns} blocked proof runs`}
                      className={navigator ? 'svg-bar-regressed svg-clickable' : 'svg-bar-regressed'}
                      onClick={() =>
                        navigator?.navigate({
                          tab: 'runs',
                          statusFilter: 'regression',
                          reason: 'Fleet Health → Blocked / Regressed Proof Runs',
                        })
                      }
                      onKeyDown={(e) => {
                        if (navigator && (e.key === 'Enter' || e.key === ' ')) {
                          e.preventDefault();
                          navigator.navigate({
                            tab: 'runs',
                            statusFilter: 'regression',
                            reason: 'Fleet Health → Blocked / Regressed Proof Runs',
                          });
                        }
                      }}
                    >
                      <title>{`Blocked: ${blockedRuns} (click to filter)`}</title>
                    </rect>
                  </>
                )}
              </g>
            </svg>
            {navigator && (
              <div className="dist-action-links">
                <button
                  type="button"
                  className="inline-link-btn"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'runs',
                      statusFilter: blockedRuns > 0 ? 'regression' : 'all',
                      reason:
                        blockedRuns > 0
                          ? 'Inspecting blocked proof runs'
                          : 'Inspecting proof runs',
                    })
                  }
                >
                  {blockedRuns > 0 ? `Inspect ${blockedRuns} Blocked →` : 'Open Proof Runs →'}
                </button>
              </div>
            )}
          </div>

          <div className="fleet-dist-item">
            <div className="hw-bar-head">
              <span className="hw-label">SLO Alarm Posture</span>
              <span className="hw-metric mono tabular">
                {`${firingCount} firing • ${ackedCount} acked • ${resolvedCount} resolved`}
              </span>
            </div>
            <svg viewBox={`0 0 ${svgW} 18`} className="dist-bar-svg" role="group" aria-label="SLO alarm posture distribution">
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
                      role={navigator ? 'button' : undefined}
                      tabIndex={navigator && firingCount > 0 ? 0 : undefined}
                      aria-label={`Triage ${firingCount} firing alarms`}
                      className={navigator ? 'svg-bar-regressed svg-clickable' : 'svg-bar-regressed'}
                      onClick={() =>
                        navigator?.navigate({
                          tab: 'alarms',
                          stateFilter: 'firing',
                          reason: 'Fleet Health → Firing Alarms',
                        })
                      }
                      onKeyDown={(e) => {
                        if (navigator && (e.key === 'Enter' || e.key === ' ')) {
                          e.preventDefault();
                          navigator.navigate({
                            tab: 'alarms',
                            stateFilter: 'firing',
                            reason: 'Fleet Health → Firing Alarms',
                          });
                        }
                      }}
                    >
                      <title>{`Firing: ${firingCount} (click to triage)`}</title>
                    </rect>
                    <rect
                      x={(firingCount / totalAlarms) * svgW}
                      y="2"
                      width={(ackedCount / totalAlarms) * svgW}
                      height="14"
                      role={navigator ? 'button' : undefined}
                      tabIndex={navigator && ackedCount > 0 ? 0 : undefined}
                      aria-label={`Filter ${ackedCount} acknowledged alarms`}
                      className={navigator ? 'svg-bar-warn svg-clickable' : 'svg-bar-warn'}
                      onClick={() =>
                        navigator?.navigate({
                          tab: 'alarms',
                          stateFilter: 'acknowledged',
                          reason: 'Fleet Health → Acknowledged Alarms',
                        })
                      }
                      onKeyDown={(e) => {
                        if (navigator && (e.key === 'Enter' || e.key === ' ')) {
                          e.preventDefault();
                          navigator.navigate({
                            tab: 'alarms',
                            stateFilter: 'acknowledged',
                            reason: 'Fleet Health → Acknowledged Alarms',
                          });
                        }
                      }}
                    >
                      <title>{`Acknowledged: ${ackedCount} (click to filter)`}</title>
                    </rect>
                    <rect
                      x={((firingCount + ackedCount) / totalAlarms) * svgW}
                      y="2"
                      width={(resolvedCount / totalAlarms) * svgW}
                      height="14"
                      role={navigator ? 'button' : undefined}
                      tabIndex={navigator && resolvedCount > 0 ? 0 : undefined}
                      aria-label={`Filter ${resolvedCount} resolved alarms`}
                      className={navigator ? 'svg-bar-ok svg-clickable' : 'svg-bar-ok'}
                      onClick={() =>
                        navigator?.navigate({
                          tab: 'alarms',
                          stateFilter: 'resolved',
                          reason: 'Fleet Health → Resolved Alarms',
                        })
                      }
                      onKeyDown={(e) => {
                        if (navigator && (e.key === 'Enter' || e.key === ' ')) {
                          e.preventDefault();
                          navigator.navigate({
                            tab: 'alarms',
                            stateFilter: 'resolved',
                            reason: 'Fleet Health → Resolved Alarms',
                          });
                        }
                      }}
                    >
                      <title>{`Resolved: ${resolvedCount} (click to filter)`}</title>
                    </rect>
                  </>
                )}
              </g>
            </svg>
            {navigator && (
              <div className="dist-action-links">
                <button
                  type="button"
                  className="inline-link-btn"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'alarms',
                      stateFilter: firingCount > 0 ? 'firing' : 'all',
                      reason: 'Fleet Health → Alarms & On-Call',
                    })
                  }
                >
                  {firingCount > 0 ? `Triage ${firingCount} Firing →` : 'Open Alarms & On-Call →'}
                </button>
              </div>
            )}
          </div>

          <div className="fleet-dist-item">
            <div className="hw-bar-head">
              <span className="hw-label">VPC Worker Jobs</span>
              <span className="hw-metric mono tabular">
                {`${succeededJobs} ok • ${runningJobs} active • ${failedJobs} failed`}
              </span>
            </div>
            <svg viewBox={`0 0 ${svgW} 18`} className="dist-bar-svg" role="group" aria-label="VPC worker job status distribution">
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
                      role="button"
                      tabIndex={succeededJobs > 0 ? 0 : -1}
                      aria-label={`Filter ${succeededJobs} succeeded VPC jobs`}
                      className="svg-bar-ok svg-clickable"
                      onClick={() => {
                        setJobStatusFilter('succeeded');
                        scrollToElementId('overview-vpc-jobs');
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setJobStatusFilter('succeeded');
                          scrollToElementId('overview-vpc-jobs');
                        }
                      }}
                    >
                      <title>{`Succeeded: ${succeededJobs} (click to filter)`}</title>
                    </rect>
                    <rect
                      x={(succeededJobs / totalJobs) * svgW}
                      y="2"
                      width={(runningJobs / totalJobs) * svgW}
                      height="14"
                      role="button"
                      tabIndex={runningJobs > 0 ? 0 : -1}
                      aria-label={`Filter ${runningJobs} active VPC jobs`}
                      className="svg-bar-candidate svg-clickable"
                      onClick={() => {
                        setJobStatusFilter('active');
                        scrollToElementId('overview-vpc-jobs');
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setJobStatusFilter('active');
                          scrollToElementId('overview-vpc-jobs');
                        }
                      }}
                    >
                      <title>{`Active/Pending: ${runningJobs} (click to filter)`}</title>
                    </rect>
                    <rect
                      x={((succeededJobs + runningJobs) / totalJobs) * svgW}
                      y="2"
                      width={(failedJobs / totalJobs) * svgW}
                      height="14"
                      role="button"
                      tabIndex={failedJobs > 0 ? 0 : -1}
                      aria-label={`Filter ${failedJobs} failed VPC jobs`}
                      className="svg-bar-regressed svg-clickable"
                      onClick={() => {
                        setJobStatusFilter('failed');
                        scrollToElementId('overview-vpc-jobs');
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setJobStatusFilter('failed');
                          scrollToElementId('overview-vpc-jobs');
                        }
                      }}
                    >
                      <title>{`Failed: ${failedJobs} (click to filter)`}</title>
                    </rect>
                  </>
                )}
              </g>
            </svg>
            <div className="dist-action-links">
              <button
                type="button"
                className="inline-link-btn"
                onClick={() => {
                  setJobStatusFilter(failedJobs > 0 ? 'failed' : 'all');
                  scrollToElementId('overview-vpc-jobs');
                }}
              >
                {failedJobs > 0 ? `Filter ${failedJobs} Failed Jobs ↓` : 'View VPC Jobs Below ↓'}
              </button>
            </div>
          </div>
        </div>
      </div>

      <div className="kv-grid">
        <div className="card kv-action-card">
          <div>
            <div className="kv-key">Project &amp; Approval Mode</div>
            <div className="kv-val">
              {`${snapshot.project_name} (${snapshot.approval_mode.toUpperCase()})`}
            </div>
          </div>
          {navigator && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() =>
                navigator.navigate({
                  tab: 'approvals',
                  reason: `Inspecting ${snapshot.approval_mode.toUpperCase()} approval gate & change log`,
                })
              }
            >
              Approvals →
            </button>
          )}
        </div>

        <div className="card kv-action-card">
          <div>
            <div className="kv-key">Cloud Target</div>
            <div className="kv-val">
              <Badge
                label={(snapshot.cloud ?? 'local').toUpperCase()}
                tone={snapshot.cloud ? 'info' : 'ok'}
              />
            </div>
          </div>
          {navigator && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() =>
                navigator.navigate({
                  tab: 'aws',
                  reason: 'Fleet Overview → AWS Cloud & Edge',
                })
              }
            >
              AWS Cloud →
            </button>
          )}
        </div>

        <div className="card kv-action-card">
          <div style={{ minWidth: 0 }}>
            <div className="kv-key">Ed25519 Verifying Key</div>
            <div className="kv-val">{snapshot.public_key_hex || '—'}</div>
          </div>
          {navigator && snapshot.public_key_hex && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() =>
                navigator.copyText(snapshot.public_key_hex, 'Ed25519 Verifying Key')
              }
            >
              Copy Key
            </button>
          )}
        </div>
      </div>

      <div id="overview-vpc-jobs" className="section-header">
        <h2 className="section-title">Queued VPC Control Plane Jobs</h2>
        {snapshot.queued_jobs.length > 0 && (
          <div className="filter-pills" role="group" aria-label="Filter VPC jobs by status">
            {(
              [
                { id: 'all', label: 'All' },
                { id: 'active', label: 'Active' },
                { id: 'succeeded', label: 'Succeeded' },
                { id: 'failed', label: 'Failed' },
              ] as const
            ).map((opt) => (
              <button
                key={opt.id}
                type="button"
                className={`filter-pill ${jobStatusFilter === opt.id ? 'filter-pill-active' : ''}`}
                aria-pressed={jobStatusFilter === opt.id}
                onClick={() => setJobStatusFilter(opt.id)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        )}
      </div>
      <div className="table-wrap">
        {snapshot.queued_jobs.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No queued VPC control jobs.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({ tab: 'runs', reason: 'Checking Proof Runs' })
                  }
                >
                  View Proof Runs →
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({ tab: 'aws', reason: 'Checking AWS Cloud & Edge' })
                  }
                >
                  Open AWS Cloud &amp; Edge →
                </button>
              </div>
            )}
          </div>
        ) : visibleJobs.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No VPC jobs match the selected status filter.</div>
            <div className="empty-actions">
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => setJobStatusFilter('all')}
              >
                Reset Job Filter
              </button>
            </div>
          </div>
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
                {navigator && <th>Next Step</th>}
              </tr>
            </thead>
            <tbody>
              {visibleJobs.map((job) => {
                const repoPr = job.pr_number ? `${job.repo}#${job.pr_number}` : job.repo;
                const tone =
                  job.status === 'succeeded'
                    ? 'ok'
                    : job.status === 'failed'
                      ? 'err'
                      : 'warn';
                const jobShaPrefix = job.commit_sha.trim().slice(0, 8);
                const matchingRun = snapshot.recent_runs.find(
                  (r) =>
                    r.repo === job.repo &&
                    ((job.pr_number !== null && r.pr_number === job.pr_number) ||
                      (jobShaPrefix.length >= 7 && r.candidate_commit.startsWith(jobShaPrefix)))
                );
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
                    {navigator && (
                      <td>
                        <div className="row-actions-inline">
                          {job.kind === 'incident_repro' ? (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() =>
                                navigator.navigate({
                                  tab: 'alarms',
                                  focusSection: 'incidents',
                                  reason: `Job ${job.job_id} → Incident Reproductions`,
                                })
                              }
                            >
                              View Incident →
                            </button>
                          ) : matchingRun ? (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() =>
                                navigator.navigate({
                                  tab: 'runs',
                                  focusRunId: matchingRun.run_id,
                                  searchQuery: matchingRun.run_id,
                                  reason: `Job ${job.job_id} → Proof Run ${matchingRun.run_id}`,
                                })
                              }
                            >
                              Proof Run →
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() =>
                                navigator.navigate({
                                  tab: 'runs',
                                  searchQuery: job.pr_number ? String(job.pr_number) : job.repo,
                                  reason: `Job ${job.job_id} → Proof Runs`,
                                })
                              }
                            >
                              Track Run →
                            </button>
                          )}
                          {job.pr_number !== null && (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() =>
                                navigator.navigate({
                                  tab: 'approvals',
                                  prefill: {
                                    repo: job.repo,
                                    prNumber: job.pr_number!,
                                    commitSha: job.commit_sha,
                                    sourceLabel: `VPC Job ${job.job_id}`,
                                    runId: matchingRun?.run_id,
                                  },
                                  reason: `Job ${job.job_id} → Review ${repoPr}`,
                                })
                              }
                            >
                              Review PR →
                            </button>
                          )}
                        </div>
                      </td>
                    )}
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>

      <div id="overview-audit-receipts" className="section-header">
        <div>
          <h2 className="section-title">Verified PR Test Certificates</h2>
          <p className="panel-card-subtitle">
            Tamper-proof cryptographic proofs automatically signed when a PR finishes fork &amp; traffic replay testing
          </p>
        </div>
      </div>
      <div className="table-wrap">
        {snapshot.recent_receipts.length === 0 ? (
          <div className="empty-with-actions">
            <div className="empty">No verified PR test certificates recorded yet.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({ tab: 'profiles', reason: 'Checking Feature Lab profiles' })
                  }
                >
                  Open Feature Lab →
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({ tab: 'approvals', reason: 'Checking Change Log' })
                  }
                >
                  View Approvals &amp; Change Log →
                </button>
              </div>
            )}
          </div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Certificate ID</th>
                <th>Tested PR / Service</th>
                <th>Payload SHA-256</th>
                <th>Compliance</th>
                <th>Test Verdict</th>
                <th>Created At</th>
                <th>Proof</th>
              </tr>
            </thead>
            <tbody>
              {snapshot.recent_receipts.map((rcpt) => {
                const conn = findReceiptConnections(data, rcpt.receipt_id);
                const prOrService = conn.run
                  ? `${conn.run.pr_number ? `PR #${conn.run.pr_number} · ` : ''}${conn.run.repo}`
                  : conn.profile
                    ? `${conn.profile.app_name} (${conn.profile.candidate_ref})`
                    : conn.changelogEntry
                      ? `${conn.changelogEntry.pr_number ? `PR #${conn.changelogEntry.pr_number} · ` : ''}${conn.changelogEntry.repo}`
                      : snapshot.project_name;
                return (
                  <tr key={rcpt.receipt_id}>
                    <td className="mono">{rcpt.receipt_id}</td>
                    <td className="mono strong">{prOrService}</td>
                    <td className="mono">{rcpt.statement_sha256.slice(0, 20)}</td>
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
                        aria-label="Inspect DSSE"
                        onClick={() => openReceiptDetails(rcpt)}
                      >
                        View Proof
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>

      {/* Standalone fallback DSSE Modal when OverviewView is mounted without App navigator */}
      {!navigator && selectedReceipt && (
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
