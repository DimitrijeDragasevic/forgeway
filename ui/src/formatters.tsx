export type BadgeTone = 'info' | 'ok' | 'warn' | 'err';

export function formatBytes(bytes: number): string {
  const val = Number(bytes || 0);
  if (val < 1024) return `${val} B`;
  if (val < 1024 * 1024) return `${(val / 1024).toFixed(1)} KiB`;
  if (val < 1024 * 1024 * 1024) return `${(val / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(val / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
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

export function Badge({ label, tone = 'info' }: { label: string; tone?: BadgeTone }) {
  const cls = tone === 'info' ? 'badge' : `badge badge-${tone}`;
  return <span className={cls}>{label}</span>;
}
