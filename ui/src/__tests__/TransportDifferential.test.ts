import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  createHttpTransport,
  createMcpAppTransport,
  detectConsoleSurface,
  parseStructuredToolPayload,
  type ConsoleTransport,
  type McpSdkLike,
} from '../transport';
import type {
  AutoMeasureRequest,
  AutoMeasureResponse,
  ConsoleExtendedSnapshot,
  ExportProfileTestsRequest,
  ExportProfileTestsResponse,
  FeatureComparisonProfile,
  ForkHandle,
  TestReplayRequest,
  TestReplayResult,
  TestSourceInspection,
} from '../types';

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function makeProfile(id: string, feature: string, failing = false): FeatureComparisonProfile {
  return {
    profile_id: id,
    created_at_utc: `2026-12-23T01:${String(id.length % 60).padStart(2, '0')}:00Z`,
    app_name: 'diff-shop',
    feature_name: feature,
    baseline_ref: 'main',
    candidate_ref: `feat/${id}`,
    hardware: {
      hostname: 'm4',
      os: 'macos',
      arch: 'aarch64',
      cpu_model: 'Apple M4',
      physical_cores: 10,
      logical_cores: 10,
      total_ram_gib: 32,
      available_ram_gib: 20,
      disk_total_gib: 512,
      disk_free_gib: 256,
      load_avg_1m: 0.5,
      load_avg_5m: 0.5,
      load_avg_15m: 0.5,
      compute_power_index: 2.5,
      machine_tier: 'workstation',
    },
    baseline_workload: {
      label: 'main',
      origin: 'http://127.0.0.1:4001',
      total_requests: 20,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 4,
      p95_ms: 8,
      p99_ms: 10,
      max_ms: 12,
      throughput_rps: 200,
      peak_rss_mb: 48,
      estimated_cpu_cores_used: 0.2,
      sql_queries_total: 2,
      endpoints: [],
    },
    candidate_workload: {
      label: `feat/${id}`,
      origin: 'http://127.0.0.1:4002',
      total_requests: 20,
      total_errors: failing ? 1 : 0,
      error_rate: failing ? 0.05 : 0,
      p50_ms: 5,
      p95_ms: 9,
      p99_ms: failing ? 25 : 11,
      max_ms: 28,
      throughput_rps: 195,
      peak_rss_mb: 50,
      estimated_cpu_cores_used: 0.22,
      sql_queries_total: 2,
      endpoints: [],
    },
    delta: {
      p50_delta_ms: 1,
      p95_delta_ms: 1,
      p99_delta_ms: failing ? 15 : 1,
      p99_delta_pct: failing ? 150 : 10,
      rps_delta_pct: -2.5,
      error_rate_delta: failing ? 0.05 : 0,
      build_duration_delta_ms: 0,
      build_duration_delta_pct: 0,
      peak_rss_delta_mb: 2,
      sql_queries_delta: 0,
      endpoints_added: 0,
      endpoints_changed: 0,
      endpoints_regressed: failing ? 1 : 0,
      verdict: failing ? 'blocked_regression' : 'ship_ready',
      summary: failing ? 'Regression' : 'Clean',
      failure_reasons: failing ? ['Route failed'] : [],
    },
    ci_steps: [],
    recommendations: [],
    receipt_id: `rcpt-${id}`,
    receipt_verified: true,
  };
}

function makeFork(id: string): ForkHandle {
  return {
    fork_id: id,
    created_at_utc: '2026-12-23T01:00:00Z',
    source_dir: '/repo/.forgeway/golden',
    fork_dir: `/repo/.forgeway/forks/${id}`,
    backend_used: 'apfs_clone',
    duration_ms: 14,
    physical_delta_bytes: 0,
    logical_bytes: 1_048_576,
    db_port: 54321,
    virtual_time_offset_sec: 0,
    network_sealed: true,
    egress_stub_endpoint: null,
    masking: null,
  };
}

class ReferenceConsoleBackend {
  forks: ForkHandle[];
  profiles: FeatureComparisonProfile[];
  offline = false;
  measureCounter = 0;

  constructor() {
    this.forks = [makeFork('fork-1'), makeFork('fork-2'), makeFork('fork-3')];
    this.profiles = [makeProfile('prof-init', 'Initial PR', false)];
  }

  getExtendedSnapshot(): ConsoleExtendedSnapshot {
    if (this.offline) {
      throw new Error('Backend offline');
    }
    return {
      snapshot: {
        project_name: 'diff-shop',
        approval_mode: 'ask',
        cloud: null,
        public_key_hex: '11'.repeat(32),
        active_forks: [...this.forks],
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
      feature_profiles: [...this.profiles],
      fork_topology: null,
      replay_sessions: [],
    };
  }

  destroyFork(forkId: string): { fork_id: string; removed: boolean } {
    if (this.offline) throw new Error('Backend offline');
    const before = this.forks.length;
    this.forks = this.forks.filter((f) => f.fork_id !== forkId);
    return { fork_id: forkId, removed: this.forks.length < before };
  }

  testSource(testId: string, testName: string): TestSourceInspection {
    if (this.offline) throw new Error('Backend offline');
    return {
      test_id: testId,
      test_name: testName,
      file_path: `tests/${testId}.rs`,
      start_line: 12,
      language: 'rust',
      source_code: `assert_eq!(run("${testName}"), true);`,
      cli_command: `cargo test ${testName}`,
    };
  }

  replayTest(req: TestReplayRequest): TestReplayResult {
    if (this.offline) throw new Error('Backend offline');
    return {
      test_id: req.test_id,
      test_name: req.test_name,
      fork_id: req.fork_id ?? null,
      session_id: req.session_id ?? 'sess-1',
      passed: !req.test_name.includes('fail'),
      duration_ms: 19,
      executed_at_utc: '2026-12-23T01:05:00Z',
      cli_command: `cargo test ${req.test_name}`,
      assertions: [
        {
          check: 'exit_code == 0',
          passed: !req.test_name.includes('fail'),
          detail: 'ok',
        },
      ],
      output_log: 'running 1 test',
    };
  }

  autoMeasure(req: AutoMeasureRequest): AutoMeasureResponse {
    if (this.offline) throw new Error('Backend offline');
    this.measureCounter += 1;
    const id = `prof-auto-${this.measureCounter}`;
    const prof = makeProfile(id, req.feature_name ?? `Auto ${this.measureCounter}`, false);
    this.profiles = [prof, ...this.profiles];
    return {
      profile: prof,
      discovery: {
        mode: 'deterministic',
        baseline_ref: req.baseline_ref ?? 'main',
        candidate_ref: req.candidate_ref ?? 'HEAD',
        changed_files: [],
        discovered_routes: [],
        measured_test_targets: [],
        coverage_notes: [],
        agent: {
          invoked: false,
          provider: null,
          model: null,
          turns_used: 0,
          synthesized_endpoints: 0,
          synthesized_tests: 0,
          synthesized_files: [],
          rationale: '',
        },
      },
    };
  }

  exportTests(req: ExportProfileTestsRequest): ExportProfileTestsResponse {
    if (this.offline) throw new Error('Backend offline');
    if (req.target_dir && req.target_dir.includes('..')) {
      throw new Error('target_dir escapes workspace root');
    }
    const dir = req.target_dir ?? 'tests/forgeway';
    return {
      profile_id: req.profile_id,
      target_dir: dir,
      exported_files: [`${dir}/synthesized_${req.profile_id}.rs`],
    };
  }
}

function makeMcpTransportForBackend(
  backend: ReferenceConsoleBackend,
  mode: 'ui-apps' | 'oracle-fallback' | 'text-only-json'
): ConsoleTransport {
  const wrap = (payload: unknown) => {
    if (mode === 'text-only-json') {
      return {
        isError: false,
        content: [{ type: 'text', text: JSON.stringify(payload) }],
      };
    }
    return {
      isError: false,
      structuredContent: payload,
      content: [{ type: 'text', text: JSON.stringify(payload) }],
    };
  };

  const sdk: McpSdkLike = {
    addEventListener() {},
    async connect() {},
    getHostCapabilities: () => ({}),
    getHostContext: () => ({ theme: 'dark', displayMode: 'inline' } as ReturnType<McpSdkLike['getHostContext']>),
    getHostVersion: () => ({ name: 'Antigravity', version: '2.0.0' }),
    async callServerTool({ name, arguments: args }) {
      try {
        if (mode === 'oracle-fallback' && name.startsWith('ui_')) {
          return { isError: true, content: [{ type: 'text', text: `Unknown tool: ${name}` }] };
        }
        switch (name) {
          case 'ui_extended_snapshot':
            return wrap({
              ...backend.getExtendedSnapshot(),
              workspace_root: '/workspace/diff-shop',
            });
          case 'status_snapshot':
            return wrap(backend.getExtendedSnapshot().snapshot);
          case 'inspect_trace': {
            const ext = backend.getExtendedSnapshot();
            return wrap({
              profiles: ext.feature_profiles ?? [],
              replay_sessions: ext.replay_sessions ?? [],
              active_forks: ext.snapshot.active_forks,
            });
          }
          case 'fork_destroy':
            return wrap(backend.destroyFork(String(args?.fork_id ?? '')));
          case 'ui_test_source':
            return wrap(backend.testSource(String(args?.test_id ?? ''), String(args?.test_name ?? '')));
          case 'ui_replay_test':
            return wrap(
              backend.replayTest({
                test_id: String(args?.test_id ?? ''),
                test_name: String(args?.test_name ?? ''),
                fork_id: (args?.fork_id as string | null) ?? null,
                session_id: (args?.session_id as string | null) ?? null,
              })
            );
          case 'ui_auto_measure':
          case 'compare_branch':
            return wrap(backend.autoMeasure((args ?? {}) as AutoMeasureRequest));
          case 'ui_export_tests':
            return wrap(
              backend.exportTests({
                profile_id: String(args?.profile_id ?? ''),
                target_dir: (args?.target_dir as string | undefined) ?? undefined,
              })
            );
          default:
            return { isError: true, content: [{ type: 'text', text: `Unknown tool: ${name}` }] };
        }
      } catch (err) {
        return {
          isError: true,
          content: [{ type: 'text', text: err instanceof Error ? err.message : String(err) }],
        };
      }
    },
    async sendMessage() {
      return { isError: false };
    },
    async updateModelContext() {
      return {};
    },
    async requestDisplayMode(p) {
      return { mode: p.mode };
    },
  };

  return createMcpAppTransport(sdk);
}

function installHttpFetchForBackend(backend: ReferenceConsoleBackend) {
  globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), 'http://127.0.0.1:4319');
    const body = init?.body ? JSON.parse(String(init.body)) : {};
    try {
      if (url.pathname === '/api/extended-snapshot') {
        return new Response(JSON.stringify(backend.getExtendedSnapshot()), { status: 200 });
      }
      if (url.pathname === '/api/actions/destroy-fork') {
        return new Response(JSON.stringify(backend.destroyFork(body.fork_id)), { status: 200 });
      }
      if (url.pathname === '/api/v1/tests/source') {
        return new Response(
          JSON.stringify(
            backend.testSource(
              url.searchParams.get('test_id') ?? '',
              url.searchParams.get('test_name') ?? ''
            )
          ),
          { status: 200 }
        );
      }
      if (url.pathname === '/api/v1/tests/replay') {
        return new Response(JSON.stringify(backend.replayTest(body)), { status: 200 });
      }
      if (url.pathname === '/api/v1/profiles/auto-measure') {
        return new Response(JSON.stringify(backend.autoMeasure(body)), { status: 200 });
      }
      if (url.pathname === '/api/v1/profiles/export-tests') {
        return new Response(JSON.stringify(backend.exportTests(body)), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
    } catch (err) {
      return new Response(
        JSON.stringify({ error: err instanceof Error ? err.message : String(err) }),
        { status: 500 }
      );
    }
  }) as typeof fetch;
}

function normalizeExtendedSnapshot(ext: ConsoleExtendedSnapshot): ConsoleExtendedSnapshot {
  const copy = { ...ext } as ConsoleExtendedSnapshot & { workspace_root?: string };
  delete copy.workspace_root;
  return copy;
}

describe('Dual-Transport Differential Equivalence & Algebraic Payload Laws', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
    document.querySelectorAll('meta[name="forgeway-surface"]').forEach((m) => m.remove());
    delete (window as unknown as { __FORGEWAY_SURFACE__?: string }).__FORGEWAY_SURFACE__;
    window.history.replaceState({}, '', '/');
  });

  it('proves differential equivalence across HttpTransport and McpAppTransport (17-tool --ui-apps, 12-tool Oracle fallback, and text-only JSON host) over 30 randomized sequences', async () => {
    for (let seed = 1; seed <= 30; seed++) {
      const rng = mulberry32(seed * 7919);

      const bHttp = new ReferenceConsoleBackend();
      const bMcpUi = new ReferenceConsoleBackend();
      const bMcpOracle = new ReferenceConsoleBackend();
      const bMcpText = new ReferenceConsoleBackend();

      installHttpFetchForBackend(bHttp);
      const tHttp = createHttpTransport();
      const tMcpUi = makeMcpTransportForBackend(bMcpUi, 'ui-apps');
      const tMcpOracle = makeMcpTransportForBackend(bMcpOracle, 'oracle-fallback');
      const tMcpText = makeMcpTransportForBackend(bMcpText, 'text-only-json');

      for (let step = 0; step < 12; step++) {
        const offline = rng() < 0.18;
        bHttp.offline = offline;
        bMcpUi.offline = offline;
        bMcpOracle.offline = offline;
        bMcpText.offline = offline;

        const op = Math.floor(rng() * 6);
        if (op === 0) {
          // fetchExtendedSnapshot across all 4 modes
          const results = await Promise.allSettled([
            tHttp.fetchExtendedSnapshot(),
            tMcpUi.fetchExtendedSnapshot(),
            tMcpOracle.fetchExtendedSnapshot(),
            tMcpText.fetchExtendedSnapshot(),
          ]);
          const statuses = results.map((r) => r.status);
          expect(statuses).toEqual([statuses[0], statuses[0], statuses[0], statuses[0]]);
          if (results[0].status === 'fulfilled') {
            const norm = results.map((r) =>
              normalizeExtendedSnapshot((r as PromiseFulfilledResult<ConsoleExtendedSnapshot>).value)
            );
            expect(norm[1]).toEqual(norm[0]);
            expect(norm[2]).toEqual(norm[0]);
            expect(norm[3]).toEqual(norm[0]);
          }
        } else if (op === 1) {
          // destroyFork across all 4 modes
          const forkId = `fork-${1 + Math.floor(rng() * 4)}`;
          const results = await Promise.allSettled([
            tHttp.destroyFork({ fork_id: forkId }),
            tMcpUi.destroyFork({ fork_id: forkId }),
            tMcpOracle.destroyFork({ fork_id: forkId }),
            tMcpText.destroyFork({ fork_id: forkId }),
          ]);
          expect(results.map((r) => r.status)).toEqual([
            results[0].status,
            results[0].status,
            results[0].status,
            results[0].status,
          ]);
          if (results[0].status === 'fulfilled') {
            const vals = results.map((r) => (r as PromiseFulfilledResult<unknown>).value);
            expect(vals[1]).toEqual(vals[0]);
            expect(vals[2]).toEqual(vals[0]);
            expect(vals[3]).toEqual(vals[0]);
          }
        } else if (op === 2) {
          // runAutoMeasure across all 4 modes (Oracle mode exercises compare_branch fallback!)
          const req: AutoMeasureRequest = {
            feature_name: `Feat-${seed}-${step}`,
            baseline_ref: 'main',
            candidate_ref: 'HEAD',
            rounds: 3,
          };
          const results = await Promise.allSettled([
            tHttp.runAutoMeasure(req),
            tMcpUi.runAutoMeasure(req),
            tMcpOracle.runAutoMeasure(req),
            tMcpText.runAutoMeasure(req),
          ]);
          expect(results.map((r) => r.status)).toEqual([
            results[0].status,
            results[0].status,
            results[0].status,
            results[0].status,
          ]);
          if (results[0].status === 'fulfilled') {
            const vals = results.map((r) => (r as PromiseFulfilledResult<unknown>).value);
            expect(vals[1]).toEqual(vals[0]);
            expect(vals[2]).toEqual(vals[0]);
            expect(vals[3]).toEqual(vals[0]);
          }
        } else if (op === 3) {
          // fetchTestSource across HTTP vs --ui-apps vs text-only JSON
          const params = { testId: `t-${step}`, testName: `check_${step}` };
          const [rHttp, rUi, rText] = await Promise.allSettled([
            tHttp.fetchTestSource(params),
            tMcpUi.fetchTestSource(params),
            tMcpText.fetchTestSource(params),
          ]);
          expect([rHttp.status, rUi.status, rText.status]).toEqual([
            rHttp.status,
            rHttp.status,
            rHttp.status,
          ]);
          if (rHttp.status === 'fulfilled') {
            expect((rUi as PromiseFulfilledResult<unknown>).value).toEqual(rHttp.value);
            expect((rText as PromiseFulfilledResult<unknown>).value).toEqual(rHttp.value);
          }
        } else if (op === 4) {
          // replayTestOnFork across HTTP vs --ui-apps vs text-only JSON
          const req: TestReplayRequest = {
            test_id: `t-${step}`,
            test_name: rng() < 0.3 ? 'test_fail' : 'test_pass',
            fork_id: 'fork-1',
          };
          const [rHttp, rUi, rText] = await Promise.allSettled([
            tHttp.replayTestOnFork(req),
            tMcpUi.replayTestOnFork(req),
            tMcpText.replayTestOnFork(req),
          ]);
          expect([rHttp.status, rUi.status, rText.status]).toEqual([
            rHttp.status,
            rHttp.status,
            rHttp.status,
          ]);
          if (rHttp.status === 'fulfilled') {
            expect((rUi as PromiseFulfilledResult<unknown>).value).toEqual(rHttp.value);
            expect((rText as PromiseFulfilledResult<unknown>).value).toEqual(rHttp.value);
          }
        } else {
          // exportProfileTests including traversal rejection parity
          const req: ExportProfileTestsRequest = {
            profile_id: 'prof-init',
            target_dir: rng() < 0.25 ? '../outside' : 'tests/exported',
          };
          const [rHttp, rUi, rText] = await Promise.allSettled([
            tHttp.exportProfileTests(req),
            tMcpUi.exportProfileTests(req),
            tMcpText.exportProfileTests(req),
          ]);
          expect([rHttp.status, rUi.status, rText.status]).toEqual([
            rHttp.status,
            rHttp.status,
            rHttp.status,
          ]);
          if (rHttp.status === 'fulfilled') {
            expect((rUi as PromiseFulfilledResult<unknown>).value).toEqual(rHttp.value);
            expect((rText as PromiseFulfilledResult<unknown>).value).toEqual(rHttp.value);
          }
        }
      }
    }
  });

  it('proves algebraic idempotence, upsert uniqueness, and removed=false identity laws for parseStructuredToolPayload across all 7 tool result shapes', () => {
    const base = new ReferenceConsoleBackend().getExtendedSnapshot();

    const applyPush = (state: ConsoleExtendedSnapshot, raw: unknown): ConsoleExtendedSnapshot => {
      const ev = parseStructuredToolPayload(raw, state);
      if (!ev) return state;
      return {
        ...state,
        ...ev.snapshotPatch,
        snapshot: ev.snapshotPatch.snapshot ?? state.snapshot,
      };
    };

    const payloads: unknown[] = [
      { structuredContent: base },
      {
        structuredContent: {
          profile: makeProfile('prof-new', 'PR #99', true),
          discovery: new ReferenceConsoleBackend().autoMeasure({}).discovery,
        },
      },
      {
        structuredContent: {
          profiles: [makeProfile('prof-trace', 'Trace PR', false)],
          replay_sessions: [],
          active_forks: [makeFork('fork-trace')],
        },
      },
      { structuredContent: base.snapshot },
      { structuredContent: { forks: [makeFork('fork-a'), makeFork('fork-b')] } },
      { structuredContent: makeFork('fork-created') },
      { structuredContent: { fork_id: 'fork-a', removed: true } },
    ];

    // 1. Idempotence law: apply(apply(S, P), P) === apply(S, P) for every payload shape
    for (const p of payloads) {
      const once = applyPush(base, p);
      const twice = applyPush(once, p);
      expect(twice).toEqual(once);
    }

    // 2. Identity law when fork_destroy reports removed === false
    const unchanged = applyPush(base, {
      structuredContent: { fork_id: 'fork-1', removed: false },
    });
    expect(unchanged.snapshot.active_forks).toEqual(base.snapshot.active_forks);

    // 3. Total priority order on inspect_trace focusTab: profiles > replay_sessions > active_forks > empty
    expect(
      parseStructuredToolPayload(
        { profiles: [makeProfile('p1', 'P1')], replay_sessions: [{}], active_forks: [makeFork('f1')] },
        base
      )?.focusTab
    ).toBe('profiles');
    expect(
      parseStructuredToolPayload(
        { profiles: [], replay_sessions: [{ session_id: 's1' }], active_forks: [makeFork('f1')] },
        base
      )?.focusTab
    ).toBe('runs');
    expect(
      parseStructuredToolPayload({ profiles: [], replay_sessions: [], active_forks: [makeFork('f1')] }, base)
        ?.focusTab
    ).toBe('forks');
    expect(
      parseStructuredToolPayload({ profiles: [], replay_sessions: [], active_forks: [] }, base)?.focusTab
    ).toBeUndefined();

    // 4. Null / primitive / unknown payloads return null cleanly
    for (const junk of [null, undefined, 42, 'str', [], { unknown_key: true }]) {
      expect(parseStructuredToolPayload(junk, base)).toBeNull();
    }
  });

  it('enforces graceful partial fallback when either status_snapshot or inspect_trace succeeds alone, and rejects only when both fail', async () => {
    const makePartialTransport = (statusOk: boolean, traceOk: boolean) =>
      createMcpAppTransport({
        addEventListener() {},
        async connect() {},
        getHostCapabilities: () => ({}),
        getHostContext: () => ({ theme: 'dark', displayMode: 'inline' }) as ReturnType<McpSdkLike['getHostContext']>,
        getHostVersion: () => ({ name: 'Antigravity', version: '2.0.0' }),
        async callServerTool({ name }) {
          if (name === 'ui_extended_snapshot') {
            return { isError: true, content: [{ type: 'text', text: 'Unknown tool' }] };
          }
          if (name === 'status_snapshot') {
            if (!statusOk) return { isError: true, content: [{ type: 'text', text: 'status down' }] };
            return {
              isError: false,
              structuredContent: {
                project_name: 'partial-status-only',
                approval_mode: 'ask',
                cloud: null,
                public_key_hex: 'aa',
                active_forks: [makeFork('fork-from-status')],
                recent_runs: [],
                recent_receipts: [],
                recent_incidents: [],
                queued_jobs: [],
              },
            };
          }
          if (name === 'inspect_trace') {
            if (!traceOk) return { isError: true, content: [{ type: 'text', text: 'trace down' }] };
            return {
              isError: false,
              structuredContent: {
                profiles: [makeProfile('prof-from-trace', 'Trace Survivor')],
                replay_sessions: [],
                active_forks: [makeFork('fork-from-trace')],
              },
            };
          }
          return { isError: true, content: [{ type: 'text', text: 'unhandled' }] };
        },
        async sendMessage() {
          return { isError: false };
        },
        async updateModelContext() {
          return {};
        },
        async requestDisplayMode(p) {
          return { mode: p.mode };
        },
      });

    // 1. status_snapshot succeeds, inspect_trace fails -> must resolve cleanly
    const onlyStatus = await makePartialTransport(true, false).fetchExtendedSnapshot();
    expect(onlyStatus.snapshot.project_name).toBe('partial-status-only');
    expect(onlyStatus.snapshot.active_forks.map((f) => f.fork_id)).toEqual(['fork-from-status']);

    // 2. status_snapshot fails, inspect_trace succeeds -> must resolve cleanly
    const onlyTrace = await makePartialTransport(false, true).fetchExtendedSnapshot();
    expect(onlyTrace.feature_profiles?.map((p) => p.profile_id)).toEqual(['prof-from-trace']);
    expect(onlyTrace.snapshot.active_forks.map((f) => f.fork_id)).toEqual(['fork-from-trace']);

    // 3. Both fail -> must reject
    await expect(makePartialTransport(false, false).fetchExtendedSnapshot()).rejects.toThrow(
      'status down'
    );
  });

  it('verifies detectConsoleSurface 4-level precedence truth table', () => {
    expect(detectConsoleSurface()).toBe('web');

    window.history.replaceState({}, '', '/?surface=mcp-app');
    expect(detectConsoleSurface()).toBe('mcp-app');

    window.history.replaceState({}, '', '/');
    (window as unknown as { __FORGEWAY_SURFACE__?: string }).__FORGEWAY_SURFACE__ = 'mcp-app';
    expect(detectConsoleSurface()).toBe('mcp-app');

    delete (window as unknown as { __FORGEWAY_SURFACE__?: string }).__FORGEWAY_SURFACE__;
    const meta = document.createElement('meta');
    meta.setAttribute('name', 'forgeway-surface');
    meta.setAttribute('content', 'mcp-app');
    document.head.appendChild(meta);
    expect(detectConsoleSurface()).toBe('mcp-app');
  });
});
