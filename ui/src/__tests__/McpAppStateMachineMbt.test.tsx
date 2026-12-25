import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { App } from '../App';
import { tabLabel } from '../navigation';
import { createMcpAppTransport, type McpSdkLike } from '../transport';
import type {
  ConsoleTabId,
  ConsoleTheme,
  FeatureComparisonProfile,
  ForkHandle,
  ReplayTimelineSession,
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

function makeMbtProfile(id: string, failing: boolean): FeatureComparisonProfile {
  return {
    profile_id: id,
    created_at_utc: `2026-12-23T02:${String(id.length % 60).padStart(2, '0')}:00Z`,
    app_name: 'mbt-mcp-app',
    feature_name: `PR · ${id}`,
    baseline_ref: 'main',
    candidate_ref: `feat/${id}`,
    hardware: {
      hostname: 'm4-pro',
      os: 'macos',
      arch: 'aarch64',
      cpu_model: 'Apple M4 Pro',
      physical_cores: 12,
      logical_cores: 12,
      total_ram_gib: 36,
      available_ram_gib: 24,
      disk_total_gib: 1000,
      disk_free_gib: 600,
      load_avg_1m: 0.5,
      load_avg_5m: 0.5,
      load_avg_15m: 0.5,
      compute_power_index: 3.0,
      machine_tier: 'workstation',
    },
    baseline_workload: {
      label: 'main',
      origin: 'http://127.0.0.1:4101',
      total_requests: 30,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 4,
      p95_ms: 8,
      p99_ms: 11,
      max_ms: 15,
      throughput_rps: 240,
      peak_rss_mb: 52,
      estimated_cpu_cores_used: 0.3,
      sql_queries_total: 2,
      endpoints: [],
    },
    candidate_workload: {
      label: `feat/${id}`,
      origin: 'http://127.0.0.1:4102',
      total_requests: 30,
      total_errors: failing ? 2 : 0,
      error_rate: failing ? 0.067 : 0,
      p50_ms: 5,
      p95_ms: 10,
      p99_ms: failing ? 32 : 12,
      max_ms: 36,
      throughput_rps: 210,
      peak_rss_mb: 55,
      estimated_cpu_cores_used: 0.35,
      sql_queries_total: failing ? 9 : 2,
      endpoints: [],
    },
    delta: {
      p50_delta_ms: 1,
      p95_delta_ms: 2,
      p99_delta_ms: failing ? 21 : 1,
      p99_delta_pct: failing ? 190.9 : 9.1,
      rps_delta_pct: -12.5,
      error_rate_delta: failing ? 0.067 : 0,
      build_duration_delta_ms: 0,
      build_duration_delta_pct: 0,
      peak_rss_delta_mb: 3,
      sql_queries_delta: failing ? 7 : 0,
      endpoints_added: 0,
      endpoints_changed: 0,
      endpoints_regressed: failing ? 1 : 0,
      verdict: failing ? 'blocked_regression' : 'ship_ready',
      summary: failing ? `Regression in ${id}` : `Clean ${id}`,
      failure_reasons: failing ? [`Route /api/${id} p99 spiked +21ms`] : [],
    },
    discovery: {
      mode: 'deterministic',
      baseline_ref: 'main',
      candidate_ref: `feat/${id}`,
      changed_files: [{ path: `src/${id}.rs`, status: 'modified', added_lines: 12, deleted_lines: 3 }],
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
    ci_steps: [{ name: 'sql-lint', status: 'passed', duration_ms: 20 }],
    recommendations: [],
    receipt_id: `rcpt-${id}`,
    receipt_verified: true,
  };
}

function makeMbtFork(id: string): ForkHandle {
  return {
    fork_id: id,
    created_at_utc: '2026-12-23T02:00:00Z',
    source_dir: '/repo/.forgeway/golden',
    fork_dir: `/repo/.forgeway/forks/${id}`,
    backend_used: 'apfs_clone',
    duration_ms: 16,
    physical_delta_bytes: 0,
    logical_bytes: 2_097_152,
    db_port: 55410,
    virtual_time_offset_sec: 0,
    network_sealed: true,
    egress_stub_endpoint: null,
    masking: null,
  };
}

function makeMbtReplaySession(id: string): ReplayTimelineSession {
  return {
    session_id: id,
    title: `Session ${id}`,
    source: 'recorded_corpus',
    created_at_utc: '2026-12-23T02:00:00Z',
    pii_scrubbed: true,
    total_duration_ms: 28,
    nodes: [],
    hops: [
      {
        hop_id: `${id}-h1`,
        seq: 1,
        offset_ms: 0,
        duration_ms: 28,
        recorded_at_utc: '2026-12-23T02:00:00Z',
        from_node: 'client',
        to_node: 'api',
        protocol: 'HTTP',
        method: 'POST',
        route: '/api/checkout',
        status: 500,
        sql_queries: 2,
      },
    ],
  };
}

describe('Coalgebraic Stateful MBT Fuzzer for MCP App Lifecycle', () => {
  it('preserveslistener delivery when data calls precede connectMcpHost (order-independence proof)', async () => {
    const listeners = new Map<string, Array<(p: unknown) => void>>();
    let theme: ConsoleTheme = 'dark';
    const sdk: McpSdkLike = {
      addEventListener(ev, cb) {
        const arr = listeners.get(ev) ?? [];
        arr.push(cb);
        listeners.set(ev, arr);
      },
      async connect() {},
      getHostCapabilities: () => ({ message: {}, updateModelContext: {} }),
      getHostContext: () =>
        ({
          theme,
          displayMode: 'inline',
          availableDisplayModes: ['inline', 'fullscreen'],
        }) as ReturnType<McpSdkLike['getHostContext']>,
      getHostVersion: () => ({ name: 'Codex', version: '1.2.0' }),
      async callServerTool({ name }) {
        if (name === 'ui_extended_snapshot') {
          return {
            isError: false,
            structuredContent: {
              snapshot: {
                project_name: 'order-proof',
                approval_mode: 'ask',
                cloud: null,
                public_key_hex: '22'.repeat(32),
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
              feature_profiles: [makeMbtProfile('p-initial', false)],
              replay_sessions: [],
              workspace_root: '/workspace/order-proof',
            },
          };
        }
        return { isError: true, content: [{ type: 'text', text: 'unsupported' }] };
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

    const transport = createMcpAppTransport(sdk);
    // Call fetchExtendedSnapshot BEFORE mounting <App /> / connectMcpHost!
    const preSnap = await transport.fetchExtendedSnapshot();
    expect(preSnap.snapshot.project_name).toBe('order-proof');

    const { container } = render(<App transport={transport} />);
    await waitFor(() => expect(screen.getByTestId('mcp-host-status')).toHaveTextContent('MCP · Codex'));

    // Now emit toolresult & hostcontextchanged -> must still reach App!
    act(() => {
      theme = 'light';
      for (const cb of listeners.get('hostcontextchanged') ?? []) cb({ theme: 'light' });
      for (const cb of listeners.get('toolresult') ?? []) {
        cb({
          structuredContent: makeMbtFork('fork-after-preconnect'),
        });
      }
    });

    await waitFor(() => {
      expect(container.querySelector('.console-shell')?.getAttribute('data-theme')).toBe('light');
      expect(screen.getByRole('tab', { name: 'Sandboxes' })).toHaveAttribute('aria-selected', 'true');
      expect(screen.getByTestId('fork-object-node-vol:fork-after-preconnect')).toHaveAttribute(
        'aria-pressed',
        'true'
      );
    });
    cleanup();
  });

  it('drives 25 seeds x 24 randomized transitions (600 steps) across MCP host pushes, capability matrices, theme/display switches, aux-pane file links, and agent actions with non-vacuity proofs', async () => {
    // Non-vacuity transition counters: every branch MUST fire > 0 times across the campaign
    const transitionHits = {
      pushComparePass: 0,
      pushCompareFail: 0,
      pushForkCreateFocus: 0,
      pushForkDestroyTrue: 0,
      pushForkDestroyFalse: 0,
      pushInspectTraceRuns: 0,
      themeSwitch: 0,
      fullscreenToggle: 0,
      fixWithAgentMessage: 0,
      contextOnlyAgentFallback: 0,
      openAuxPaneFile: 0,
      manualTabSwitch: 0,
    };

    for (let seed = 1; seed <= 25; seed++) {
      const rng = mulberry32(seed * 104729);
      const listeners = new Map<string, Array<(p: unknown) => void>>();

      let expectedTheme: ConsoleTheme = seed % 2 === 0 ? 'dark' : 'light';
      let expectedDisplayMode: 'inline' | 'fullscreen' = 'inline';
      const canFullscreen = seed % 5 !== 0;
      const canMessage = seed % 3 !== 0;
      const canUpdateContext = seed % 4 !== 0 || !canMessage;
      const hostNames = ['Antigravity', 'Claude Desktop', 'Codex'];
      const hostName = hostNames[seed % hostNames.length];

      let modelProfiles = new Map<string, FeatureComparisonProfile>([
        ['p-0', makeMbtProfile('p-0', true)],
      ]);
      let expectedSelectedProfileId = 'p-0';
      let modelForks = new Map<string, ForkHandle>([['f-0', makeMbtFork('f-0')]]);
      let modelSessions: ReplayTimelineSession[] = [makeMbtReplaySession('s-0')];
      let expectedTab: ConsoleTabId = 'profiles';

      const sentMessages: string[] = [];
      const updatedContexts: string[] = [];
      const auxPaneUris: string[] = [];

      const sdk: McpSdkLike = {
        addEventListener(ev, cb) {
          const arr = listeners.get(ev) ?? [];
          arr.push(cb);
          listeners.set(ev, arr);
        },
        async connect() {},
        getHostCapabilities() {
          return {
            serverTools: {},
            ...(canMessage ? { message: {} } : {}),
            ...(canUpdateContext ? { updateModelContext: {} } : {}),
          } as ReturnType<McpSdkLike['getHostCapabilities']>;
        },
        getHostContext() {
          return {
            theme: expectedTheme,
            displayMode: expectedDisplayMode,
            availableDisplayModes: canFullscreen ? ['inline', 'fullscreen'] : ['inline'],
          } as ReturnType<McpSdkLike['getHostContext']>;
        },
        getHostVersion: () => ({ name: hostName, version: '2.0.0' }),
        async callServerTool({ name, arguments: args }) {
          if (name === 'ui_extended_snapshot') {
            return {
              isError: false,
              structuredContent: {
                snapshot: {
                  project_name: `proj-${seed}`,
                  approval_mode: 'ask',
                  cloud: null,
                  public_key_hex: 'aa'.repeat(32),
                  active_forks: Array.from(modelForks.values()),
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
                feature_profiles: Array.from(modelProfiles.values()),
                replay_sessions: [...modelSessions],
                workspace_root: `/workspace/proj-${seed}`,
              },
            };
          }
          if (name === 'fork_destroy') {
            const id = String(args?.fork_id ?? '');
            const existed = modelForks.delete(id);
            return { isError: false, structuredContent: { fork_id: id, removed: existed } };
          }
          return { isError: true, content: [{ type: 'text', text: `Unknown ${name}` }] };
        },
        async sendMessage(p) {
          sentMessages.push(p.content[0]?.text ?? '');
          return { isError: false };
        },
        async updateModelContext(p) {
          updatedContexts.push(p.content[0]?.text ?? '');
          return {};
        },
        async requestDisplayMode(p) {
          expectedDisplayMode = p.mode === 'fullscreen' ? 'fullscreen' : 'inline';
          return { mode: expectedDisplayMode };
        },
        async request(req) {
          if (req.method === 'com.google.antigravity/toggle-aux-pane') {
            auxPaneUris.push(String(req.params?.uri ?? ''));
          }
          return { isError: false };
        },
      };

      const emit = (event: string, payload: unknown) => {
        for (const cb of listeners.get(event) ?? []) cb(payload);
      };

      const transport = createMcpAppTransport(sdk);
      const { container } = render(<App transport={transport} />);

      await waitFor(() => {
        expect(screen.getByTestId('mcp-host-status')).toHaveTextContent(`MCP · ${hostName}`);
      });

      for (let step = 0; step < 24; step++) {
        const action = Math.floor(rng() * 9);

        if (action === 0) {
          // Push compare_branch (pass or fail)
          const failing = rng() < 0.55;
          const id = `p-${(step % 3) + 1}`;
          const prof = makeMbtProfile(id, failing);
          modelProfiles.set(id, prof);
          expectedSelectedProfileId = id;
          expectedTab = 'profiles';
          if (failing) transitionHits.pushCompareFail += 1;
          else transitionHits.pushComparePass += 1;

          act(() => {
            emit('toolresult', {
              structuredContent: {
                profile: prof,
                discovery: prof.discovery,
                verdict: prof.delta.verdict,
                passed: !failing,
              },
            });
          });
        } else if (action === 1) {
          // Push fork_create -> switches to Sandboxes AND selects focusForkId!
          const fId = `f-${(step % 3) + 1}`;
          const fh = makeMbtFork(fId);
          modelForks.set(fId, fh);
          expectedTab = 'forks';
          transitionHits.pushForkCreateFocus += 1;

          act(() => {
            emit('toolresult', { structuredContent: fh });
          });

          await waitFor(() => {
            expect(screen.getByTestId(`fork-object-node-vol:${fId}`)).toHaveAttribute(
              'aria-pressed',
              'true'
            );
          });
        } else if (action === 2) {
          // Push fork_destroy (with removed: true or removed: false)
          const removed = rng() < 0.6;
          const targetId = Array.from(modelForks.keys())[0] ?? 'f-nonexistent';
          if (removed) {
            modelForks.delete(targetId);
            transitionHits.pushForkDestroyTrue += 1;
          } else {
            transitionHits.pushForkDestroyFalse += 1;
          }
          act(() => {
            emit('toolresult', {
              structuredContent: { fork_id: targetId, removed },
            });
          });
        } else if (action === 3) {
          // Push inspect_trace with empty profiles + replay_sessions -> focuses 'runs'
          const sess = makeMbtReplaySession(`s-${step}`);
          modelSessions = [sess];
          expectedTab = 'runs';
          transitionHits.pushInspectTraceRuns += 1;
          act(() => {
            emit('toolresult', {
              structuredContent: {
                profiles: [],
                replay_sessions: modelSessions,
                active_forks: Array.from(modelForks.values()),
              },
            });
          });
        } else if (action === 4) {
          // Host theme switch
          expectedTheme = expectedTheme === 'dark' ? 'light' : 'dark';
          transitionHits.themeSwitch += 1;
          act(() => {
            emit('hostcontextchanged', { theme: expectedTheme, displayMode: expectedDisplayMode });
          });
        } else if (action === 5 && canFullscreen) {
          // Toggle fullscreen button
          transitionHits.fullscreenToggle += 1;
          fireEvent.click(screen.getByTestId('mcp-fullscreen-btn'));
        } else if (
          action === 6 &&
          expectedTab === 'profiles' &&
          modelProfiles.get(expectedSelectedProfileId)?.delta.verdict === 'blocked_regression'
        ) {
          // Click "Fix with Agent" on failing profile
          const prevMsgs = sentMessages.length;
          const prevCtxs = updatedContexts.length;
          fireEvent.click(screen.getByTestId('send-failure-to-agent-btn'));
          await waitFor(() => {
            if (canUpdateContext) expect(updatedContexts.length).toBe(prevCtxs + 1);
            if (canMessage) {
              expect(sentMessages.length).toBe(prevMsgs + 1);
              transitionHits.fixWithAgentMessage += 1;
            } else if (canUpdateContext) {
              transitionHits.contextOnlyAgentFallback += 1;
            }
          });
        } else if (action === 7 && expectedTab === 'profiles') {
          // Click changed file link -> invokes Antigravity aux-pane fileView with workspace_root
          const fileBtn = container.querySelector('.file-link-btn') as HTMLButtonElement | null;
          if (fileBtn) {
            const prevCount = auxPaneUris.length;
            fireEvent.click(fileBtn);
            await waitFor(() => {
              expect(auxPaneUris.length).toBe(prevCount + 1);
              expect(auxPaneUris[auxPaneUris.length - 1]).toContain(
                `file:///workspace/proj-${seed}/src/`
              );
            });
            transitionHits.openAuxPaneFile += 1;
          }
        } else {
          // Manual 3-tab switch
          const tabs: ConsoleTabId[] = ['profiles', 'forks', 'runs'];
          expectedTab = tabs[Math.floor(rng() * tabs.length)];
          transitionHits.manualTabSwitch += 1;
          fireEvent.click(screen.getByRole('tab', { name: tabLabel(expectedTab) }));
        }

        // Coalgebraic simulation invariants checked after EVERY transition:
        await waitFor(() => {
          const shell = container.querySelector('.console-shell');
          expect(shell?.getAttribute('data-surface')).toBe('mcp-app');
          expect(shell?.getAttribute('data-theme')).toBe(expectedTheme);
          expect(screen.queryByTestId('topbar-system-deck')).not.toBeInTheDocument();
          expect(screen.queryByLabelText('Access token')).not.toBeInTheDocument();
          expect(screen.getByRole('tab', { name: tabLabel(expectedTab) })).toHaveAttribute(
            'aria-selected',
            'true'
          );
          if (canFullscreen) {
            expect(screen.getByTestId('mcp-fullscreen-btn')).toHaveTextContent(
              expectedDisplayMode === 'fullscreen' ? 'Inline' : 'Expand'
            );
          } else {
            expect(screen.queryByTestId('mcp-fullscreen-btn')).not.toBeInTheDocument();
          }
        });
      }

      cleanup();
    }

    // Fail-closed Non-Vacuity Proof: every transition branch actually fired!
    for (const [branch, count] of Object.entries(transitionHits)) {
      expect(count, `Non-vacuity violation: transition '${branch}' never fired`).toBeGreaterThan(0);
    }
  }, 30_000);
});
