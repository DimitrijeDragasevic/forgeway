export interface TraceSpan {
  id: string;
  parentId?: string;
  depth: number;
  service: string;
  operation: string;
  protocol: 'HTTP' | 'SQL' | 'CPU' | 'REDIS' | 'EGRESS' | 'BROWSER';
  startMs: number;
  durationMs: number;
  baselineMs: number;
  status: 'ok' | 'warn' | 'fail';
  detail: string;
  sqlOrSnippet?: string;
  meta: Array<{ label: string; value: string }>;
}

export interface HotFunction {
  fn: string;
  file: string;
  baselinePct: number;
  candidatePct: number;
  selfMs: number;
}

export interface PrScenario {
  id: 'n-plus-one' | 'ddl-lock' | 'ship-ready';
  prNumber: number;
  branch: string;
  title: string;
  commit: string;
  author: string;
  verdict: 'blocked_regression' | 'review_perf' | 'ship_ready';
  verdictLabel: string;
  summary: string;
  forkTimeMs: number;
  forkDiskMb: number;
  p50BaseMs: number;
  p50CandMs: number;
  p99BaseMs: number;
  p99CandMs: number;
  sqlCountBase: number;
  sqlCountCand: number;
  peakRssMb: number;
  rssDeltaMb: number;
  screenshotMatch: string;
  screenshotStatus: 'pass' | 'fail';
  lockDurationMs: number;
  lockBudgetMs: number;
  recommendedTarget: string;
  recommendedNote: string;
  failureReasons: string[];
  spans: TraceSpan[];
  hotFunctions: HotFunction[];
  receipt: {
    id: string;
    keyFingerprint: string;
    signature: string;
    payloadSha256: string;
    verifiedAt: string;
    evidence: string[];
  };
}

export const PR_SCENARIOS: PrScenario[] = [
  {
    id: 'n-plus-one',
    prNumber: 418,
    branch: 'feat/checkout-loyalty-badges',
    title: 'Show per-item loyalty tier badge on checkout summary',
    commit: '9c4e18b',
    author: 'maya-chen',
    verdict: 'blocked_regression',
    verdictLabel: 'BLOCKED · Regression',
    summary:
      'Detected N+1 SQL fan-out (+42 queries/req) and a +592% p99 latency spike on POST /api/checkout. Merge blocked before touching main.',
    forkTimeMs: 33,
    forkDiskMb: 0.4,
    p50BaseMs: 14.2,
    p50CandMs: 91.6,
    p99BaseMs: 28.0,
    p99CandMs: 193.8,
    sqlCountBase: 6,
    sqlCountCand: 48,
    peakRssMb: 186.4,
    rssDeltaMb: 21.8,
    screenshotMatch: '100/100 (0px diff)',
    screenshotStatus: 'pass',
    lockDurationMs: 0,
    lockBudgetMs: 250,
    recommendedTarget: 'aws-t4g-small (2 vCPU / 2 GB)',
    recommendedNote: 'Candidate exceeds aws-fargate-nano headroom (+592% tail latency). Fix N+1 before sizing down.',
    failureReasons: [
      'POST /api/checkout p99 regressed 28.0 ms → 193.8 ms (+592.1%, budget <= +15%)',
      'SQL queries per request jumped 6 → 48 (+42 added queries, max_added_queries_per_req = 2)',
      'Hot V8 function hydrateLineItems() rose from 4.1% → 38.4% self CPU',
    ],
    spans: [
      {
        id: 'sp-1',
        depth: 0,
        service: 'shop-api',
        operation: 'POST /api/checkout',
        protocol: 'HTTP',
        startMs: 0,
        durationMs: 193.8,
        baselineMs: 28.0,
        status: 'fail',
        detail: 'Root W3C traceparent span captured on native-speed candidate fork (proxies disabled).',
        sqlOrSnippet: 'traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01',
        meta: [
          { label: 'HTTP Status', value: '200 OK' },
          { label: 'p99 Delta', value: '+165.8 ms (+592%)' },
          { label: 'Fork Backend', value: 'APFS CoW · 33 ms' },
          { label: 'Egress Seal', value: 'Air-gapped (0 leaks)' },
        ],
      },
      {
        id: 'sp-2',
        parentId: 'sp-1',
        depth: 1,
        service: 'postgres-fork',
        operation: 'SELECT cart_items WHERE cart_id = $1',
        protocol: 'SQL',
        startMs: 4.2,
        durationMs: 5.4,
        baselineMs: 5.1,
        status: 'ok',
        detail: 'Baseline cart fetch via embedded PG wire proxy — indexed scan, zero regression.',
        sqlOrSnippet: 'SELECT id, sku_id, qty, unit_cents FROM cart_items WHERE cart_id = $1;',
        meta: [
          { label: 'Rows', value: '42' },
          { label: 'Plan', value: 'Index Scan on idx_cart_items_cart_id' },
          { label: 'Lock Mode', value: 'AccessShareLock' },
        ],
      },
      {
        id: 'sp-3',
        parentId: 'sp-1',
        depth: 1,
        service: 'postgres-fork',
        operation: 'SELECT loyalty_tiers WHERE sku_id = $1 (×42 N+1 loop)',
        protocol: 'SQL',
        startMs: 11.4,
        durationMs: 148.6,
        baselineMs: 0,
        status: 'fail',
        detail: '42 sequential queries triggered inside hydrateLineItems() instead of a single WHERE sku_id = ANY($1) batch query.',
        sqlOrSnippet:
          '-- Fired 42 times sequentially in PR #418\nSELECT tier, badge_label, multiplier FROM loyalty_tiers WHERE sku_id = $1;\n-- Suggested fix:\nSELECT sku_id, tier, badge_label FROM loyalty_tiers WHERE sku_id = ANY($1::uuid[]);',
        meta: [
          { label: 'Executions', value: '42× per request' },
          { label: 'Total DB Time', value: '148.6 ms (76.6% of request)' },
          { label: 'Rule Violated', value: 'max_added_queries_per_req = 2' },
        ],
      },
      {
        id: 'sp-4',
        parentId: 'sp-1',
        depth: 1,
        service: 'node-v8-probe',
        operation: 'hydrateLineItems (src/checkout/loyalty.ts:84)',
        protocol: 'CPU',
        startMs: 160.8,
        durationMs: 24.4,
        baselineMs: 3.1,
        status: 'warn',
        detail: 'Zero-config V8 CPU profiler caught repeated schema normalization & JSON re-parsing inside the item loop.',
        sqlOrSnippet: 'at hydrateLineItems (src/checkout/loyalty.ts:84:19)\n  at buildCheckoutSummary (src/checkout/service.ts:142:11)',
        meta: [
          { label: 'Self CPU', value: '38.4% (was 4.1%)' },
          { label: 'Heap Delta', value: '+21.8 MB peak RSS' },
        ],
      },
      {
        id: 'sp-5',
        parentId: 'sp-1',
        depth: 1,
        service: 'egress-seal',
        operation: 'POST https://api.stripe.com/v1/payment_intents (recorded)',
        protocol: 'EGRESS',
        startMs: 186.0,
        durationMs: 4.8,
        baselineMs: 4.7,
        status: 'ok',
        detail: 'Answered deterministically from local disk recording. Unrecorded external calls are hard-blocked with HTTP 599.',
        sqlOrSnippet: 'X-Forgeway-Egress: RECORDED_FIXTURE (0 external packets sent)',
        meta: [
          { label: 'Network Mode', value: 'Air-gapped netns' },
          { label: 'Live Cards Touched', value: '0' },
        ],
      },
    ],
    hotFunctions: [
      { fn: 'hydrateLineItems', file: 'src/checkout/loyalty.ts:84', baselinePct: 4.1, candidatePct: 38.4, selfMs: 24.4 },
      { fn: 'pgWireParseRow', file: 'node_modules/pg-protocol/parser.js', baselinePct: 6.2, candidatePct: 26.8, selfMs: 17.1 },
      { fn: 'serializeCheckoutDto', file: 'src/checkout/dto.ts:39', baselinePct: 9.8, candidatePct: 10.2, selfMs: 6.5 },
    ],
    receipt: {
      id: 'rcpt_pr418_9c4e18b',
      keyFingerprint: 'ed25519:7f3b92a1e4c0...8d12',
      signature: 'dsse:MEUCIQDr8k9W3pV...9aQx4mF2==',
      payloadSha256: 'e3b0c44298fc1c149afbf4c8996fb924',
      verifiedAt: 'Offline Ed25519 verification valid',
      evidence: ['dual_fork_ab_profile', 'pg_wire_sql_trace', 'v8_cpu_profile', 'browser_determinism_100'],
    },
  },
  {
    id: 'ddl-lock',
    prNumber: 421,
    branch: 'chore/add-orders-tax-jurisdiction',
    title: 'Add non-null tax_jurisdiction column to orders table',
    commit: '4a7b20f',
    author: 'devon-brooks',
    verdict: 'blocked_regression',
    verdictLabel: 'BLOCKED · Table Lock',
    summary:
      'Migration 20261218_add_tax_jurisdiction.sql held an ACCESS EXCLUSIVE lock on orders for 1,420 ms (budget: 250 ms). Safe pgroll plan generated.',
    forkTimeMs: 41,
    forkDiskMb: 0.6,
    p50BaseMs: 14.2,
    p50CandMs: 15.1,
    p99BaseMs: 28.0,
    p99CandMs: 31.4,
    sqlCountBase: 6,
    sqlCountCand: 6,
    peakRssMb: 164.8,
    rssDeltaMb: 0.2,
    screenshotMatch: '100/100 (0px diff)',
    screenshotStatus: 'pass',
    lockDurationMs: 1420,
    lockBudgetMs: 250,
    recommendedTarget: 'aws-fargate-nano (0.5 vCPU / 512 MB)',
    recommendedNote: 'Runtime footprint unchanged; fix blocking DDL lock before deploy.',
    failureReasons: [
      'SQL migration acquires ACCESS EXCLUSIVE lock on public.orders for 1,420 ms (exceeds max_lock_ms = 250)',
      'Concurrent checkout writes stalled for 1.42 s during fork replay stress check',
      'Auto-generated zero-downtime expand/contract plan available via forgeway platform migration-gov',
    ],
    spans: [
      {
        id: 'dl-1',
        depth: 0,
        service: 'fw-gate',
        operation: 'forgeway sql-lint + migration replay',
        protocol: 'SQL',
        startMs: 0,
        durationMs: 1468.0,
        baselineMs: 12.0,
        status: 'fail',
        detail: 'Executed migration against a real 1% FK-preserving Postgres fork while replaying live checkout traffic.',
        sqlOrSnippet:
          '-- Unsafe migration in PR #421:\nALTER TABLE orders ADD COLUMN tax_jurisdiction TEXT NOT NULL DEFAULT upper(region);\n-- Volatile expression triggers full table rewrite + ACCESS EXCLUSIVE lock!',
        meta: [
          { label: 'Lock Mode', value: 'ACCESS EXCLUSIVE' },
          { label: 'Observed Lock', value: '1,420 ms' },
          { label: 'Configured Budget', value: '250 ms' },
        ],
      },
      {
        id: 'dl-2',
        parentId: 'dl-1',
        depth: 1,
        service: 'shop-api',
        operation: 'POST /api/orders (blocked waiting on relation lock)',
        protocol: 'HTTP',
        startMs: 34.0,
        durationMs: 1392.0,
        baselineMs: 24.5,
        status: 'fail',
        detail: 'Live replayed write queued behind the table rewrite lock—would trigger 504 timeouts in production.',
        sqlOrSnippet: 'pg_locks: waiting for AccessExclusiveLock on relation "orders" (pid 4128)',
        meta: [
          { label: 'Blocked Writes', value: '19 concurrent requests' },
          { label: 'Peak Queue Wait', value: '1,392 ms' },
        ],
      },
      {
        id: 'dl-3',
        parentId: 'dl-1',
        depth: 1,
        service: 'fw-migration-gov',
        operation: 'Synthesize pgroll expand/contract migration',
        protocol: 'SQL',
        startMs: 1430.0,
        durationMs: 38.0,
        baselineMs: 0,
        status: 'ok',
        detail: 'Forgeway generated a safe 3-step nullable add + batched backfill + NOT VALID constraint migration (lock: 4 ms).',
        sqlOrSnippet:
          '-- Safe Forgeway migration-gov plan (4 ms lock):\n1. ALTER TABLE orders ADD COLUMN tax_jurisdiction TEXT;\n2. Backfill in 5,000-row batches\n3. ALTER TABLE orders ADD CONSTRAINT chk_tax CHECK (tax_jurisdiction IS NOT NULL) NOT VALID;\n4. ALTER TABLE orders VALIDATE CONSTRAINT chk_tax;',
        meta: [
          { label: 'Safe Lock Time', value: '4 ms (355× safer)' },
          { label: 'Engine', value: 'pgroll / PostgreSQL 17' },
        ],
      },
    ],
    hotFunctions: [
      { fn: 'ordersTableRewrite', file: 'postgres:20261218_add_tax.sql:3', baselinePct: 0, candidatePct: 91.2, selfMs: 1420.0 },
      { fn: 'insertOrderTx', file: 'src/orders/repo.ts:51', baselinePct: 11.4, candidatePct: 11.6, selfMs: 7.2 },
    ],
    receipt: {
      id: 'rcpt_pr421_4a7b20f',
      keyFingerprint: 'ed25519:7f3b92a1e4c0...8d12',
      signature: 'dsse:MEQCIH7pLm2xQ8...1vYn0kA==',
      payloadSha256: '9f86d081884c7d659a2feaa0c55ad015',
      verifiedAt: 'Offline Ed25519 verification valid',
      evidence: ['sql_lock_lint', 'live_fork_ddl_replay', 'pgroll_safe_plan'],
    },
  },
  {
    id: 'ship-ready',
    prNumber: 425,
    branch: 'perf/batch-loyalty-lookup-and-idx',
    title: 'Batch loyalty tier lookup with ANY($1) + composite index',
    commit: 'f21d09c',
    author: 'maya-chen',
    verdict: 'ship_ready',
    verdictLabel: 'SHIP READY · Verified',
    summary:
      'Checkout p99 improved 28.0 ms → 19.4 ms (-30.7%), SQL queries held at 4/req, zero table locks, and 100/100 pixel-identical browser screenshots.',
    forkTimeMs: 33,
    forkDiskMb: 0.4,
    p50BaseMs: 14.2,
    p50CandMs: 9.8,
    p99BaseMs: 28.0,
    p99CandMs: 19.4,
    sqlCountBase: 6,
    sqlCountCand: 4,
    peakRssMb: 158.2,
    rssDeltaMb: -6.4,
    screenshotMatch: '100/100 (0px diff)',
    screenshotStatus: 'pass',
    lockDurationMs: 3,
    lockBudgetMs: 250,
    recommendedTarget: 'aws-fargate-nano (0.5 vCPU / 512 MB)',
    recommendedNote: 'Safe to downsize from aws-t4g-small → aws-fargate-nano (-38% compute cost with 4.1× p99 headroom).',
    failureReasons: [],
    spans: [
      {
        id: 'sr-1',
        depth: 0,
        service: 'shop-api',
        operation: 'POST /api/checkout',
        protocol: 'HTTP',
        startMs: 0,
        durationMs: 19.4,
        baselineMs: 28.0,
        status: 'ok',
        detail: 'Measured across 5 native-speed rounds (4 concurrent workers) on identical APFS CoW forks.',
        sqlOrSnippet: 'verdict: ship_ready | p99: 19.4 ms (-30.7%) | rss: 158.2 MB (-6.4 MB)',
        meta: [
          { label: 'HTTP Status', value: '200 OK' },
          { label: 'p99 Delta', value: '-8.6 ms (-30.7%)' },
          { label: 'SQL Queries', value: '4 (-2 vs main)' },
        ],
      },
      {
        id: 'sr-2',
        parentId: 'sr-1',
        depth: 1,
        service: 'postgres-fork',
        operation: 'SELECT loyalty_tiers WHERE sku_id = ANY($1)',
        protocol: 'SQL',
        startMs: 3.1,
        durationMs: 2.8,
        baselineMs: 11.4,
        status: 'ok',
        detail: 'Single batched index-only scan replaced 42 per-item queries.',
        sqlOrSnippet: 'SELECT sku_id, tier, badge_label FROM loyalty_tiers WHERE sku_id = ANY($1::uuid[]);',
        meta: [
          { label: 'Executions', value: '1× per request' },
          { label: 'Plan', value: 'Index Only Scan on idx_loyalty_sku_tier' },
        ],
      },
      {
        id: 'sr-3',
        parentId: 'sr-1',
        depth: 1,
        service: 'node-v8-probe',
        operation: 'hydrateLineItems (Map lookup)',
        protocol: 'CPU',
        startMs: 6.4,
        durationMs: 2.1,
        baselineMs: 4.1,
        status: 'ok',
        detail: 'O(1) Map lookup cut self CPU share from 4.1% → 2.6%.',
        sqlOrSnippet: 'const tierMap = new Map(rows.map((r) => [r.sku_id, r]));',
        meta: [
          { label: 'Self CPU', value: '2.6% (-1.5%)' },
          { label: 'Peak RSS', value: '158.2 MB (-6.4 MB)' },
        ],
      },
      {
        id: 'sr-4',
        parentId: 'sr-1',
        depth: 1,
        service: 'chrome-determinism',
        operation: 'browser-prove /checkout (frozen clock + fixed PRNG)',
        protocol: 'BROWSER',
        startMs: 9.2,
        durationMs: 10.2,
        baselineMs: 10.4,
        status: 'ok',
        detail: 'Stock headless Chrome under Forgeway virtual clock produced 100/100 pixel-exact screenshots.',
        sqlOrSnippet: 'viewport: 1280x720 | pixel_diff: 0 | dom_match: 100% | console_errors: 0',
        meta: [
          { label: 'Match Rate', value: '100/100 runs' },
          { label: 'Pixel Diff', value: '0 px' },
        ],
      },
    ],
    hotFunctions: [
      { fn: 'serializeCheckoutDto', file: 'src/checkout/dto.ts:39', baselinePct: 9.8, candidatePct: 8.9, selfMs: 1.8 },
      { fn: 'hydrateLineItems', file: 'src/checkout/loyalty.ts:61', baselinePct: 4.1, candidatePct: 2.6, selfMs: 0.7 },
    ],
    receipt: {
      id: 'rcpt_pr425_f21d09c',
      keyFingerprint: 'ed25519:7f3b92a1e4c0...8d12',
      signature: 'dsse:MEUCIQCa4n0ZtR...7xKp9eQ==',
      payloadSha256: '4b227777d4dd1fc61c6f884f48641d02',
      verifiedAt: 'Offline Ed25519 verification valid',
      evidence: ['dual_fork_ab_profile', 'pg_wire_sql_trace', 'sql_lock_lint', 'browser_determinism_100'],
    },
  },
];

export interface StorageBackendSpec {
  id: 'apfs' | 'btrfs' | 'zfs' | 'xfs' | 'aurora';
  name: string;
  platform: string;
  baseCopyMsAt10Gb: number;
  extraDiskMb: number;
  writePenaltyNote: string;
  cliCommand: (dbGb: number) => string;
}

export const STORAGE_BACKENDS: StorageBackendSpec[] = [
  {
    id: 'btrfs',
    name: 'Btrfs Snapshot',
    platform: 'Linux (measured)',
    baseCopyMsAt10Gb: 33.1,
    extraDiskMb: 0.4,
    writePenaltyNote: 'Measured 33 ms at 10 GB (41 ms / 0.6 MB at 1 GB; 22–32% CoW write split cancels in A/B).',
    cliCommand: (dbGb) => `forgeway fork create pr-42 --backend btrfs # ${dbGb} GB shared blocks`,
  },
  {
    id: 'apfs',
    name: 'APFS Clonefile',
    platform: 'macOS Apple Silicon',
    baseCopyMsAt10Gb: 38,
    extraDiskMb: 0.4,
    writePenaltyNote: 'Native macOS clonefile(2) metadata clone; zero block copy until first write.',
    cliCommand: (dbGb) => `forgeway fork create pr-42 --backend apfs # ${dbGb} GB instant laptop clone`,
  },
  {
    id: 'zfs',
    name: 'ZFS Clone (8K/128K)',
    platform: 'Linux / BSD (measured)',
    baseCopyMsAt10Gb: 61,
    extraDiskMb: 0.8,
    writePenaltyNote: 'Measured 61–66 ms on 1 GB DB; supports instant nested PR branches.',
    cliCommand: (dbGb) => `forgeway fork create pr-42 --backend zfs # ${dbGb} GB ZFS snapshot clone`,
  },
  {
    id: 'xfs',
    name: 'XFS Reflink',
    platform: 'Linux (measured)',
    baseCopyMsAt10Gb: 83,
    extraDiskMb: 1.1,
    writePenaltyNote: 'Measured 83 ms on 1 GB DB using FICLONERANGE reflinks.',
    cliCommand: (dbGb) => `forgeway fork create pr-42 --backend xfs # ${dbGb} GB XFS reflink`,
  },
  {
    id: 'aurora',
    name: 'AWS Aurora Fast Clone',
    platform: 'AWS Cloud (OIDC IAM)',
    baseCopyMsAt10Gb: 2400,
    extraDiskMb: 0.5,
    writePenaltyNote: 'Native Aurora storage-layer CoW clone with Serverless v2 (0.5–2.0 ACU) & forgeway-fork-* guardrail.',
    cliCommand: () =>
      `forgeway fork aurora-clone --source-cluster prod-aurora --fork-id pr-42 --min-acu 0.5 --max-acu 2.0 --wait`,
  },
];

export interface SubsetTableRow {
  table: string;
  prodRows: number;
  subsetRows: number;
  rule: string;
  fkStatus: string;
  sizeBeforeGb: number;
  sizeAfterMb: number;
}

export const SUBSET_SCHEMA_TABLES: SubsetTableRow[] = [
  {
    table: 'plans',
    prodRows: 12,
    subsetRows: 12,
    rule: '100% lookup (<= 100 rows)',
    fkStatus: 'Root reference preserved',
    sizeBeforeGb: 0.001,
    sizeAfterMb: 0.1,
  },
  {
    table: 'organizations',
    prodRows: 140_000,
    subsetRows: 1_940,
    rule: '1% sample + upward FK walk',
    fkStatus: '0 orphans (FK -> plans)',
    sizeBeforeGb: 4.8,
    sizeAfterMb: 66.5,
  },
  {
    table: 'users',
    prodRows: 2_850_000,
    subsetRows: 31_420,
    rule: '1% sample + PII scrubbed',
    fkStatus: '0 orphans (FK -> organizations)',
    sizeBeforeGb: 22.4,
    sizeAfterMb: 246.0,
  },
  {
    table: 'orders',
    prodRows: 18_400_000,
    subsetRows: 184_000,
    rule: '1% deterministic hash sample',
    fkStatus: '0 orphans (FK -> users, orgs)',
    sizeBeforeGb: 54.6,
    sizeAfterMb: 546.0,
  },
  {
    table: 'order_items',
    prodRows: 42_100_000,
    subsetRows: 421_000,
    rule: 'Matched child rows + seq sync',
    fkStatus: '0 orphans (composite FK -> orders)',
    sizeBeforeGb: 38.2,
    sizeAfterMb: 382.0,
  },
];

export interface PiiSampleRecord {
  id: string;
  orgId: string;
  rawName: string;
  maskedName: string;
  rawEmail: string;
  maskedEmail: string;
  rawPhone: string;
  maskedPhone: string;
  rawApiKey: string;
  maskedApiKey: string;
}

export const PII_SAMPLE_RECORDS: PiiSampleRecord[] = [
  {
    id: 'usr_90218',
    orgId: 'org_4102',
    rawName: 'Sarah Chen',
    maskedName: 'Jordan Vance',
    rawEmail: 'sarah.chen@acmecorp.io',
    maskedEmail: 'user_90218@masked.forgeway.local',
    rawPhone: '+1-415-555-0192',
    maskedPhone: '+1-555-010-9021',
    rawApiKey: 'sk_live_51Nx92aK...8mQ2',
    maskedApiKey: 'sk_fake_00000000...9021',
  },
  {
    id: 'usr_90441',
    orgId: 'org_4102',
    rawName: 'Marcus Alverez',
    maskedName: 'Taylor Brooks',
    rawEmail: 'm.alverez@northwind.dev',
    maskedEmail: 'user_90441@masked.forgeway.local',
    rawPhone: '+1-212-555-0148',
    maskedPhone: '+1-555-010-9044',
    rawApiKey: 'sk_live_51Nx77zP...3wL9',
    maskedApiKey: 'sk_fake_00000000...9044',
  },
  {
    id: 'usr_91105',
    orgId: 'org_4188',
    rawName: 'Priya Nair',
    maskedName: 'Alex Mercer',
    rawEmail: 'priya@finledger.co',
    maskedEmail: 'user_91105@masked.forgeway.local',
    rawPhone: '+44-20-7946-0911',
    maskedPhone: '+1-555-010-9110',
    rawApiKey: 'sk_live_51Nx19rV...4tC1',
    maskedApiKey: 'sk_fake_00000000...9110',
  },
];

export interface AgentStep {
  step: number;
  actor: 'USER' | 'AGENT' | 'MCP' | 'FORGEWAY' | 'VERDICT';
  tool?: string;
  headline: string;
  output: string;
  status: 'info' | 'warn' | 'fail' | 'ok';
  durationMs: number;
}

export interface AgentTaskDemo {
  id: 'n-plus-one-fix' | 'safe-migration' | 'ui-checkout-refactor';
  label: string;
  editor: string;
  prompt: string;
  steps: AgentStep[];
}

export const AGENT_TASK_DEMOS: AgentTaskDemo[] = [
  {
    id: 'n-plus-one-fix',
    label: 'Fix Checkout Loyalty N+1',
    editor: 'Claude Code + Forgeway MCP',
    prompt: 'Add loyalty tier badges to POST /api/checkout and verify there are no latency or SQL regressions.',
    steps: [
      {
        step: 1,
        actor: 'MCP',
        tool: 'fork_create',
        headline: 'Spin up air-gapped CoW fork of shop-api + Postgres',
        output: '✓ Created fork "agent-pr-418" via APFS clone in 33 ms (0.4 MB disk, mask_pii=true, egress=SEALED)',
        status: 'info',
        durationMs: 33,
      },
      {
        step: 2,
        actor: 'AGENT',
        headline: 'Edits src/checkout/loyalty.ts on branch feat/checkout-loyalty-badges',
        output: 'Modified 2 files. Protected branch guard active (main/prod writes blocked by Seatbelt sandbox).',
        status: 'info',
        durationMs: 140,
      },
      {
        step: 3,
        actor: 'MCP',
        tool: 'compare_branch',
        headline: 'Dual-fork Split-Plane comparison (main vs branch)',
        output:
          '✗ BLOCKED_REGRESSION — POST /api/checkout p99: 28.0ms → 193.8ms (+592%)\n  SQL queries/req: 6 → 48 (+42 added queries, limit 2)\n  Hot span: SELECT loyalty_tiers WHERE sku_id = $1 (×42)',
        status: 'fail',
        durationMs: 840,
      },
      {
        step: 4,
        actor: 'MCP',
        tool: 'inspect_trace',
        headline: 'Agent inspects distributed trace waterfall & V8 hot function',
        output: 'Root cause located at src/checkout/loyalty.ts:84 (hydrateLineItems). Rewriting loop into single WHERE sku_id = ANY($1) batch query.',
        status: 'warn',
        durationMs: 42,
      },
      {
        step: 5,
        actor: 'MCP',
        tool: 'compare_branch',
        headline: 'Re-run dual-fork verification + 100/100 browser proof',
        output:
          '✓ SHIP_READY — POST /api/checkout p99: 28.0ms → 19.4ms (-30.7%)\n  SQL queries/req: 6 → 4 | Browser diff: 0px (100/100)\n  Signed Ed25519 receipt: rcpt_pr425_f21d09c (verified offline)',
        status: 'ok',
        durationMs: 790,
      },
    ],
  },
  {
    id: 'safe-migration',
    label: 'Zero-Downtime Postgres Migration',
    editor: 'Cursor + Forgeway MCP',
    prompt: 'Add a non-null tax_jurisdiction column to orders without locking production writes.',
    steps: [
      {
        step: 1,
        actor: 'MCP',
        tool: 'fork_create',
        headline: 'Fork 1% FK-preserving Postgres golden subset',
        output: '✓ Created fork "agent-ddl-421" from ./golden-1pct in 41 ms (0.6 MB delta, 0 orphan FKs)',
        status: 'info',
        durationMs: 41,
      },
      {
        step: 2,
        actor: 'MCP',
        tool: 'sql_prove',
        headline: 'Run sql-lint + live migration replay under write traffic',
        output:
          '✗ BLOCKED_REGRESSION — ACCESS EXCLUSIVE lock held 1,420 ms on public.orders (budget: 250 ms)\n  19 concurrent writes stalled behind volatile DEFAULT rewrite.',
        status: 'fail',
        durationMs: 1468,
      },
      {
        step: 3,
        actor: 'AGENT',
        headline: 'Rewrites migration into expand/contract with NOT VALID constraint',
        output: 'Updated migrations/20261218_add_tax_jurisdiction.sql using pgroll-compatible 3-step rollout.',
        status: 'warn',
        durationMs: 110,
      },
      {
        step: 4,
        actor: 'MCP',
        tool: 'sql_prove',
        headline: 'Re-verify lock duration & signed receipt',
        output:
          '✓ SHIP_READY — Peak lock duration: 4 ms (budget: 250 ms) | 0 stalled writes\n  Signed Ed25519 receipt: rcpt_ddl_9081b (verified offline)',
        status: 'ok',
        durationMs: 310,
      },
    ],
  },
  {
    id: 'ui-checkout-refactor',
    label: 'Zero-Flake Browser Visual Diff',
    editor: 'Codex + Forgeway MCP',
    prompt: 'Refactor the checkout summary sticky bar and prove there are zero visual or console regressions.',
    steps: [
      {
        step: 1,
        actor: 'MCP',
        tool: 'fork_create',
        headline: 'Resume live Next.js + Postgres app fork via CRIU',
        output: '✓ Resumed live app + DB copy in 214 ms (0.4 MB disk, user session kept signed in)',
        status: 'info',
        durationMs: 214,
      },
      {
        step: 2,
        actor: 'MCP',
        tool: 'browser_prove',
        headline: 'Capture deterministic headless Chrome screenshots (base vs candidate)',
        output:
          '✗ BLOCKED_REGRESSION — 142px layout shift detected on /checkout mobile sticky CTA (z-index overlap)\n  Determinism guarantee: frozen clock + fixed PRNG (0 flake across 100 runs)',
        status: 'fail',
        durationMs: 520,
      },
      {
        step: 3,
        actor: 'AGENT',
        headline: 'Fixes sticky bar z-index & bottom safe-area inset',
        output: 'Updated src/components/CheckoutBar.css and re-ran browser_prove.',
        status: 'warn',
        durationMs: 95,
      },
      {
        step: 4,
        actor: 'MCP',
        tool: 'browser_prove',
        headline: 'Confirm 100/100 pixel match & export Playwright spec',
        output:
          '✓ SHIP_READY — 100/100 identical screenshots (0px unexpected diff), 0 console errors\n  Exported deterministic spec: tests/generated/checkout-bar.spec.ts',
        status: 'ok',
        durationMs: 490,
      },
    ],
  },
];

export const VERIFIED_BENCHMARKS = [
  {
    task: 'Copy a 10 GB Postgres database',
    oldWay: '60.7 s (pg_dump | pg_restore)',
    forgeway: '33 ms (CoW disk snapshot)',
    delta: '1,832× faster',
    highlight: true,
  },
  {
    task: 'Copy live Next.js + Postgres app',
    oldWay: '10.1 s · 1.2 GB disk',
    forgeway: '214 ms · 0.4 MB disk',
    delta: '47× faster · 3,000× less disk',
    highlight: true,
  },
  {
    task: 'Start isolated Firecracker microVM',
    oldWay: '11.6 s fresh boot',
    forgeway: '192 ms · 4.3 MB RAM/copy',
    delta: '60× faster · 50+ copies/4 GB',
    highlight: false,
  },
  {
    task: 'Repeat a headless Chrome screenshot',
    oldWay: '7%–23% match (normal Chrome)',
    forgeway: '100% match (100/100 runs)',
    delta: 'Zero flaky visual diffs',
    highlight: true,
  },
  {
    task: 'Create isolated private network',
    oldWay: '25 ms fresh netns',
    forgeway: '0.01 ms pre-warmed pool',
    delta: '2,500× faster',
    highlight: false,
  },
  {
    task: 'Copy DB during live writes',
    oldWay: 'CREATE DATABASE TEMPLATE fails 5/5',
    forgeway: '0.6–2.0 s snapshot / ~320 ms Neon',
    delta: 'Zero lock failures',
    highlight: false,
  },
];

export const QUICKSTART_TABS = [
  {
    id: 'cli',
    label: 'Local CLI (5 min)',
    description: 'Single Rust binary. Works offline on macOS (APFS) and Linux (Btrfs / ZFS / XFS).',
    code: `# 1. Install a SHA-256 verified release binary (or build from source with Rust 1.88+)
curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh

# 2. Verify local OS, CoW filesystem, and sandbox readiness
forgeway doctor

# 3. Detect services, Postgres, Docker & OpenTofu → writes forgeway.toml
forgeway --root ./my-service init

# 4. Compare your branch vs main on isolated CoW copies
forgeway --root ./my-service compare

# 5. Open the embedded offline 3-tab dashboard (Changes · Sandboxes · Traces)
forgeway --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth`,
  },
  {
    id: 'github',
    label: 'GitHub Actions',
    description: 'Drop-in composite action. Blocks PRs on SQL regressions, table locks, or p99 spikes.',
    code: `name: Forgeway PR Proof Gate
on: [pull_request]

jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Forgeway Dual-Fork Proof & A/B Profile
        uses: DimitrijeDragasevic/forgeway@v1
        with:
          rounds: "5"
          warmup-rounds: "1"
          concurrency: "4"
          emulate-target: "aws-fargate-nano"
          # Emits verdict: ship_ready | review_perf | blocked_regression
          # Plus offline-verifiable Ed25519 DSSE receipt`,
  },
  {
    id: 'mcp',
    label: 'Antigravity / Claude / Codex MCP',
    description:
      '12 focused Verification Oracle tools + native MCP App UI by default (pass --platform-tools for all 25 ops tools).',
    code: `# Option 1 — Portable multi-host plugin (Antigravity, Claude App/Code, Codex):
ln -sfn "$(pwd)/plugin" ~/.gemini/config/plugins/forgeway

# Option 2 — Direct stdio MCP server config (Cursor, Claude Code, Codex):
{
  "mcpServers": {
    "forgeway": {
      "command": "/usr/local/bin/forgeway",
      "args": ["--root", "/path/to/your-repo", "mcp", "--ui-apps"]
    }
  }
}

# Default 12 Verification Oracle tools (zero API keys in Forgeway):
# fork_create · fork_list · fork_destroy · compare_branch · sql_prove · replay_traffic
# browser_prove · inspect_trace · verify_properties · verify_diff_mutations · receipt_verify · status_snapshot`,
  },
  {
    id: 'aurora',
    label: 'AWS Aurora & 1% Subset',
    description: 'One-command least-privilege OIDC IAM for Aurora clones, or pull an FK-valid 1% slice.',
    code: `# 1. Generate least-privilege AWS OIDC IAM OpenTofu module
forgeway platform up --cloud aws --aurora-only --aurora-cluster my-prod-aurora

# 2. Spin up a native Aurora CoW fast clone (forgeway-fork-* safety prefix)
forgeway fork aurora-clone \\
  --source-cluster my-prod-aurora \\
  --fork-id pr-42 --min-acu 0.5 --max-acu 2.0 --wait

# Or extract a 1% FK-preserving, PII-scrubbed local golden subset:
forgeway fork subset \\
  --source-url "postgresql://readonly@prod-ro.rds.amazonaws.com:5432/app" \\
  --target-dir ./golden-1pct --percent 1.0`,
  },
];

export const HONEST_LIMITS = [
  {
    title: 'CoW first-write overhead (22%–39%)',
    detail:
      'Writing to a snapshot disk is 22%–39% slower than a plain disk when shared blocks split on first write. Forgeway always runs main and your branch on identical CoW forks so the delta cancels out.',
  },
  {
    title: 'Recording traffic cuts throughput by ~41%',
    detail:
      'Our measurements proved HTTP proxy recording drops throughput 41%–42% and syscall tracing drops it 63%. That is why Forgeway splits Behavior checks (proxies on) from Speed checks (proxies off).',
  },
  {
    title: '16-user parallel replay ordering varies',
    detail:
      'Under 16 concurrent users, responses finish in non-deterministic order (0/100 byte-identical). For parallel tests, Forgeway asserts final database row states instead of brittle response ordering.',
  },
  {
    title: 'Open external DB sockets reset on live clone',
    detail:
      'When resuming a CRIU live app snapshot, open TCP sockets to external databases reset once and require a single automatic pool retry—handled transparently by Forgeway.',
  },
];
