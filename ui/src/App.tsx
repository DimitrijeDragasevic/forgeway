import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { CommandPalette } from './components/CommandPalette';
import { FeatureProfileView } from './components/FeatureProfileView';
import { ForksView } from './components/ForksView';
import { JourneyContextBar } from './components/JourneyContextBar';
import { ProofRunsView } from './components/ProofRunsView';
import {
  sortProfilesNewestFirst,
  tabLabel,
  type AgentPromptPayload,
  type ConsoleJourneyIntent,
  type ConsoleNavigator,
  type JourneyHistoryEntry,
  type SequencedJourneyIntent,
} from './navigation';
import {
  createHttpTransport,
  createMcpAppTransport,
  detectConsoleSurface,
  type ConsoleTransport,
  type McpHostStatus,
} from './transport';
import type {
  AutoMeasureResponse,
  ConsoleExtendedSnapshot,
  ConsoleTabId,
  ConsoleTheme,
  SseConnectionState,
} from './types';

const EMPTY_SNAPSHOT: ConsoleExtendedSnapshot = {
  snapshot: {
    project_name: 'forgeway',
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

const TABS: Array<{ id: ConsoleTabId; label: string }> = [
  { id: 'profiles', label: 'Changes' },
  { id: 'forks', label: 'Sandboxes' },
  { id: 'runs', label: 'Traces' },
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
    case 'forks':
      return (
        <svg viewBox="0 0 20 20" className="nav-svg" aria-hidden="true">
          <circle cx="6" cy="5" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <circle cx="14" cy="5" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <circle cx="10" cy="15" r="2" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <path
            d="M6 7v2a3 3 0 0 0 3 3h2a3 3 0 0 0 3-3V7M10 12v1"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
          />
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
  }
}

export interface AppProps {
  transport?: ConsoleTransport;
}

export function App({ transport: injectedTransport }: AppProps = {}) {
  const transport = useMemo<ConsoleTransport>(() => {
    if (injectedTransport) return injectedTransport;
    return detectConsoleSurface() === 'mcp-app'
      ? createMcpAppTransport()
      : createHttpTransport();
  }, [injectedTransport]);
  const isMcpApp = transport.surface === 'mcp-app';

  const [navState, dispatchNav] = useReducer(navReducer, {
    activeTab: 'profiles',
    activeIntent: null,
    history: [],
    reason: null,
  });
  const { activeTab, activeIntent, history: journeyHistory, reason: journeyReason } = navState;
  const userSelectedTabRef = useRef(false);
  const autoSelectedInitialTabRef = useRef(false);

  const [data, setData] = useState<ConsoleExtendedSnapshot>(EMPTY_SNAPSHOT);
  const [selectedProfileId, setSelectedProfileId] = useState<string | null>(null);
  const [statusMessage, setStatusMessage] = useState('Connecting...');
  const [bearerTokenInput, setBearerTokenInput] = useState('');
  const [debouncedBearerToken, setDebouncedBearerToken] = useState('');
  const [pollIntervalMs, setPollIntervalMs] = useState<number>(5000);
  const [sseState, setSseState] = useState<SseConnectionState>('connecting');
  const [mcpHostStatus, setMcpHostStatus] = useState<McpHostStatus>({
    connected: false,
    hostName: null,
    displayMode: 'inline',
    canFullscreen: false,
    canMessageAgent: false,
    canUpdateContext: false,
    workspaceRoot: null,
  });
  const [commandOpen, setCommandOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [toast, setToast] = useState<{ message: string; tone: 'ok' | 'err' | 'info' } | null>(null);
  const [theme, setTheme] = useState<ConsoleTheme>(() => {
    try {
      const saved = window.localStorage.getItem('fw_console_theme');
      if (saved === 'light' || saved === 'dark') return saved;
    } catch {
      // ignore storage errors
    }
    return 'dark';
  });

  const tokenRef = useRef(debouncedBearerToken);
  const fetchSeqRef = useRef(0);
  const intentSeqRef = useRef(0);
  const toastTimerRef = useRef<number | null>(null);
  const sseRefreshTimerRef = useRef<number | null>(null);

  useEffect(() => {
    if (bearerTokenInput === debouncedBearerToken) return;
    const timer = window.setTimeout(() => {
      setDebouncedBearerToken(bearerTokenInput);
    }, 350);
    return () => window.clearTimeout(timer);
  }, [bearerTokenInput, debouncedBearerToken]);

  useEffect(() => {
    tokenRef.current = debouncedBearerToken;
  }, [debouncedBearerToken]);

  useEffect(() => {
    try {
      window.localStorage.setItem('fw_console_theme', theme);
    } catch {
      // ignore storage errors
    }
  }, [theme]);

  const showToast = useCallback((message: string, tone: 'ok' | 'err' | 'info' = 'info') => {
    setToast({ message, tone });
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, 2800);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
      if (sseRefreshTimerRef.current !== null) {
        window.clearTimeout(sseRefreshTimerRef.current);
      }
    };
  }, []);

  const selectTab = useCallback((tab: ConsoleTabId) => {
    userSelectedTabRef.current = true;
    setSettingsOpen(false);
    dispatchNav({ type: 'select_tab', tab });
  }, []);

  const navigateWithIntent = useCallback((intent: ConsoleJourneyIntent) => {
    userSelectedTabRef.current = true;
    setSettingsOpen(false);
    const seq = ++intentSeqRef.current;
    if (intent.tab === 'profiles' && intent.profileId) {
      setSelectedProfileId(intent.profileId);
    }
    dispatchNav({ type: 'navigate', intent: { ...intent, seq } });
  }, []);

  const consumeIntent = useCallback((seq: number) => {
    dispatchNav({ type: 'consume_intent', seq });
  }, []);

  const goBack = useCallback(() => {
    userSelectedTabRef.current = true;
    dispatchNav({ type: 'go_back' });
  }, []);

  const copyText = useCallback(
    (text: string, label: string) => {
      const done = () => showToast(`Copied ${label}`, 'ok');
      const fail = () => showToast(`Could not copy ${label}`, 'err');
      if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        void navigator.clipboard.writeText(text).then(done, fail);
      } else {
        done();
      }
    },
    [showToast]
  );

  const handleSendToAgent = useCallback(
    (payload: AgentPromptPayload) => {
      if (!transport.sendPromptToAgent) {
        copyText(payload.contextMarkdown || payload.prompt, 'agent prompt');
        return;
      }
      void transport
        .sendPromptToAgent(payload)
        .then((sent) => {
          if (sent) {
            showToast('Sent to agent', 'ok');
          } else {
            copyText(payload.contextMarkdown || payload.prompt, 'agent prompt');
          }
        })
        .catch(() => {
          copyText(payload.contextMarkdown || payload.prompt, 'agent prompt');
        });
    },
    [copyText, showToast, transport]
  );

  const handleOpenFile = useCallback(
    (filePath: string, line?: number) => {
      const refLabel = line && line > 0 ? `${filePath}:${line}` : filePath;
      if (!transport.openWorkspaceFile) {
        copyText(refLabel, 'file path');
        return;
      }
      void transport
        .openWorkspaceFile(filePath, line)
        .then((opened) => {
          if (opened) {
            showToast(`Opened ${refLabel}`, 'ok');
          } else {
            copyText(refLabel, 'file path');
          }
        })
        .catch(() => {
          copyText(refLabel, 'file path');
        });
    },
    [copyText, showToast, transport]
  );

  const handleToggleFullscreen = useCallback(() => {
    if (!transport.toggleFullscreen) return;
    void transport
      .toggleFullscreen()
      .then((mode) => {
        setMcpHostStatus((prev) => ({ ...prev, displayMode: mode }));
      })
      .catch(() => {
        showToast('Display mode change unsupported', 'info');
      });
  }, [showToast, transport]);

  const consoleNavigator = useMemo<ConsoleNavigator>(
    () => ({
      navigate: navigateWithIntent,
      consumeIntent,
      copyText,
      goBack,
      isMcpApp,
      sendToAgent:
        isMcpApp && (mcpHostStatus.canMessageAgent || mcpHostStatus.canUpdateContext)
          ? handleSendToAgent
          : undefined,
      openFile: isMcpApp ? handleOpenFile : undefined,
    }),
    [
      navigateWithIntent,
      consumeIntent,
      copyText,
      goBack,
      isMcpApp,
      mcpHostStatus.canMessageAgent,
      mcpHostStatus.canUpdateContext,
      handleSendToAgent,
      handleOpenFile,
    ]
  );

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setCommandOpen((open) => !open);
      } else if (e.key === 'Escape' && settingsOpen) {
        setSettingsOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [settingsOpen]);

  const refresh = useCallback(
    async (explicitToken?: string) => {
      const seq = ++fetchSeqRef.current;
      const tok = explicitToken !== undefined ? explicitToken : tokenRef.current;
      try {
        const ext = await transport.fetchExtendedSnapshot(tok);
        if (seq !== fetchSeqRef.current) return;
        setData(ext);
        setStatusMessage('Connected');

        const sorted = sortProfilesNewestFirst(ext.feature_profiles);
        setSelectedProfileId((prev) => {
          if (prev && sorted.some((p) => p.profile_id === prev)) return prev;
          return sorted[0]?.profile_id ?? null;
        });

        if (!autoSelectedInitialTabRef.current && !userSelectedTabRef.current) {
          autoSelectedInitialTabRef.current = true;
          if (sorted.length > 0) {
            dispatchNav({ type: 'auto_focus_tab', tab: 'profiles' });
          } else if (ext.snapshot.active_forks.length > 0) {
            dispatchNav({ type: 'auto_focus_tab', tab: 'forks' });
          } else if (
            ext.snapshot.recent_runs.length > 0 ||
            (ext.replay_sessions?.length ?? 0) > 0
          ) {
            dispatchNav({ type: 'auto_focus_tab', tab: 'runs' });
          }
        }
      } catch (err) {
        if (seq !== fetchSeqRef.current) return;
        const msg = err instanceof Error ? err.message : String(err);
        setStatusMessage(`Error: ${msg}`);
      }
    },
    [transport]
  );

  const handleManualRefresh = useCallback(() => {
    tokenRef.current = bearerTokenInput;
    setDebouncedBearerToken(bearerTokenInput);
    void refresh(bearerTokenInput);
  }, [bearerTokenInput, refresh]);

  const scheduleSseRefresh = useCallback(() => {
    if (sseRefreshTimerRef.current !== null) return;
    sseRefreshTimerRef.current = window.setTimeout(() => {
      sseRefreshTimerRef.current = null;
      void refresh();
    }, 150);
  }, [refresh]);

  useEffect(() => {
    if (!isMcpApp || !transport.connectMcpHost) return;
    let cancelled = false;
    void transport
      .connectMcpHost({
        onToolPush: (ev) => {
          if (cancelled) return;
          // Invalidate any in-flight `refresh()` so stale RPC responses cannot overwrite pushed results.
          fetchSeqRef.current += 1;
          setData((prev) => ({
            ...prev,
            ...ev.snapshotPatch,
            snapshot: ev.snapshotPatch.snapshot ?? prev.snapshot,
          }));
          setStatusMessage('Connected');
          if (ev.focusProfileId) {
            setSelectedProfileId(ev.focusProfileId);
          }
          if (ev.focusForkId) {
            autoSelectedInitialTabRef.current = true;
            navigateWithIntent({ tab: 'forks', focusForkId: ev.focusForkId });
          } else if (ev.focusTab) {
            autoSelectedInitialTabRef.current = true;
            dispatchNav({ type: 'auto_focus_tab', tab: ev.focusTab });
          }
        },
        onThemeChange: (hostTheme) => {
          if (!cancelled) setTheme(hostTheme);
        },
        onHostStatusChange: (status) => {
          if (!cancelled) setMcpHostStatus(status);
        },
      })
      .then(() => {
        if (!cancelled) return refresh();
        return undefined;
      })
      .catch((err) => {
        if (cancelled) return;
        const msg = err instanceof Error ? err.message : String(err);
        setStatusMessage(`MCP host connection failed: ${msg}`);
      });
    return () => {
      cancelled = true;
    };
  }, [isMcpApp, navigateWithIntent, refresh, transport]);

  useEffect(() => {
    if (isMcpApp) return;
    void refresh(debouncedBearerToken);
  }, [isMcpApp, refresh, debouncedBearerToken]);

  useEffect(() => {
    if (isMcpApp || pollIntervalMs <= 0) return;
    const id = window.setInterval(() => {
      void refresh();
    }, pollIntervalMs);
    return () => window.clearInterval(id);
  }, [isMcpApp, refresh, pollIntervalMs]);

  useEffect(() => {
    return transport.subscribeLiveEvents(scheduleSseRefresh, setSseState, debouncedBearerToken);
  }, [transport, scheduleSseRefresh, debouncedBearerToken]);

  const handleDestroyFork = async (forkId: string): Promise<boolean> => {
    try {
      await transport.destroyFork({ fork_id: forkId }, bearerTokenInput);
      showToast(`Removed ${forkId}`, 'ok');
      await refresh(bearerTokenInput);
      return true;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast(`Remove failed: ${msg}`, 'err');
      return false;
    }
  };

  const handleProfileCreated = useCallback(
    (resp: AutoMeasureResponse) => {
      setData((prev) => {
        const existing = prev.feature_profiles ?? [];
        const deduped = existing.filter((p) => p.profile_id !== resp.profile.profile_id);
        return {
          ...prev,
          feature_profiles: [resp.profile, ...deduped],
        };
      });
      setSelectedProfileId(resp.profile.profile_id);
      showToast(`Measured ${resp.profile.feature_name}`, 'ok');
      void refresh();
    },
    [refresh, showToast]
  );

  const { snapshot } = data;
  const sortedProfiles = useMemo(
    () => sortProfilesNewestFirst(data.feature_profiles),
    [data.feature_profiles]
  );
  const previousHistoryEntry =
    journeyHistory.length > 0 ? journeyHistory[journeyHistory.length - 1] : null;

  const traceCount = useMemo(() => {
    const sessions = data.replay_sessions?.length ?? 0;
    return sessions > 0 ? sessions : snapshot.recent_runs.length;
  }, [data.replay_sessions, snapshot.recent_runs.length]);

  const tabCount = (id: ConsoleTabId): number | null => {
    switch (id) {
      case 'profiles':
        return sortedProfiles.length > 0 ? sortedProfiles.length : null;
      case 'forks':
        return snapshot.active_forks.length > 0 ? snapshot.active_forks.length : null;
      case 'runs':
        return traceCount > 0 ? traceCount : null;
    }
  };

  const sseLabel =
    sseState === 'live'
      ? 'Live'
      : sseState === 'connecting'
        ? 'Connecting'
        : sseState === 'reconnecting'
          ? 'Reconnecting'
          : 'Offline';

  const handleCloseCommandPalette = useCallback(() => {
    setCommandOpen(false);
  }, []);

  return (
    <div
      className="console-shell"
      data-theme={theme}
      data-surface={transport.surface}
    >
      <header className="topbar topbar-centered">
        <div className="topbar-inner">
          <div className="brand">
            <button
              type="button"
              className="brand-home-btn"
              aria-label="Go to Changes"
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
                <circle cx="32" cy="28" r="5" fill="#19e5a6" />
              </svg>
              <span className="brand-title">{snapshot.project_name}</span>
            </button>
            <button
              type="button"
              className="pill-btn-reset"
              title="Refresh"
              onClick={handleManualRefresh}
            >
              {isMcpApp ? (
                <span className="mcp-host-pill" data-testid="mcp-host-status">
                  <span className="sse-dot" aria-hidden="true" />
                  <span>{mcpHostStatus.hostName ? `MCP · ${mcpHostStatus.hostName}` : 'MCP'}</span>
                </span>
              ) : (
                <span className={`sse-pill sse-${sseState}`} data-testid="sse-status">
                  <span className="sse-dot" aria-hidden="true" />
                  <span>{sseLabel}</span>
                </span>
              )}
            </button>
          </div>

          <nav className="flat-primary-nav" role="tablist" aria-label="Views">
            {TABS.map((tab) => {
              const isSelected = activeTab === tab.id;
              const count = tabCount(tab.id);
              return (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-label={tab.label}
                  aria-selected={isSelected}
                  className={`flat-nav-tab ${isSelected ? 'flat-nav-tab-active' : ''}`}
                  onClick={() => selectTab(tab.id)}
                >
                  <NavIcon id={tab.id} />
                  <span>{tab.label}</span>
                  {count !== null && <span className="rail-count tabular">{count}</span>}
                </button>
              );
            })}
          </nav>

          <div className="controls">
            <button
              type="button"
              className="cmd-trigger"
              aria-label="Open Search"
              onClick={() => setCommandOpen(true)}
            >
              <span>Search</span>
              <kbd className="kbd-chip">⌘K</kbd>
            </button>

            {isMcpApp ? (
              <>
                <button
                  type="button"
                  className="cmd-trigger"
                  aria-label="Refresh"
                  onClick={handleManualRefresh}
                >
                  <span>Refresh</span>
                </button>
                {mcpHostStatus.canFullscreen && (
                  <button
                    type="button"
                    className="cmd-trigger"
                    data-testid="mcp-fullscreen-btn"
                    aria-label={
                      mcpHostStatus.displayMode === 'fullscreen'
                        ? 'Exit Fullscreen'
                        : 'Expand Fullscreen'
                    }
                    onClick={handleToggleFullscreen}
                  >
                    <span>
                      {mcpHostStatus.displayMode === 'fullscreen' ? 'Inline' : 'Expand'}
                    </span>
                  </button>
                )}
              </>
            ) : (
              <button
                type="button"
                className={`cmd-trigger ${settingsOpen ? 'cmd-trigger-active' : ''}`}
                aria-expanded={settingsOpen}
                aria-label="Toggle Settings"
                onClick={() => setSettingsOpen((prev) => !prev)}
              >
                <span>{settingsOpen ? 'Done' : 'Settings'}</span>
              </button>
            )}
          </div>
        </div>

        {!isMcpApp && (
          <div
            className={`topbar-deck ${settingsOpen ? 'topbar-deck-open' : 'topbar-deck-collapsed'}`}
            data-testid="topbar-system-deck"
          >
            <div className="topbar-deck-inner">
              <input
                type="password"
                aria-label="Access token"
                placeholder="Access token"
                value={bearerTokenInput}
                onChange={(e) => setBearerTokenInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    handleManualRefresh();
                  }
                }}
                className="topbar-input-token"
              />
              <select
                aria-label="Auto refresh"
                value={String(pollIntervalMs)}
                onChange={(e) => setPollIntervalMs(Number(e.target.value))}
              >
                <option value="2000">2s</option>
                <option value="5000">5s</option>
                <option value="15000">15s</option>
                <option value="0">Paused</option>
              </select>
              <button type="button" className="btn-ghost-sm" onClick={handleManualRefresh}>
                Refresh
              </button>
              <button
                type="button"
                className="theme-toggle"
                aria-label={theme === 'dark' ? 'Switch to Light Theme' : 'Switch to Dark Theme'}
                onClick={() => setTheme((prev) => (prev === 'dark' ? 'light' : 'dark'))}
              >
                {theme === 'dark' ? 'Light' : 'Dark'}
              </button>
              <span className="muted-text mono" data-testid="console-status">
                {statusMessage}
              </span>
            </div>
          </div>
        )}
      </header>

      <main className="main-stage main-stage-centered">
        <JourneyContextBar
          previousEntry={previousHistoryEntry}
          activeReason={journeyReason}
          onGoBack={goBack}
          onDismiss={() => dispatchNav({ type: 'dismiss_context' })}
        />

        <div role="tabpanel">
          {activeTab === 'profiles' && (
            <FeatureProfileView
              profiles={sortedProfiles}
              selectedProfileId={selectedProfileId}
              onSelectProfile={(id) => setSelectedProfileId(id)}
              onProfileCreated={handleProfileCreated}
              recentRuns={snapshot.recent_runs}
              activeForks={snapshot.active_forks}
              replaySessions={data.replay_sessions ?? []}
              bearerToken={debouncedBearerToken}
              navigator={consoleNavigator}
              transport={transport}
              intent={activeIntent?.tab === 'profiles' ? activeIntent : null}
            />
          )}
          {activeTab === 'forks' && (
            <ForksView
              forks={snapshot.active_forks}
              forkTopology={data.fork_topology ?? null}
              telemetrySummary={data.telemetry_summary}
              profiles={sortedProfiles}
              recentRuns={snapshot.recent_runs}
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
              navigator={consoleNavigator}
              intent={activeIntent?.tab === 'runs' ? activeIntent : null}
            />
          )}
        </div>
      </main>

      <CommandPalette
        open={commandOpen}
        onClose={handleCloseCommandPalette}
        tabs={TABS}
        profiles={sortedProfiles}
        forks={snapshot.active_forks}
        runs={snapshot.recent_runs}
        theme={theme}
        onSelectTab={selectTab}
        onSelectProfile={(id) => setSelectedProfileId(id)}
        onToggleTheme={() => setTheme((prev) => (prev === 'dark' ? 'light' : 'dark'))}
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
            aria-label="Dismiss"
            onClick={() => setToast(null)}
          >
            ×
          </button>
        </div>
      )}
    </div>
  );
}
