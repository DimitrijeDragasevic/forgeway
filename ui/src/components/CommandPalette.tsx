import { useEffect, useMemo, useRef, useState } from 'react';
import type {
  ConsoleAccent,
  ConsoleTabId,
  ConsoleTheme,
  FeatureComparisonProfile,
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
  theme: ConsoleTheme;
  accent?: ConsoleAccent;
  onSelectTab: (tab: ConsoleTabId) => void;
  onSelectProfile: (profileId: string) => void;
  onToggleTheme: () => void;
  onSelectAccent?: (accent: ConsoleAccent) => void;
  onRefresh: () => void;
}

export function CommandPalette({
  open,
  onClose,
  tabs,
  profiles,
  theme,
  accent = 'ember',
  onSelectTab,
  onSelectProfile,
  onToggleTheme,
  onSelectAccent,
  onRefresh,
}: CommandPaletteProps) {
  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (open) {
      setQuery('');
      setActiveIndex(0);
      window.setTimeout(() => inputRef.current?.focus(), 0);
    }
  }, [open]);

  const items = useMemo<CommandItem[]>(() => {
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
        group: 'Feature Profiles',
        label: `${p.app_name} — ${p.feature_name}`,
        hint: `${p.baseline_ref} → ${p.candidate_ref}`,
        action: () => {
          onSelectProfile(p.profile_id);
          onSelectTab('profiles');
          onClose();
        },
      })),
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
              { id: 'ember', label: 'Accent: Ember Forge (Orange)' },
              { id: 'gold', label: 'Accent: Stealth Gold (Yellow)' },
              { id: 'mono', label: 'Accent: Monochrome Noir (White)' },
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
    theme,
    accent,
    query,
    onSelectTab,
    onSelectProfile,
    onToggleTheme,
    onSelectAccent,
    onRefresh,
    onClose,
  ]);

  useEffect(() => {
    setActiveIndex(0);
  }, [query]);

  if (!open) {
    return null;
  }

  return (
    <div
      className="cmd-backdrop"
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
            placeholder="Jump to view, feature profile, or action..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault();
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
            <div className="cmd-empty">No matching views or actions.</div>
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
