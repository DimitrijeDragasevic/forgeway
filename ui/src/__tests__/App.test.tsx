import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import type { ConsoleExtendedSnapshot } from '../types';

function createMockExtendedSnapshot(): ConsoleExtendedSnapshot {
  return {
    snapshot: {
      project_name: 'payments-core',
      approval_mode: 'ask',
      cloud: 'aws',
      public_key_hex: 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90',
      active_forks: [
        {
          fork_id: 'fork-pr-108',
          created_at_utc: '2026-11-29T12:00:00Z',
          source_dir: '/golden/main',
          fork_dir: '/forks/fork-pr-108',
          backend_used: 'apfs_clone',
          duration_ms: 14,
          physical_delta_bytes: 32768,
          logical_bytes: 1073741824,
          db_port: 15432,
          virtual_time_offset_sec: 0,
          network_sealed: true,
          egress_stub_endpoint: '127.0.0.1:19080',
          masking: {
            files_scanned: 8,
            fields_masked: 24,
            secrets_scrubbed: 2,
            seeded_accounts: ['alice@example.test'],
          },
        },
      ],
      recent_runs: [
        {
          run_id: 'run-501',
          created_at_utc: '2026-11-29T12:05:00Z',
          repo: 'acme/payments',
          pr_number: 108,
          candidate_commit: '99887766554433221100ff',
          decision: {
            effective_mode: 'ask',
            computed_risk: 'low',
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: 'auto_merge_allowed',
            reasons: ['All Tri-Fork and browser checks passed'],
          },
          receipt_id: 'rcpt-501',
          tri_fork_p99_delta_ms: -1.4,
          browser_diff_pixels: 0,
        },
      ],
      recent_receipts: [
        {
          receipt_id: 'rcpt-501',
          created_at_utc: '2026-11-29T12:05:02Z',
          statement_sha256:
            'deadbeefcafebabe00112233445566778899aabbccddeeff0011223344556677',
          compliance_controls: ['SOC2-CC8.1'],
          decision: {
            effective_mode: 'ask',
            computed_risk: 'low',
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: 'auto_merge_allowed',
            reasons: [],
          },
          envelope: {
            payload_type: 'application/vnd.in-toto+json',
            payload_base64: 'e30=',
            signatures: [{ keyid: 'a1b2c3d4', sig_base64: 'c2ln' }],
          },
        },
      ],
      recent_incidents: [],
      queued_jobs: [
        {
          job_id: 'job-77',
          kind: 'pr_proof',
          status: 'running',
          repo: 'acme/payments',
          pr_number: 108,
          commit_sha: '998877665544',
          payload_json: '{}',
          worker_id: 'vpc-worker-01',
          created_at_utc: '2026-11-29T12:04:00Z',
          updated_at_utc: '2026-11-29T12:04:02Z',
          attempts: 1,
          last_error: null,
        },
      ],
    },
    active_alarms: [
      {
        alarm_id: 'alm-burn-01',
        rule_id: 'payments-slo-burn',
        service: 'payments-api',
        severity: 'critical',
        state: 'firing',
        title: '5xx error rate above 0.10% SLO budget',
        summary: 'error_rate=4.20%, p99=390ms',
        error_rate: 0.042,
        p99_ms: 390.0,
        failing_route: 'POST /v1/charges',
        triggered_at_utc: '2026-11-29T12:06:00Z',
        acknowledged_by: null,
        acknowledged_at_utc: null,
        escalation_level: 1,
        assigned_oncall: 'sre-primary',
      },
    ],
    dashboards: [
      {
        kind: 'Dashboard',
        metadata: {
          name: 'payments-api-slo',
          project: 'payments-core',
          version: 1,
        },
        spec: {
          display: { name: 'payments-api Golden Signals' },
          duration: '1h',
          datasources: {},
          panels: {
            error_rate: {
              kind: 'Panel',
              spec: {
                display: { name: '5xx Error Rate' },
                plugin: { kind: 'TimeSeriesChart', spec: {} },
                queries: [
                  {
                    kind: 'TimeSeriesQuery',
                    spec: {
                      kind: 'PrometheusTimeSeriesQuery',
                      spec: { query: 'rate(http_requests_total[5m])' },
                    },
                  },
                ],
              },
            },
          },
          layouts: [],
        },
      },
    ],
    changelog: [
      {
        entry_id: 'chg-001',
        created_at_utc: '2026-11-29T12:05:10Z',
        repo: 'acme/payments',
        pr_number: 108,
        commit_sha: '9988776655443322',
        what_changed: 'Add idempotency index on charges',
        why_changed: 'Eliminate duplicate retries',
        checks_ran: ['tri-fork-replay', 'browser-proof'],
        ai_council_passed: true,
        approved_by: 'staff-sre',
        approval_source: 'console',
        gate_action: 'auto_merge_allowed',
        receipt_id: 'rcpt-501',
        payload_sha256: 'aa'.repeat(32),
        key_id: 'a1b2c3d4',
        signature_hex: 'bb'.repeat(64),
      },
    ],
    push_subscriptions_count: 0,
  };
}

describe('Makefast Air-Gapped React Console', () => {
  let state: ConsoleExtendedSnapshot;
  const calls: Array<{ url: string; method: string; body: unknown; auth: string | null }> = [];

  beforeEach(() => {
    state = createMockExtendedSnapshot();
    calls.length = 0;

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString();
        const method = init?.method ?? 'GET';
        const headersObj = (init?.headers ?? {}) as Record<string, string>;
        const auth = headersObj['Authorization'] ?? null;
        const parsedBody =
          typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        calls.push({ url, method, body: parsedBody, auth });

        if (url === '/api/extended-snapshot' && method === 'GET') {
          return new Response(JSON.stringify(state), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }

        if (url === '/api/actions/ack-alarm' && method === 'POST') {
          const req = parsedBody as { alarm_id: string; actor: string };
          const target = state.active_alarms.find((a) => a.alarm_id === req.alarm_id)!;
          target.state = 'acknowledged';
          target.acknowledged_by = req.actor;
          return new Response(
            JSON.stringify({ acknowledged: true, alarm: target }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }

        if (url === '/api/actions/approve-pr' && method === 'POST') {
          return new Response(
            JSON.stringify({
              recorded: true,
              ...(parsedBody as object),
              detail: { total_recorded_approvals: 1 },
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }

        if (url === '/api/actions/destroy-fork' && method === 'POST') {
          const req = parsedBody as { fork_id: string };
          state.snapshot.active_forks = state.snapshot.active_forks.filter(
            (f) => f.fork_id !== req.fork_id
          );
          return new Response(
            JSON.stringify({ fork_id: req.fork_id, removed: true }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }

        if (url === '/api/push/vapid-public-key' && method === 'GET') {
          return new Response(
            JSON.stringify({
              public_key:
                'BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }

        if (url === '/api/push/subscribe' && method === 'POST') {
          state.push_subscriptions_count += 1;
          return new Response(
            JSON.stringify({
              subscribed: true,
              push_subscriptions_count: state.push_subscriptions_count,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }

        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );
  });

  it('navigates flat primary views (Fork, Replay, Measure) and Ops views with live state', async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('payments-core')).toBeInTheDocument();
    });

    // Starts on Fork view when active forks exist, showing the interactive object visualizer
    expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
    expect(screen.getByTestId('fork-object-inspector')).toHaveTextContent('fork-pr-108');
    expect(screen.getAllByText('ApfsClone').length).toBeGreaterThan(0);

    // Switch to Replay Traces -> renders timeline editor + run-501
    fireEvent.click(screen.getByRole('tab', { name: 'Replay Traces' }));
    expect(screen.getByTestId('replay-timeline-editor')).toBeInTheDocument();
    expect(screen.getByText('run-501')).toBeInTheDocument();
    expect(screen.getByText('0 px')).toBeInTheDocument();

    // Switch to Pull Requests -> shows test breakdown matrix from recorded run & changelog
    fireEvent.click(screen.getByRole('tab', { name: 'Pull Requests' }));
    expect(screen.getByTestId('measure-tests-matrix')).toHaveTextContent('acme/payments#108');

    // Switch to Infra & Review Queue views
    fireEvent.click(screen.getByRole('tab', { name: 'Fleet Overview' }));
    expect(screen.getByText('job-77')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: 'SLO Alarms' }));
    expect(
      screen.getByText('Active SLO Alarms & On-Call Escalation')
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: 'Review Queue' }));
    expect(screen.getByText('Add idempotency index on charges')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: 'PromQL Metrics' }));
    expect(screen.getByText('payments-api Golden Signals')).toBeInTheDocument();
    expect(screen.getByTestId('promql-preview')).toHaveTextContent(
      'http_requests_total{service="payments-api"'
    );
  });

  it('acknowledges a firing alarm with Bearer token and hides the firing banner', async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole('alert')).toBeInTheDocument();
    });

    fireEvent.change(screen.getByLabelText('Bearer token'), {
      target: { value: 'oidc-tok-123' },
    });
    fireEvent.change(screen.getByLabelText('Operator handle'), {
      target: { value: 'sre-dana' },
    });

    const banner = screen.getByRole('alert');
    fireEvent.click(within(banner).getByRole('button', { name: 'Acknowledge' }));

    await waitFor(() => {
      expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    });

    const ackCall = calls.find((c) => c.url === '/api/actions/ack-alarm');
    expect(ackCall).toBeDefined();
    expect(ackCall?.auth).toBe('Bearer oidc-tok-123');
    expect(ackCall?.body).toEqual({
      alarm_id: 'alm-burn-01',
      actor: 'sre-dana',
    });
  });

  it('submits human PR approval and tears down a CoW system fork', async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('payments-core')).toBeInTheDocument();
    });

    // Submit project-bound PR approval (no org/repo picker required!)
    fireEvent.click(screen.getByRole('tab', { name: 'Review Queue' }));
    expect(screen.queryByLabelText('Repository')).toBeNull();
    expect(screen.getByTestId('project-pr-list')).toHaveTextContent('PR #108');

    fireEvent.click(screen.getByTestId('toggle-custom-pr-btn'));
    fireEvent.change(screen.getByLabelText('PR Number'), {
      target: { value: '77' },
    });
    fireEvent.change(screen.getByLabelText('Commit SHA'), {
      target: { value: 'deadbeef77' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Approve PR #77' }));

    await waitFor(() => {
      expect(
        calls.some((c) => c.url === '/api/actions/approve-pr')
      ).toBe(true);
    });
    const prCall = calls.find((c) => c.url === '/api/actions/approve-pr');
    expect(prCall?.body).toEqual({
      repo: 'acme/payments',
      pr_number: 77,
      commit_sha: 'deadbeef77',
      actor: 'console-operator',
      approved: true,
    });

    // Tear down CoW fork (2-click safe confirmation)
    fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
    expect(screen.getByTestId('fork-object-inspector')).toHaveTextContent('fork-pr-108');
    fireEvent.click(screen.getByRole('button', { name: 'Destroy Fork' }));
    expect(calls.some((c) => c.url === '/api/actions/destroy-fork')).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: 'Confirm Destroy' }));

    await waitFor(() => {
      expect(
        screen.getByText('No active CoW system forks.')
      ).toBeInTheDocument();
    });
    const forkCall = calls.find((c) => c.url === '/api/actions/destroy-fork');
    expect(forkCall?.body).toEqual({ fork_id: 'fork-pr-108' });
  });

  it('fetches VAPID public key and registers Web Push subscription', async () => {
    const fakeKey = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]).buffer;
    const mockSubscribe = vi.fn().mockResolvedValue({
      endpoint: 'https://push.makefast.internal/subscriptions/sub-001',
      getKey: (name: string) => (name === 'p256dh' || name === 'auth' ? fakeKey : null),
    });
    const origServiceWorker = Object.getOwnPropertyDescriptor(navigator, 'serviceWorker');
    const origPushManager = Object.getOwnPropertyDescriptor(window, 'PushManager');

    Object.defineProperty(navigator, 'serviceWorker', {
      configurable: true,
      value: {
        ready: Promise.resolve({
          pushManager: { subscribe: mockSubscribe },
        }),
      },
    });
    Object.defineProperty(window, 'PushManager', {
      configurable: true,
      value: function MockPushManager() {},
    });

    try {
      render(<App />);

      await waitFor(() => {
        expect(screen.getByText('PUSH SUBS: 0')).toBeInTheDocument();
      });

      fireEvent.click(screen.getByRole('button', { name: 'Enable Push Alerts' }));

      await waitFor(() => {
        expect(screen.getByText('PUSH SUBS: 1')).toBeInTheDocument();
      });

      expect(calls.some((c) => c.url === '/api/push/vapid-public-key')).toBe(true);
      const pushCall = calls.find((c) => c.url === '/api/push/subscribe');
      expect(pushCall).toBeDefined();
      expect((pushCall?.body as { endpoint: string }).endpoint).toBe(
        'https://push.makefast.internal/subscriptions/sub-001'
      );
    } finally {
      if (origServiceWorker) {
        Object.defineProperty(navigator, 'serviceWorker', origServiceWorker);
      } else {
        delete (navigator as unknown as Record<string, unknown>).serviceWorker;
      }
      if (origPushManager) {
        Object.defineProperty(window, 'PushManager', origPushManager);
      } else {
        delete (window as unknown as Record<string, unknown>).PushManager;
      }
    }
  });
});
