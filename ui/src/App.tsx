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
import { JourneyContextBar } from './components/JourneyContextBar';
import { ObservabilityView } from './components/ObservabilityView';
import { OverviewView } from './components/OverviewView';
import { ProofRunsView } from './components/ProofRunsView';
import { ReceiptInspectorModal } from './components/ReceiptInspectorModal';
import { Badge } from './formatters';
import {
  extractPrNumberFromForkId,
  sortProfilesNewestFirst,
  tabLabel,
  type ConsoleJourneyIntent,
  type ConsoleNavigator,
  type JourneyHistoryEntry,
  type SequencedJourneyIntent,
} from './navigation';
import type {
  AutoMeasureResponse,
  ConsoleAccent,
  ConsoleExtendedSnapshot,
  ConsoleTabId,
  ConsoleTheme,
  SseConnectionState,
} from './types';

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
  pr_approvals: [],
  push_subscriptions_count: 0,
  feature_profiles: [],
  fork_topology: null,
  replay_sessions: [],
};

const PRIMARY_TABS: Array<{ id: ConsoleTabId; label: string }> = [
  { id: 'profiles', label: 'Branch & PR' },
  { id: 'runs', label: 'Runs & Replay' },
  { id: 'forks', label: 'Forks' },
  { id: 'approvals', label: 'Approvals' },
];

const OPS_TABS: Array<{ id: ConsoleTabId; label: string; short: string }> = [
  { id: 'aws', label: 'Cloud & Sizing', short: 'Cloud' },
  { id: 'alarms', label: 'Alarms', short: 'Alarms' },
  { id: 'observability', label: 'Metrics', short: 'Metrics' },
  { id: 'overview', label: 'Overview', short: 'Overview' },
];

const OPS_TAB_IDS = new Set<ConsoleTabId>(OPS_TABS.map((t) => t.id));

const ALL_TABS: Array<{ id: ConsoleTabId; label: string }> = [
  ...PRIMARY_TABS,
  ...OPS_TABS.map(({ id, label }) => ({ id, label })),
];

interface NavState {
  activeTab: ConsoleTabId;
  activeIntent: SequencedJourneyIntent | null;
  history: JourneyHistoryEntry[];
  reason: string | null;
}

type NavAction =
  | { type: 'auto_focus_tab'; tab: ConsoleTabId }
  | { type: 'select_tab'; tab: ConsoleTabId }
  | { type: 'navigate'; intent: SequencedJourneyIntent }
  | { type: 'consume_intent'; seq: number }
  | { type: 'go_back' }
  | { type: 'dismiss_context' };

function navReducer(state: NavState, action: NavAction): NavState {
  switch (action.type) {
    case 'auto_focus_tab':
      return { ...state, activeTab: action.tab };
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
          <polygon
            points="6,4.5 15.5,10 6,15.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinejoin="round"
          />
        </svg>
      );
    case 'profiles':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <circle cx="5.5" cy="5" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <circle cx="5.5" cy="15" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <circle cx="14.5" cy="15" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <path
            d="M5.5 7v6M11.5 5h1.5a1.5 1.5 0 0 1 1.5 1.5V13M11.5 5l1.6-1.6M11.5 5l1.6 1.6"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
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
    activeTab: 'profiles',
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
  const [opsOpen, setOpsOpen] = useState(false);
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

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedBearerToken(bearerTokenInput);
    }, 350);
    return () => window.clearTimeout(timer);
  }, [bearerTokenInput]);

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
      if (!isBackgroundPoll || Date.now() >= stickyStatusUntilRef.current) {
        setStatusMessage(`Synced ${next.snapshot.project_name}`);
      }

      if (!userPickedTabRef.current) {
        if (Array.isArray(next.feature_profiles) && next.feature_profiles.length > 0) {
          dispatchNav({ type: 'auto_focus_tab', tab: 'profiles' });
        } else if (next.snapshot.active_forks.length > 0) {
          dispatchNav({ type: 'auto_focus_tab', tab: 'forks' });
        } else if (
          (Array.isArray(next.replay_sessions) && next.replay_sessions.length > 0) ||
          next.snapshot.recent_runs.length > 0
        ) {
          dispatchNav({ type: 'auto_focus_tab', tab: 'runs' });
        }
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
      setStatusMessage(`Sync error: ${message}`);
    }
  }, []);

  const refreshRef = useRef(refreshData);
  refreshRef.current = refreshData;

  useEffect(() => {
    void refreshData(debouncedBearerToken, false);
  }, [debouncedBearerToken, refreshData]);

  useEffect(() => {
    if (pollIntervalMs <= 0) {
      return undefined;
    }
    const timer = window.setInterval(() => {
      void refreshRef.current(undefined, true);
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [pollIntervalMs]);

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
    if (OPS_TAB_IDS.has(tab)) {
      setOpsOpen(true);
    }
    dispatchNav({ type: 'select_tab', tab });
  }, []);

  const navigateWithIntent = useCallback((intent: ConsoleJourneyIntent) => {
    userPickedTabRef.current = true;
    if (OPS_TAB_IDS.has(intent.tab)) {
      setOpsOpen(true);
    }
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
        const msg = `Copied ${label}`;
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
          // Fall through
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

  const handleProfileCreated = useCallback(
    (resp: AutoMeasureResponse) => {
      const created = resp.profile.discovery
        ? resp.profile
        : { ...resp.profile, discovery: resp.discovery };
      setData((prev) => {
        const existing = prev.feature_profiles ?? [];
        const rest = existing.filter((p) => p.profile_id !== created.profile_id);
        return {
          ...prev,
          feature_profiles: [created, ...rest],
        };
      });
      setSelectedProfileId(created.profile_id);
      stickyStatusUntilRef.current = Date.now() + 8000;
      const summary = `Auto-measured ${created.app_name} / ${created.feature_name}`;
      setStatusMessage(summary);
      showToast(summary, 'ok');
      void refreshData(bearerTokenRef.current, true);
    },
    [refreshData, showToast]
  );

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

  const handleSubscribePush = async () => {
    const token = bearerTokenRef.current;
    try {
      const vapid = await fetchVapidPublicKey(token);

      if (typeof Notification !== 'undefined' && Notification.permission === 'denied') {
        stickyStatusUntilRef.current = Date.now() + 12000;
        setStatusMessage(
          'Web Push subscribe error: browser notification permission is denied.'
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
          'Web Push unavailable: browser PushManager or Service Worker is not supported.'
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
        setStatusMessage('Web Push subscribe error: incomplete push subscription key bundle.');
        return;
      }

      const result = await subscribePush({ endpoint, p256dh, auth }, token);
      stickyStatusUntilRef.current = Date.now() + 8000;
      setStatusMessage(`Subscribed Web Push alerts (${result.push_subscriptions_count} active)`);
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

  const replayCount =
    (data.replay_sessions?.length ?? 0) > 0
      ? data.replay_sessions!.length
      : snapshot.recent_runs.length;
  const measureCount =
    sortedProfiles.length > 0 ? sortedProfiles.length : snapshot.recent_runs.length;

  const approvalsCount = useMemo(() => {
    const prNums = new Set<number>();
    for (const r of snapshot.recent_runs) {
      if (r.pr_number !== null && r.pr_number > 0) prNums.add(r.pr_number);
    }
    for (const f of snapshot.active_forks) {
      const pr = extractPrNumberFromForkId(f.fork_id);
      if (pr !== null) prNums.add(pr);
    }
    for (const c of data.changelog) {
      if (c.pr_number !== null && c.pr_number > 0) prNums.add(c.pr_number);
    }
    for (const a of data.pr_approvals ?? []) {
      if (a.pr_number > 0) prNums.add(a.pr_number);
    }
    for (const j of snapshot.queued_jobs) {
      if (j.pr_number !== null && j.pr_number > 0) prNums.add(j.pr_number);
    }
    return prNums.size > 0 ? prNums.size : data.changelog.length;
  }, [
    snapshot.recent_runs,
    snapshot.active_forks,
    snapshot.queued_jobs,
    data.changelog,
    data.pr_approvals,
  ]);

  const tabCount = (id: ConsoleTabId): number | null => {
    switch (id) {
      case 'forks':
        return snapshot.active_forks.length > 0 ? snapshot.active_forks.length : null;
      case 'runs':
        return replayCount > 0 ? replayCount : null;
      case 'profiles':
        return measureCount > 0 ? measureCount : null;
      case 'aws':
        return data.aws_emulator?.running ? 9 : null;
      case 'alarms':
        return firingCount > 0 ? firingCount : null;
      case 'approvals':
        return approvalsCount > 0 ? approvalsCount : null;
      default:
        return null;
    }
  };

  const sseLabel =
    sseState === 'live'
      ? 'Live'
      : sseState === 'connecting'
        ? 'Connecting'
        : sseState === 'reconnecting'
          ? 'Reconnecting'
          : 'Polling';

  const activeOpsTab = OPS_TABS.find((t) => t.id === activeTab) ?? null;

  return (
    <div className="console-shell" data-theme={theme} data-accent={accent}>
      <header className="topbar">
        <div className="brand">
          <button
            type="button"
            className="brand-home-btn"
            aria-label="Go to Branch & PR"
            onClick={() => selectTab('profiles')}
          >
            <svg
              viewBox="0 0 64 64"
              width="24"
              height="24"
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
                stroke="rgba(255,255,255,0.2)"
                strokeWidth="2.4"
              />
              <path
                d="M18 46V35.5L32 28M32 28V16M46 46V35.5L32 28"
                fill="none"
                stroke="#f5f5f7"
                strokeWidth="3.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
              <circle cx="32" cy="28" r="5" fill="#f5c518" />
            </svg>
            <span className="brand-title">{snapshot.project_name}</span>
          </button>
          <span className="topbar-crumb-sep" aria-hidden="true">
            /
          </span>
          <span className="topbar-active-crumb">{tabLabel(activeTab)}</span>
          <button
            type="button"
            className="pill-btn-reset"
            title="Sync live snapshot"
            onClick={handleManualRefresh}
          >
            <span className={`sse-pill sse-${sseState}`} data-testid="sse-status">
              <span className="sse-dot" aria-hidden="true" />
              <span>{sseLabel}</span>
            </span>
          </button>
        </div>

        <div className="controls">
          <button
            type="button"
            className="cmd-search-bar"
            aria-label="Open Command Palette"
            onClick={() => {
              setInspectedReceipt(null);
              setCommandOpen(true);
            }}
          >
            <svg viewBox="0 0 18 18" className="cmd-search-icon" aria-hidden="true">
              <circle cx="8" cy="8" r="5.2" fill="none" stroke="currentColor" strokeWidth="1.6" />
              <path d="M12 12l3.4 3.4" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
            </svg>
            <span className="cmd-search-placeholder">Search branches, PRs, forks…</span>
            <kbd className="kbd-chip">⌘K</kbd>
          </button>

          <button
            type="button"
            className={`cmd-icon-btn ${firingCount > 0 ? 'cmd-icon-btn-alert' : ''}`}
            aria-label="Open Alarms"
            title={firingCount > 0 ? `${firingCount} firing alarm(s)` : 'SLO Alarms'}
            onClick={() => selectTab('alarms')}
          >
            <NavIcon id="alarms" />
            {firingCount > 0 && (
              <span className="cmd-alert-dot tabular">{firingCount}</span>
            )}
          </button>

          <button
            type="button"
            className={`cmd-trigger ${deckOpen ? 'cmd-trigger-active' : ''}`}
            aria-expanded={deckOpen}
            aria-label="Toggle Settings"
            onClick={() => setDeckOpen((prev) => !prev)}
          >
            <span>{deckOpen ? 'Done' : 'Settings'}</span>
          </button>
        </div>

        {/* Clean single-row operator settings drawer */}
        <div
          className={`topbar-deck ${deckOpen ? 'topbar-deck-open' : 'topbar-deck-collapsed'}`}
          data-testid="topbar-system-deck"
        >
          <div className="topbar-deck-inner">
            <input
              type="password"
              aria-label="Bearer token"
              placeholder="Bearer token"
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
              className="btn-ghost-sm"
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
              {theme === 'dark' ? 'Light' : 'Dark'}
            </button>

            <div className="meta-pills">
              <Badge
                label={`MODE: ${modeUpper}`}
                tone={modeUpper === 'AUTO' ? 'ok' : 'warn'}
              />
              <button
                type="button"
                className="pill-btn-reset"
                title="Open Cloud & Sizing topology"
                onClick={() => selectTab('aws')}
              >
                <Badge label={`CLOUD: ${cloudUpper}`} />
              </button>
              <Badge
                label={`PUSH SUBS: ${data.push_subscriptions_count}`}
                tone={data.push_subscriptions_count > 0 ? 'ok' : 'info'}
              />
              <span className="muted-text mono" data-testid="console-status">
                {statusMessage}
              </span>
              {snapshot.public_key_hex && (
                <button
                  type="button"
                  className="btn-ghost-sm mono"
                  onClick={() =>
                    copyText(snapshot.public_key_hex, 'Ed25519 Verifying Key')
                  }
                >
                  {`Key ${snapshot.public_key_hex.slice(0, 10)}…`}
                </button>
              )}
            </div>
          </div>
        </div>
      </header>

      <div className="console-body">
        <aside className="swe-sidebar" aria-label="Workspace Navigation">
          <nav
            className="flat-primary-nav swe-sidebar-nav"
            role="tablist"
            aria-orientation="vertical"
            aria-label="Makefast Console Views"
          >
            <div className="sidebar-section">
              <span className="sidebar-section-label">Workspace</span>
              <div className="sidebar-tab-list">
                {PRIMARY_TABS.map((tab) => {
                  const isSelected = activeTab === tab.id;
                  const count = tabCount(tab.id);
                  return (
                    <button
                      key={tab.id}
                      type="button"
                      role="tab"
                      aria-label={tab.label}
                      aria-selected={isSelected}
                      className={`flat-nav-tab sidebar-nav-item ${isSelected ? 'flat-nav-tab-active' : ''}`}
                      onClick={() => selectTab(tab.id)}
                    >
                      <NavIcon id={tab.id} />
                      <span className="sidebar-nav-label">{tab.label}</span>
                      {count !== null && <span className="rail-count tabular">{count}</span>}
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="sidebar-divider" aria-hidden="true" />

            <div className="sidebar-section sidebar-infra-section">
              <button
                type="button"
                aria-expanded={opsOpen}
                aria-label="Infrastructure Views"
                data-testid="ops-nav-toggle"
                className={`sidebar-section-toggle ${activeOpsTab ? 'sidebar-section-toggle-active' : ''}`}
                onClick={() => setOpsOpen((prev) => !prev)}
              >
                <span className="sidebar-section-label">Infrastructure</span>
                <span className="sidebar-toggle-right">
                  {firingCount > 0 && (
                    <span className="rail-count rail-count-err tabular">{firingCount}</span>
                  )}
                  <span aria-hidden="true" className="sidebar-caret">
                    {opsOpen ? '▾' : '▸'}
                  </span>
                </span>
              </button>

              <div
                className={`sidebar-infra-list ${
                  opsOpen ? 'sidebar-infra-open' : 'sidebar-infra-collapsed'
                }`}
                role="group"
                aria-label="Infrastructure Views"
              >
                {OPS_TABS.map((tab) => {
                  const count = tabCount(tab.id);
                  const isSel = activeTab === tab.id;
                  return (
                    <button
                      key={tab.id}
                      type="button"
                      role="tab"
                      aria-label={tab.label}
                      aria-selected={isSel}
                      className={`flat-nav-tab sidebar-nav-item sidebar-infra-item ${isSel ? 'flat-nav-tab-active' : ''}`}
                      onClick={() => selectTab(tab.id)}
                    >
                      <NavIcon id={tab.id} />
                      <span className="sidebar-nav-label">{tab.label}</span>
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

          <div className="sidebar-footer">
            <div className="sidebar-cta-card">
              <div className="sidebar-cta-title">Quick Verify</div>
              <div className="sidebar-cta-sub">Diff branch &amp; run CoW checks</div>
              <button
                type="button"
                className="btn-accent sidebar-cta-btn"
                onClick={() =>
                  navigateWithIntent({
                    tab: 'profiles',
                    focusSection: 'tests',
                    reason: 'Quick Verify → Branch & PR',
                  })
                }
              >
                ⚡ Branch Hub
              </button>
            </div>
            <div className="sidebar-footer-row">
              <span className="sidebar-meta-label">Gate</span>
              <span className="mono sidebar-meta-val">{modeUpper}</span>
            </div>
            <div className="sidebar-footer-row">
              <span className="sidebar-meta-label">Target</span>
              <span className="mono sidebar-meta-val">{cloudUpper}</span>
            </div>
            {snapshot.public_key_hex && (
              <button
                type="button"
                className="sidebar-key-btn mono"
                title="Copy Ed25519 Verifying Key"
                onClick={() => copyText(snapshot.public_key_hex, 'Ed25519 Verifying Key')}
              >
                {`DSSE ${snapshot.public_key_hex.slice(0, 8)}…`}
              </button>
            )}
          </div>
        </aside>

        <main className="main-stage main-stage-workspace">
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

        <div role="tabpanel">
          {activeTab === 'forks' && (
            <ForksView
              forks={snapshot.active_forks}
              forkTopology={data.fork_topology ?? null}
              telemetrySummary={data.telemetry_summary}
              profiles={sortedProfiles}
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
              replaySessions={data.replay_sessions ?? []}
              activeForks={snapshot.active_forks}
              profiles={sortedProfiles}
              telemetrySummary={data.telemetry_summary}
              awsLive={data.aws_live}
              awsEmulator={data.aws_emulator}
              navigator={consoleNavigator}
              intent={activeIntent?.tab === 'runs' ? activeIntent : null}
            />
          )}
          {activeTab === 'profiles' && (
            <FeatureProfileView
              profiles={sortedProfiles}
              featureAggregate={data.feature_aggregate ?? null}
              selectedProfileId={selectedProfileId}
              onSelectProfile={(id) => setSelectedProfileId(id)}
              onProfileCreated={handleProfileCreated}
              recentRuns={snapshot.recent_runs}
              changelog={data.changelog}
              activeForks={snapshot.active_forks}
              replaySessions={data.replay_sessions ?? []}
              awsLive={data.aws_live}
              awsEmulator={data.aws_emulator}
              bearerToken={debouncedBearerToken}
              navigator={consoleNavigator}
              intent={activeIntent?.tab === 'profiles' ? activeIntent : null}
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
                  focusSection: 'sizing',
                  tierName,
                  reason: tierName
                    ? `Cloud → Measure Sizing (${tierName})`
                    : 'Cloud → Measure Sizing',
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
                  reason: 'Overview → Measure',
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
          {activeTab === 'approvals' && (
            <ApprovalsView
              projectName={snapshot.project_name}
              changelog={data.changelog}
              prApprovals={data.pr_approvals ?? []}
              queuedJobs={snapshot.queued_jobs}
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
        tabs={ALL_TABS}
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
  );
}
