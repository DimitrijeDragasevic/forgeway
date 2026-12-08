import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ackAlarm,
  approvePr,
  arrayBufferToBase64Url,
  destroyFork,
  fetchExtendedSnapshot,
  fetchVapidPublicKey,
  subscribeLiveEvents,
  subscribePush,
  urlBase64ToUint8Array,
} from './api';
import { playAlarmChime } from './audio';
import { AlarmsView } from './components/AlarmsView';
import { ApprovalsView } from './components/ApprovalsView';
import { AwsCloudView } from './components/AwsCloudView';
import { CommandPalette } from './components/CommandPalette';
import { FeatureProfileView } from './components/FeatureProfileView';
import { FiringAlarmBanner } from './components/FiringAlarmBanner';
import { ForksView } from './components/ForksView';
import { JourneyContextBar } from './components/JourneyContextBar';
import { ObservabilityView } from './components/ObservabilityView';
import { OverviewView } from './components/OverviewView';
import { ProofRunsView } from './components/ProofRunsView';
import { ReceiptInspectorModal } from './components/ReceiptInspectorModal';
import { Badge } from './formatters';
import {
  tabLabel,
  type ConsoleJourneyIntent,
  type ConsoleNavigator,
  type JourneyHistoryEntry,
  type SequencedJourneyIntent,
} from './navigation';
import type {
  ConsoleAccent,
  ConsoleExtendedSnapshot,
  ConsoleTabId,
  ConsoleTheme,
  SseConnectionState,
} from './types';

const ACCENT_OPTIONS: Array<{ id: ConsoleAccent; label: string }> = [
  { id: 'gold', label: 'Gold' },
  { id: 'mono', label: 'Noir' },
  { id: 'ember', label: 'Ember' },
  { id: 'crimson', label: 'Crimson' },
];

const EMPTY_SNAPSHOT: ConsoleExtendedSnapshot = {
  snapshot: {
    project_name: 'Makefast Console',
    approval_mode: 'ask',
    cloud: null,
    public_key_hex: '',
    active_forks: [],
    recent_runs: [],
    recent_receipts: [],
    recent_incidents: [],
    queued_jobs: [],
  },
  active_alarms: [],
  dashboards: [],
  changelog: [],
  push_subscriptions_count: 0,
  feature_profiles: [],
};

const TABS: Array<{ id: ConsoleTabId; label: string; short: string }> = [
  { id: 'profiles', label: 'Feature Lab', short: 'Lab' },
  { id: 'aws', label: 'AWS Cloud & Edge', short: 'AWS' },
  { id: 'overview', label: 'Fleet Overview', short: 'Fleet' },
  { id: 'alarms', label: 'Alarms & On-Call', short: 'Alarms' },
  { id: 'forks', label: 'System Forks', short: 'Forks' },
  { id: 'runs', label: 'Proof Runs & Replays', short: 'Proofs' },
  { id: 'approvals', label: 'Approvals & Change Log', short: 'Approvals' },
  { id: 'observability', label: 'Observability & Dashboards', short: 'Metrics' },
];

function NavIcon({ id }: { id: ConsoleTabId }) {
  switch (id) {
    case 'profiles':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <path
            d="M3 15.5h14M5.5 12.5V8.5M10 12.5V4.5M14.5 12.5V6.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.7"
            strokeLinecap="round"
          />
        </svg>
      );
    case 'aws':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <path
            d="M6 14.5h8.2a3.3 3.3 0 0 0 .5-6.56A4.5 4.5 0 0 0 6.1 6.7a3.2 3.2 0 0 0-.1 7.8Z"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      );
    case 'overview':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <rect x="3" y="3" width="6" height="6" rx="1.4" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <rect x="11" y="3" width="6" height="6" rx="1.4" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <rect x="3" y="11" width="6" height="6" rx="1.4" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <rect x="11" y="11" width="6" height="6" rx="1.4" fill="none" stroke="currentColor" strokeWidth="1.6" />
        </svg>
      );
    case 'alarms':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <path
            d="M10 3.2a4.5 4.5 0 0 0-4.5 4.5v2.8L4 13v1h12v-1l-1.5-2.5V7.7A4.5 4.5 0 0 0 10 3.2Zm-1.8 12.8a2 2 0 0 0 3.6 0"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      );
    case 'forks':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <circle cx="6" cy="5" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <circle cx="14" cy="5" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <circle cx="10" cy="15" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <path d="M6 7v2a3 3 0 0 0 3 3h2a3 3 0 0 0 3-3V7M10 12v1" fill="none" stroke="currentColor" strokeWidth="1.6" />
        </svg>
      );
    case 'runs':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <path
            d="M4 10.5 8 14.5 16 6.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      );
    case 'approvals':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <path
            d="M10 2.8 16 5.3v4.4c0 3.7-2.5 6.4-6 7.5-3.5-1.1-6-3.8-6-7.5V5.3L10 2.8Z"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinejoin="round"
          />
        </svg>
      );
    case 'observability':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <path
            d="M2.5 11.5h3.2l2.1-5.5 3.1 8 2.2-4.5h4.4"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.7"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      );
  }
}

export function App() {
  const [activeTab, setActiveTab] = useState<ConsoleTabId>('overview');
  const [selectedProfileId, setSelectedProfileId] = useState<string | null>(null);
  const [data, setData] = useState<ConsoleExtendedSnapshot>(EMPTY_SNAPSHOT);
  const [bearerTokenInput, setBearerTokenInput] = useState('');
  const [debouncedBearerToken, setDebouncedBearerToken] = useState('');
  const [actor, setActor] = useState('console-operator');
  const [pollIntervalMs, setPollIntervalMs] = useState(5000);
  const [audibleEnabled, setAudibleEnabled] = useState(false);
  const [theme, setTheme] = useState<ConsoleTheme>('dark');
  const [accent, setAccent] = useState<ConsoleAccent>('gold');
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [commandOpen, setCommandOpen] = useState(false);
  const [sseState, setSseState] = useState<SseConnectionState>('connecting');
  const [statusMessage, setStatusMessage] = useState(
    'Connecting to local Makefast snapshot API...'
  );

  // Global cross-view user journey state
  const [activeIntent, setActiveIntent] = useState<SequencedJourneyIntent | null>(null);
  const [journeyHistory, setJourneyHistory] = useState<JourneyHistoryEntry[]>([]);
  const [journeyReason, setJourneyReason] = useState<string | null>(null);
  const [inspectedReceipt, setInspectedReceipt] = useState<{
    receiptId: string;
    sourceLabel?: string;
  } | null>(null);

  const intentSeqRef = useRef(0);
  const activeTabRef = useRef<ConsoleTabId>(activeTab);
  activeTabRef.current = activeTab;

  const audibleRef = useRef(audibleEnabled);
  audibleRef.current = audibleEnabled;

  const bearerTokenRef = useRef(bearerTokenInput);
  bearerTokenRef.current = bearerTokenInput;

  const userPickedTabRef = useRef(false);
  const seenFiringAlarmIdsRef = useRef<Set<string>>(new Set());

  // Debounce Bearer token changes (350ms) so typing never triggers a network/SSE storm (NEW-25).
  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedBearerToken(bearerTokenInput);
    }, 350);
    return () => window.clearTimeout(timer);
  }, [bearerTokenInput]);

  // Global Cmd+K / Ctrl+K shortcut for Command Palette.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setCommandOpen((prev) => !prev);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const refreshData = useCallback(async (tokenOverride?: string) => {
    const tok = tokenOverride ?? bearerTokenRef.current;
    try {
      const next = await fetchExtendedSnapshot(tok);
      setData(next);
      setStatusMessage(`Live snapshot synced (${next.snapshot.project_name})`);

      if (
        !userPickedTabRef.current &&
        Array.isArray(next.feature_profiles) &&
        next.feature_profiles.length > 0
      ) {
        setActiveTab('profiles');
      }

      const currentFiringIds = new Set(
        next.active_alarms
          .filter((alarm) => alarm.state === 'firing')
          .map((alarm) => alarm.alarm_id)
      );
      const hasNewFiringAlarm = [...currentFiringIds].some(
        (id) => !seenFiringAlarmIdsRef.current.has(id)
      );
      seenFiringAlarmIdsRef.current = currentFiringIds;

      if (audibleRef.current && hasNewFiringAlarm) {
        playAlarmChime();
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Snapshot sync error: ${message}`);
    }
  }, []);

  const refreshRef = useRef(refreshData);
  refreshRef.current = refreshData;

  // Initial sync & sync whenever the debounced bearer token settles.
  useEffect(() => {
    void refreshData(debouncedBearerToken);
  }, [debouncedBearerToken, refreshData]);

  // Auto-refresh polling interval (uses debounced token via ref).
  useEffect(() => {
    if (pollIntervalMs <= 0) {
      return undefined;
    }
    const timer = window.setInterval(() => {
      void refreshRef.current();
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [pollIntervalMs]);

  // Single persistent SSE subscription to GET /api/v1/events (uses authenticated fetch stream when Bearer token is set).
  useEffect(() => {
    return subscribeLiveEvents(
      () => {
        void refreshRef.current();
      },
      (state) => {
        setSseState(state);
      },
      debouncedBearerToken
    );
  }, [debouncedBearerToken]);

  const selectTab = useCallback((tab: ConsoleTabId) => {
    userPickedTabRef.current = true;
    const prevTab = activeTabRef.current;
    if (prevTab !== tab) {
      setJourneyHistory((hist) => [
        ...hist.slice(-9),
        { tab: prevTab, label: tabLabel(prevTab) },
      ]);
    }
    setActiveTab(tab);
    setJourneyReason(null);
  }, []);

  const navigateWithIntent = useCallback((intent: ConsoleJourneyIntent) => {
    userPickedTabRef.current = true;
    const prevTab = activeTabRef.current;
    if (prevTab !== intent.tab) {
      setJourneyHistory((hist) => [
        ...hist.slice(-9),
        { tab: prevTab, label: tabLabel(prevTab), reason: intent.reason },
      ]);
    }
    if (intent.tab === 'profiles' && intent.profileId) {
      setSelectedProfileId(intent.profileId);
    }
    intentSeqRef.current += 1;
    setActiveIntent({ ...intent, seq: intentSeqRef.current });
    setActiveTab(intent.tab);
    setJourneyReason(intent.reason ?? null);
  }, []);

  const goBack = useCallback(() => {
    setJourneyHistory((hist) => {
      if (hist.length === 0) return hist;
      const last = hist[hist.length - 1];
      userPickedTabRef.current = true;
      setActiveTab(last.tab);
      setJourneyReason(null);
      return hist.slice(0, -1);
    });
  }, []);

  const openReceipt = useCallback((receiptId: string, sourceLabel?: string) => {
    setInspectedReceipt({ receiptId, sourceLabel });
  }, []);

  const copyText = useCallback((text: string, label: string) => {
    if (
      typeof navigator !== 'undefined' &&
      navigator.clipboard &&
      typeof navigator.clipboard.writeText === 'function'
    ) {
      void navigator.clipboard
        .writeText(text)
        .then(() => {
          setStatusMessage(`Copied ${label} to clipboard`);
        })
        .catch(() => {
          setStatusMessage(`Prepared ${label} (${text.slice(0, 32)}${text.length > 32 ? '…' : ''})`);
        });
    } else {
      setStatusMessage(`Copied ${label} to clipboard`);
    }
  }, []);

  const consoleNavigator = useMemo<ConsoleNavigator>(
    () => ({
      navigate: navigateWithIntent,
      openReceipt,
      copyText,
      goBack,
    }),
    [navigateWithIntent, openReceipt, copyText, goBack]
  );

  const handleManualRefresh = () => {
    setDebouncedBearerToken(bearerTokenRef.current);
    void refreshData(bearerTokenRef.current);
  };

  const handleAckAlarm = async (alarmId: string) => {
    const token = bearerTokenRef.current;
    try {
      await ackAlarm(
        {
          alarm_id: alarmId,
          actor: actor.trim() || 'console-operator',
        },
        token
      );
      setStatusMessage(`Acknowledged alarm ${alarmId}`);
      await refreshData(token);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Acknowledge error: ${message}`);
    }
  };

  const handleDestroyFork = async (forkId: string) => {
    const token = bearerTokenRef.current;
    try {
      await destroyFork({ fork_id: forkId }, token);
      setStatusMessage(`Destroyed fork ${forkId}`);
      await refreshData(token);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Destroy fork error: ${message}`);
    }
  };

  const handleSubmitApproval = async (params: {
    repo: string;
    prNumber: number;
    commitSha: string;
    approved: boolean;
  }) => {
    const token = bearerTokenRef.current;
    try {
      await approvePr(
        {
          repo: params.repo,
          pr_number: params.prNumber,
          commit_sha: params.commitSha,
          actor: actor.trim() || 'console-operator',
          approved: params.approved,
        },
        token
      );
      setStatusMessage(
        `Recorded PR #${params.prNumber} ${params.approved ? 'approval' : 'rejection'}`
      );
      await refreshData(token);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`PR approval error: ${message}`);
    }
  };

  // SECURITY / CORRECTNESS (NEW-25): Never fabricate local-pwa-push:// endpoints or swallow errors.
  const handleSubscribePush = async () => {
    const token = bearerTokenRef.current;
    try {
      const vapid = await fetchVapidPublicKey(token);

      if (typeof Notification !== 'undefined' && Notification.permission === 'denied') {
        setStatusMessage(
          'Web Push subscribe error: browser notification permission is denied. Enable notifications in site settings.'
        );
        return;
      }

      if (
        typeof navigator === 'undefined' ||
        !('serviceWorker' in navigator) ||
        !navigator.serviceWorker?.ready ||
        typeof window === 'undefined' ||
        !('PushManager' in window)
      ) {
        setStatusMessage(
          'Web Push unavailable: browser PushManager or Service Worker is not supported in this context.'
        );
        return;
      }

      const registration = await navigator.serviceWorker.ready;
      if (!registration || !registration.pushManager) {
        setStatusMessage(
          'Web Push unavailable: Service Worker registration does not expose PushManager.'
        );
        return;
      }

      const sub = await registration.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: urlBase64ToUint8Array(vapid.public_key),
      });

      const endpoint = sub.endpoint;
      const p256dh = arrayBufferToBase64Url(sub.getKey('p256dh'));
      const auth = arrayBufferToBase64Url(sub.getKey('auth'));

      if (!endpoint || !p256dh || !auth) {
        setStatusMessage(
          'Web Push subscribe error: browser returned an incomplete push subscription key bundle.'
        );
        return;
      }

      const result = await subscribePush({ endpoint, p256dh, auth }, token);
      setStatusMessage(
        `Subscribed Web Push alerts (${result.push_subscriptions_count} active)`
      );
      await refreshData(token);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setStatusMessage(`Web Push subscribe error: ${message}`);
    }
  };

  const { snapshot } = data;
  const featureProfiles = data.feature_profiles ?? [];
  const modeUpper = snapshot.approval_mode.toUpperCase();
  const cloudUpper = (snapshot.cloud ?? 'local').toUpperCase();
  const firingCount = data.active_alarms.filter((a) => a.state === 'firing').length;
  const previousHistoryEntry =
    journeyHistory.length > 0 ? journeyHistory[journeyHistory.length - 1] : null;

  const tabCount = (id: ConsoleTabId): number | null => {
    switch (id) {
      case 'profiles':
        return featureProfiles.length > 0 ? featureProfiles.length : null;
      case 'aws':
        return data.aws_emulator?.running ? 9 : null;
      case 'alarms':
        return firingCount > 0 ? firingCount : null;
      case 'forks':
        return snapshot.active_forks.length > 0 ? snapshot.active_forks.length : null;
      case 'runs':
        return snapshot.recent_runs.length > 0 ? snapshot.recent_runs.length : null;
      default:
        return null;
    }
  };

  const sseLabel =
    sseState === 'live'
      ? 'SSE Live'
      : sseState === 'connecting'
        ? 'SSE Connecting'
        : sseState === 'reconnecting'
          ? 'SSE Reconnecting'
          : 'Polling';

  return (
    <div className="console-shell" data-theme={theme} data-accent={accent}>
      <header className="topbar">
        <div className="brand">
          <button
            type="button"
            className="sidebar-toggle"
            aria-label={sidebarCollapsed ? 'Expand navigation rail' : 'Collapse navigation rail'}
            onClick={() => setSidebarCollapsed((prev) => !prev)}
          >
            <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
              <path
                d="M3.5 5.5h13M3.5 10h13M3.5 14.5h13"
                stroke="currentColor"
                strokeWidth="1.7"
                strokeLinecap="round"
              />
            </svg>
          </button>
          <button
            type="button"
            className="brand-home-btn"
            aria-label="Go to Fleet Overview"
            onClick={() =>
              navigateWithIntent({
                tab: 'overview',
                reason: undefined,
              })
            }
          >
            <svg viewBox="0 0 64 64" width="28" height="28" className="brand-logo" aria-hidden="true">
              <rect x="4" y="4" width="56" height="56" rx="14" fill="var(--surface-0)" stroke="var(--accent)" strokeWidth="3.2" />
              <path d="M16 44V20h7l9 13 9-13h7v24h-7V31l-9 12-9-12v13z" fill="var(--text-primary)" />
              <circle cx="49" cy="15" r="4" fill="var(--accent)" />
            </svg>
            <span className="brand-title">{snapshot.project_name}</span>
          </button>
          <div className="meta-pills">
            <button
              type="button"
              className={`sse-pill sse-${sseState} pill-btn-reset`}
              data-testid="sse-status"
              title="Click to sync live snapshot now"
              onClick={handleManualRefresh}
            >
              <span className="sse-dot" aria-hidden="true" />
              <span>{sseLabel}</span>
            </button>
            <button
              type="button"
              className="pill-btn-reset"
              title="Open Approvals & Governance"
              onClick={() =>
                navigateWithIntent({
                  tab: 'approvals',
                  reason: `Approval gate mode: ${modeUpper}`,
                })
              }
            >
              <Badge
                label={`MODE: ${modeUpper}`}
                tone={modeUpper === 'AUTO' ? 'ok' : 'warn'}
              />
            </button>
            <button
              type="button"
              className="pill-btn-reset"
              title="Open AWS Cloud & Edge topology"
              onClick={() =>
                navigateWithIntent({
                  tab: 'aws',
                  reason: `Cloud target: ${cloudUpper}`,
                })
              }
            >
              <Badge label={`CLOUD: ${cloudUpper}`} />
            </button>
            <button
              type="button"
              className="pill-btn-reset"
              title="Open Alarms & On-Call notification routing"
              onClick={() =>
                navigateWithIntent({
                  tab: 'alarms',
                  reason: `Push alert subscriptions: ${data.push_subscriptions_count}`,
                })
              }
            >
              <Badge
                label={`PUSH SUBS: ${data.push_subscriptions_count}`}
                tone={data.push_subscriptions_count > 0 ? 'ok' : 'info'}
              />
            </button>
          </div>
        </div>

        <div className="controls">
          <button
            type="button"
            className="cmd-trigger"
            aria-label="Open Command Palette"
            onClick={() => setCommandOpen(true)}
          >
            <span>Quick Jump</span>
            <kbd className="kbd-chip">⌘K</kbd>
          </button>
          <input
            type="password"
            aria-label="Bearer token"
            placeholder="OIDC / Bearer token"
            value={bearerTokenInput}
            onChange={(e) => setBearerTokenInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                handleManualRefresh();
              }
            }}
            style={{ width: '160px' }}
          />
          <input
            type="text"
            aria-label="Operator handle"
            placeholder="Operator handle"
            value={actor}
            onChange={(e) => setActor(e.target.value)}
            style={{ width: '140px' }}
          />
          <button
            type="button"
            className="btn-accent"
            onClick={() => void handleSubscribePush()}
          >
            Enable Push Alerts
          </button>
          <select
            aria-label="Auto refresh interval"
            value={String(pollIntervalMs)}
            onChange={(e) => setPollIntervalMs(Number(e.target.value))}
          >
            <option value="2000">2s</option>
            <option value="5000">5s</option>
            <option value="15000">15s</option>
            <option value="0">Paused</option>
          </select>
          <button type="button" onClick={handleManualRefresh}>
            Refresh Now
          </button>
          <div className="accent-switcher" role="group" aria-label="Accent Palette">
            {ACCENT_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                className={`accent-btn ${accent === opt.id ? 'accent-btn-active' : ''}`}
                aria-pressed={accent === opt.id}
                onClick={() => setAccent(opt.id)}
              >
                <span className={`accent-swatch accent-swatch-${opt.id}`} aria-hidden="true" />
                <span>{opt.label}</span>
              </button>
            ))}
          </div>
          <button
            type="button"
            className="theme-toggle"
            aria-label={theme === 'dark' ? 'Switch to Light Theme' : 'Switch to Dark Theme'}
            onClick={() => setTheme((prev) => (prev === 'dark' ? 'light' : 'dark'))}
          >
            {theme === 'dark' ? '☀ Light' : '☾ Dark'}
          </button>
        </div>
      </header>

      <div className={`workspace-frame ${sidebarCollapsed ? 'workspace-collapsed' : ''}`}>
        <aside className="sidebar-rail" aria-label="Primary Navigation">
          <nav className="nav-rail-list" role="tablist" aria-label="Makefast Console Views">
            {TABS.map((tab) => {
              const count = tabCount(tab.id);
              const isSelected = activeTab === tab.id;
              return (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-label={tab.label}
                  aria-selected={isSelected}
                  className={`rail-tab-btn ${isSelected ? 'rail-tab-active' : ''}`}
                  onClick={() => selectTab(tab.id)}
                  title={tab.label}
                >
                  <NavIcon id={tab.id} />
                  {!sidebarCollapsed && <span className="rail-tab-label">{tab.label}</span>}
                  {!sidebarCollapsed && count !== null && (
                    <span
                      aria-hidden="true"
                      className={`rail-count tabular ${tab.id === 'alarms' ? 'rail-count-err' : ''}`}
                    >
                      {count}
                    </span>
                  )}
                </button>
              );
            })}
          </nav>

          {!sidebarCollapsed && (
            <button
              type="button"
              className="sidebar-footer sidebar-footer-btn"
              disabled={!snapshot.public_key_hex}
              title={
                snapshot.public_key_hex
                  ? 'Click to copy full Ed25519 verifying key'
                  : 'Verifying key pending'
              }
              onClick={() => {
                if (snapshot.public_key_hex) {
                  copyText(snapshot.public_key_hex, 'Ed25519 Verifying Key');
                }
              }}
            >
              <div className="sidebar-key-label">Ed25519 Verifying Key</div>
              <div className="sidebar-key-val mono">
                {snapshot.public_key_hex
                  ? `${snapshot.public_key_hex.slice(0, 16)}...`
                  : 'pending'}
              </div>
            </button>
          )}
        </aside>

        <main className="main-stage">
          <FiringAlarmBanner
            alarms={data.active_alarms}
            audibleEnabled={audibleEnabled}
            onToggleAudible={() => setAudibleEnabled((prev) => !prev)}
            onAcknowledge={(alarmId) => void handleAckAlarm(alarmId)}
            navigator={consoleNavigator}
          />

          <div className="status-banner">
            <span data-testid="console-status">{statusMessage}</span>
            <button
              type="button"
              className="status-key-btn mono"
              disabled={!snapshot.public_key_hex}
              title={
                snapshot.public_key_hex
                  ? 'Click to copy full Ed25519 verifying key'
                  : 'Verifying key pending'
              }
              onClick={() => {
                if (snapshot.public_key_hex) {
                  copyText(snapshot.public_key_hex, 'Ed25519 Verifying Key');
                }
              }}
            >
              {snapshot.public_key_hex
                ? `Ed25519 Key: ${snapshot.public_key_hex.slice(0, 16)}...`
                : 'Ed25519 Key: pending'}
            </button>
          </div>

          <JourneyContextBar
            previousEntry={previousHistoryEntry}
            activeReason={journeyReason}
            onGoBack={goBack}
            onDismissReason={() => setJourneyReason(null)}
          />

          <div role="tabpanel">
            {activeTab === 'profiles' && (
              <FeatureProfileView
                profiles={featureProfiles}
                featureAggregate={data.feature_aggregate ?? null}
                selectedProfileId={selectedProfileId}
                onSelectProfile={(id) => setSelectedProfileId(id)}
                recentRuns={snapshot.recent_runs}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'profiles' ? activeIntent : null}
              />
            )}
            {activeTab === 'aws' && (
              <AwsCloudView
                awsLive={data.aws_live}
                awsEmulator={data.aws_emulator}
                latestProfile={featureProfiles[0] ?? null}
                onOpenFeatureLab={(profileId) => {
                  navigateWithIntent({
                    tab: 'profiles',
                    profileId,
                    focusSection: 'cost',
                    reason: 'AWS Cloud & Edge → Feature Lab Cost Studio',
                  });
                }}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'aws' ? activeIntent : null}
              />
            )}
            {activeTab === 'overview' && (
              <OverviewView
                data={data}
                onOpenFeatureLab={(profileId) => {
                  navigateWithIntent({
                    tab: 'profiles',
                    profileId,
                    reason: 'Fleet Overview → Feature Lab',
                  });
                }}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'overview' ? activeIntent : null}
              />
            )}
            {activeTab === 'alarms' && (
              <AlarmsView
                alarms={data.active_alarms}
                incidents={snapshot.recent_incidents}
                audibleEnabled={audibleEnabled}
                onToggleAudible={() => setAudibleEnabled((prev) => !prev)}
                onAcknowledge={(alarmId) => void handleAckAlarm(alarmId)}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'alarms' ? activeIntent : null}
              />
            )}
            {activeTab === 'forks' && (
              <ForksView
                forks={snapshot.active_forks}
                incidents={snapshot.recent_incidents}
                onDestroyFork={(forkId) => void handleDestroyFork(forkId)}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'forks' ? activeIntent : null}
              />
            )}
            {activeTab === 'runs' && (
              <ProofRunsView
                runs={snapshot.recent_runs}
                activeForks={snapshot.active_forks}
                profiles={featureProfiles}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'runs' ? activeIntent : null}
              />
            )}
            {activeTab === 'approvals' && (
              <ApprovalsView
                changelog={data.changelog}
                recentRuns={snapshot.recent_runs}
                actor={actor}
                onSubmitApproval={(params) => void handleSubmitApproval(params)}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'approvals' ? activeIntent : null}
              />
            )}
            {activeTab === 'observability' && (
              <ObservabilityView
                dashboards={data.dashboards}
                defaultService={data.active_alarms[0]?.service ?? snapshot.project_name}
                telemetrySummary={data.telemetry_summary}
                bearerToken={debouncedBearerToken}
                alarms={data.active_alarms}
                profiles={featureProfiles}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'observability' ? activeIntent : null}
              />
            )}
          </div>
        </main>
      </div>

      <ReceiptInspectorModal
        receiptId={inspectedReceipt?.receiptId ?? null}
        sourceLabel={inspectedReceipt?.sourceLabel}
        data={data}
        navigator={consoleNavigator}
        onClose={() => setInspectedReceipt(null)}
      />

      <CommandPalette
        open={commandOpen}
        onClose={() => setCommandOpen(false)}
        tabs={TABS}
        profiles={featureProfiles}
        alarms={data.active_alarms}
        forks={snapshot.active_forks}
        runs={snapshot.recent_runs}
        receipts={snapshot.recent_receipts}
        incidents={snapshot.recent_incidents}
        services={data.telemetry_summary?.services ?? []}
        theme={theme}
        accent={accent}
        onSelectTab={selectTab}
        onSelectProfile={(id) => setSelectedProfileId(id)}
        onToggleTheme={() => setTheme((prev) => (prev === 'dark' ? 'light' : 'dark'))}
        onSelectAccent={(next) => setAccent(next)}
        onRefresh={handleManualRefresh}
        navigator={consoleNavigator}
      />
    </div>
  );
}
