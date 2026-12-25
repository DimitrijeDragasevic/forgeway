import { useEffect, useState } from 'react';
import { PII_SAMPLE_RECORDS, SUBSET_SCHEMA_TABLES } from '../data/forgewayData';
import { CopyButton } from './CopyButton';

const SUBSET_STAGES = [
  { id: 1, title: '1. Read-Only TX', desc: 'REPEATABLE READ READ ONLY on Aurora reader' },
  { id: 2, title: '2. Lookup Tables', desc: '100% of tables <= 100 rows kept intact' },
  { id: 3, title: '3. 1% Upward FK Walk', desc: 'Deterministic sample + 0 orphan foreign keys' },
  { id: 4, title: '4. Sequence Sync', desc: 'Resets Postgres serial/identity sequences' },
  { id: 5, title: '5. PII Masking', desc: 'Replaces emails, phones & keys deterministically' },
];

const SUBSET_CMD = `forgeway fork subset \\
  --source-url "postgresql://readonly@prod-aurora.cluster-ro.us-east-1.rds.amazonaws.com:5432/app" \\
  --target-dir ./golden-1pct \\
  --percent 1.0`;

export function SubsetScrubberDemo() {
  const [completedStage, setCompletedStage] = useState<number>(5);
  const [isRunning, setIsRunning] = useState<boolean>(false);
  const [maskPii, setMaskPii] = useState<boolean>(true);

  useEffect(() => {
    if (!isRunning) return;
    if (completedStage >= 5) {
      setIsRunning(false);
      return;
    }
    const timer = window.setTimeout(() => {
      setCompletedStage((prev) => prev + 1);
    }, 360);
    return () => window.clearTimeout(timer);
  }, [isRunning, completedStage]);

  const handleRunSubset = () => {
    setCompletedStage(1);
    setIsRunning(true);
  };

  return (
    <div className="demo-shell" data-testid="demo-subset-scrubber">
      <div className="demo-topbar">
        <div>
          <strong style={{ fontSize: 15 }}>1% FK-Preserving Postgres Subsetter &amp; PII Scrubber</strong>
          <div style={{ fontSize: 12.5, color: 'var(--text-muted)', marginTop: 2 }}>
            Shrink a 120 GB production Aurora database into a 1.24 GB golden local image with 0 broken foreign keys
          </div>
        </div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={() => setMaskPii((m) => !m)}
            aria-pressed={maskPii}
          >
            {maskPii ? '🔒 PII Masking: ON (Default)' : '⚠️ PII Masking: OFF (Raw Prod)'}
          </button>
          <button type="button" className="btn btn-primary btn-sm" onClick={handleRunSubset}>
            {isRunning ? 'Extracting 1%...' : '▶ Simulate 1% Extraction'}
          </button>
        </div>
      </div>

      <div className="demo-body">
        <div className="subset-stage-bar">
          {SUBSET_STAGES.map((stage) => {
            const done = completedStage >= stage.id;
            return (
              <div key={stage.id} className={`subset-stage ${done ? 'done' : ''}`}>
                <div style={{ fontWeight: 700, marginBottom: 4 }}>
                  {done ? '✓ ' : '○ '}
                  {stage.title}
                </div>
                <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>{stage.desc}</div>
              </div>
            );
          })}
        </div>

        <div className="pr-split-layout">
          <div className="waterfall-panel">
            <div className="panel-heading">
              <span>Relational Graph Integrity (120.0 GB → 1.24 GB)</span>
              <span className="pill pill-ok">0 Orphan FKs</span>
            </div>
            <table className="data-table">
              <thead>
                <tr>
                  <th>Table</th>
                  <th>Prod Rows</th>
                  <th>1% Subset</th>
                  <th>Rule &amp; FK Check</th>
                </tr>
              </thead>
              <tbody>
                {SUBSET_SCHEMA_TABLES.map((row) => (
                  <tr key={row.table}>
                    <td className="mono" style={{ fontWeight: 650 }}>
                      {row.table}
                    </td>
                    <td className="mono" style={{ color: 'var(--text-muted)' }}>
                      {row.prodRows.toLocaleString()}
                    </td>
                    <td className="mono" style={{ color: 'var(--emerald)', fontWeight: 650 }}>
                      {completedStage >= 3 ? row.subsetRows.toLocaleString() : '—'}
                    </td>
                    <td>
                      <div style={{ fontSize: 12.5 }}>{row.rule}</div>
                      <div className="mono" style={{ fontSize: 11, color: 'var(--cyan)' }}>
                        {row.fkStatus}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          <div className="inspector-panel" style={{ minWidth: 0 }}>
            <div className="panel-heading">
              <span>
                Live PII Masking Preview (<span className="mono">users</span> table)
              </span>
              <span className={`pill ${maskPii ? 'pill-ok' : 'pill-fail'}`}>
                {maskPii ? 'Scrubbed & FK-Valid' : 'Unmasked Prod'}
              </span>
            </div>
            <p style={{ margin: '0 0 10px', fontSize: 12.5, color: 'var(--text-secondary)' }}>
              Primary and foreign keys (<span className="mono">id</span>, <span className="mono">org_id</span>) stay
              identical so every join works—while names, emails, phones, and API keys are deterministically replaced.
            </p>
            <div style={{ overflowX: 'auto' }}>
              <table className="data-table" style={{ tableLayout: 'fixed', width: '100%' }}>
                <thead>
                  <tr>
                    <th style={{ width: '24%' }}>Key / FK</th>
                    <th style={{ width: '43%' }}>Email</th>
                    <th style={{ width: '33%' }}>API Token</th>
                  </tr>
                </thead>
                <tbody>
                  {PII_SAMPLE_RECORDS.map((rec) => (
                    <tr key={rec.id}>
                      <td className="mono" style={{ fontSize: 11, wordBreak: 'break-word' }}>
                        <div>{rec.id}</div>
                        <div style={{ color: 'var(--text-muted)' }}>{rec.orgId}</div>
                      </td>
                      <td
                        className="mono"
                        style={{
                          fontSize: 11,
                          wordBreak: 'break-word',
                          color: maskPii ? 'var(--emerald)' : 'var(--rose)',
                        }}
                      >
                        {maskPii ? rec.maskedEmail : rec.rawEmail}
                      </td>
                      <td
                        className="mono"
                        style={{
                          fontSize: 11,
                          wordBreak: 'break-word',
                          color: maskPii ? 'var(--cyan)' : 'var(--rose)',
                        }}
                      >
                        {maskPii ? rec.maskedApiKey : rec.rawApiKey}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            <div style={{ marginTop: 14 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <span style={{ fontSize: 11, textTransform: 'uppercase', color: 'var(--text-muted)' }}>
                  Extract Once, Then Fork Locally in 33 ms
                </span>
                <CopyButton text={SUBSET_CMD} label="Copy CLI" />
              </div>
              <pre className="code-block" style={{ marginTop: 6 }}>
                $ {SUBSET_CMD}
              </pre>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
