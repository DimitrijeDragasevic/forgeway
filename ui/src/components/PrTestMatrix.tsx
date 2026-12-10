import { useMemo } from 'react';
import { Badge } from '../formatters';
import type { ConsoleNavigator } from '../navigation';
import { buildPrTestMatrixRows } from '../prLineage';
import type { ConsoleExtendedSnapshot } from '../types';

interface PrTestMatrixProps {
  data: ConsoleExtendedSnapshot;
  navigator?: ConsoleNavigator;
  activeProfileId?: string | null;
  onSelectProfile?: (profileId: string) => void;
  maxRows?: number;
}

const SAMPLE_CLI =
  'makefast profile compare --app payments-api --feature checkout-v2 --baseline main --candidate feat/checkout-v2';

/**
 * Developer-first PR Test Matrix:
 * Shows at one glance which Pull Requests / branches were tested, against which
 * Environments, using which Copy-on-Write System Forks, and against what Databases.
 */
export function PrTestMatrix({
  data,
  navigator,
  activeProfileId = null,
  onSelectProfile,
  maxRows = 8,
}: PrTestMatrixProps) {
  const rows = useMemo(() => buildPrTestMatrixRows(data), [data]);
  const visible = rows.slice(0, maxRows);

  return (
    <div className="panel-card pr-matrix-card" data-testid="pr-test-matrix">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">DEVELOPER PR TEST LINEAGE</span>
          <h3 className="panel-card-title">
            Tested Pull Requests × Environments × System Forks × Databases
          </h3>
          <p className="panel-card-subtitle">
            Every PR and branch benchmark mapped to its exact sandbox/cloud environment, Copy-on-Write fork, and isolated database clone
          </p>
        </div>
        <div className="meta-pills">
          <Badge
            label={`${rows.length} ${rows.length === 1 ? 'PR / Branch Lineage' : 'PR / Branch Lineages'}`}
            tone={rows.length > 0 ? 'info' : 'neutral'}
          />
        </div>
      </div>

      {rows.length === 0 ? (
        <div className="pr-matrix-blueprint" data-testid="pr-matrix-empty-blueprint">
          <div className="pr-blueprint-banner">
            <Badge label="NO LIVE PRS RECORDED YET · WORKFLOW BLUEPRINT" tone="neutral" />
            <span className="muted-text mono">
              Run a PR proof or branch benchmark to populate live rows below:
            </span>
          </div>
          <div className="pr-blueprint-grid">
            <div className="pr-blueprint-col">
              <span className="graph-ctx-tag graph-ctx-tag-pr mono">1 · PULL REQUEST</span>
              <strong className="mono">PR #108 · feat/branch ← main</strong>
              <span className="muted-text">Candidate commit compared against baseline main</span>
            </div>
            <div className="pr-blueprint-col">
              <span className="graph-ctx-tag graph-ctx-tag-env mono">2 · ENVIRONMENT</span>
              <strong className="mono">Sealed Sandbox / AWS Region</strong>
              <span className="muted-text">Throttled vCPU/RAM + HTTP 599 egress stub + AWS emulator</span>
            </div>
            <div className="pr-blueprint-col">
              <span className="graph-ctx-tag graph-ctx-tag-fork mono">3 · SYSTEM FORK</span>
              <strong className="mono">Tri-Fork CoW (&lt;15ms clone)</strong>
              <span className="muted-text">APFS / Btrfs / ZFS candidate fork vs Base-A &amp; Base-B controls</span>
            </div>
            <div className="pr-blueprint-col">
              <span className="graph-ctx-tag graph-ctx-tag-db mono">4 · DATABASE</span>
              <strong className="mono">PostgreSQL CoW Twin (:port)</strong>
              <span className="muted-text">Zero-copy DB clone with PII masking, SQL delta &amp; RDS sizing</span>
            </div>
          </div>
          <div className="pr-blueprint-cli">
            <code className="mono">{SAMPLE_CLI}</code>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => navigator.copyText(SAMPLE_CLI, 'PR Compare CLI Command')}
              >
                Copy CLI
              </button>
            )}
          </div>
        </div>
      ) : (
        <div className="table-wrap table-wrap-flush">
          <table>
            <thead>
              <tr>
                <th>Pull Request / Branch</th>
                <th>Environment</th>
                <th>System Fork</th>
                <th>Database</th>
                <th>Result &amp; Graphs</th>
              </tr>
            </thead>
            <tbody>
              {visible.map((row) => {
                const isActive = Boolean(
                  activeProfileId && row.profileId && activeProfileId === row.profileId
                );
                return (
                  <tr
                    key={row.key}
                    className={isActive ? 'row-highlighted' : ''}
                    data-testid={`pr-matrix-row-${row.key}`}
                  >
                    <td>
                      <div className="pr-matrix-cell">
                        <div className="pr-matrix-primary">
                          <span className="graph-ctx-tag graph-ctx-tag-pr mono">
                            {row.prBadge}
                          </span>
                          <span className="strong">{row.repoLabel}</span>
                        </div>
                        <span className="pr-matrix-sub mono tabular">{row.branchDiff}</span>
                      </div>
                    </td>
                    <td>
                      <div className="pr-matrix-cell">
                        <span className="mono strong">{row.environmentBadge}</span>
                        <span className="pr-matrix-sub mono tabular">{row.environmentDetail}</span>
                      </div>
                    </td>
                    <td>
                      <div className="pr-matrix-cell">
                        <span className="mono strong">{row.forkBadge}</span>
                        <span className="pr-matrix-sub mono tabular">{row.forkDetail}</span>
                      </div>
                    </td>
                    <td>
                      <div className="pr-matrix-cell">
                        <span className="mono strong">{row.databaseBadge}</span>
                        <span className="pr-matrix-sub mono tabular">{row.databaseDetail}</span>
                      </div>
                    </td>
                    <td>
                      <div className="pr-matrix-actions">
                        <div className="pr-matrix-verdict-col">
                          <Badge label={row.verdictLabel} tone={row.verdictTone} />
                          <span className="pr-matrix-sub mono tabular">{row.metricsSummary}</span>
                        </div>
                        <div className="row-actions-inline">
                          {row.profileId && (onSelectProfile || navigator) && (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() => {
                                if (onSelectProfile) {
                                  onSelectProfile(row.profileId!);
                                }
                                navigator?.navigate({
                                  tab: 'profiles',
                                  profileId: row.profileId!,
                                  reason: `${row.prBadge} → Empirical Graphs`,
                                });
                              }}
                            >
                              Graphs →
                            </button>
                          )}
                          {!row.profileId && row.runId && navigator && (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() =>
                                navigator.navigate({
                                  tab: 'runs',
                                  focusRunId: row.runId!,
                                  reason: `${row.prBadge} → Proof Replay`,
                                })
                              }
                            >
                              Replay →
                            </button>
                          )}
                          {row.forkId && navigator && (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() =>
                                navigator.navigate({
                                  tab: 'forks',
                                  focusForkId: row.forkId!,
                                  reason: `${row.prBadge} → Fork & DB`,
                                })
                              }
                            >
                              Fork &amp; DB →
                            </button>
                          )}
                        </div>
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
