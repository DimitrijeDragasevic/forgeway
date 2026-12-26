import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { App } from '../App';
import { createMcpAppTransport, type McpSdkLike } from '../transport';
import type { FeatureComparisonProfile, ForkHandle } from '../types';

function makeSampleProfile(verdict: 'ship_ready' | 'blocked_regression'): FeatureComparisonProfile {
  return {
    profile_id: 'prof-mcp-1',
    created_at_utc: '2026-12-23T01:00:00Z',
    app_name: 'payments-api',
    feature_name: 'PR #88 · Checkout Query Index',
    baseline_ref: 'main',
    candidate_ref: 'feat/checkout-idx@91ab23c',
    hardware: {
      hostname: 'm4-max',
      os: 'macos',
      arch: 'aarch64',
      cpu_model: 'Apple M4 Max',
      physical_cores: 14,
      logical_cores: 14,
      total_ram_gib: 36,
      available_ram_gib: 24,
      disk_total_gib: 1000,
      disk_free_gib: 500,
      load_avg_1m: 1.0,
      load_avg_5m: 1.0,
      load_avg_15m: 1.0,
      compute_power_index: 3.2,
      machine_tier: 'workstation',
    },
    baseline_workload: {
      label: 'main',
      origin: 'http://127.0.0.1:4101',
      total_requests: 40,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 5,
      p95_ms: 10,
      p99_ms: 14,
      max_ms: 18,
      throughput_rps: 220,
      peak_rss_mb: 58,
      estimated_cpu_cores_used: 0.3,
      sql_queries_total: 4,
      endpoints: [],
    },
    candidate_workload: {
      label: 'feat/checkout-idx',
      origin: 'http://127.0.0.1:4102',
      total_requests: 40,
      total_errors: verdict === 'blocked_regression' ? 2 : 0,
      error_rate: verdict === 'blocked_regression' ? 0.05 : 0,
      p50_ms: 8,
      p95_ms: 19,
      p99_ms: 28,
      max_ms: 34,
      throughput_rps: 180,
      peak_rss_mb: 62,
      estimated_cpu_cores_used: 0.4,
      sql_queries_total: 12,
      endpoints: [],
    },
    delta: {
      p50_delta_ms: 3,
      p95_delta_ms: 9,
      p99_delta_ms: 14,
      p99_delta_pct: 100,
      rps_delta_pct: -18,
      error_rate_delta: verdict === 'blocked_regression' ? 0.05 : 0,
      build_duration_delta_ms: 0,
      build_duration_delta_pct: 0,
      peak_rss_delta_mb: 4,
      sql_queries_delta: 8,
      endpoints_added: 0,
      endpoints_changed: 0,
      endpoints_regressed: verdict === 'blocked_regression' ? 1 : 0,
      verdict,
      summary: 'N+1 SQL regression on /api/checkout',
      failure_reasons:
        verdict === 'blocked_regression'
          ? ['Route /api/checkout added +8 SQL queries and p99 doubled (+14.0ms)']
          : [],
    },
    discovery: {
      mode: 'deterministic',
      baseline_ref: 'main',
      candidate_ref: 'feat/checkout-idx',
      changed_files: [{ path: 'src/checkout.rs', status: 'modified', added_lines: 18, deleted_lines: 4 }],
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
    ci_steps: [{ name: 'sql-lint', status: 'passed', duration_ms: 35 }],
    recommendations: [],
    receipt_id: 'rcpt-mcp-88',
    receipt_verified: true,
    fork_latency_ms: 32,
  };
}

function createFakeMcpHost() {
  const listeners = new Map<string, Array<(params: unknown) => void>>();
  let displayMode: 'inline' | 'fullscreen' | 'pip' = 'inline';
  let theme: 'dark' | 'light' = 'dark';
  let forks: ForkHandle[] = [
    {
      fork_id: 'fork-mcp-88',
      created_at_utc: '2026-12-23T01:00:00Z',
      source_dir: '/repo/.forgeway/golden',
      fork_dir: '/repo/.forgeway/forks/fork-mcp-88',
      backend_used: 'apfs_clone',
      duration_ms: 28,
      physical_delta_bytes: 4096,
      logical_bytes: 8_388_608,
      db_port: 55440,
      virtual_time_offset_sec: 0,
      network_sealed: true,
      egress_stub_endpoint: null,
      masking: null,
    },
  ];

  const sentMessages: Array<{ role: string; text: string }> = [];
  const updatedContexts: string[] = [];
  const auxPaneRequests: Array<Record<string, unknown>> = [];

  const sdk: McpSdkLike = {
    addEventListener(event, cb) {
      const list = listeners.get(event) ?? [];
      list.push(cb);
      listeners.set(event, list);
    },
    async connect() {},
    getHostCapabilities() {
      return {
        serverTools: {},
        message: {},
        updateModelContext: {},
        openLinks: {},
      } as ReturnType<McpSdkLike['getHostCapabilities']>;
    },
    getHostContext() {
      return {
        theme,
        displayMode,
        availableDisplayModes: ['inline', 'fullscreen'],
        styles: {
          variables: {
            '--color-background-primary': theme === 'dark' ? '#050506' : '#f5f6f8',
          },
        },
      } as ReturnType<McpSdkLike['getHostContext']>;
    },
    getHostVersion() {
      return { name: 'Antigravity', version: '2.0.0' };
    },
    async callServerTool({ name, arguments: args }) {
      if (name === 'ui_extended_snapshot') {
        // Exercise fallback to 12-tool Verification Oracle (`status_snapshot` + `inspect_trace`)
        return { isError: true, content: [{ type: 'text', text: 'Unknown tool' }] };
      }
      if (name === 'status_snapshot') {
        return {
          isError: false,
          structuredContent: {
            project_name: 'payments-api',
            approval_mode: 'ask',
            cloud: null,
            public_key_hex: 'aa'.repeat(32),
            active_forks: forks,
            recent_runs: [],
            recent_receipts: [],
            recent_incidents: [],
            queued_jobs: [],
          },
        };
      }
      if (name === 'inspect_trace') {
        return {
          isError: false,
          structuredContent: {
            profiles: [makeSampleProfile('ship_ready')],
            replay_sessions: [],
            active_forks: forks,
          },
        };
      }
      if (name === 'fork_destroy') {
        const target = String(args?.fork_id ?? '');
        forks = forks.filter((f) => f.fork_id !== target);
        return {
          isError: false,
          structuredContent: { fork_id: target, removed: true },
        };
      }
      return { isError: true, content: [{ type: 'text', text: `Unhandled ${name}` }] };
    },
    async sendMessage(params) {
      sentMessages.push({
        role: params.role,
        text: params.content[0]?.text ?? '',
      });
      return { isError: false };
    },
    async updateModelContext(params) {
      updatedContexts.push(params.content[0]?.text ?? '');
      return {};
    },
    async requestDisplayMode(params) {
      displayMode = params.mode;
      return { mode: displayMode };
    },
    async request(req) {
      auxPaneRequests.push(req as unknown as Record<string, unknown>);
      return { isError: false };
    },
  };

  return {
    sdk,
    sentMessages,
    updatedContexts,
    auxPaneRequests,
    emit(event: string, payload: unknown) {
      for (const cb of listeners.get(event) ?? []) {
        cb(payload);
      }
    },
    setTheme(next: 'dark' | 'light') {
      theme = next;
    },
  };
}

describe('MCP App Native Transport (Antigravity, Claude App & Codex)', () => {
  it('hydrates over MCP server tools, hides web-only auth chrome, pushes compare_branch failures, sends fixes to agent, and toggles fullscreen/theme', async () => {
    const host = createFakeMcpHost();
    const transport = createMcpAppTransport(host.sdk);

    const { container } = render(<App transport={transport} />);

    // Hydrates via 12-tool Verification Oracle fallback (`status_snapshot` + `inspect_trace`)
    await waitFor(() => {
      expect(screen.getByText('PR #88 · Checkout Query Index')).toBeInTheDocument();
    });

    // Hides standalone HTTP auth/SSE chrome and shows native MCP host badge
    expect(screen.getByTestId('mcp-host-status')).toHaveTextContent('MCP · Antigravity');
    expect(screen.queryByTestId('topbar-system-deck')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Access token')).not.toBeInTheDocument();
    expect(container.querySelector('.console-shell')?.getAttribute('data-surface')).toBe('mcp-app');

    // Push a failing `compare_branch` tool result from the host -> updates UI immediately
    act(() => {
      host.emit('toolresult', {
        structuredContent: {
          profile: makeSampleProfile('blocked_regression'),
          discovery: makeSampleProfile('blocked_regression').discovery,
          verdict: 'blocked_regression',
          passed: false,
        },
      });
    });

    await waitFor(() => {
      expect(screen.getByTestId('pr-failure-report')).toHaveTextContent('Why this PR failed');
      expect(screen.getByTestId('send-failure-to-agent-btn')).toBeInTheDocument();
    });

    // Clicking "Fix with Agent" attaches structured context + sends message to conversation
    fireEvent.click(screen.getByTestId('send-failure-to-agent-btn'));
    await waitFor(() => {
      expect(host.updatedContexts.length).toBe(1);
      expect(host.updatedContexts[0]).toContain('Why This PR Failed');
      expect(host.sentMessages.length).toBe(1);
      expect(host.sentMessages[0].text).toContain('Fix the failing Forgeway verification checks');
    });

    // Clicking fullscreen button calls `requestDisplayMode({ mode: 'fullscreen' })`
    fireEvent.click(screen.getByTestId('mcp-fullscreen-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('mcp-fullscreen-btn')).toHaveTextContent('Inline');
    });

    // Host theme switch (`hostcontextchanged`) updates console theme live
    act(() => {
      host.setTheme('light');
      host.emit('hostcontextchanged', { theme: 'light' });
    });
    await waitFor(() => {
      expect(container.querySelector('.console-shell')?.getAttribute('data-theme')).toBe('light');
    });

    // Destroying a sandbox calls `fork_destroy` over MCP `callServerTool`
    fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Destroy' })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole('button', { name: 'Destroy' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    await waitFor(() => {
      expect(screen.getByText('No active sandboxes.')).toBeInTheDocument();
    });

    // Opening a workspace file with a line number forwards both `#L<line>` URI fragment and `line` param
    expect(transport.openWorkspaceFile).toBeDefined();
    const opened = await transport.openWorkspaceFile?.('/repo/src/checkout.rs', 42);
    expect(opened).toBe(true);
    expect(host.auxPaneRequests).toHaveLength(1);
    expect(host.auxPaneRequests[0]).toEqual({
      method: 'com.google.antigravity/toggle-aux-pane',
      params: {
        tabType: 'fileView',
        uri: 'file:///repo/src/checkout.rs#L42',
        line: 42,
      },
    });
  });

  it('recovers from a transient connectMcpHost() failure on retry and forwards emulate_target in compare_branch fallback', async () => {
    let connectAttempts = 0;
    const toolCalls: Array<{ name: string; arguments?: Record<string, unknown> }> = [];
    const baseHost = createFakeMcpHost();
    const flakySdk: McpSdkLike = {
      ...baseHost.sdk,
      async connect() {
        connectAttempts += 1;
        if (connectAttempts === 1) {
          throw new Error('transient host bridge timeout');
        }
      },
      async callServerTool(params) {
        toolCalls.push(params);
        if (params.name === 'ui_auto_measure') {
          throw new Error('Unknown tool ui_auto_measure');
        }
        return {
          structuredContent: {
            profile: makeSampleProfile('ship_ready'),
            discovery: makeSampleProfile('ship_ready').discovery,
          },
        };
      },
    };

    const transport = createMcpAppTransport(flakySdk);
    const noopHandlers = {
      onToolPush: () => {},
      onThemeChange: () => {},
      onHostStatusChange: () => {},
    };
    await expect(transport.connectMcpHost?.(noopHandlers)).rejects.toThrow(
      'transient host bridge timeout'
    );
    await expect(transport.connectMcpHost?.(noopHandlers)).resolves.toBeUndefined();
    expect(connectAttempts).toBe(2);

    const res = await transport.runAutoMeasure({
      baseline_ref: 'main',
      candidate_ref: 'feat/perf',
      app_name: 'checkout-api',
      rounds: 5,
      warmup_rounds: 2,
      concurrency: 4,
      emulate_target: 'aws-t4g-micro',
      build_cmd: 'cargo build',
      start_cmd: './target/debug/api',
      health_path: '/healthz',
      extra_endpoints: ['/api/cart', '/api/checkout'],
    });
    expect(res.profile.app_name).toBe('payments-api');

    const fallbackCall = toolCalls.find((c) => c.name === 'compare_branch');
    expect(fallbackCall).toBeDefined();
    expect(fallbackCall?.arguments).toMatchObject({
      baseline_ref: 'main',
      candidate_ref: 'feat/perf',
      app_name: 'checkout-api',
      rounds: 5,
      warmup_rounds: 2,
      concurrency: 4,
      emulate_target: 'aws-t4g-micro',
      build_cmd: 'cargo build',
      start_cmd: './target/debug/api',
      health_path: '/healthz',
      extra_endpoints: ['/api/cart', '/api/checkout'],
    });

    // Real domain errors from `ui_auto_measure` must propagate without falling back to `compare_branch`
    let domainCalls = 0;
    const domainErrSdk: McpSdkLike = {
      ...baseHost.sdk,
      async callServerTool(params) {
        domainCalls += 1;
        if (params.name === 'ui_auto_measure') {
          return {
            isError: true,
            content: [{ type: 'text', text: 'invalid baseline ref `nonexistent-branch`' }],
          };
        }
        throw new Error(`unexpected fallback call to ${params.name}`);
      },
    };
    const domainTransport = createMcpAppTransport(domainErrSdk);
    await expect(
      domainTransport.runAutoMeasure({ baseline_ref: 'nonexistent-branch', candidate_ref: 'HEAD' })
    ).rejects.toThrow('invalid baseline ref `nonexistent-branch`');
    expect(domainCalls).toBe(1);
  });
});
