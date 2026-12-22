import { useMemo, useState } from 'react';
import { PR_SCENARIOS, type PrScenario } from '../data/makefastData';
import { CopyButton } from './CopyButton';

export function PrGateWaterfallDemo() {
  const [scenarioId, setScenarioId] = useState<PrScenario['id']>('n-plus-one');
  const [selectedSpanId, setSelectedSpanId] = useState<string>(PR_SCENARIOS[0].spans[2].id);
  const [receiptVerified, setReceiptVerified] = useState<boolean>(false);

  const scenario = useMemo(
    () => PR_SCENARIOS.find((s) => s.id === scenarioId) ?? PR_SCENARIOS[0],
    [scenarioId]
  );

  const selectedSpan = useMemo(
    () => scenario.spans.find((sp) => sp.id === selectedSpanId) ?? scenario.spans[0],
    [scenario, selectedSpanId]
  );

  const totalDuration = useMemo(
    () => Math.max(...scenario.spans.map((sp) => sp.startMs + sp.durationMs), 1),
    [scenario]
  );

  const handleSelectScenario = (next: PrScenario) => {
    setScenarioId(next.id);
    const interestingSpan = next.spans.find((sp) => sp.status === 'fail') ?? next.spans[1] ?? next.spans[0];
    setSelectedSpanId(interestingSpan.id);
    setReceiptVerified(false);
  };

  const p99DeltaPct = Math.round(((scenario.p99CandMs - scenario.p99BaseMs) / scenario.p99BaseMs) * 100);
  const verdictTone = scenario.verdict === 'ship_ready' ? 'pill-ok' : 'pill-fail';

  return (
    <div className="demo-shell" data-testid="demo-pr-waterfall">
      <div className="demo-topbar">
        <div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 6 }}>
            Interactive Makefast Console Preview · Select a pull request to inspect its dual-fork trace
          </div>
          <div className="scenario-pills" role="tablist" aria-label="Pull request scenarios">
            {PR_SCENARIOS.map((item) => (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={item.id === scenario.id}
                className={`scenario-btn ${item.id === scenario.id ? 'active' : ''}`}
                onClick={() => handleSelectScenario(item)}
              >
                <span className={`pill ${item.verdict === 'ship_ready' ? 'pill-ok' : 'pill-fail'}`}>
                  PR #{item.prNumber}
                </span>
                <span>
                  {item.id === 'n-plus-one'
                    ? 'N+1 SQL Spike'
                    : item.id === 'ddl-lock'
                      ? 'DDL Table Lock'
                      : 'Ship Ready (-31% p99)'}
                </span>
              </button>
            ))}
          </div>
        </div>
        <span className={`pill ${verdictTone}`}>{scenario.verdictLabel}</span>
      </div>

      <div className="demo-body">
        <div
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            justifyContent: 'space-between',
            alignItems: 'baseline',
            gap: 12,
            marginBottom: 14,
          }}
        >
          <div>
            <h3 style={{ margin: 0, fontSize: 18, letterSpacing: '-0.02em' }}>
              PR #{scenario.prNumber}: {scenario.title}
            </h3>
            <div className="mono" style={{ fontSize: 12, color: 'var(--text-muted)', marginTop: 4 }}>
              main → {scenario.branch} ({scenario.commit}) · by @{scenario.author} · CoW fork in{' '}
              {scenario.forkTimeMs} ms ({scenario.forkDiskMb} MB disk)
            </div>
          </div>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={() => setReceiptVerified((v) => !v)}
          >
            {receiptVerified ? '✓ Ed25519 Receipt Verified' : 'Verify Ed25519 Receipt'}
          </button>
        </div>

        <p style={{ margin: '0 0 16px', fontSize: 14, color: 'var(--text-secondary)' }}>{scenario.summary}</p>

        {receiptVerified && (
          <div
            className="code-block"
            role="status"
            style={{
              marginTop: 0,
              marginBottom: 16,
              borderColor: 'var(--emerald-border)',
              background: 'var(--emerald-soft)',
            }}
          >
            {`✓ makefast platform receipt-verify ${scenario.receipt.id}.json\n  status:    ${scenario.receipt.verifiedAt}\n  key:       ${scenario.receipt.keyFingerprint}\n  signature: ${scenario.receipt.signature}\n  sha256:    ${scenario.receipt.payloadSha256}\n  evidence:  [${scenario.receipt.evidence.join(', ')}]`}
          </div>
        )}

        <div className="pr-kpi-grid">
          <div className="metric-box">
            <div className="metric-label">p99 Latency</div>
            <div
              className="metric-value mono"
              style={{ color: p99DeltaPct > 0 ? 'var(--rose)' : 'var(--emerald)' }}
            >
              {scenario.p99CandMs.toFixed(1)} ms
            </div>
            <div className="metric-sub mono">
              base {scenario.p99BaseMs.toFixed(1)} ms ({p99DeltaPct > 0 ? `+${p99DeltaPct}%` : `${p99DeltaPct}%`})
            </div>
          </div>

          <div className="metric-box">
            <div className="metric-label">SQL / Request</div>
            <div
              className="metric-value mono"
              style={{ color: scenario.sqlCountCand > scenario.sqlCountBase + 2 ? 'var(--rose)' : 'var(--emerald)' }}
            >
              {scenario.sqlCountCand}
            </div>
            <div className="metric-sub mono">
              was {scenario.sqlCountBase} ({scenario.sqlCountCand - scenario.sqlCountBase >= 0 ? '+' : ''}
              {scenario.sqlCountCand - scenario.sqlCountBase})
            </div>
          </div>

          <div className="metric-box">
            <div className="metric-label">DDL Table Lock</div>
            <div
              className="metric-value mono"
              style={{ color: scenario.lockDurationMs > scenario.lockBudgetMs ? 'var(--rose)' : 'var(--emerald)' }}
            >
              {scenario.lockDurationMs} ms
            </div>
            <div className="metric-sub mono">budget &le; {scenario.lockBudgetMs} ms</div>
          </div>

          <div className="metric-box">
            <div className="metric-label">Browser Diff</div>
            <div className="metric-value mono" style={{ color: 'var(--emerald)', fontSize: 16 }}>
              {scenario.screenshotMatch}
            </div>
            <div className="metric-sub">Frozen clock + PRNG</div>
          </div>

          <div className="metric-box">
            <div className="metric-label">Sizing Target</div>
            <div className="metric-value mono" style={{ fontSize: 13.5, color: 'var(--cyan)' }}>
              {scenario.recommendedTarget.split(' ')[0]}
            </div>
            <div className="metric-sub">{scenario.peakRssMb} MB peak RSS</div>
          </div>
        </div>

        <div className="pr-split-layout">
          <div className="waterfall-panel">
            <div className="panel-heading">
              <span>Distributed Trace Waterfall (Click any span)</span>
              <span className="mono">{totalDuration.toFixed(1)} ms total</span>
            </div>

            {scenario.spans.map((span) => {
              const leftPct = (span.startMs / totalDuration) * 100;
              const widthPct = Math.max((span.durationMs / totalDuration) * 100, 2.5);
              return (
                <button
                  key={span.id}
                  type="button"
                  className={`span-row ${selectedSpan.id === span.id ? 'selected' : ''}`}
                  onClick={() => setSelectedSpanId(span.id)}
                >
                  <div style={{ paddingLeft: span.depth * 14, minWidth: 0 }}>
                    <div className="span-op">{span.operation}</div>
                    <div className="span-svc mono">
                      {span.protocol} · {span.service}
                    </div>
                  </div>
                  <div className="span-track" aria-hidden="true">
                    <div
                      className={`span-bar ${span.status}`}
                      style={{ left: `${leftPct}%`, width: `${Math.min(widthPct, 100 - leftPct)}%` }}
                    />
                  </div>
                  <div
                    className="mono"
                    style={{
                      textAlign: 'right',
                      fontSize: 12,
                      color:
                        span.status === 'fail'
                          ? 'var(--rose)'
                          : span.status === 'warn'
                            ? 'var(--gold)'
                            : 'var(--emerald)',
                    }}
                  >
                    {span.durationMs.toFixed(1)} ms
                  </div>
                </button>
              );
            })}

            <div className="hot-fn-list">
              <div className="panel-heading" style={{ marginBottom: 4 }}>
                <span>V8 CPU Hot Functions (Baseline → Candidate)</span>
                <span className="mono">Zero-config probe</span>
              </div>
              {scenario.hotFunctions.map((hf) => {
                const delta = Number((hf.candidatePct - hf.baselinePct).toFixed(1));
                return (
                  <div key={hf.fn} className="hot-fn-row">
                    <div>
                      <span className="mono" style={{ fontWeight: 600 }}>
                        {hf.fn}()
                      </span>{' '}
                      <span className="mono" style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                        {hf.file}
                      </span>
                    </div>
                    <div
                      className="mono"
                      style={{
                        textAlign: 'right',
                        color: delta > 5 ? 'var(--rose)' : delta < 0 ? 'var(--emerald)' : 'var(--text-secondary)',
                      }}
                    >
                      {hf.baselinePct}% → {hf.candidatePct}% ({delta > 0 ? `+${delta}%` : `${delta}%`})
                    </div>
                  </div>
                );
              })}
            </div>
          </div>

          <div className="inspector-panel">
            <div className="panel-heading">
              <span>Span Inspector</span>
              <span
                className={`pill ${
                  selectedSpan.status === 'fail'
                    ? 'pill-fail'
                    : selectedSpan.status === 'warn'
                      ? 'pill-warn'
                      : 'pill-ok'
                }`}
              >
                {selectedSpan.protocol}
              </span>
            </div>

            <div style={{ fontWeight: 700, fontSize: 14, marginBottom: 6 }}>{selectedSpan.operation}</div>
            <p style={{ margin: 0, fontSize: 13, color: 'var(--text-secondary)' }}>{selectedSpan.detail}</p>

            <div className="meta-kv-grid">
              {selectedSpan.meta.map((item) => (
                <div key={item.label} className="meta-kv">
                  <div className="meta-kv-label">{item.label}</div>
                  <div className="meta-kv-val mono">{item.value}</div>
                </div>
              ))}
            </div>

            {selectedSpan.sqlOrSnippet && (
              <div style={{ marginTop: 12 }}>
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    marginBottom: 4,
                  }}
                >
                  <span style={{ fontSize: 11, textTransform: 'uppercase', color: 'var(--text-muted)' }}>
                    Captured Trace Payload
                  </span>
                  <CopyButton text={selectedSpan.sqlOrSnippet} label="Copy snippet" />
                </div>
                <pre className="code-block" style={{ marginTop: 4 }}>
                  {selectedSpan.sqlOrSnippet}
                </pre>
              </div>
            )}

            <div
              style={{
                marginTop: 14,
                padding: '10px 12px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-1)',
                border: '1px solid var(--border-subtle)',
                fontSize: 12.5,
                color: 'var(--text-secondary)',
              }}
            >
              <strong style={{ color: 'var(--text-primary)' }}>Machine Sizing Advice:</strong>{' '}
              {scenario.recommendedNote}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
