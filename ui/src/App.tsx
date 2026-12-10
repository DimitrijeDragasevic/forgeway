import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react';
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
import type { ConsoleDepthLevel } from './components/HoloDepthPod';
import { HolographicBackdrop } from './components/HolographicBackdrop';
import { JourneyContextBar } from './components/JourneyContextBar';
import { ObservabilityView } from './components/ObservabilityView';
import { OverviewView } from './components/OverviewView';
import { PipelineOverviewStrip } from './components/PipelineOverviewStrip';
import { ProofRunsView } from './components/ProofRunsView';
import { DesignSkinContext } from './components/ProtossRelicDeck';
import { ReceiptInspectorModal } from './components/ReceiptInspectorModal';
import { Badge } from './formatters';
import {
  sortProfilesNewestFirst,
  tabLabel,
  type ConsoleJourneyIntent,
  type ConsoleNavigator,
  type JourneyHistoryEntry,
  type SequencedJourneyIntent,
} from './navigation';
import type {
  ConsoleAccent,
  ConsoleDesignSkin,
  ConsoleExtendedSnapshot,
  ConsoleTabId,
  ConsoleTheme,
  SseConnectionState,
} from './types';

const ACCENT_OPTIONS: Array<{ id: ConsoleAccent; label: string }> = [
  { id: 'gold', label: 'Gold' },
  { id: 'psionic', label: 'Psionic' },
  { id: 'void', label: 'Void' },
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

interface NavState {
  activeTab: ConsoleTabId;
  activeIntent: SequencedJourneyIntent | null;
  history: JourneyHistoryEntry[];
  reason: string | null;
}

type NavAction =
  | { type: 'auto_focus_profiles' }
  | { type: 'select_tab'; tab: ConsoleTabId }
  | { type: 'navigate'; intent: SequencedJourneyIntent }
  | { type: 'consume_intent'; seq: number }
  | { type: 'go_back' }
  | { type: 'dismiss_context' };

function navReducer(state: NavState, action: NavAction): NavState {
  switch (action.type) {
    case 'auto_focus_profiles':
      return { ...state, activeTab: 'profiles' };
    case 'select_tab':
      return {
        activeTab: action.tab,
        activeIntent: null,
        history: [],
        reason: null,
      };
    case 'navigate': {
      const nextHistory =
        state.activeTab !== action.intent.tab
          ? [
              ...state.history
                .filter((entry, idx) =>
                  idx === state.history.length - 1 ? entry.tab !== state.activeTab : true
                )
                .slice(-9),
              {
                tab: state.activeTab,
                label: tabLabel(state.activeTab),
                reason: state.reason,
              },
            ]
          : state.history;
      return {
        activeTab: action.intent.tab,
        activeIntent: action.intent,
        history: nextHistory,
        reason: action.intent.reason ?? null,
      };
    }
    case 'consume_intent':
      if (state.activeIntent?.seq !== action.seq) {
        return state;
      }
      return { ...state, activeIntent: null };
    case 'go_back': {
      if (state.history.length === 0) return state;
      const prev = state.history[state.history.length - 1];
      return {
        activeTab: prev.tab,
        activeIntent: null,
        history: state.history.slice(0, -1),
        reason: prev.reason ?? null,
      };
    }
    case 'dismiss_context':
      return {
        ...state,
        activeIntent: null,
        history: [],
        reason: null,
      };
  }
}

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
  const [navState, dispatchNav] = useReducer(navReducer, {
    activeTab: 'overview',
    activeIntent: null,
    history: [],
    reason: null,
  });
  const [selectedProfileId, setSelectedProfileId] = useState<string | null>(null);
  const [data, setData] = useState<ConsoleExtendedSnapshot>(EMPTY_SNAPSHOT);
  const [bearerTokenInput, setBearerTokenInput] = useState('');
  const [debouncedBearerToken, setDebouncedBearerToken] = useState('');
  const [actor, setActor] = useState('console-operator');
  const [pollIntervalMs, setPollIntervalMs] = useState(5000);
  const [audibleEnabled, setAudibleEnabled] = useState(false);
  const [theme, setTheme] = useState<ConsoleTheme>('dark');
  const [accent, setAccent] = useState<ConsoleAccent>('gold');
  const [skin, setSkin] = useState<ConsoleDesignSkin>('apple');
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [depthLevel, setDepthLevel] = useState<ConsoleDepthLevel>(1);
  const [deckOpen, setDeckOpen] = useState(false);
  const [commandOpen, setCommandOpen] = useState(false);
  const [sseState, setSseState] = useState<SseConnectionState>('connecting');
  const [statusMessage, setStatusMessage] = useState(
    'Connecting to local Makefast snapshot API...'
  );
  const [toast, setToast] = useState<{
    id: number;
    message: string;
    tone: 'ok' | 'err' | 'info';
  } | null>(null);

  const [inspectedReceipt, setInspectedReceipt] = useState<{
    receiptId: string;
    sourceLabel?: string;
  } | null>(null);

  const intentSeqRef = useRef(0);
  const toastSeqRef = useRef(0);
  const toastTimerRef = useRef<number | null>(null);
  const stickyStatusUntilRef = useRef<number>(0);

  const audibleRef = useRef(audibleEnabled);
  audibleRef.current = audibleEnabled;

  const bearerTokenRef = useRef(bearerTokenInput);
  bearerTokenRef.current = bearerTokenInput;

  const userPickedTabRef = useRef(false);
  const seenFiringAlarmIdsRef = useRef<Set<string>>(new Set());

  const showToast = useCallback((message: string, tone: 'ok' | 'err' | 'info' = 'info') => {
    toastSeqRef.current += 1;
    const id = toastSeqRef.current;
    setToast({ id, message, tone });
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast((prev) => (prev?.id === id ? null : prev));
    }, 3200);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  // Debounce Bearer token changes (350ms) so typing never triggers a network/SSE storm (NEW-25).
  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedBearerToken(bearerTokenInput);
    }, 350);
    return () => window.clearTimeout(timer);
  }, [bearerTokenInput]);

  // Global Cmd+K / Ctrl+K shortcut for Command Palette (closes stacked Receipt modal first).
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setInspectedReceipt(null);
        setCommandOpen((prev) => !prev);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const refreshData = useCallback(async (tokenOverride?: string, isBackgroundPoll = false) => {
    const tok = tokenOverride ?? bearerTokenRef.current;
    try {
      const next = await fetchExtendedSnapshot(tok);
      setData(next);
      // Do not overwrite recent action errors or confirmations during silent background polls
      if (!isBackgroundPoll || Date.now() >= stickyStatusUntilRef.current) {
        setStatusMessage(`Live snapshot synced (${next.snapshot.project_name})`);
      }

      if (
        !userPickedTabRef.current &&
        Array.isArray(next.feature_profiles) &&
        next.feature_profiles.length > 0
      ) {
        dispatchNav({ type: 'auto_focus_profiles' });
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
    void refreshData(debouncedBearerToken, false);
  }, [debouncedBearerToken, refreshData]);

  // Auto-refresh polling interval (uses debounced token via ref).
  useEffect(() => {
    if (pollIntervalMs <= 0) {
      return undefined;
    }
    const timer = window.setInterval(() => {
      void refreshRef.current(undefined, true);
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [pollIntervalMs]);

  // Single persistent SSE subscription to GET /api/v1/events (uses authenticated fetch stream when Bearer token is set).
  useEffect(() => {
    return subscribeLiveEvents(
      () => {
        void refreshRef.current(undefined, true);
      },
      (state) => {
        setSseState(state);
      },
      debouncedBearerToken
    );
  }, [debouncedBearerToken]);

  const selectTab = useCallback((tab: ConsoleTabId) => {
    userPickedTabRef.current = true;
    dispatchNav({ type: 'select_tab', tab });
  }, []);

  const navigateWithIntent = useCallback((intent: ConsoleJourneyIntent) => {
    userPickedTabRef.current = true;
    if (intent.tab === 'profiles' && intent.profileId) {
      setSelectedProfileId(intent.profileId);
    }
    intentSeqRef.current += 1;
    dispatchNav({ type: 'navigate', intent: { ...intent, seq: intentSeqRef.current } });
  }, []);

  const consumeIntent = useCallback((seq: number) => {
    dispatchNav({ type: 'consume_intent', seq });
  }, []);

  const goBack = useCallback(() => {
    userPickedTabRef.current = true;
    dispatchNav({ type: 'go_back' });
  }, []);

  const openReceipt = useCallback((receiptId: string, sourceLabel?: string) => {
    setCommandOpen(false);
    setInspectedReceipt({ receiptId, sourceLabel });
  }, []);

  const copyText = useCallback(
    (text: string, label: string) => {
      const announceOk = () => {
        stickyStatusUntilRef.current = Date.now() + 8000;
        const msg = `Copied ${label} to clipboard`;
        setStatusMessage(msg);
        showToast(msg, 'ok');
      };
      const announceFallback = () => {
        stickyStatusUntilRef.current = Date.now() + 8000;
        const msg = `Clipboard unavailable for ${label}`;
        setStatusMessage(msg);
        showToast(msg, 'info');
      };

      if (
        typeof navigator !== 'undefined' &&
        navigator.clipboard &&
        typeof navigator.clipboard.writeText === 'function'
      ) {
        void navigator.clipboard
          .writeText(text)
          .then(announceOk)
          .catch(announceFallback);
        return;
      }

      // Honest fallback via textarea + execCommand when Clipboard API isn't present
      if (typeof document !== 'undefined' && typeof document.execCommand === 'function') {
        try {
          const ta = document.createElement('textarea');
          ta.value = text;
          ta.setAttribute('readonly', 'true');
          ta.style.position = 'fixed';
          ta.style.opacity = '0';
          document.body.appendChild(ta);
          ta.select();
          const ok = document.execCommand('copy');
          document.body.removeChild(ta);
          if (ok) {
            announceOk();
            return;
          }
        } catch {
          // Fall through to honest unavailable notice
        }
      }
      announceFallback();
    },
    [showToast]
  );

  const consoleNavigator = useMemo<ConsoleNavigator>(
    () => ({
      navigate: navigateWithIntent,
      consumeIntent,
      openReceipt,
      copyText,
      goBack,
    }),
    [navigateWithIntent, consumeIntent, openReceipt, copyText, goBack]
  );

  const handleManualRefresh = () => {
    stickyStatusUntilRef.current = 0;
    setDebouncedBearerToken(bearerTokenRef.current);
    void refreshData(bearerTokenRef.current, false);
  };

  const handleAckAlarm = async (alarmId: string): Promise<boolean> => {
    const token = bearerTokenRef.current;
    try {
      await ackAlarm(
        {
          alarm_id: alarmId,
          actor: actor.trim() || 'console-operator',
        },
        token
      );
      stickyStatusUntilRef.current = Date.now() + 8000;
      setStatusMessage(`Acknowledged alarm ${alarmId}`);
      showToast(`Acknowledged alarm ${alarmId}`, 'ok');
      await refreshData(token, true);
      return true;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      stickyStatusUntilRef.current = Date.now() + 12000;
      setStatusMessage(`Acknowledge error: ${message}`);
      showToast(`Acknowledge failed: ${message}`, 'err');
      return false;
    }
  };

  const handleDestroyFork = async (forkId: string): Promise<boolean> => {
    const token = bearerTokenRef.current;
    try {
      await destroyFork({ fork_id: forkId }, token);
      stickyStatusUntilRef.current = Date.now() + 8000;
      setStatusMessage(`Destroyed fork ${forkId}`);
      showToast(`Destroyed fork ${forkId}`, 'ok');
      await refreshData(token, true);
      return true;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      stickyStatusUntilRef.current = Date.now() + 12000;
      setStatusMessage(`Destroy fork error: ${message}`);
      showToast(`Destroy fork failed: ${message}`, 'err');
      return false;
    }
  };

  const handleSubmitApproval = async (params: {
    repo: string;
    prNumber: number;
    commitSha: string;
    approved: boolean;
  }): Promise<{ ok: boolean; error?: string }> => {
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
      const summary = `Recorded PR #${params.prNumber} ${params.approved ? 'approval' : 'rejection'}`;
      stickyStatusUntilRef.current = Date.now() + 8000;
      setStatusMessage(summary);
      showToast(summary, 'ok');
      await refreshData(token, true);
      return { ok: true };
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      stickyStatusUntilRef.current = Date.now() + 12000;
      setStatusMessage(`PR approval error: ${message}`);
      showToast(`PR approval failed: ${message}`, 'err');
      return { ok: false, error: message };
    }
  };

  // SECURITY / CORRECTNESS (NEW-25): Never fabricate local-pwa-push:// endpoints or swallow errors.
  const handleSubscribePush = async () => {
    const token = bearerTokenRef.current;
    try {
      const vapid = await fetchVapidPublicKey(token);

      if (typeof Notification !== 'undefined' && Notification.permission === 'denied') {
        stickyStatusUntilRef.current = Date.now() + 12000;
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
        stickyStatusUntilRef.current = Date.now() + 12000;
        setStatusMessage(
          'Web Push unavailable: browser PushManager or Service Worker is not supported in this context.'
        );
        return;
      }

      const registration = await navigator.serviceWorker.ready;
      if (!registration || !registration.pushManager) {
        stickyStatusUntilRef.current = Date.now() + 12000;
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
        stickyStatusUntilRef.current = Date.now() + 12000;
        setStatusMessage(
          'Web Push subscribe error: browser returned an incomplete push subscription key bundle.'
        );
        return;
      }

      const result = await subscribePush({ endpoint, p256dh, auth }, token);
      stickyStatusUntilRef.current = Date.now() + 8000;
      setStatusMessage(
        `Subscribed Web Push alerts (${result.push_subscriptions_count} active)`
      );
      showToast(`Web Push alerts enabled (${result.push_subscriptions_count} active)`, 'ok');
      await refreshData(token, true);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      stickyStatusUntilRef.current = Date.now() + 12000;
      setStatusMessage(`Web Push subscribe error: ${message}`);
    }
  };

  const { snapshot } = data;
  const sortedProfiles = useMemo(
    () => sortProfilesNewestFirst(data.feature_profiles),
    [data.feature_profiles]
  );
  const activeProfileForAws =
    (selectedProfileId
      ? sortedProfiles.find((p) => p.profile_id === selectedProfileId)
      : null) ??
    sortedProfiles[0] ??
    null;

  const modeUpper = snapshot.approval_mode.toUpperCase();
  const cloudUpper = (snapshot.cloud ?? 'local').toUpperCase();
  const firingCount = data.active_alarms.filter((a) => a.state === 'firing').length;
  const previousHistoryEntry =
    navState.history.length > 0 ? navState.history[navState.history.length - 1] : null;
  const { activeTab, activeIntent, reason: journeyReason } = navState;

  const tabCount = (id: ConsoleTabId): number | null => {
    switch (id) {
      case 'profiles':
        return sortedProfiles.length > 0 ? sortedProfiles.length : null;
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

  const isInfraPillar = activeTab === 'forks' || activeTab === 'aws';
  const isShipPillar = activeTab === 'runs' || activeTab === 'approvals';
  const isAdvancedPillar =
    activeTab === 'overview' || activeTab === 'alarms' || activeTab === 'observability';

  const advancedTabs: Array<{ id: ConsoleTabId; label: string; short: string }> = [
    { id: 'overview', label: 'Fleet Overview', short: 'Fleet' },
    { id: 'alarms', label: 'Alarms & On-Call', short: 'Alarms' },
    { id: 'observability', label: 'Observability & Dashboards', short: 'Metrics' },
  ];

  const activeAdvancedShort =
    advancedTabs.find((t) => t.id === activeTab)?.short ?? null;

  return (
    <DesignSkinContext.Provider value={skin}>
      <div className="console-shell" data-theme={theme} data-accent={accent} data-skin={skin}>
        <HolographicBackdrop />
        <header className="topbar">
          <div className="brand">
            <button
              type="button"
              className="brand-home-btn"
              aria-label="Go to Fleet Overview"
              onClick={() => {
                setAdvancedOpen(false);
                selectTab('overview');
              }}
            >
              {skin === 'apple' ? (
                <svg
                  viewBox="0 0 64 64"
                  width="26"
                  height="26"
                  className="brand-logo"
                  aria-hidden="true"
                >
                  <rect
                    x="4"
                    y="4"
                    width="56"
                    height="56"
                    rx="14"
                    fill="#050506"
                    stroke="rgba(255,255,255,0.18)"
                    strokeWidth="2"
                  />
                  <path
                    d="M18 46V35.5L32 28M32 28V16M46 46V35.5L32 28"
                    fill="none"
                    stroke="#f5f5f7"
                    strokeWidth="3.2"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                  <path
                    d="M32 28L46 19"
                    fill="none"
                    stroke="#64d2ff"
                    strokeWidth="3.6"
                    strokeLinecap="round"
                  />
                  <circle cx="32" cy="28" r="5" fill="#f5c518" />
                </svg>
              ) : (
                <svg
                  viewBox="0 0 64 64"
                  width="28"
                  height="28"
                  className="brand-logo"
                  aria-hidden="true"
                >
                  <polygon
                    points="32,3 57,17.5 57,46.5 32,61 7,46.5 7,17.5"
                    fill="var(--surface-0)"
                    stroke="var(--accent)"
                    strokeWidth="3.2"
                  />
                  <polygon points="32,14 42,32 32,50 22,32" fill="var(--psionic)" />
                </svg>
              )}
              <span className="brand-title">{snapshot.project_name}</span>
            </button>
            <button
              type="button"
              className="pill-btn-reset"
              title="Click to sync live snapshot now"
              onClick={handleManualRefresh}
            >
              <span className={`sse-pill sse-${sseState}`} data-testid="sse-status">
                <span className="sse-dot" aria-hidden="true" />
                <span>{sseLabel}</span>
              </span>
            </button>
          </div>

          {/* 3-Step Empirical Pipeline Segmented Control (1 · Fork → 2 · Replay → 3 · Measure) + Ops */}
          <nav
            className="protoss-workflow-nav apple-pipeline-nav"
            role="tablist"
            aria-label="Makefast Console Views"
          >
            <div
              className={`pipeline-step-cluster ${
                isInfraPillar ? 'pipeline-step-cluster-active' : ''
              }`}
            >
              <button
                type="button"
                aria-label="1 · Fork"
                aria-pressed={isInfraPillar}
                className={`workflow-pillar-btn ${isInfraPillar ? 'workflow-pillar-active' : ''}`}
                onClick={() => {
                  setAdvancedOpen(false);
                  selectTab(activeTab === 'aws' ? 'aws' : 'forks');
                }}
              >
                <NavIcon id="forks" />
                <span>1 · Fork</span>
                {!isInfraPillar && snapshot.active_forks.length > 0 && (
                  <span className="rail-count tabular">{snapshot.active_forks.length}</span>
                )}
              </button>
              <div
                className={`pillar-inline-tabs ${
                  isInfraPillar ? 'pillar-inline-tabs-open' : 'pillar-inline-tabs-collapsed'
                }`}
              >
                <button
                  type="button"
                  role="tab"
                  aria-label="System Forks"
                  aria-selected={activeTab === 'forks'}
                  className={`pillar-subnav-btn ${
                    activeTab === 'forks' ? 'pillar-subnav-active' : ''
                  }`}
                  onClick={() => {
                    setAdvancedOpen(false);
                    selectTab('forks');
                  }}
                >
                  {`Forks & DBs (${snapshot.active_forks.length})`}
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-label="AWS Cloud & Edge"
                  aria-selected={activeTab === 'aws'}
                  className={`pillar-subnav-btn ${
                    activeTab === 'aws' ? 'pillar-subnav-active' : ''
                  }`}
                  onClick={() => {
                    setAdvancedOpen(false);
                    selectTab('aws');
                  }}
                >
                  AWS Env
                </button>
              </div>
            </div>

            <span className="pipeline-nav-chevron" aria-hidden="true">
              ›
            </span>

            <div
              className={`pipeline-step-cluster ${
                isShipPillar ? 'pipeline-step-cluster-active' : ''
              }`}
            >
              <button
                type="button"
                aria-label="2 · Replay"
                aria-pressed={isShipPillar}
                className={`workflow-pillar-btn ${isShipPillar ? 'workflow-pillar-active' : ''}`}
                onClick={() => {
                  setAdvancedOpen(false);
                  selectTab(activeTab === 'approvals' ? 'approvals' : 'runs');
                }}
              >
                <NavIcon id="runs" />
                <span>2 · Replay</span>
                {!isShipPillar && snapshot.recent_runs.length > 0 && (
                  <span className="rail-count tabular">{snapshot.recent_runs.length}</span>
                )}
              </button>
              <div
                className={`pillar-inline-tabs ${
                  isShipPillar ? 'pillar-inline-tabs-open' : 'pillar-inline-tabs-collapsed'
                }`}
              >
                <button
                  type="button"
                  role="tab"
                  aria-label="Proof Runs & Replays"
                  aria-selected={activeTab === 'runs'}
                  className={`pillar-subnav-btn ${
                    activeTab === 'runs' ? 'pillar-subnav-active' : ''
                  }`}
                  onClick={() => {
                    setAdvancedOpen(false);
                    selectTab('runs');
                  }}
                >
                  {`PR Test Runs (${snapshot.recent_runs.length})`}
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-label="Approvals & Change Log"
                  aria-selected={activeTab === 'approvals'}
                  className={`pillar-subnav-btn ${
                    activeTab === 'approvals' ? 'pillar-subnav-active' : ''
                  }`}
                  onClick={() => {
                    setAdvancedOpen(false);
                    selectTab('approvals');
                  }}
                >
                  {`PR Approvals (${data.changelog.length})`}
                </button>
              </div>
            </div>

            <span className="pipeline-nav-chevron" aria-hidden="true">
              ›
            </span>

            <button
              type="button"
              role="tab"
              aria-label="Feature Lab"
              aria-selected={activeTab === 'profiles'}
              className={`workflow-pillar-btn ${
                activeTab === 'profiles' ? 'workflow-pillar-active' : ''
              }`}
              onClick={() => {
                setAdvancedOpen(false);
                selectTab('profiles');
              }}
            >
              <NavIcon id="profiles" />
              <span>3 · Measure</span>
              {sortedProfiles.length > 0 && (
                <span className="rail-count tabular">{sortedProfiles.length}</span>
              )}
            </button>

            <span className="pipeline-nav-divider" aria-hidden="true" />

            <div className="advanced-menu-wrap">
              <button
                type="button"
                aria-expanded={advancedOpen}
                aria-haspopup="menu"
                aria-label="Advanced Views"
                data-testid="advanced-nav-toggle"
                className={`workflow-pillar-btn workflow-advanced-trigger ${
                  isAdvancedPillar || advancedOpen ? 'workflow-pillar-active' : ''
                }`}
                onClick={() => setAdvancedOpen((prev) => !prev)}
              >
                <span>{activeAdvancedShort ? `Ops · ${activeAdvancedShort}` : 'Ops'}</span>
                {firingCount > 0 && (
                  <span className="rail-count rail-count-err tabular">{firingCount}</span>
                )}
                <span aria-hidden="true" className="advanced-caret">
                  ▾
                </span>
              </button>

              <div
                className={`advanced-dropdown-menu ${
                  advancedOpen ? 'advanced-dropdown-open' : 'advanced-dropdown-collapsed'
                }`}
                aria-label="Advanced Console Views"
              >
                {advancedTabs.map((tab) => {
                  const count = tabCount(tab.id);
                  const isSel = activeTab === tab.id;
                  return (
                    <button
                      key={tab.id}
                      type="button"
                      role="tab"
                      aria-label={tab.label}
                      aria-selected={isSel}
                      className={`advanced-menu-item ${isSel ? 'advanced-menu-item-active' : ''}`}
                      onClick={() => {
                        setAdvancedOpen(false);
                        selectTab(tab.id);
                      }}
                    >
                      <NavIcon id={tab.id} />
                      <span>{tab.label}</span>
                      {count !== null && (
                        <span
                          className={`rail-count tabular ${
                            tab.id === 'alarms' ? 'rail-count-err' : ''
                          }`}
                        >
                          {count}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
          </nav>

        <div className="controls">
          <button
            type="button"
            className="cmd-trigger"
            aria-label="Open Command Palette"
            onClick={() => {
              setInspectedReceipt(null);
              setCommandOpen(true);
            }}
          >
            <span>Jump</span>
            <kbd className="kbd-chip">⌘K</kbd>
          </button>
          <button
            type="button"
            className={`cmd-trigger ${deckOpen ? 'cmd-trigger-active' : ''}`}
            aria-expanded={deckOpen}
            aria-label="Toggle System Control Deck"
            onClick={() => setDeckOpen((prev) => !prev)}
          >
            <span>{deckOpen ? 'Close ▴' : '⚙'}</span>
          </button>
        </div>

        {/* Collapsible System Settings Drawer (Hidden by default — zero top clutter) */}
        <div
          className={`topbar-deck ${deckOpen ? 'topbar-deck-open' : 'topbar-deck-collapsed'}`}
          data-testid="topbar-system-deck"
        >
          <div className="topbar-deck-inner">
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
              className="topbar-input-token"
            />
            <input
              type="text"
              aria-label="Operator handle"
              placeholder="Operator handle"
              value={actor}
              onChange={(e) => setActor(e.target.value)}
              className="topbar-input-actor"
            />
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
            <button type="button" className="btn-ghost-sm" onClick={handleManualRefresh}>
              Refresh Now
            </button>
            <button
              type="button"
              className="btn-accent"
              onClick={() => void handleSubscribePush()}
            >
              Enable Push Alerts
            </button>
            <button
              type="button"
              className="theme-toggle"
              aria-label={theme === 'dark' ? 'Switch to Light Theme' : 'Switch to Dark Theme'}
              onClick={() => setTheme((prev) => (prev === 'dark' ? 'light' : 'dark'))}
            >
              {theme === 'dark' ? '☀ Light' : '☾ Dark'}
            </button>
            <div
              className="design-skin-switcher"
              role="group"
              aria-label="Design System"
              data-testid="design-skin-toggle"
            >
              <button
                type="button"
                aria-pressed={skin === 'apple'}
                className={`design-skin-btn ${skin === 'apple' ? 'design-skin-btn-active' : ''}`}
                onClick={() => setSkin('apple')}
              >
                Apple Precision
              </button>
              <button
                type="button"
                aria-pressed={skin === 'protoss'}
                className={`design-skin-btn ${skin === 'protoss' ? 'design-skin-btn-active' : ''}`}
                onClick={() => setSkin('protoss')}
              >
                Protoss (Saved)
              </button>
            </div>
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
            <div
              className="holo-depth-dial"
              role="group"
              aria-label="Telemetry Depth Level"
              data-testid="holo-depth-dial"
            >
              {([
                { level: 1 as ConsoleDepthLevel, label: 'L1 · Bridge' },
                { level: 2 as ConsoleDepthLevel, label: 'L2 · Analysis' },
                { level: 3 as ConsoleDepthLevel, label: 'L3 · Forensics' },
              ]).map((m) => (
                <button
                  key={m.level}
                  type="button"
                  aria-pressed={depthLevel === m.level}
                  className={`holo-depth-dial-btn mono ${
                    depthLevel === m.level ? 'holo-depth-dial-btn-active' : ''
                  }`}
                  onClick={() => setDepthLevel(m.level)}
                >
                  {m.label}
                </button>
              ))}
            </div>
            <div className="meta-pills">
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
              <span className="muted-text mono" data-testid="console-status">
                {statusMessage}
              </span>
              <button
                type="button"
                className="btn-ghost-sm mono"
                disabled={!snapshot.public_key_hex}
                onClick={() => {
                  if (snapshot.public_key_hex) {
                    copyText(snapshot.public_key_hex, 'Ed25519 Verifying Key');
                  }
                }}
              >
                {snapshot.public_key_hex
                  ? `Ed25519 Key: ${snapshot.public_key_hex.slice(0, 12)}...`
                  : 'Ed25519 Key: pending'}
              </button>
            </div>
          </div>
        </div>
      </header>

      <main
        className={`main-stage main-stage-centered ${
          isInfraPillar || isShipPillar ? 'main-stage-with-subnav' : ''
        }`}
      >
        <FiringAlarmBanner
          alarms={data.active_alarms}
          audibleEnabled={audibleEnabled}
          onToggleAudible={() => setAudibleEnabled((prev) => !prev)}
          onAcknowledge={handleAckAlarm}
          navigator={consoleNavigator}
        />

        <JourneyContextBar
          previousEntry={previousHistoryEntry}
          activeReason={journeyReason}
          onGoBack={goBack}
          onDismiss={() => dispatchNav({ type: 'dismiss_context' })}
        />

        <PipelineOverviewStrip
          data={data}
          activeTab={activeTab}
          onSelectTab={(tab) => {
            setAdvancedOpen(false);
            selectTab(tab);
          }}
        />

        <div role="tabpanel">
            {activeTab === 'profiles' && (
              <FeatureProfileView
                profiles={sortedProfiles}
                featureAggregate={data.feature_aggregate ?? null}
                selectedProfileId={selectedProfileId}
                onSelectProfile={(id) => setSelectedProfileId(id)}
                recentRuns={snapshot.recent_runs}
                activeForks={snapshot.active_forks}
                awsLive={data.aws_live}
                awsEmulator={data.aws_emulator}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'profiles' ? activeIntent : null}
                depthLevel={depthLevel}
              />
            )}
            {activeTab === 'aws' && (
              <AwsCloudView
                awsLive={data.aws_live}
                awsEmulator={data.aws_emulator}
                latestProfile={activeProfileForAws}
                activeForks={snapshot.active_forks}
                recentRuns={snapshot.recent_runs}
                onOpenFeatureLab={(profileId, tierName) => {
                  navigateWithIntent({
                    tab: 'profiles',
                    profileId,
                    focusSection: 'cost',
                    tierName,
                    reason: tierName
                      ? `AWS Cloud & Edge → Feature Lab Cost Studio (${tierName})`
                      : 'AWS Cloud & Edge → Feature Lab Cost Studio',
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
                activeForks={snapshot.active_forks}
                audibleEnabled={audibleEnabled}
                onToggleAudible={() => setAudibleEnabled((prev) => !prev)}
                onAcknowledge={handleAckAlarm}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'alarms' ? activeIntent : null}
              />
            )}
            {activeTab === 'forks' && (
              <ForksView
                forks={snapshot.active_forks}
                incidents={snapshot.recent_incidents}
                recentRuns={snapshot.recent_runs}
                awsLive={data.aws_live}
                awsEmulator={data.aws_emulator}
                onDestroyFork={handleDestroyFork}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'forks' ? activeIntent : null}
              />
            )}
            {activeTab === 'runs' && (
              <ProofRunsView
                runs={snapshot.recent_runs}
                activeForks={snapshot.active_forks}
                profiles={sortedProfiles}
                awsLive={data.aws_live}
                awsEmulator={data.aws_emulator}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'runs' ? activeIntent : null}
              />
            )}
            {activeTab === 'approvals' && (
              <ApprovalsView
                changelog={data.changelog}
                recentRuns={snapshot.recent_runs}
                activeForks={snapshot.active_forks}
                profiles={sortedProfiles}
                awsLive={data.aws_live}
                actor={actor}
                onSubmitApproval={handleSubmitApproval}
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
                profiles={sortedProfiles}
                activeForks={snapshot.active_forks}
                recentRuns={snapshot.recent_runs}
                awsLive={data.aws_live}
                navigator={consoleNavigator}
                intent={activeIntent?.tab === 'observability' ? activeIntent : null}
              />
            )}
        </div>
      </main>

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
        profiles={sortedProfiles}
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

      {toast && (
        <div
          className={`console-toast console-toast-${toast.tone}`}
          role="status"
          aria-live="polite"
          data-testid="console-toast"
        >
          <span>{toast.message}</span>
          <button
            type="button"
            className="toast-dismiss-btn"
            aria-label="Dismiss notification"
            onClick={() => setToast(null)}
          >
            ×
          </button>
        </div>
      )}
      </div>
    </DesignSkinContext.Provider>
  );
}
