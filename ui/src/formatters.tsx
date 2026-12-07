export type BadgeTone = 'info' | 'ok' | 'warn' | 'err' | 'neutral';

export function formatBytes(bytes: number): string {
  const val = Number(bytes || 0);
  if (val < 1024) return `${val} B`;
  if (val < 1024 * 1024) return `${(val / 1024).toFixed(1)} KiB`;
  if (val < 1024 * 1024 * 1024) return `${(val / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(val / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function formatDurationMs(ms: number): string {
  const val = Number(ms || 0);
  if (val >= 60_000) {
    const mins = Math.floor(val / 60_000);
    const secs = ((val % 60_000) / 1000).toFixed(1);
    return `${mins}m ${secs}s`;
  }
  if (val >= 1000) {
    return `${(val / 1000).toFixed(2)}s`;
  }
  if (val >= 100) {
    return `${val.toFixed(0)}ms`;
  }
  return `${val.toFixed(1)}ms`;
}

export function formatDeltaMs(ms: number): string {
  const sign = ms > 0 ? '+' : '';
  if (Math.abs(ms) >= 1000) {
    return `${sign}${(ms / 1000).toFixed(2)}s`;
  }
  return `${sign}${ms.toFixed(1)}ms`;
}

export function formatDeltaPct(pct: number): string {
  const sign = pct > 0 ? '+' : '';
  return `${sign}${pct.toFixed(1)}%`;
}

export function formatUsd(usd: number): string {
  return `$${usd.toLocaleString('en-US', {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  })}`;
}

export function formatDeltaUsd(usd: number): string {
  const abs = Math.abs(usd);
  const formatted = `$${abs.toLocaleString('en-US', {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  })}`;
  if (usd > 0.005) return `+${formatted}/mo`;
  if (usd < -0.005) return `-${formatted}/mo`;
  return '$0.00/mo';
}

export function formatRps(rps: number): string {
  if (rps >= 1000) {
    return `${rps.toLocaleString('en-US', { maximumFractionDigits: 0 })} req/s`;
  }
  return `${rps.toFixed(1)} req/s`;
}

export function formatNumber(n: number): string {
  return n.toLocaleString('en-US');
}

export function formatBackend(backend: string): string {
  const map: Record<string, string> = {
    apfs_clone: 'ApfsClone',
    btrfs: 'Btrfs',
    zfs: 'Zfs',
    xfs_reflink: 'XfsReflink',
    hardlink_copy: 'HardlinkCopy',
  };
  return map[backend] ?? backend;
}

export function formatReproStatus(status: string): string {
  const map: Record<string, string> = {
    pending: 'Pending',
    reproduced: 'Reproduced',
    not_reproduced: 'NotReproduced',
    fix_proven: 'FixProven',
    fix_failed: 'FixFailed',
  };
  return map[status] ?? status;
}

export function formatAlertSource(source: string): string {
  const map: Record<string, string> = {
    pager_duty: 'PagerDuty',
    datadog: 'Datadog',
    open_telemetry: 'OpenTelemetry',
    generic: 'Generic',
  };
  return map[source] ?? source;
}

export function riskTone(risk: string): BadgeTone {
  const normalized = risk.toLowerCase();
  if (normalized === 'low') return 'ok';
  if (normalized === 'medium') return 'warn';
  return 'err';
}

export function gateActionTone(action: string): BadgeTone {
  const normalized = action.toLowerCase();
  if (normalized === 'auto_merge_allowed') return 'ok';
  if (normalized.startsWith('blocked')) return 'err';
  return 'warn';
}

export function verdictDisplay(verdict: string): { label: string; tone: BadgeTone } {
  const normalized = verdict.toLowerCase();
  if (normalized === 'ship_ready') {
    return { label: 'Ship Ready', tone: 'ok' };
  }
  if (normalized === 'blocked_regression') {
    return { label: 'Blocked Regression', tone: 'err' };
  }
  return { label: 'Review Perf', tone: 'warn' };
}

export function Badge({ label, tone = 'info' }: { label: string; tone?: BadgeTone }) {
  const cls = tone === 'info' ? 'badge' : `badge badge-${tone}`;
  return <span className={cls}>{label}</span>;
}
