import { useEffect, useState } from 'react';
import { STORAGE_BACKENDS, type StorageBackendSpec } from '../data/forgewayData';
import { CopyButton } from './CopyButton';

function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 61_000) return `${(Math.round(ms / 100) / 10).toFixed(1)} s`;
  const totalSecs = Math.round(ms / 1000);
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  return secs === 0 ? `${mins}m` : `${mins}m ${secs}s`;
}

export function ForkRaceSimulator() {
  const [dbGb, setDbGb] = useState<number>(10);
  const [dailyPrs, setDailyPrs] = useState<number>(30);
  const [backendId, setBackendId] = useState<StorageBackendSpec['id']>('btrfs');
  const [raceRunning, setRaceRunning] = useState<boolean>(false);
  const [raceRunId, setRaceRunId] = useState<number>(0);
  const [raceProgress, setRaceProgress] = useState<{ oldPct: number; fastPct: number }>({
    oldPct: 100,
    fastPct: 100,
  });

  const backend = STORAGE_BACKENDS.find((b) => b.id === backendId) ?? STORAGE_BACKENDS[0];

  // Anchored directly to measured 10 GB Apple M4 Max baseline: 60.65 s pg_dump|pg_restore vs 33.1 ms Btrfs CoW snapshot (1,832× faster)
  const oldRestoreMs = dbGb * 6065;
  // CoW metadata snapshot scales minimally with size (anchored at 10 GB so 10 GB renders exact measured figure)
  const sizeRatioLog = Math.log2(Math.max(dbGb, 1) / 10);
  const forgewayMs =
    backend.id === 'aurora'
      ? Math.max(100, backend.baseCopyMsAt10Gb + sizeRatioLog * 180)
      : Math.max(10, backend.baseCopyMsAt10Gb + sizeRatioLog * 2.5);

  const speedup = Math.max(1, Math.round(oldRestoreMs / forgewayMs));
  const monthlyForks = dailyPrs * 22;
  const hoursSavedPerMonth = (((oldRestoreMs - forgewayMs) * monthlyForks) / 3_600_000).toFixed(1);
  const oldDiskPerForkGb = dbGb;
  const forgewayDiskPerForkMb = backend.extraDiskMb;
  const diskSavedPerDayGb = Math.max(0, dailyPrs * (oldDiskPerForkGb - forgewayDiskPerForkMb / 1024));

  useEffect(() => {
    if (!raceRunning) return;
    let frame = 0;
    const totalFrames = 36;
    const timer = window.setInterval(() => {
      frame += 1;
      // Forgeway finishes in frame 2; pg_dump crawls across all frames
      const fastPct = Math.min(100, (frame / 2) * 100);
      const oldPct = Math.min(100, (frame / totalFrames) * 100);
      setRaceProgress({ oldPct, fastPct });
      if (frame >= totalFrames) {
        window.clearInterval(timer);
        setRaceRunning(false);
      }
    }, 55);
    return () => window.clearInterval(timer);
  }, [raceRunning, raceRunId]);

  const startRace = () => {
    setRaceProgress({ oldPct: 0, fastPct: 0 });
    setRaceRunning(true);
    setRaceRunId((n) => n + 1);
  };

  const generatedCmd = backend.cliCommand(dbGb);

  return (
    <div className="demo-shell" data-testid="demo-fork-race">
      <div className="demo-topbar">
        <div>
          <strong style={{ fontSize: 15 }}>Copy-on-Write Fork Race &amp; CI Time-Saved Simulator</strong>
          <div style={{ fontSize: 12.5, color: 'var(--text-muted)', marginTop: 2 }}>
            Anchored to verified Apple M4 Max measurements (<span className="mono">60.7 s</span> pg_dump vs{' '}
            <span className="mono">33 ms</span> CoW snapshot at 10 GB)
          </div>
        </div>
        <button type="button" className="btn btn-primary btn-sm" onClick={startRace} disabled={raceRunning}>
          {raceRunning ? 'Racing...' : '▶ Run Live Race'}
        </button>
      </div>

      <div className="demo-body">
        <div className="calc-grid">
          <div className="control-card">
            <div className="slider-group">
              <label htmlFor="db-size-slider">
                <span>PostgreSQL Database Size</span>
                <span className="mono" style={{ color: 'var(--emerald)' }}>
                  {dbGb} GB
                </span>
              </label>
              <input
                id="db-size-slider"
                type="range"
                min={1}
                max={250}
                step={1}
                value={dbGb}
                onChange={(e) => setDbGb(Number(e.target.value))}
              />
              <div
                className="mono"
                style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-muted)' }}
              >
                <span>1 GB</span>
                <span>10 GB (measured)</span>
                <span>250 GB</span>
              </div>
            </div>

            <div className="slider-group">
              <label htmlFor="daily-prs-slider">
                <span>PR / Agent Forks per Day</span>
                <span className="mono" style={{ color: 'var(--cyan)' }}>
                  {dailyPrs} forks/day
                </span>
              </label>
              <input
                id="daily-prs-slider"
                type="range"
                min={5}
                max={150}
                step={5}
                value={dailyPrs}
                onChange={(e) => setDailyPrs(Number(e.target.value))}
              />
            </div>

            <div>
              <div style={{ fontSize: 13, fontWeight: 600, marginBottom: 8 }}>Storage Backend</div>
              <div className="backend-grid">
                {STORAGE_BACKENDS.map((b) => (
                  <button
                    key={b.id}
                    type="button"
                    className={`backend-btn ${b.id === backend.id ? 'active' : ''}`}
                    onClick={() => setBackendId(b.id)}
                  >
                    <div style={{ fontSize: 13, fontWeight: 650 }}>{b.name}</div>
                    <div style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>{b.platform}</div>
                  </button>
                ))}
              </div>
              <p style={{ margin: '10px 0 0', fontSize: 12, color: 'var(--text-muted)' }}>
                {backend.writePenaltyNote}
              </p>
            </div>
          </div>

          <div className="race-card">
            <div className="race-lane">
              <div className="race-lane-top">
                <span style={{ fontWeight: 650 }}>
                  Old Way <span className="mono" style={{ color: 'var(--text-muted)' }}>(pg_dump | pg_restore)</span>
                </span>
                <span className="mono" style={{ color: 'var(--rose)', fontWeight: 700 }}>
                  {formatDuration(oldRestoreMs)} · {oldDiskPerForkGb} GB copied
                </span>
              </div>
              <div className="race-bar-track">
                <div
                  className="race-bar-fill old"
                  style={{ width: `${raceRunning ? raceProgress.oldPct : 100}%` }}
                />
              </div>
            </div>

            <div className="race-lane">
              <div className="race-lane-top">
                <span style={{ fontWeight: 650 }}>
                  Forgeway <span className="mono" style={{ color: 'var(--emerald)' }}>({backend.name})</span>
                </span>
                <span className="mono" style={{ color: 'var(--emerald)', fontWeight: 700 }}>
                  {formatDuration(forgewayMs)} · {forgewayDiskPerForkMb} MB delta
                </span>
              </div>
              <div className="race-bar-track">
                <div
                  className="race-bar-fill fast"
                  style={{
                    width: `${
                      raceRunning
                        ? raceProgress.fastPct
                        : Math.max(2.5, Math.min(100, (forgewayMs / oldRestoreMs) * 100 * 12))
                    }%`,
                  }}
                />
              </div>
            </div>

            <div className="hero-metric-row">
              <div className="metric-box">
                <div className="metric-label">Speedup</div>
                <div className="metric-value mono" style={{ color: 'var(--emerald)' }}>
                  {speedup.toLocaleString()}×
                </div>
                <div className="metric-sub">faster per fork</div>
              </div>
              <div className="metric-box">
                <div className="metric-label">CI Wait Saved</div>
                <div className="metric-value mono" style={{ color: 'var(--cyan)' }}>
                  {hoursSavedPerMonth} h
                </div>
                <div className="metric-sub">saved / month</div>
              </div>
              <div className="metric-box">
                <div className="metric-label">Disk Avoided</div>
                <div className="metric-value mono" style={{ color: 'var(--gold)' }}>
                  {diskSavedPerDayGb >= 1000
                    ? `${(diskSavedPerDayGb / 1024).toFixed(1)} TB`
                    : `${Math.round(diskSavedPerDayGb)} GB`}
                </div>
                <div className="metric-sub">not copied / day</div>
              </div>
            </div>

            <div>
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  marginBottom: 6,
                }}
              >
                <span style={{ fontSize: 11.5, textTransform: 'uppercase', color: 'var(--text-muted)' }}>
                  Exact Forgeway Command
                </span>
                <CopyButton text={generatedCmd} label="Copy command" />
              </div>
              <pre className="code-block" style={{ marginTop: 0 }}>
                $ {generatedCmd}
              </pre>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
