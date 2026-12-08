import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import type { ConsoleExtendedSnapshot, ForkHandle } from '../types';

function makeFork(id: string, port: number, sealed = true): ForkHandle {
  return {
    fork_id: id,
    created_at_utc: '2026-12-04T12:00:00Z',
    source_dir: '/golden/main',
    fork_dir: `/forks/${id}`,
    backend_used: 'apfs_clone',
    duration_ms: 9,
    physical_delta_bytes: 16384,
    logical_bytes: 536870912,
    db_port: port,
    virtual_time_offset_sec: 0,
    network_sealed: sealed,
    egress_stub_endpoint: 'http://127.0.0.1:19100',
    masking: {
      files_scanned: 4,
      fields_masked: 12,
      secrets_scrubbed: 1,
      seeded_accounts: ['masked@example.invalid'],
    },
  };
}

function makeBaselineSnapshot(): ConsoleExtendedSnapshot {
  return {
    snapshot: {
      project_name: 'checkout-platform',
      approval_mode: 'ask',
      cloud: 'aws',
      public_key_hex: '11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff',
      active_forks: [makeFork('fork-pr-201', 15432, true)],
      recent_runs: [
        {
          run_id: 'run-901',
          created_at_utc: '2026-12-04T12:05:00Z',
          repo: 'acme/checkout',
          pr_number: 201,
          candidate_commit: 'abcdef1234567890',
          decision: {
            effective_mode: 'ask',
            computed_risk: 'low',
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: 'auto_merge_allowed',
            reasons: ['Tri-Fork and browser proofs green'],
          },
          receipt_id: 'rcpt-901',
          tri_fork_p99_delta_ms: -2.1,
          browser_diff_pixels: 0,
        },
        {
          run_id: 'run-902',
          created_at_utc: '2026-12-04T12:06:00Z',
          repo: 'acme/checkout',
          pr_number: 202,
          candidate_commit: 'deadbeef00001111',
          decision: {
            effective_mode: 'ask',
            computed_risk: 'high',
            checks_passed: false,
            distinct_approver_satisfied: false,
            action: 'blocked_failed_checks',
            reasons: ['Breaking schema delta on /api/checkout'],
          },
          receipt_id: null,
          tri_fork_p99_delta_ms: 48.5,
          browser_diff_pixels: 412,
        },
      ],
      recent_receipts: [
        {
          receipt_id: 'rcpt-901',
          created_at_utc: '2026-12-04T12:05:02Z',
          statement_sha256: 'aa11bb22cc33dd44ee55ff6600112233445566778899aabbccddeeff00112233',
          compliance_controls: ['SOC2-CC8.1', 'ISO27001-A.8.32'],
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
            signatures: [{ keyid: '11223344', sig_base64: 'c2ln' }],
          },
        },
      ],
      recent_incidents: [
        {
          incident_id: 'inc-303',
          alert: {
            incident_id: 'inc-303',
            source: 'open_telemetry',
            service: 'checkout-api',
            title: '500 spike on POST /v1/checkout',
            triggered_at_utc: '2026-12-04T11:54:00Z',
            failing_route: 'POST /v1/checkout',
            error_rate_pct: 6.2,
            metadata: { env: 'prod' },
          },
          selected_snapshot_id: 'snap-pre-303',
          repro_fork_id: 'fork-inc-303',
          status: 'fix_proven',
          failing_exchange_ids: ['ex-303-1'],
          before_5xx_count: 5,
          after_5xx_count: 0,
          proven_fix_commit: 'fix303abc',
          receipt_id: 'rcpt-inc-303',
          pr_title: 'fix(checkout): handle rounding edge case',
          pr_body_markdown: null,
        },
      ],
      queued_jobs: [
        {
          job_id: 'job-201',
          kind: 'pr_proof',
          status: 'running',
          repo: 'acme/checkout',
          pr_number: 201,
          commit_sha: 'abcdef123456',
          payload_json: '{}',
          worker_id: 'vpc-worker-us-east',
          created_at_utc: '2026-12-04T12:04:00Z',
          updated_at_utc: '2026-12-04T12:04:30Z',
          attempts: 1,
          last_error: null,
        },
      ],
    },
    active_alarms: [
      {
        alarm_id: 'alm-slo-201',
        rule_id: 'checkout-5xx-burn',
        service: 'checkout-api',
        severity: 'critical',
        state: 'firing',
        title: '5xx burn rate exceeded 14.4x SLO',
        summary: 'error_rate=5.10%, p99=420ms',
        error_rate: 0.051,
        p99_ms: 420.0,
        failing_route: 'POST /v1/checkout',
        triggered_at_utc: '2026-12-04T12:07:00Z',
        acknowledged_by: null,
        acknowledged_at_utc: null,
        escalation_level: 2,
        assigned_oncall: 'oncall-primary',
      },
    ],
    dashboards: [
      {
        kind: 'Dashboard',
        metadata: {
          name: 'checkout-api-golden',
          project: 'checkout-platform',
          version: 1,
        },
        spec: {
          display: { name: 'checkout-api Golden Signals' },
          duration: '1h',
          datasources: {},
          panels: {
            error_ratio: {
              kind: 'Panel',
              spec: {
                display: { name: 'Error Ratio' },
                plugin: { kind: 'TimeSeriesChart', spec: {} },
                queries: [
                  {
                    kind: 'TimeSeriesQuery',
                    spec: {
                      kind: 'PrometheusTimeSeriesQuery',
                      spec: { query: 'sum(rate(http_requests_total[5m]))' },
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
        entry_id: 'chg-201',
        created_at_utc: '2026-12-04T12:05:10Z',
        repo: 'acme/checkout',
        pr_number: 201,
        commit_sha: 'abcdef1234567890',
        what_changed: 'Add idempotency key constraint',
        why_changed: 'Prevent double charges on retry',
        checks_ran: ['tri-fork-replay', 'browser-proof'],
        ai_council_passed: true,
        approved_by: 'staff-eng',
        approval_source: 'console',
        gate_action: 'auto_merge_allowed',
        receipt_id: 'rcpt-901',
        payload_sha256: '11'.repeat(32),
        key_id: '11223344',
        signature_hex: '22'.repeat(64),
      },
      {
        entry_id: 'chg-202',
        created_at_utc: '2026-12-04T12:06:15Z',
        repo: 'acme/checkout',
        pr_number: 202,
        commit_sha: 'deadbeef00001111',
        what_changed: 'Attempt unreviewed IAM wildcard',
        why_changed: 'Blocked by AI council security reviewer',
        checks_ran: ['ai-council'],
        ai_council_passed: false,
        approved_by: 'none',
        approval_source: 'gate',
        gate_action: 'blocked_self_approval',
        receipt_id: 'rcpt-902',
        payload_sha256: '33'.repeat(32),
        key_id: '11223344',
        signature_hex: '44'.repeat(64),
      },
    ],
    push_subscriptions_count: 0,
  };
}

class MockEventSource {
  static instances: MockEventSource[] = [];
  url: string;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  private listeners = new Map<string, Array<(ev: MessageEvent) => void>>();

  constructor(url: string) {
    this.url = url;
    MockEventSource.instances.push(this);
  }

  addEventListener(type: string, cb: (ev: MessageEvent) => void) {
    const list = this.listeners.get(type) ?? [];
    list.push(cb);
    this.listeners.set(type, list);
  }

  removeEventListener(type: string, cb: (ev: MessageEvent) => void) {
    const list = this.listeners.get(type) ?? [];
    this.listeners.set(
      type,
      list.filter((fn) => fn !== cb)
    );
  }

  emit(type: string, data = '{}') {
    const ev = { data } as MessageEvent;
    for (const cb of this.listeners.get(type) ?? []) {
      cb(ev);
    }
  }

  close() {
    this.listeners.clear();
  }
}

interface RecordedCall {
  url: string;
  method: string;
  body: unknown;
  auth: string | null;
}

describe('Makefast Console E2E & Differential Integration Tests', () => {
  let state: ConsoleExtendedSnapshot;
  let calls: RecordedCall[];
  let endpointOverrides: Record<string, { status: number; body: unknown } | undefined>;

  beforeEach(() => {
    state = makeBaselineSnapshot();
    calls = [];
    endpointOverrides = {};
    MockEventSource.instances = [];

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource);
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

        const override = endpointOverrides[`${method} ${url}`];
        if (override) {
          return new Response(JSON.stringify(override.body), {
            status: override.status,
            headers: { 'Content-Type': 'application/json' },
          });
        }

        if (url === '/api/extended-snapshot' && method === 'GET') {
          return new Response(JSON.stringify(state), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }

        if (url === '/api/snapshot' && method === 'GET') {
          return new Response(JSON.stringify(state.snapshot), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }

        if (url === '/api/actions/ack-alarm' && method === 'POST') {
          const req = parsedBody as { alarm_id: string; actor: string };
          const alarm = state.active_alarms.find((a) => a.alarm_id === req.alarm_id);
          if (!alarm) {
            return new Response(JSON.stringify({ error: 'alarm not found' }), {
              status: 404,
            });
          }
          alarm.state = 'acknowledged';
          alarm.acknowledged_by = req.actor;
          alarm.acknowledged_at_utc = '2026-12-04T12:08:00Z';
          return new Response(JSON.stringify({ acknowledged: true, alarm }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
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

        if (url === '/api/actions/approve-pr' && method === 'POST') {
          const req = parsedBody as {
            repo: string;
            pr_number: number;
            commit_sha: string;
            actor: string;
            approved: boolean;
          };
          state.changelog = [
            {
              entry_id: `chg-pr-${req.pr_number}-${req.approved ? 'ok' : 'no'}`,
              created_at_utc: '2026-12-04T12:10:00Z',
              repo: req.repo,
              pr_number: req.pr_number,
              commit_sha: req.commit_sha,
              what_changed: req.approved
                ? `Approved PR #${req.pr_number}`
                : `Rejected PR #${req.pr_number}`,
              why_changed: 'Console operator decision',
              checks_ran: ['console-approval'],
              ai_council_passed: req.approved,
              approved_by: req.actor,
              approval_source: 'console',
              gate_action: req.approved ? 'auto_merge_allowed' : 'blocked_failed_checks',
              receipt_id: null,
              payload_sha256: 'aa'.repeat(32),
              key_id: '11223344',
              signature_hex: 'bb'.repeat(64),
            },
            ...state.changelog,
          ];
          return new Response(
            JSON.stringify({
              recorded: true,
              ...req,
              detail: { total_recorded_approvals: 1 },
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }

        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('navigates all 6 tabs and updates PromQL query builder differentially across templates and windows', async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('checkout-platform')).toBeInTheDocument();
    });
    expect(screen.getByTestId('console-status')).toHaveTextContent(
      'Live snapshot synced (checkout-platform)'
    );
    expect(screen.getByText('MODE: ASK')).toBeInTheDocument();
    expect(screen.getByText('CLOUD: AWS')).toBeInTheDocument();
    expect(screen.getByText('job-201')).toBeInTheDocument();

    // Alarms & On-Call tab shows firing alarm AND reproduced incident
    fireEvent.click(screen.getByRole('tab', { name: 'Alarms & On-Call' }));
    expect(screen.getByText('alm-slo-201')).toBeInTheDocument();
    expect(screen.getByText('inc-303')).toBeInTheDocument();
    expect(screen.getByText('FixProven')).toBeInTheDocument();

    // Proof Runs & Replays tab differentially displays green pass vs blocked regression
    fireEvent.click(screen.getByRole('tab', { name: 'Proof Runs & Replays' }));
    expect(screen.getByText('run-901')).toBeInTheDocument();
    expect(screen.getByText('run-902')).toBeInTheDocument();
    expect(screen.getByText('PASS')).toBeInTheDocument();
    expect(screen.getByText('REGRESSION')).toBeInTheDocument();
    expect(screen.getByText('0 px')).toBeInTheDocument();
    expect(screen.getByText('412 px')).toBeInTheDocument();

    // Approvals & Change Log tab displays both COUNCIL PASS and COUNCIL BLOCK badges
    fireEvent.click(screen.getByRole('tab', { name: 'Approvals & Change Log' }));
    expect(screen.getByText('COUNCIL PASS')).toBeInTheDocument();
    expect(screen.getByText('COUNCIL BLOCK')).toBeInTheDocument();

    // Observability & Dashboards tab updates PromQL preview dynamically
    fireEvent.click(screen.getByRole('tab', { name: 'Observability & Dashboards' }));
    expect(screen.getByText('checkout-api Golden Signals')).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('PromQL Service'), {
      target: { value: 'billing-worker' },
    });
    fireEvent.change(screen.getByLabelText('SLI Signal'), {
      target: { value: 'p99_latency' },
    });
    fireEvent.change(screen.getByLabelText('Rollup Window'), {
      target: { value: '1h' },
    });
    expect(screen.getByTestId('promql-preview')).toHaveTextContent(
      'histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket{service="billing-worker"}[1h])))'
    );
  });

  it('drives complete alarm lifecycle: firing -> audible toggle -> acknowledged -> banner cleared -> resolved empty state', async () => {
    render(<App />);

    // Initial state: firing banner visible
    const banner = await screen.findByRole('alert');
    expect(banner).toHaveTextContent('[ALARM FIRING] checkout-api (alm-slo-201)');

    // Toggle audible alert from banner and verify Alarms tab reflects pressed state
    fireEvent.click(within(banner).getByRole('button', { name: 'Audible Alert: OFF' }));
    expect(
      within(banner).getByRole('button', { name: 'Audible Alert: ON' })
    ).toHaveAttribute('aria-pressed', 'true');

    fireEvent.click(screen.getByRole('tab', { name: 'Alarms & On-Call' }));
    expect(
      screen.getByRole('button', { name: 'WebAudio Alert Enabled' })
    ).toHaveAttribute('aria-pressed', 'true');

    // Configure operator + bearer token and acknowledge from banner
    fireEvent.change(screen.getByLabelText('Bearer token'), {
      target: { value: 'sre-jwt-999' },
    });
    fireEvent.change(screen.getByLabelText('Operator handle'), {
      target: { value: '@oncall-lead' },
    });
    fireEvent.click(within(banner).getByRole('button', { name: 'Acknowledge' }));

    // Banner disappears and Alarms table transitions to ACKNOWLEDGED with actor handle
    await waitFor(() => {
      expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    });
    expect(screen.getByText('ACKNOWLEDGED')).toBeInTheDocument();
    expect(screen.getByText('Acked by @oncall-lead')).toBeInTheDocument();

    const ackCall = calls.find((c) => c.url === '/api/actions/ack-alarm');
    expect(ackCall?.auth).toBe('Bearer sre-jwt-999');
    expect(ackCall?.body).toEqual({
      alarm_id: 'alm-slo-201',
      actor: '@oncall-lead',
    });

    // Simulate backend resolution delivered via SSE live event -> Alarms table shows empty state
    state.active_alarms = [];
    await act(async () => {
      MockEventSource.instances
        .at(-1)
        ?.emit('makefast', '{"type":"alarm.resolved"}');
    });
    await waitFor(() => {
      expect(screen.getByText('No active SLO alarms.')).toBeInTheDocument();
    });
  });

  it('reconciles CoW fork creation via live sync and sequential fork teardown in UI state', async () => {
    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('checkout-platform')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('tab', { name: 'System Forks' }));
    expect(screen.getByText('fork-pr-201')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Destroy Fork' })).toHaveLength(1);

    // Backend creates a second fork; live SSE notification triggers UI reconciliation
    state.snapshot.active_forks = [
      ...state.snapshot.active_forks,
      makeFork('fork-pr-209', 15433, false),
    ];
    await act(async () => {
      MockEventSource.instances
        .at(-1)
        ?.emit('makefast', '{"type":"fork.created"}');
    });

    await waitFor(() => {
      expect(screen.getByText('fork-pr-209')).toBeInTheDocument();
    });
    expect(screen.getByText('Network Sealed')).toBeInTheDocument();
    expect(screen.getByText('Unsealed')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Destroy Fork' })).toHaveLength(2);

    // Destroy the first fork (2-click confirmation) -> only the second remains
    const rows = screen.getAllByRole('row');
    const firstForkRow = rows.find((r) => r.textContent?.includes('fork-pr-201'))!;
    fireEvent.click(within(firstForkRow).getByRole('button', { name: 'Destroy Fork' }));
    fireEvent.click(within(firstForkRow).getByRole('button', { name: 'Confirm Destroy' }));

    await waitFor(() => {
      expect(screen.queryByText('fork-pr-201')).not.toBeInTheDocument();
    });
    expect(screen.getByText('fork-pr-209')).toBeInTheDocument();

    // Destroy the remaining fork (2-click confirmation) -> empty state rendered
    fireEvent.click(screen.getByRole('button', { name: 'Destroy Fork' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm Destroy' }));
    await waitFor(() => {
      expect(screen.getByText('No active CoW system forks.')).toBeInTheDocument();
    });
    expect(
      calls.filter((c) => c.url === '/api/actions/destroy-fork').map((c) => c.body)
    ).toEqual([{ fork_id: 'fork-pr-201' }, { fork_id: 'fork-pr-209' }]);
  });

  it('handles both PR approval and rejection workflows and reconciles changelog entries', async () => {
    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('checkout-platform')).toBeInTheDocument();
    });

    fireEvent.change(screen.getByLabelText('Bearer token'), {
      target: { value: 'approver-tok' },
    });
    fireEvent.change(screen.getByLabelText('Operator handle'), {
      target: { value: '@principal-reviewer' },
    });

    fireEvent.click(screen.getByRole('tab', { name: 'Approvals & Change Log' }));
    fireEvent.change(screen.getByLabelText('Repository'), {
      target: { value: 'acme/payments' },
    });
    fireEvent.change(screen.getByLabelText('PR Number'), {
      target: { value: '305' },
    });
    fireEvent.change(screen.getByLabelText('Commit SHA'), {
      target: { value: 'facefeed305' },
    });

    // Approve PR #305
    fireEvent.click(screen.getByRole('button', { name: 'Approve PR' }));
    await waitFor(() => {
      expect(screen.getByText('Approved PR #305')).toBeInTheDocument();
    });

    // Reject PR #306
    fireEvent.change(screen.getByLabelText('PR Number'), {
      target: { value: '306' },
    });
    fireEvent.change(screen.getByLabelText('Commit SHA'), {
      target: { value: 'bad0000306' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Reject PR' }));
    await waitFor(() => {
      expect(screen.getByText('Rejected PR #306')).toBeInTheDocument();
    });

    const prCalls = calls.filter((c) => c.url === '/api/actions/approve-pr');
    expect(prCalls).toHaveLength(2);
    expect(prCalls[0]).toMatchObject({
      auth: 'Bearer approver-tok',
      body: {
        repo: 'acme/payments',
        pr_number: 305,
        commit_sha: 'facefeed305',
        actor: '@principal-reviewer',
        approved: true,
      },
    });
    expect(prCalls[1]).toMatchObject({
      auth: 'Bearer approver-tok',
      body: {
        repo: 'acme/payments',
        pr_number: 306,
        commit_sha: 'bad0000306',
        actor: '@principal-reviewer',
        approved: false,
      },
    });
  });

  it('remains resilient on HTTP 401 and 500 backend errors without crashing and recovers on retry', async () => {
    // 1. Initial sync returns 401 Unauthorized -> UI stays mounted and surfaces error in status banner
    endpointOverrides['GET /api/extended-snapshot'] = {
      status: 401,
      body: { error: 'missing or invalid bearer token' },
    };
    render(<App />);

    await waitFor(() => {
      expect(screen.getByTestId('console-status')).toHaveTextContent(
        'Snapshot sync error: missing or invalid bearer token'
      );
    });
    // Fallback brand remains rendered and tabs remain interactive
    expect(screen.getByText('Makefast Console')).toBeInTheDocument();

    // 2. Restore snapshot endpoint to 200 and click Refresh Now -> recovers cleanly
    delete endpointOverrides['GET /api/extended-snapshot'];
    fireEvent.click(screen.getByRole('button', { name: 'Refresh Now' }));
    await waitFor(() => {
      expect(screen.getByText('checkout-platform')).toBeInTheDocument();
    });

    // 3. Ack alarm returns 401 -> firing banner remains visible and error is surfaced
    endpointOverrides['POST /api/actions/ack-alarm'] = {
      status: 401,
      body: { error: 'unauthorized operator token' },
    };
    const banner = screen.getByRole('alert');
    fireEvent.click(within(banner).getByRole('button', { name: 'Acknowledge' }));
    await waitFor(() => {
      expect(screen.getByTestId('console-status')).toHaveTextContent(
        'Acknowledge error: unauthorized operator token'
      );
    });
    expect(screen.getByRole('alert')).toBeInTheDocument();

    // 4. Destroy fork returns 500 -> fork stays in table and error is surfaced
    endpointOverrides['POST /api/actions/destroy-fork'] = {
      status: 500,
      body: { error: 'apfs volume busy' },
    };
    fireEvent.click(screen.getByRole('tab', { name: 'System Forks' }));
    fireEvent.click(screen.getByRole('button', { name: 'Destroy Fork' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm Destroy' }));
    await waitFor(() => {
      expect(screen.getByTestId('console-status')).toHaveTextContent(
        'Destroy fork error: apfs volume busy'
      );
    });
    expect(screen.getByText('fork-pr-201')).toBeInTheDocument();

    // 5. Approve PR returns 500 -> status banner reports error cleanly
    endpointOverrides['POST /api/actions/approve-pr'] = {
      status: 500,
      body: { error: 'database write locked' },
    };
    fireEvent.click(screen.getByRole('tab', { name: 'Approvals & Change Log' }));
    fireEvent.change(screen.getByLabelText('Repository'), {
      target: { value: 'acme/checkout' },
    });
    fireEvent.change(screen.getByLabelText('PR Number'), {
      target: { value: '201' },
    });
    fireEvent.change(screen.getByLabelText('Commit SHA'), {
      target: { value: 'abcdef123456' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Approve PR' }));
    await waitFor(() => {
      expect(screen.getByTestId('console-status')).toHaveTextContent(
        'PR approval error: database write locked'
      );
    });

    // 6. Push VAPID endpoint returns 500 -> status banner reports error cleanly
    endpointOverrides['GET /api/push/vapid-public-key'] = {
      status: 500,
      body: { error: 'vapid key store unavailable' },
    };
    fireEvent.click(screen.getByRole('button', { name: 'Enable Push Alerts' }));
    await waitFor(() => {
      expect(screen.getByTestId('console-status')).toHaveTextContent(
        'Web Push subscribe error: vapid key store unavailable'
      );
    });
  });

  it('falls back to /api/snapshot when /api/extended-snapshot returns 404 (legacy control plane differential)', async () => {
    endpointOverrides['GET /api/extended-snapshot'] = {
      status: 404,
      body: { error: 'not found' },
    };
    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('checkout-platform')).toBeInTheDocument();
    });
    expect(calls.some((c) => c.url === '/api/extended-snapshot')).toBe(true);
    expect(calls.some((c) => c.url === '/api/snapshot')).toBe(true);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});
