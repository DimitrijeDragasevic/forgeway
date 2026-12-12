import {
  Badge,
  formatBytes,
  formatDeltaMs,
  formatDeltaPct,
  formatDurationMs,
} from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { BuildTimingReport } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface BuildProfileChartProps {
  baselineBuild?: BuildTimingReport | null;
  candidateBuild?: BuildTimingReport | null;
  baselinePeakRssMb: number;
  candidatePeakRssMb: number;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
}

interface ComparisonRow {
  label: string;
  baseVal: number;
  candVal: number;
  baseDisplay: string;
  candDisplay: string;
  formatAbsDelta: (absDelta: number) => string;
  lowerIsBetter: boolean;
}

function formatSignedMbDelta(deltaMb: number): string {
  const sign = deltaMb >= 0 ? '+' : '';
  return `${sign}${deltaMb.toFixed(1)} MB`;
}

function formatSignedBytesDelta(deltaBytes: number): string {
  if (Math.abs(deltaBytes) < 1) return '0 B';
  const sign = deltaBytes >= 0 ? '+' : '-';
  return `${sign}${formatBytes(Math.abs(deltaBytes))}`;
}

export function BuildProfileChart({
  baselineBuild,
  candidateBuild,
  baselinePeakRssMb,
  candidatePeakRssMb,
  lineage,
  navigator,
}: BuildProfileChartProps) {
  const hasBuilds = Boolean(baselineBuild || candidateBuild);
  const baseCpu = baselineBuild ? baselineBuild.cpu_user_ms + baselineBuild.cpu_sys_ms : 0;
  const candCpu = candidateBuild ? candidateBuild.cpu_user_ms + candidateBuild.cpu_sys_ms : 0;
  const hasRusageCpu = baseCpu > 0 || candCpu > 0;

  const showCompilerPeakRss =
    ((baselineBuild?.peak_rss_mb ?? 0) > 0 || (candidateBuild?.peak_rss_mb ?? 0) > 0) &&
    (candidateBuild?.command !== '(external)' ||
      candidateBuild?.peak_rss_mb !== candidatePeakRssMb);

  const rows: ComparisonRow[] = [];
  if (baselineBuild || candidateBuild) {
    rows.push({
      label: 'Build Wall Time',
      baseVal: baselineBuild?.duration_ms ?? 0,
      candVal: candidateBuild?.duration_ms ?? 0,
      baseDisplay: baselineBuild ? formatDurationMs(baselineBuild.duration_ms) : '—',
      candDisplay: candidateBuild ? formatDurationMs(candidateBuild.duration_ms) : '—',
      formatAbsDelta: formatDeltaMs,
      lowerIsBetter: true,
    });

    if (hasRusageCpu) {
      rows.push({
        label: 'CPU Time (User + Sys)',
        baseVal: baseCpu,
        candVal: candCpu,
        baseDisplay: baselineBuild ? formatDurationMs(baseCpu) : '—',
        candDisplay: candidateBuild ? formatDurationMs(candCpu) : '—',
        formatAbsDelta: formatDeltaMs,
        lowerIsBetter: true,
      });
    }

    if (showCompilerPeakRss) {
      rows.push({
        label: 'Compiler Peak RSS',
        baseVal: baselineBuild?.peak_rss_mb ?? 0,
        candVal: candidateBuild?.peak_rss_mb ?? 0,
        baseDisplay: baselineBuild ? `${baselineBuild.peak_rss_mb.toFixed(1)} MB` : '—',
        candDisplay: candidateBuild ? `${candidateBuild.peak_rss_mb.toFixed(1)} MB` : '—',
        formatAbsDelta: formatSignedMbDelta,
        lowerIsBetter: true,
      });
    }

    if (
      (baselineBuild?.artifact_size_bytes ?? null) !== null ||
      (candidateBuild?.artifact_size_bytes ?? null) !== null
    ) {
      rows.push({
        label: 'Artifact Size',
        baseVal: baselineBuild?.artifact_size_bytes ?? 0,
        candVal: candidateBuild?.artifact_size_bytes ?? 0,
        baseDisplay:
          baselineBuild?.artifact_size_bytes != null
            ? formatBytes(baselineBuild.artifact_size_bytes)
            : '—',
        candDisplay:
          candidateBuild?.artifact_size_bytes != null
            ? formatBytes(candidateBuild.artifact_size_bytes)
            : '—',
        formatAbsDelta: formatSignedBytesDelta,
        lowerIsBetter: true,
      });
    }
  }

  rows.push({
    label: 'Runtime Peak RSS',
    baseVal: baselinePeakRssMb,
    candVal: candidatePeakRssMb,
    baseDisplay: `${baselinePeakRssMb.toFixed(1)} MB`,
    candDisplay: `${candidatePeakRssMb.toFixed(1)} MB`,
    formatAbsDelta: formatSignedMbDelta,
    lowerIsBetter: true,
  });

  const candCores =
    candidateBuild && candidateBuild.duration_ms > 0
      ? candCpu / candidateBuild.duration_ms
      : 0;
  const baseCores =
    baselineBuild && baselineBuild.duration_ms > 0
      ? baseCpu / baselineBuild.duration_ms
      : 0;

  const isExternalCmd = candidateBuild?.command === '(external)';
  const displayCommand = isExternalCmd
    ? 'Recorded build timing'
    : (candidateBuild?.command ?? baselineBuild?.command ?? '');
  const samplingIndicator =
    hasRusageCpu || showCompilerPeakRss
      ? 'getrusage + Mach/proc RSS'
      : hasBuilds
        ? 'Wall-clock timer + Mach RSS'
        : 'Runtime Mach/proc RSS';

  return (
    <div className="panel-card" data-testid="build-profile-chart">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">SYSTEMS BUILD &amp; MEMORY PROFILER</span>
          <h3 className="panel-card-title">Build &amp; Memory Profile</h3>
          <p className="panel-card-subtitle">
            Wall time, kernel/user CPU saturation, compiler &amp; runtime RSS, and binary size
          </p>
        </div>
        <div className="meta-pills">
          {hasRusageCpu && candCores > 0 && (
            <Badge label={`${candCores.toFixed(1)}× cores`} tone="info" />
          )}
          {hasBuilds && candidateBuild && (
            <Badge
              label={
                candidateBuild.succeeded
                  ? `Build OK (exit ${candidateBuild.exit_code})`
                  : `Exit ${candidateBuild.exit_code}`
              }
              tone={candidateBuild.succeeded ? 'ok' : 'err'}
            />
          )}
        </div>
      </div>

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}

      {!hasBuilds && (
        <div className="inline-callout">
          Build command timing was not captured for this profile. Showing runtime memory footprint.
        </div>
      )}

      {hasRusageCpu && (
        <div className="build-rusage-strip mono tabular" data-testid="build-rusage-breakdown">
          {candidateBuild && candCpu > 0 && (
            <span>
              <strong>Cand CPU:</strong>
              {` user ${formatDurationMs(candidateBuild.cpu_user_ms)} · sys ${formatDurationMs(candidateBuild.cpu_sys_ms)} (${candCores.toFixed(1)}× cores)`}
            </span>
          )}
          {baselineBuild && baseCpu > 0 && (
            <span className="muted-text">
              {`Base: user ${formatDurationMs(baselineBuild.cpu_user_ms)} · sys ${formatDurationMs(baselineBuild.cpu_sys_ms)} (${baseCores.toFixed(1)}× cores)`}
            </span>
          )}
        </div>
      )}

      <div className="metric-bars-list">
        {rows.map((row) => {
          const maxVal = Math.max(1, row.baseVal, row.candVal);
          const basePct = Math.max(2, (row.baseVal / maxVal) * 100);
          const candPct = Math.max(2, (row.candVal / maxVal) * 100);
          const absDelta = row.candVal - row.baseVal;
          const deltaPct =
            row.baseVal > 0.0001
              ? ((row.candVal - row.baseVal) / row.baseVal) * 100
              : 0;
          const isWorse = row.lowerIsBetter ? deltaPct > 10 : deltaPct < -10;
          const isImproved = row.lowerIsBetter ? deltaPct < -2 : deltaPct > 2;
          const deltaTone = isWorse ? 'delta-err' : isImproved ? 'delta-ok' : 'delta-neutral';

          return (
            <div key={row.label} className="metric-bar-group">
              <div className="metric-bar-head">
                <span className="metric-bar-label">{row.label}</span>
                <span className={`metric-bar-delta tabular ${deltaTone}`}>
                  {row.baseVal > 0
                    ? `${row.formatAbsDelta(absDelta)} (${formatDeltaPct(deltaPct)})`
                    : '—'}
                </span>
              </div>
              <div className="dual-bar-rows">
                <div className="dual-bar-row">
                  <span className="dual-bar-tag">Base</span>
                  <div className="bar-track">
                    <div
                      className="bar-fill bar-fill-baseline"
                      style={{ width: `${basePct.toFixed(1)}%` }}
                    />
                  </div>
                  <span className="dual-bar-val mono tabular">{row.baseDisplay}</span>
                </div>
                <div className="dual-bar-row">
                  <span className="dual-bar-tag">Feat</span>
                  <div className="bar-track">
                    <div
                      className={`bar-fill ${isWorse ? 'bar-fill-err' : 'bar-fill-candidate'}`}
                      style={{ width: `${candPct.toFixed(1)}%` }}
                    />
                  </div>
                  <span className="dual-bar-val mono tabular strong">{row.candDisplay}</span>
                </div>
              </div>
            </div>
          );
        })}
      </div>

      <div className="build-command-strip" data-testid="build-provenance-strip">
        <span className="build-command-label">{isExternalCmd || !hasBuilds ? 'SRC' : 'CMD'}</span>
        <code className="mono" style={{ flex: 1, minWidth: 0 }}>
          {displayCommand || 'Runtime process RSS telemetry'}
        </code>
        {candidateBuild && (
          <span className="muted-text mono tabular">{`exit ${candidateBuild.exit_code}`}</span>
        )}
        <span className="build-provenance-chip mono">{samplingIndicator}</span>
        {navigator && candidateBuild?.command && !isExternalCmd && (
          <button
            type="button"
            className="copy-micro-btn"
            onClick={() => navigator.copyText(candidateBuild.command, 'Build Command')}
          >
            Copy
          </button>
        )}
      </div>
    </div>
  );
}
