import { useEffect, useMemo, useRef, useState } from 'react';
import {
  buildServiceErrorRatePromql,
  buildServiceRpsPromql,
  type ConsoleNavigator,
} from '../navigation';
import type {
  ActiveAlarm,
  ConsoleAccent,
  ConsoleTabId,
  ConsoleTheme,
  FeatureComparisonProfile,
  ForkHandle,
  IncidentReport,
  ProofRunSummary,
  SignedAuditReceipt,
  TelemetryServiceOverview,
} from '../types';

export interface CommandItem {
  id: string;
  group: string;
  label: string;
  hint?: string;
  action: () => void;
}

interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  tabs: Array<{ id: ConsoleTabId; label: string }>;
  profiles: FeatureComparisonProfile[];
  alarms?: ActiveAlarm[];
  forks?: ForkHandle[];
  runs?: ProofRunSummary[];
  receipts?: SignedAuditReceipt[];
  incidents?: IncidentReport[];
  services?: TelemetryServiceOverview[];
  theme: ConsoleTheme;
  accent?: ConsoleAccent;
  onSelectTab: (tab: ConsoleTabId) => void;
  onSelectProfile: (profileId: string) => void;
  onToggleTheme: () => void;
  onSelectAccent?: (accent: ConsoleAccent) => void;
  onRefresh: () => void;
  navigator?: ConsoleNavigator;
}

export function CommandPalette({
  open,
  onClose,
  tabs,
  profiles,
  alarms = [],
  forks = [],
  runs = [],
  receipts = [],
  incidents = [],
  services = [],
  theme,
  accent = 'gold',
  onSelectTab,
  onSelectProfile,
  onToggleTheme,
  onSelectAccent,
  onRefresh,
  navigator,
}: CommandPaletteProps) {
  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const triggerRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (!open) return;
    triggerRef.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setQuery('');
    setActiveIndex(0);
    const timer = window.setTimeout(() => inputRef.current?.focus(), 0);
    const onGlobalKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener('keydown', onGlobalKey, true);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('keydown', onGlobalKey, true);
      triggerRef.current?.focus();
    };
  }, [open, onClose]);

  const items = useMemo<CommandItem[]>(() => {
    const entityItems: CommandItem[] = [];

    if (navigator) {
      for (const alarm of alarms) {
        entityItems.push({
          id: `alarm:${alarm.alarm_id}`,
          group: 'Alarms',
          label: `${alarm.service} — ${alarm.title}`,
          hint: `${alarm.state.toUpperCase()} • ${alarm.alarm_id}`,
          action: () => {
            navigator.navigate({
              tab: 'alarms',
              stateFilter: alarm.state,
              serviceFilter: alarm.service,
              reason: `Jumped to alarm ${alarm.alarm_id}`,
            });
            onClose();
          },
        });
        entityItems.push({
          id: `alarm-promql:${alarm.alarm_id}`,
          group: 'PromQL Triage',
          label: `Query 5xx for ${alarm.service} (${alarm.alarm_id})`,
          hint: 'Run PromQL',
          action: () => {
            navigator.navigate({
              tab: 'observability',
              service: alarm.service,
              promqlQuery: buildServiceErrorRatePromql(alarm.service, '5m'),
              unitHint: '%',
              autoRun: true,
              reason: `PromQL triage for ${alarm.alarm_id}`,
            });
            onClose();
          },
        });
      }

      for (const fork of forks) {
        entityItems.push({
          id: `fork:${fork.fork_id}`,
          group: 'Fork',
          label: `${fork.fork_id} (${fork.backend_used})`,
          hint: `${fork.duration_ms}ms CoW`,
          action: () => {
            navigator.navigate({
              tab: 'forks',
              focusForkId: fork.fork_id,
              reason: `Inspecting CoW fork ${fork.fork_id}`,
            });
            onClose();
          },
        });
      }

      for (const run of runs.slice(0, 8)) {
        const repoPr = run.pr_number ? `${run.repo}#${run.pr_number}` : run.repo;
        entityItems.push({
          id: `run:${run.run_id}`,
          group: 'Replay',
          label: `${run.run_id} — ${repoPr}`,
          hint: run.decision.checks_passed ? 'PASS' : 'REGRESSION',
          action: () => {
            navigator.navigate({
              tab: 'runs',
              focusRunId: run.run_id,
              searchQuery: run.run_id,
              reason: `Inspecting proof run ${run.run_id}`,
            });
            onClose();
          },
        });
        if (run.pr_number !== null) {
          entityItems.push({
            id: `approve:${run.run_id}`,
            group: 'Approvals',
            label: `Approve / Reject ${repoPr}`,
            hint: run.candidate_commit.slice(0, 10),
            action: () => {
              navigator.navigate({
                tab: 'approvals',
                prefill: {
                  repo: run.repo,
                  prNumber: run.pr_number!,
                  commitSha: run.candidate_commit,
                  sourceLabel: `Proof Run ${run.run_id}`,
                  runId: run.run_id,
                },
                reason: `Reviewing ${repoPr} from Command Palette`,
              });
              onClose();
            },
          });
        }
      }

      for (const inc of incidents.slice(0, 6)) {
        entityItems.push({
          id: `incident:${inc.incident_id}`,
          group: 'Incidents',
          label: `${inc.incident_id} — ${inc.alert.title}`,
          hint: `${inc.before_5xx_count} → ${inc.after_5xx_count ?? '?'} 5xx`,
          action: () => {
            navigator.navigate({
              tab: 'alarms',
              focusIncidentId: inc.incident_id,
              focusSection: 'incidents',
              reason: `Inspecting incident ${inc.incident_id}`,
            });
            onClose();
          },
        });
      }

      for (const rcpt of receipts.slice(0, 6)) {
        entityItems.push({
          id: `receipt:${rcpt.receipt_id}`,
          group: 'DSSE Receipts',
          label: `Inspect DSSE Receipt ${rcpt.receipt_id}`,
          hint: rcpt.decision.action,
          action: () => {
            onClose();
            navigator.openReceipt(rcpt.receipt_id, 'Command Palette');
          },
        });
      }

      for (const svc of services.slice(0, 6)) {
        entityItems.push({
          id: `svc-promql:${svc.service}`,
          group: 'Telemetry Services',
          label: `Query ${svc.service} RPS in PromQL`,
          hint: `p99 ${svc.p99_ms.toFixed(1)}ms`,
          action: () => {
            navigator.navigate({
              tab: 'observability',
              service: svc.service,
              promqlQuery: buildServiceRpsPromql(svc.service, '5m'),
              unitHint: ' rps',
              autoRun: true,
              reason: `Live PromQL for ${svc.service}`,
            });
            onClose();
          },
        });
      }
    }

    const base: CommandItem[] = [
      ...tabs.map((t) => ({
        id: `tab:${t.id}`,
        group: 'Navigation',
        label: t.label,
        hint: 'Switch View',
        action: () => {
          onSelectTab(t.id);
          onClose();
        },
      })),
      ...profiles.map((p) => ({
        id: `profile:${p.profile_id}`,
        group: 'Measure',
        label: `${p.app_name} — ${p.feature_name}`,
        hint: `${p.baseline_ref} → ${p.candidate_ref}`,
        action: () => {
          if (navigator) {
            navigator.navigate({
              tab: 'profiles',
              profileId: p.profile_id,
              reason: `Command Palette → ${p.app_name} / ${p.feature_name}`,
            });
          } else {
            onSelectProfile(p.profile_id);
            onSelectTab('profiles');
          }
          onClose();
        },
      })),
      ...entityItems,
      {
        id: 'action:refresh',
        group: 'Actions',
        label: 'Refresh Live Snapshot',
        hint: 'Sync now',
        action: () => {
          onRefresh();
          onClose();
        },
      },
      {
        id: 'action:theme',
        group: 'Appearance',
        label:
          theme === 'dark'
            ? 'Switch to Alabaster Light Theme'
            : 'Switch to Carbon Dark Theme',
        hint: theme === 'dark' ? 'Light' : 'Dark',
        action: () => {
          onToggleTheme();
          onClose();
        },
      },
      ...(onSelectAccent
        ? (
            [
              { id: 'gold', label: 'Accent: Noir & Gold (Default)' },
              { id: 'psionic', label: 'Accent: Psionic Cyan' },
              { id: 'void', label: 'Accent: Void Violet' },
              { id: 'mono', label: 'Accent: Monochrome Noir (White)' },
              { id: 'ember', label: 'Accent: Ember Forge (Orange)' },
              { id: 'crimson', label: 'Accent: Crimson Noir (Red)' },
            ] as Array<{ id: ConsoleAccent; label: string }>
          ).map((a) => ({
            id: `accent:${a.id}`,
            group: 'Appearance',
            label: a.label,
            hint: accent === a.id ? 'Active' : 'Apply',
            action: () => {
              onSelectAccent(a.id);
              onClose();
            },
          }))
        : []),
    ];

    const q = query.trim().toLowerCase();
    if (!q) return base;
    return base.filter(
      (item) =>
        item.label.toLowerCase().includes(q) ||
        item.group.toLowerCase().includes(q) ||
        (item.hint ?? '').toLowerCase().includes(q)
    );
  }, [
    tabs,
    profiles,
    alarms,
    forks,
    runs,
    receipts,
    incidents,
    services,
    theme,
    accent,
    query,
    onSelectTab,
    onSelectProfile,
    onToggleTheme,
    onSelectAccent,
    onRefresh,
    onClose,
    navigator,
  ]);

  useEffect(() => {
    setActiveIndex((prev) => {
      if (items.length === 0) return 0;
      return Math.min(prev, items.length - 1);
    });
  }, [items.length]);

  useEffect(() => {
    setActiveIndex(0);
  }, [query]);

  if (!open) {
    return null;
  }

  return (
    <div
      className="cmd-backdrop cmd-backdrop-palette"
      role="dialog"
      aria-modal="true"
      aria-label="Command Palette"
      onClick={onClose}
    >
      <div className="cmd-modal" onClick={(e) => e.stopPropagation()}>
        <div className="cmd-input-row">
          <span className="cmd-search-icon" aria-hidden="true">
            ⌘
          </span>
          <input
            ref={inputRef}
            type="text"
            className="cmd-input"
            aria-label="Jump to view or action"
            placeholder="Jump to view, profile, alarm, fork, PR, receipt, or PromQL..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault();
                e.stopPropagation();
                onClose();
              } else if (e.key === 'ArrowDown') {
                e.preventDefault();
                setActiveIndex((idx) => (items.length ? (idx + 1) % items.length : 0));
              } else if (e.key === 'ArrowUp') {
                e.preventDefault();
                setActiveIndex((idx) =>
                  items.length ? (idx - 1 + items.length) % items.length : 0
                );
              } else if (e.key === 'Enter' && items[activeIndex]) {
                e.preventDefault();
                items[activeIndex].action();
              }
            }}
          />
          <kbd className="kbd-chip">ESC</kbd>
        </div>

        <div className="cmd-list" role="listbox">
          {items.length === 0 ? (
            <div className="cmd-empty">No matching views, entities, or actions.</div>
          ) : (
            items.map((item, idx) => (
              <button
                key={item.id}
                type="button"
                role="option"
                aria-selected={idx === activeIndex}
                className={`cmd-item ${idx === activeIndex ? 'cmd-item-active' : ''}`}
                onMouseEnter={() => setActiveIndex(idx)}
                onClick={item.action}
              >
                <div className="cmd-item-left">
                  <span className="cmd-group-tag">{item.group}</span>
                  <span className="cmd-item-label">{item.label}</span>
                </div>
                {item.hint && <span className="cmd-item-hint mono">{item.hint}</span>}
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
