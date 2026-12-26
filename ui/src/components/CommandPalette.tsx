import { useEffect, useMemo, useRef, useState } from 'react';
import type { ConsoleNavigator } from '../navigation';
import type {
  ConsoleTabId,
  ConsoleTheme,
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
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
  forks?: ForkHandle[];
  runs?: ProofRunSummary[];
  theme: ConsoleTheme;
  onSelectTab: (tab: ConsoleTabId) => void;
  onSelectProfile: (profileId: string) => void;
  onToggleTheme: () => void;
  onRefresh: () => void;
  navigator?: ConsoleNavigator;
}

export function CommandPalette({
  open,
  onClose,
  tabs,
  profiles,
  forks = [],
  runs = [],
  theme,
  onSelectTab,
  onSelectProfile,
  onToggleTheme,
  onRefresh,
  navigator,
}: CommandPaletteProps) {
  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const triggerRef = useRef<HTMLElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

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
        onCloseRef.current();
      }
    };
    window.addEventListener('keydown', onGlobalKey, true);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('keydown', onGlobalKey, true);
      triggerRef.current?.focus();
    };
  }, [open]);

  const items = useMemo<CommandItem[]>(() => {
    const entityItems: CommandItem[] = [];

    if (navigator) {
      for (const fork of forks) {
        entityItems.push({
          id: `fork:${fork.fork_id}`,
          group: 'Sandboxes',
          label: fork.fork_id,
          hint: fork.db_port ? `:${fork.db_port}` : `${fork.duration_ms}ms`,
          action: () => {
            navigator.navigate({
              tab: 'forks',
              focusForkId: fork.fork_id,
              reason: `Sandbox ${fork.fork_id}`,
            });
            onClose();
          },
        });
      }

      for (const run of runs.slice(0, 8)) {
        const label = run.pr_number ? `PR #${run.pr_number} · ${run.run_id}` : run.run_id;
        entityItems.push({
          id: `run:${run.run_id}`,
          group: 'Traces',
          label,
          hint: run.decision.checks_passed ? 'Passed' : 'Failed',
          action: () => {
            navigator.navigate({
              tab: 'runs',
              focusRunId: run.run_id,
              searchQuery: run.run_id,
              reason: `Run ${run.run_id}`,
            });
            onClose();
          },
        });
      }
    }

    const base: CommandItem[] = [
      ...tabs.map((t) => ({
        id: `tab:${t.id}`,
        group: 'Views',
        label: t.label,
        action: () => {
          onSelectTab(t.id);
          onClose();
        },
      })),
      ...profiles.map((p) => ({
        id: `profile:${p.profile_id}`,
        group: 'Changes',
        label: p.feature_name,
        hint: `${p.baseline_ref} → ${p.candidate_ref}`,
        action: () => {
          if (navigator) {
            navigator.navigate({
              tab: 'profiles',
              profileId: p.profile_id,
              reason: p.feature_name,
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
        label: 'Refresh',
        action: () => {
          onRefresh();
          onClose();
        },
      },
      {
        id: 'action:theme',
        group: 'Actions',
        label: theme === 'dark' ? 'Switch to Light Theme' : 'Switch to Dark Theme',
        hint: theme === 'dark' ? 'Light' : 'Dark',
        action: () => {
          onToggleTheme();
          onClose();
        },
      },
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
    forks,
    runs,
    theme,
    query,
    onSelectTab,
    onSelectProfile,
    onToggleTheme,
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
      aria-label="Search"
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
            aria-label="Search changes, sandboxes, traces"
            placeholder="Search changes, sandboxes, traces..."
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
            <div className="cmd-empty">No matches.</div>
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
