import {
  App as McpExtApp,
  applyDocumentTheme,
  applyHostStyleVariables,
  type McpUiHostCapabilities,
  type McpUiHostContext,
} from '@modelcontextprotocol/ext-apps';
import {
  destroyFork as httpDestroyFork,
  exportProfileTests as httpExportProfileTests,
  fetchExtendedSnapshot as httpFetchExtendedSnapshot,
  fetchTestSource as httpFetchTestSource,
  replayTestOnFork as httpReplayTestOnFork,
  runAutoMeasure as httpRunAutoMeasure,
  subscribeLiveEvents as httpSubscribeLiveEvents,
} from './api';
import type {
  AutoMeasureDiscoveryReport,
  AutoMeasureRequest,
  AutoMeasureResponse,
  ConsoleExtendedSnapshot,
  ConsoleTabId,
  ConsoleTheme,
  DashboardSnapshot,
  DestroyForkRequest,
  DestroyForkResponse,
  ExportProfileTestsRequest,
  ExportProfileTestsResponse,
  FeatureComparisonProfile,
  ForkHandle,
  ReplayTimelineSession,
  SseConnectionState,
  TestReplayRequest,
  TestReplayResult,
  TestSourceInspection,
} from './types';

export interface CompareBranchToolPayload {
  profile: FeatureComparisonProfile;
  discovery: AutoMeasureDiscoveryReport;
  verdict?: string;
  passed?: boolean;
}

export interface InspectTraceToolPayload {
  profiles: FeatureComparisonProfile[];
  replay_sessions: ReplayTimelineSession[];
  active_forks: ForkHandle[];
}

export type ConsoleSurfaceMode = 'web' | 'mcp-app';

export interface McpHostStatus {
  connected: boolean;
  hostName: string | null;
  displayMode: 'inline' | 'fullscreen' | 'pip';
  canFullscreen: boolean;
  canMessageAgent: boolean;
  canUpdateContext: boolean;
  workspaceRoot: string | null;
}

export interface ToolResultPushEvent {
  snapshotPatch: Partial<ConsoleExtendedSnapshot>;
  focusTab?: ConsoleTabId;
  focusProfileId?: string;
  focusForkId?: string;
}

export interface ConsoleTransport {
  readonly surface: ConsoleSurfaceMode;
  fetchExtendedSnapshot(token?: string): Promise<ConsoleExtendedSnapshot>;
  destroyFork(req: DestroyForkRequest, token?: string): Promise<DestroyForkResponse>;
  fetchTestSource(
    params: { testId: string; testName: string },
    token?: string
  ): Promise<TestSourceInspection>;
  replayTestOnFork(req: TestReplayRequest, token?: string): Promise<TestReplayResult>;
  runAutoMeasure(req: AutoMeasureRequest, token?: string): Promise<AutoMeasureResponse>;
  exportProfileTests(
    req: ExportProfileTestsRequest,
    token?: string
  ): Promise<ExportProfileTestsResponse>;
  subscribeLiveEvents(
    onUpdate: () => void,
    onStateChange?: (state: SseConnectionState) => void,
    token?: string
  ): () => void;
  connectMcpHost?(handlers: {
    onToolPush: (ev: ToolResultPushEvent) => void;
    onThemeChange: (theme: ConsoleTheme) => void;
    onHostStatusChange: (status: McpHostStatus) => void;
  }): Promise<void>;
  sendPromptToAgent?(params: {
    prompt: string;
    contextMarkdown?: string;
    contextLabel?: string;
  }): Promise<boolean>;
  openWorkspaceFile?(filePath: string, line?: number): Promise<boolean>;
  toggleFullscreen?(): Promise<'inline' | 'fullscreen' | 'pip'>;
}

export function detectConsoleSurface(): ConsoleSurfaceMode {
  if (typeof document !== 'undefined') {
    const meta = document.querySelector('meta[name="forgeway-surface"]');
    if (meta?.getAttribute('content') === 'mcp-app') {
      return 'mcp-app';
    }
  }
  if (typeof window !== 'undefined') {
    const win = window as unknown as { __FORGEWAY_SURFACE__?: string };
    if (win.__FORGEWAY_SURFACE__ === 'mcp-app') {
      return 'mcp-app';
    }
    try {
      const params = new URLSearchParams(window.location.search);
      if (params.get('surface') === 'mcp-app') {
        return 'mcp-app';
      }
    } catch {
      // ignore opaque origin location errors
    }
  }
  return 'web';
}

function isObject(val: unknown): val is Record<string, unknown> {
  return Boolean(val) && typeof val === 'object' && !Array.isArray(val);
}

function emptyDashboardSnapshot(projectName = 'forgeway'): DashboardSnapshot {
  return {
    project_name: projectName,
    approval_mode: 'ask',
    cloud: null,
    public_key_hex: '',
    active_forks: [],
    recent_runs: [],
    recent_receipts: [],
    recent_incidents: [],
    queued_jobs: [],
  };
}

export function parseStructuredToolPayload(
  rawResult: unknown,
  current: ConsoleExtendedSnapshot
): ToolResultPushEvent | null {
  if (!isObject(rawResult)) return null;
  const structured = isObject(rawResult.structuredContent)
    ? rawResult.structuredContent
    : rawResult;

  // 1. Full ConsoleExtendedSnapshot (`ui_extended_snapshot`)
  if (isObject(structured.snapshot) && Array.isArray(structured.feature_profiles)) {
    const ext = structured as unknown as ConsoleExtendedSnapshot;
    return {
      snapshotPatch: ext,
    };
  }

  // 2. CompareBranchResponse / AutoMeasureResponse (`compare_branch` / `profile_auto_measure`)
  if (isObject(structured.profile) && typeof structured.profile.profile_id === 'string') {
    const resp = structured as unknown as CompareBranchToolPayload;
    const incoming = resp.profile;
    const existing = current.feature_profiles ?? [];
    const mergedProfiles = [
      incoming,
      ...existing.filter((p) => p.profile_id !== incoming.profile_id),
    ];
    return {
      snapshotPatch: {
        snapshot: {
          ...current.snapshot,
          project_name: incoming.app_name || current.snapshot.project_name,
        },
        feature_profiles: mergedProfiles,
      },
      focusTab: 'profiles',
      focusProfileId: incoming.profile_id,
    };
  }

  // 3. InspectTraceResponse (`inspect_trace`: `{ profiles, replay_sessions, active_forks }`)
  if (Array.isArray(structured.profiles) && Array.isArray(structured.active_forks)) {
    const traceResp = structured as unknown as InspectTraceToolPayload;
    const profiles = traceResp.profiles ?? [];
    const replaySessions = traceResp.replay_sessions ?? [];
    const activeForks = traceResp.active_forks ?? [];
    return {
      snapshotPatch: {
        snapshot: {
          ...current.snapshot,
          project_name: profiles[0]?.app_name || current.snapshot.project_name,
          active_forks: activeForks,
        },
        feature_profiles: profiles.length > 0 ? profiles : current.feature_profiles,
        replay_sessions: replaySessions.length > 0 ? replaySessions : current.replay_sessions,
      },
      focusTab:
        profiles.length > 0
          ? 'profiles'
          : replaySessions.length > 0
            ? 'runs'
            : activeForks.length > 0
              ? 'forks'
              : undefined,
      focusProfileId: profiles[0]?.profile_id,
    };
  }

  // 4. DashboardSnapshot (`status_snapshot`)
  if (
    typeof structured.project_name === 'string' &&
    Array.isArray(structured.active_forks) &&
    Array.isArray(structured.recent_runs)
  ) {
    const dash = structured as unknown as DashboardSnapshot;
    return {
      snapshotPatch: {
        snapshot: dash,
      },
    };
  }

  // 5. `fork_list`: `{ forks: ForkHandle[] }`
  if (Array.isArray(structured.forks)) {
    const forks = structured.forks as ForkHandle[];
    return {
      snapshotPatch: {
        snapshot: {
          ...current.snapshot,
          active_forks: forks,
        },
      },
      focusTab: 'forks',
    };
  }

  // 6. `fork_create`: `ForkHandle`
  if (typeof structured.fork_id === 'string' && typeof structured.fork_dir === 'string') {
    const fork = structured as unknown as ForkHandle;
    const nextForks = [
      fork,
      ...current.snapshot.active_forks.filter((f) => f.fork_id !== fork.fork_id),
    ];
    return {
      snapshotPatch: {
        snapshot: {
          ...current.snapshot,
          active_forks: nextForks,
        },
      },
      focusTab: 'forks',
      focusForkId: fork.fork_id,
    };
  }

  // 7. `fork_destroy`: `{ fork_id, removed }`
  if (typeof structured.fork_id === 'string' && typeof structured.removed === 'boolean') {
    const removedId = structured.fork_id;
    return {
      snapshotPatch: {
        snapshot: {
          ...current.snapshot,
          active_forks: structured.removed
            ? current.snapshot.active_forks.filter((f) => f.fork_id !== removedId)
            : current.snapshot.active_forks,
        },
      },
    };
  }

  return null;
}

export function createHttpTransport(): ConsoleTransport {
  return {
    surface: 'web',
    fetchExtendedSnapshot: httpFetchExtendedSnapshot,
    destroyFork: httpDestroyFork,
    fetchTestSource: httpFetchTestSource,
    replayTestOnFork: httpReplayTestOnFork,
    runAutoMeasure: httpRunAutoMeasure,
    exportProfileTests: httpExportProfileTests,
    subscribeLiveEvents: httpSubscribeLiveEvents,
  };
}

export interface McpSdkLike {
  addEventListener(event: string, cb: (params: unknown) => void): void;
  connect(): Promise<void>;
  getHostCapabilities(): McpUiHostCapabilities | undefined;
  getHostContext(): McpUiHostContext | undefined;
  getHostVersion(): { name?: string; version?: string } | undefined;
  callServerTool(params: {
    name: string;
    arguments?: Record<string, unknown>;
  }): Promise<{
    content?: Array<{ type: string; text?: string }>;
    structuredContent?: unknown;
    isError?: boolean;
  }>;
  sendMessage(params: {
    role: 'user';
    content: Array<{ type: 'text'; text: string }>;
  }): Promise<{ isError?: boolean }>;
  updateModelContext(params: {
    content: Array<{
      type: 'text';
      text: string;
      _meta?: Record<string, unknown>;
    }>;
  }): Promise<unknown>;
  requestDisplayMode(params: {
    mode: 'inline' | 'fullscreen' | 'pip';
  }): Promise<{ mode: 'inline' | 'fullscreen' | 'pip' }>;
  request?(
    request: { method: string; params?: Record<string, unknown> },
    resultSchema?: unknown
  ): Promise<Record<string, unknown>>;
}

export function createMcpAppTransport(customApp?: McpSdkLike): ConsoleTransport {
  const app: McpSdkLike =
    customApp ??
    (new McpExtApp(
      { name: 'Forgeway', version: '1.0.0' },
      {},
      { autoResize: true, webMcpBridge: false }
    ) as unknown as McpSdkLike);

  let connected = false;
  let connectPromise: Promise<void> | null = null;
  let listenersAttached = false;
  let activeHandlers: {
    onToolPush: (ev: ToolResultPushEvent) => void;
    onThemeChange: (theme: ConsoleTheme) => void;
    onHostStatusChange: (status: McpHostStatus) => void;
  } | null = null;
  let workspaceRoot: string | null = null;
  let latestSnapshot: ConsoleExtendedSnapshot = {
    snapshot: emptyDashboardSnapshot(),
    active_alarms: [],
    dashboards: [],
    changelog: [],
    pr_approvals: [],
    push_subscriptions_count: 0,
    feature_profiles: [],
    fork_topology: null,
    replay_sessions: [],
  };

  const buildHostStatus = (): McpHostStatus => {
    const caps = app.getHostCapabilities();
    const ctx = app.getHostContext();
    const hostInfo = app.getHostVersion();
    const displayMode =
      ctx?.displayMode === 'fullscreen' || ctx?.displayMode === 'pip'
        ? ctx.displayMode
        : 'inline';
    const availableModes = Array.isArray(ctx?.availableDisplayModes)
      ? ctx.availableDisplayModes
      : [];
    return {
      connected,
      hostName: hostInfo?.name ?? null,
      displayMode,
      canFullscreen: availableModes.includes('fullscreen'),
      canMessageAgent: Boolean(caps?.message),
      canUpdateContext: Boolean(caps?.updateModelContext),
      workspaceRoot,
    };
  };

  const extractStructured = async <T>(
    toolName: string,
    args: Record<string, unknown> = {}
  ): Promise<T> => {
    const res = await app.callServerTool({ name: toolName, arguments: args });
    if (res.isError) {
      const errText =
        res.content?.find((c) => c.type === 'text' && c.text)?.text ??
        `${toolName} failed`;
      throw new Error(errText);
    }
    if (res.structuredContent !== undefined) {
      return res.structuredContent as T;
    }
    const rawText = res.content?.find((c) => c.type === 'text' && c.text)?.text;
    if (rawText) {
      return JSON.parse(rawText) as T;
    }
    throw new Error(`Empty response from ${toolName}`);
  };

  const applyHostThemeAndVars = (
    ctx: McpUiHostContext | undefined,
    onThemeChange?: (theme: ConsoleTheme) => void
  ) => {
    if (!ctx) return;
    if (ctx.theme === 'light' || ctx.theme === 'dark') {
      try {
        applyDocumentTheme(ctx.theme);
      } catch {
        // ignore DOM theme helper errors in headless tests
      }
      onThemeChange?.(ctx.theme);
    }
    if (ctx.styles?.variables) {
      try {
        applyHostStyleVariables(ctx.styles.variables);
      } catch {
        // ignore style variable helper errors in headless tests
      }
    }
  };

  const attachListenersOnce = () => {
    if (listenersAttached) return;
    listenersAttached = true;

    app.addEventListener('toolresult', (params: unknown) => {
      const parsed = parseStructuredToolPayload(params, latestSnapshot);
      if (parsed) {
        latestSnapshot = {
          ...latestSnapshot,
          ...parsed.snapshotPatch,
          snapshot: parsed.snapshotPatch.snapshot ?? latestSnapshot.snapshot,
        };
        activeHandlers?.onToolPush(parsed);
      }
    });

    app.addEventListener('hostcontextchanged', (params: unknown) => {
      const ctx = (params as McpUiHostContext | undefined) ?? app.getHostContext();
      applyHostThemeAndVars(ctx, activeHandlers?.onThemeChange);
      activeHandlers?.onHostStatusChange(buildHostStatus());
    });
  };

  const ensureConnected = async (handlers?: {
    onToolPush: (ev: ToolResultPushEvent) => void;
    onThemeChange: (theme: ConsoleTheme) => void;
    onHostStatusChange: (status: McpHostStatus) => void;
  }): Promise<void> => {
    if (handlers) {
      activeHandlers = handlers;
    }
    attachListenersOnce();

    if (connected) {
      if (handlers) {
        const ctx = app.getHostContext();
        applyHostThemeAndVars(ctx, handlers.onThemeChange);
        handlers.onHostStatusChange(buildHostStatus());
      }
      return;
    }
    if (connectPromise) {
      await connectPromise;
      if (handlers) {
        const ctx = app.getHostContext();
        applyHostThemeAndVars(ctx, handlers.onThemeChange);
        handlers.onHostStatusChange(buildHostStatus());
      }
      return;
    }

    connectPromise = app
      .connect()
      .then(() => {
        connected = true;
        const ctx = app.getHostContext();
        applyHostThemeAndVars(ctx, activeHandlers?.onThemeChange);
        activeHandlers?.onHostStatusChange(buildHostStatus());
      })
      .catch((err) => {
        connectPromise = null;
        throw err;
      });

    return connectPromise;
  };

  return {
    surface: 'mcp-app',

    async connectMcpHost(handlers) {
      await ensureConnected(handlers);
    },

    async fetchExtendedSnapshot(): Promise<ConsoleExtendedSnapshot> {
      await ensureConnected();
      // Prefer `ui_extended_snapshot` when `--ui-apps` is enabled; fall back cleanly to
      // the 12-tool Verification Oracle pair (`status_snapshot` + `inspect_trace`).
      try {
        const ext = await extractStructured<ConsoleExtendedSnapshot & { workspace_root?: string }>(
          'ui_extended_snapshot',
          {}
        );
        if (typeof ext.workspace_root === 'string' && ext.workspace_root.length > 0) {
          workspaceRoot = ext.workspace_root;
        }
        latestSnapshot = ext;
        return ext;
      } catch {
        const [dashResult, traceResult] = await Promise.allSettled([
          extractStructured<DashboardSnapshot>('status_snapshot', {}),
          extractStructured<InspectTraceToolPayload>('inspect_trace', { limit: 25 }),
        ]);

        if (dashResult.status === 'rejected' && traceResult.status === 'rejected') {
          throw dashResult.reason instanceof Error
            ? dashResult.reason
            : new Error(String(dashResult.reason ?? 'MCP snapshot unavailable'));
        }

        const snapshot: DashboardSnapshot =
          dashResult.status === 'fulfilled' ? dashResult.value : latestSnapshot.snapshot;
        const profiles: FeatureComparisonProfile[] =
          traceResult.status === 'fulfilled'
            ? traceResult.value.profiles
            : (latestSnapshot.feature_profiles ?? []);
        const replaySessions: ReplayTimelineSession[] =
          traceResult.status === 'fulfilled'
            ? traceResult.value.replay_sessions
            : (latestSnapshot.replay_sessions ?? []);
        const forks: ForkHandle[] =
          traceResult.status === 'fulfilled' && traceResult.value.active_forks.length > 0
            ? traceResult.value.active_forks
            : snapshot.active_forks;

        const combined: ConsoleExtendedSnapshot = {
          ...latestSnapshot,
          snapshot: {
            ...snapshot,
            active_forks: forks,
          },
          feature_profiles: profiles,
          replay_sessions: replaySessions,
        };
        latestSnapshot = combined;
        return combined;
      }
    },

    async destroyFork(req: DestroyForkRequest): Promise<DestroyForkResponse> {
      await ensureConnected();
      return extractStructured<DestroyForkResponse>('fork_destroy', {
        fork_id: req.fork_id,
      });
    },

    async fetchTestSource(params: {
      testId: string;
      testName: string;
    }): Promise<TestSourceInspection> {
      await ensureConnected();
      return extractStructured<TestSourceInspection>('ui_test_source', {
        test_id: params.testId,
        test_name: params.testName,
      });
    },

    async replayTestOnFork(req: TestReplayRequest): Promise<TestReplayResult> {
      await ensureConnected();
      return extractStructured<TestReplayResult>('ui_replay_test', {
        test_id: req.test_id,
        test_name: req.test_name,
        fork_id: req.fork_id ?? null,
        session_id: req.session_id ?? null,
      });
    },

    async runAutoMeasure(req: AutoMeasureRequest): Promise<AutoMeasureResponse> {
      await ensureConnected();
      try {
        return await extractStructured<AutoMeasureResponse>('ui_auto_measure', {
          ...req,
        });
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        const isUnknownTool =
          /unknown tool|tool\b[^\n]*\bnot found|method not found|not supported|-32601/i.test(msg) &&
          !/invalid params/i.test(msg);
        if (!isUnknownTool) {
          throw err;
        }
        const cmp = await extractStructured<CompareBranchToolPayload>('compare_branch', {
          ...(req.app_name ? { app_name: req.app_name } : {}),
          ...(req.feature_name ? { feature_name: req.feature_name } : {}),
          ...(req.baseline_ref ? { baseline_ref: req.baseline_ref } : {}),
          ...(req.candidate_ref ? { candidate_ref: req.candidate_ref } : {}),
          ...(req.rounds ? { rounds: req.rounds } : {}),
          ...(req.warmup_rounds !== undefined ? { warmup_rounds: req.warmup_rounds } : {}),
          ...(req.concurrency ? { concurrency: req.concurrency } : {}),
          ...(req.emulate_target ? { emulate_target: req.emulate_target } : {}),
          ...(req.build_cmd ? { build_cmd: req.build_cmd } : {}),
          ...(req.start_cmd ? { start_cmd: req.start_cmd } : {}),
          ...(req.health_path ? { health_path: req.health_path } : {}),
          ...(req.extra_endpoints && req.extra_endpoints.length > 0
            ? { extra_endpoints: req.extra_endpoints }
            : {}),
        });
        return {
          profile: cmp.profile,
          discovery: cmp.discovery,
        };
      }
    },

    async exportProfileTests(
      req: ExportProfileTestsRequest
    ): Promise<ExportProfileTestsResponse> {
      await ensureConnected();
      return extractStructured<ExportProfileTestsResponse>('ui_export_tests', {
        profile_id: req.profile_id,
        ...(req.target_dir ? { target_dir: req.target_dir } : {}),
      });
    },

    subscribeLiveEvents(_onUpdate, onStateChange) {
      onStateChange?.('live');
      return () => {};
    },

    async sendPromptToAgent({ prompt, contextMarkdown, contextLabel }) {
      await ensureConnected();
      const caps = app.getHostCapabilities();
      if (contextMarkdown && caps?.updateModelContext) {
        await app.updateModelContext({
          content: [
            {
              type: 'text',
              text: contextMarkdown,
              ...(contextLabel
                ? { _meta: { 'com.google.antigravity/ui': { label: contextLabel } } }
                : {}),
            },
          ],
        });
      }
      if (caps?.message) {
        const res = await app.sendMessage({
          role: 'user',
          content: [{ type: 'text', text: prompt }],
        });
        return !res.isError;
      }
      return Boolean(contextMarkdown && caps?.updateModelContext);
    },

    async openWorkspaceFile(filePath: string, line?: number) {
      await ensureConnected();
      if (!app.request) return false;
      const cleanPath = filePath.replace(/^file:\/\//, '');
      const absPath = cleanPath.startsWith('/')
        ? cleanPath
        : workspaceRoot
          ? `${workspaceRoot.replace(/\/+$/, '')}/${cleanPath}`
          : null;
      if (!absPath) return false;
      const validLine = typeof line === 'number' && Number.isFinite(line) && line > 0 ? Math.floor(line) : undefined;
      const fileUri = validLine ? `file://${absPath}#L${validLine}` : `file://${absPath}`;
      try {
        const passThroughSchema = {
          '~standard': {
            version: 1,
            vendor: 'forgeway',
            validate: (v: unknown) => ({ value: v }),
          },
          parse: (v: unknown) => v,
          safeParse: (v: unknown) => ({ success: true, data: v }),
        };
        const res = await app.request(
          {
            method: 'com.google.antigravity/toggle-aux-pane',
            params: {
              tabType: 'fileView',
              uri: fileUri,
              ...(validLine ? { line: validLine } : {}),
            },
          },
          passThroughSchema
        );
        return !res?.isError;
      } catch {
        return false;
      }
    },

    async toggleFullscreen() {
      await ensureConnected();
      const ctx = app.getHostContext();
      const target = ctx?.displayMode === 'fullscreen' ? 'inline' : 'fullscreen';
      const res = await app.requestDisplayMode({ mode: target });
      return res.mode;
    },
  };
}
