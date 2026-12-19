export type BadgeTone = 'info' | 'ok' | 'warn' | 'err' | 'neutral';

export function formatBytes(bytes: number): string {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) return '—';
  const val = bytes === 0 ? 0 : bytes;
  if (val < 1024) return `${val} B`;
  if (val < 1024 * 1024) return `${(val / 1024).toFixed(1)} KiB`;
  if (val < 1024 * 1024 * 1024) return `${(val / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(val / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function formatDurationMs(ms: number): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms < 0) return '—';
  const val = ms === 0 ? 0 : ms;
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
  if (typeof ms !== 'number' || !Number.isFinite(ms)) return '—';
  const val = ms === 0 ? 0 : ms;
  const sign = val > 0 ? '+' : '';
  if (Math.abs(val) >= 1000) {
    return `${sign}${(val / 1000).toFixed(2)}s`;
  }
  return `${sign}${val.toFixed(1)}ms`;
}

export function formatDeltaPct(pct: number): string {
  if (typeof pct !== 'number' || !Number.isFinite(pct)) return '—';
  const val = pct === 0 ? 0 : pct;
  const sign = val > 0 ? '+' : '';
  return `${sign}${val.toFixed(1)}%`;
}

export function formatRps(rps: number): string {
  if (typeof rps !== 'number' || !Number.isFinite(rps) || rps < 0) return '—';
  const val = rps === 0 ? 0 : rps;
  if (val >= 1000) {
    return `${val.toLocaleString('en-US', { maximumFractionDigits: 0 })} req/s`;
  }
  return `${val.toFixed(1)} req/s`;
}

export function formatNumber(n: number): string {
  if (typeof n !== 'number' || !Number.isFinite(n)) return '—';
  const val = n === 0 ? 0 : n;
  return val.toLocaleString('en-US');
}

export function formatBackend(backend: string): string {
  const map: Record<string, string> = {
    apfs_clone: 'APFS',
    btrfs: 'Btrfs',
    zfs: 'ZFS',
    xfs_reflink: 'XFS',
    hardlink_copy: 'Copy',
  };
  return map[backend] ?? backend;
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

export function formatGateAction(action: string): string {
  switch (action.toLowerCase()) {
    case 'auto_merge_allowed':
      return 'Passed';
    case 'await_human_approval':
      return 'Ready';
    case 'blocked_failed_checks':
      return 'Failed';
    case 'blocked_self_approval':
      return 'Needs reviewer';
    case 'propose_only':
      return 'Proposed';
    case 'shadow_report_only':
      return 'Report only';
    default:
      return action.replace(/_/g, ' ');
  }
}

export function verdictDisplay(verdict: string): { label: string; tone: BadgeTone } {
  const normalized = verdict.toLowerCase();
  if (normalized === 'ship_ready') {
    return { label: 'Passed', tone: 'ok' };
  }
  if (normalized === 'blocked_regression') {
    return { label: 'Blocked', tone: 'err' };
  }
  return { label: 'Review', tone: 'warn' };
}

export function Badge({ label, tone = 'info' }: { label: string; tone?: BadgeTone }) {
  const cls = tone === 'info' ? 'badge' : `badge badge-${tone}`;
  return <span className={cls}>{label}</span>;
}
