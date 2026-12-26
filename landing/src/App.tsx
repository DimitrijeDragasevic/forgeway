import { useEffect, useState } from 'react';
import { AiMcpAgentDemo } from './components/AiMcpAgentDemo';
import { CopyButton } from './components/CopyButton';
import { ForkRaceSimulator } from './components/ForkRaceSimulator';
import { PrGateWaterfallDemo } from './components/PrGateWaterfallDemo';
import { SubsetScrubberDemo } from './components/SubsetScrubberDemo';
import { HONEST_LIMITS, QUICKSTART_TABS, VERIFIED_BENCHMARKS } from './data/forgewayData';

type DemoTabId = 'pr-gate' | 'fork-race' | 'subset-pii' | 'ai-mcp';

const DEMO_TABS: Array<{ id: DemoTabId; num: string; label: string; badge: string }> = [
  { id: 'pr-gate', num: '01', label: 'PR Gate & Trace Waterfall', badge: 'N+1 · DDL Lock · Ed25519' },
  { id: 'fork-race', num: '02', label: '33 ms CoW Fork Race & ROI', badge: '1,832× Faster' },
  { id: 'subset-pii', num: '03', label: '1% FK Subsetter & PII Scrubber', badge: 'AWS Aurora · 0 Orphans' },
  { id: 'ai-mcp', num: '04', label: 'AI Agent MCP Self-Fix Loop', badge: '12 Oracle Tools (+13 Ops)' },
];

const HERO_INSTALL_CMD = 'forgeway init && forgeway compare';
const GITHUB_URL = 'https://github.com/DimitrijeDragasevic/forgeway';
const DOCS_URL = `${GITHUB_URL}/tree/main/docs`;
const RELEASES_URL = `${GITHUB_URL}/releases`;
const LICENSE_URL = `${GITHUB_URL}/blob/main/LICENSE`;

export function App() {
  const [theme, setTheme] = useState<'dark' | 'light'>('dark');
  const [activeDemo, setActiveDemo] = useState<DemoTabId>('pr-gate');
  const [activeQuickstart, setActiveQuickstart] = useState<string>('cli');

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', theme);
  }, [theme]);

  const quickstartTab =
    QUICKSTART_TABS.find((t) => t.id === activeQuickstart) ?? QUICKSTART_TABS[0];

  return (
    <div className="landing-root">
      {/* Sticky Precision Header */}
      <header className="site-nav">
        <div className="container nav-inner">
          <a href="#top" className="brand-link" aria-label="Forgeway Home">
            <img src="/icon.svg" alt="" className="brand-mark" width={30} height={30} />
            <span>Forgeway</span>
            <span className="brand-tag mono">v1.0 · Apache-2.0</span>
          </a>

          <nav className="nav-links" aria-label="Primary navigation">
            <a href="#demos">Live Demos</a>
            <a href="#architecture">How It Works</a>
            <a href="#benchmarks">Benchmarks</a>
            <a href="#quickstart">Quick Start</a>
          </nav>

          <div className="nav-actions">
            <button
              type="button"
              className="btn btn-ghost"
              onClick={() => setTheme((t) => (t === 'dark' ? 'light' : 'dark'))}
              aria-label={`Switch to ${theme === 'dark' ? 'light' : 'dark'} theme`}
            >
              {theme === 'dark' ? '☀ Light' : '☾ Dark'}
            </button>
            <a href="#demos" className="btn btn-secondary btn-sm">
              Try Demos
            </a>
            <a
              href={GITHUB_URL}
              target="_blank"
              rel="noreferrer"
              className="btn btn-ghost btn-sm"
            >
              GitHub ↗
            </a>
            <a href="#quickstart" className="btn btn-primary btn-sm">
              Get Started
            </a>
          </div>
        </div>
      </header>

      <main id="top">
        {/* Hero Section: 5-Second Rule + Above-the-Fold Product Proof */}
        <section className="hero">
          <div className="container hero-grid">
            <div>
              <div className="eyebrow">
                <span className="eyebrow-dot" aria-hidden="true" />
                <span>Single Rust Binary · macOS APFS &amp; Linux Btrfs/ZFS/XFS · Offline Ready</span>
              </div>

              <h1 className="hero-title">
                Git branches for your <span className="hero-title-accent">running app and database.</span>
              </h1>

              <p className="hero-sub">
                Test every pull request—and every AI-written edit—on a <strong>real, private, air-gapped copy</strong>{' '}
                of your app and PostgreSQL database in <strong>33 ms</strong>. Catch N+1 SQL queries, DDL table locks,
                CPU spikes, and flaky UI diffs before you merge.
              </p>

              <div className="hero-cta-row">
                <a href="#demos" className="btn btn-primary">
                  Try 4 Interactive Demos →
                </a>
                <a href="#quickstart" className="btn btn-secondary">
                  5-Min Quick Start
                </a>
                <a href="#benchmarks" className="btn btn-ghost">
                  Read Real Benchmarks
                </a>
              </div>

              <div className="install-bar">
                <div className="install-cmd mono">
                  <span className="install-prompt">$</span>
                  <span>{HERO_INSTALL_CMD}</span>
                </div>
                <CopyButton text={HERO_INSTALL_CMD} label="Copy" />
              </div>

              <div className="hero-trust-strip">
                <span className="hero-trust-item">
                  <span className="hero-trust-check">✓</span> Zero mocked databases
                </span>
                <span className="hero-trust-item">
                  <span className="hero-trust-check">✓</span> PII scrubbed + zero internet egress
                </span>
                <span className="hero-trust-item">
                  <span className="hero-trust-check">✓</span> 12-tool Verification Oracle &amp; Native MCP App UI for Antigravity, Claude &amp; Codex
                </span>
              </div>
            </div>

            {/* Above-the-Fold Real PR Proof Artifact */}
            <div className="hero-proof-card" aria-label="Example Forgeway Pull Request Proof Report">
              <div className="hero-proof-header">
                <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
                  <div className="window-dots" aria-hidden="true">
                    <span className="window-dot" />
                    <span className="window-dot" />
                    <span className="window-dot" />
                  </div>
                  <span className="mono" style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                    forgeway prove · PR #418
                  </span>
                </div>
                <span className="pill pill-fail">BLOCKED · Regression</span>
              </div>

              <div className="hero-proof-body">
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}>
                  <div>
                    <div style={{ fontWeight: 700, fontSize: 15 }}>feat/checkout-loyalty-badges</div>
                    <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                      Dual-fork A/B: main vs 9c4e18b · 10 GB Postgres cloned in 33 ms
                    </div>
                  </div>
                  <span className="pill pill-violet mono">Ed25519 Signed</span>
                </div>

                <div className="hero-metric-row">
                  <div className="metric-box">
                    <div className="metric-label">p99 Latency</div>
                    <div className="metric-value mono" style={{ color: 'var(--rose)' }}>
                      193.8 ms
                    </div>
                    <div className="metric-sub mono">was 28.0 ms (+592%)</div>
                  </div>
                  <div className="metric-box">
                    <div className="metric-label">SQL / Req</div>
                    <div className="metric-value mono" style={{ color: 'var(--rose)' }}>
                      48
                    </div>
                    <div className="metric-sub mono">+42 N+1 loop queries</div>
                  </div>
                  <div className="metric-box">
                    <div className="metric-label">Copy Footprint</div>
                    <div className="metric-value mono" style={{ color: 'var(--emerald)' }}>
                      0.4 MB
                    </div>
                    <div className="metric-sub mono">vs 1.2 GB backup</div>
                  </div>
                </div>

                <div className="hero-diff-box mono">
                  <div className="diff-line">
                    <span style={{ color: 'var(--rose)' }}>✗ POST /api/checkout</span>
                    <span style={{ color: 'var(--rose)' }}>SELECT loyalty_tiers (×42)</span>
                  </div>
                  <div className="diff-line">
                    <span style={{ color: 'var(--gold)' }}>▲ V8 Hot Function</span>
                    <span style={{ color: 'var(--gold)' }}>hydrateLineItems 4.1% → 38.4%</span>
                  </div>
                  <div className="diff-line">
                    <span style={{ color: 'var(--emerald)' }}>✓ Egress &amp; PII Seal</span>
                    <span style={{ color: 'var(--emerald)' }}>0 live emails · Stripe fixtures</span>
                  </div>
                  <div className="diff-line">
                    <span style={{ color: 'var(--emerald)' }}>✓ Browser Screenshots</span>
                    <span style={{ color: 'var(--emerald)' }}>100/100 match (0px flake)</span>
                  </div>
                </div>

                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}>
                  <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                    rcpt_pr418_9c4e18b · verifiable offline
                  </span>
                  <a
                    href="#demos"
                    className="btn btn-ghost btn-sm"
                    onClick={() => setActiveDemo('pr-gate')}
                  >
                    Inspect Full Waterfall ↓
                  </a>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* Verified Proof Ribbon */}
        <section className="stats-ribbon" aria-label="Verified benchmark highlights">
          <div className="container stats-grid">
            <div className="stat-card">
              <div className="stat-big mono">33 ms</div>
              <div className="stat-title">Copy a 10 GB Postgres DB</div>
              <div className="stat-caption">1,832× faster than pg_dump | pg_restore (60.7 s)</div>
            </div>
            <div className="stat-card">
              <div className="stat-big mono" style={{ color: 'var(--cyan)' }}>
                0.4 MB
              </div>
              <div className="stat-title">Extra disk per live app + DB fork</div>
              <div className="stat-caption">3,000× less disk than 1.2 GB restore · 214 ms resume</div>
            </div>
            <div className="stat-card">
              <div className="stat-big mono" style={{ color: 'var(--gold)' }}>
                100/100
              </div>
              <div className="stat-title">Identical headless Chrome diffs</div>
              <div className="stat-caption">Up from 7%–23% match rate in stock Chrome</div>
            </div>
            <div className="stat-card">
              <div className="stat-big mono" style={{ color: 'var(--violet)' }}>
                12 Tools
              </div>
              <div className="stat-title">Verification Oracle MCP (+13 ops)</div>
              <div className="stat-caption">Antigravity, Claude, Codex &amp; Cursor prove PRs before review</div>
            </div>
          </div>
        </section>

        {/* Interactive Demo Hub (4 Real-Capability Product Demos) */}
        <section id="demos" className="section">
          <div className="container">
            <div className="section-header">
              <div className="eyebrow">
                <span className="eyebrow-dot" aria-hidden="true" />
                <span>Zero-Install Interactive Demos</span>
              </div>
              <h2 className="section-title">Don&apos;t trust landing-page adjectives. Inspect the real workflow.</h2>
              <p className="section-lead">
                Explore four interactive simulations modeled directly on Forgeway&apos;s Rust engine, offline 3-tab
                Obsidian &amp; Gold console, verified Apple M4 Max benchmarks, and Verification Oracle MCP server.
              </p>
            </div>

            <div className="demo-switcher" role="tablist" aria-label="Interactive Forgeway demos">
              {DEMO_TABS.map((tab) => (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-selected={activeDemo === tab.id}
                  className="demo-tab-btn"
                  onClick={() => setActiveDemo(tab.id)}
                >
                  <span className="demo-tab-num mono">{tab.num}</span>
                  <span>{tab.label}</span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    · {tab.badge}
                  </span>
                </button>
              ))}
            </div>

            {activeDemo === 'pr-gate' && <PrGateWaterfallDemo />}
            {activeDemo === 'fork-race' && <ForkRaceSimulator />}
            {activeDemo === 'subset-pii' && <SubsetScrubberDemo />}
            {activeDemo === 'ai-mcp' && <AiMcpAgentDemo />}
          </div>
        </section>

        {/* Dual-Lane Architecture (The Engineering Insight That Converts Senior Devs) */}
        <section id="architecture" className="section">
          <div className="container">
            <div className="section-header">
              <div className="eyebrow">
                <span>Split-Plane Architecture</span>
              </div>
              <h2 className="section-title">Why Forgeway splits Behavior Checks from Speed Checks.</h2>
              <p className="section-lead">
                Our own benchmarks proved a hard truth: anything that forces 100% repeatability destroys throughput
                (serializing requests cuts it <strong>91%</strong>, syscall tracing cuts it <strong>63%</strong>, and
                HTTP proxy recording cuts it <strong>41%</strong>). So Forgeway runs two separate, clean lanes on
                identical CoW copies—never corrupting your latency numbers.
              </p>
            </div>

            <div className="dual-lane-grid">
              <div className="lane-card behavior">
                <span className="pill pill-info">Lane A · Behavior Proof</span>
                <h3 style={{ margin: '12px 0 6px', fontSize: 22 }}>&ldquo;Did anything break?&rdquo;</h3>
                <p style={{ margin: 0, color: 'var(--text-secondary)', fontSize: 14.5 }}>
                  Deterministic verification that eliminates flakiness without touching production.
                </p>
                <ul className="lane-list">
                  <li>
                    <span style={{ color: 'var(--cyan)' }}>▸</span>
                    <span>
                      <strong>Tri-Fork Differential Replay:</strong> Runs baseline twice and candidate once under a
                      frozen clock &amp; fixed PRNG so random noise cancels out automatically.
                    </span>
                  </li>
                  <li>
                    <span style={{ color: 'var(--cyan)' }}>▸</span>
                    <span>
                      <strong>PostgreSQL DDL Lock Linter:</strong> Replays migrations against live write traffic,
                      flags <span className="mono">ACCESS EXCLUSIVE</span> locks above your{' '}
                      <span className="mono">max_lock_ms</span> budget, and generates safe <span className="mono">pgroll</span>{' '}
                      / <span className="mono">gh-ost</span> plans.
                    </span>
                  </li>
                  <li>
                    <span style={{ color: 'var(--cyan)' }}>▸</span>
                    <span>
                      <strong>100/100 Pixel-Exact Browser Diffs:</strong> Stock headless Chrome with frozen time &amp;
                      randomness—exports clean Playwright <span className="mono">.spec.ts</span> tests.
                    </span>
                  </li>
                </ul>
              </div>

              <div className="lane-card speed">
                <span className="pill pill-warn">Lane B · Native Speed &amp; Sizing</span>
                <h3 style={{ margin: '12px 0 6px', fontSize: 22 }}>&ldquo;Did it get slower or heavier?&rdquo;</h3>
                <p style={{ margin: 0, color: 'var(--text-secondary)', fontSize: 14.5 }}>
                  Proxies and frozen clocks turn off. Old and new code race side by side at full native speed.
                </p>
                <ul className="lane-list">
                  <li>
                    <span style={{ color: 'var(--gold)' }}>▸</span>
                    <span>
                      <strong>W3C Traceparent + Embedded OTLP + PG Wire Proxy:</strong> Nested HTTP → SQL → CPU
                      waterfalls pinpoint the exact query or function behind every millisecond of regression.
                    </span>
                  </li>
                  <li>
                    <span style={{ color: 'var(--gold)' }}>▸</span>
                    <span>
                      <strong>Zero-Config Node/V8 CPU Profiler:</strong> Spots hot-function CPU jumps and peak RSS
                      memory spikes with zero code instrumentation.
                    </span>
                  </li>
                  <li>
                    <span style={{ color: 'var(--gold)' }}>▸</span>
                    <span>
                      <strong>Cloud Machine-Sizing Recommendations:</strong> Emulates{' '}
                      <span className="mono">aws-fargate-nano</span>, <span className="mono">aws-t4g-small</span>, or{' '}
                      <span className="mono">serverless-fn-512</span> to tell you the smallest safe instance tier.
                    </span>
                  </li>
                </ul>
              </div>
            </div>
          </div>
        </section>

        {/* Security, Cloud & Ecosystem Bento Grid */}
        <section className="section">
          <div className="container">
            <div className="section-header">
              <div className="eyebrow">
                <span>Fail-Closed by Default</span>
              </div>
              <h2 className="section-title">Built for skeptical security teams and large Postgres estates.</h2>
              <p className="section-lead">
                If a required token, sandbox, or real proof check is missing, Forgeway refuses to guess or rubber-stamp
                a merge.
              </p>
            </div>

            <div className="bento-grid">
              <div className="bento-card span-2">
                <span className="pill pill-ok">Air-Gapped Egress Seal + 9-Service AWS Emulator</span>
                <h3>Impossible to email a real customer or charge a live Stripe card.</h3>
                <p>
                  Every fork runs inside an isolated network namespace with internet access cut off. Recorded external
                  API responses replay from disk; unrecorded calls hard-fail with <span className="mono">HTTP 599</span>.
                  Built-in <span className="mono">forgeway platform aws-emulator</span> serves{' '}
                  <span className="mono">S3, SQS, DynamoDB, STS, KMS, SecretsManager, SSM, IAM, EventBridge</span> on
                  port <span className="mono">4566</span> completely offline.
                </p>
              </div>

              <div className="bento-card">
                <span className="pill pill-violet">Cryptographic Proof</span>
                <h3>Ed25519 DSSE Receipts</h3>
                <p>
                  Every passing check signs an uneditable proof receipt verifiable offline via{' '}
                  <span className="mono">forgeway platform receipt-verify</span>—no faked green checks on CI or AI PRs.
                </p>
              </div>

              <div className="bento-card">
                <span className="pill pill-info">AWS Aurora + OIDC</span>
                <h3>Least-Privilege Fast Clones</h3>
                <p>
                  One command (<span className="mono">forgeway platform up --cloud aws --aurora-only --aurora-cluster my-prod-aurora</span>) generates GitHub
                  OIDC OpenTofu IAM locked strictly to <span className="mono">forgeway-fork-*</span> clusters. Cannot
                  touch production.
                </p>
              </div>

              <div className="bento-card">
                <span className="pill pill-warn">OpenTofu &amp; Terraform</span>
                <h3>Secret-Redacted PR Plans</h3>
                <p>
                  <span className="mono">forgeway plan</span> strips secret values—and copies of those values—from
                  terminal output, JSON, and PR comments before posting infrastructure diffs.
                </p>
              </div>

              <div className="bento-card">
                <span className="pill pill-ok">Scale When Ready</span>
                <h3>Laptop Binary → Private VPC Fleet</h3>
                <p>
                  Start with the zero-config offline SQLite binary +{' '}
                  <span className="mono">forgeway ui --insecure-no-auth</span> (or the native MCP App plugin). Grow
                  into <span className="mono">forgeway platform serve</span> and outbound-TLS{' '}
                  <span className="mono">forgeway platform worker</span> nodes with zero inbound firewall ports.
                </p>
              </div>
            </div>
          </div>
        </section>

        {/* Verified Benchmarks + Honest Limits */}
        <section id="benchmarks" className="section">
          <div className="container">
            <div className="section-header">
              <div className="eyebrow">
                <span>Measured on Real Hardware · Zero Mocked Numbers</span>
              </div>
              <h2 className="section-title">Real benchmarks—and the honest limits we measured.</h2>
              <p className="section-lead">
                Every number below comes from repeatable runs on an <strong>Apple M4 Max</strong> running Linux in a
                4-CPU, 4 GB RAM Lima VM (raw logs and CSVs live in <span className="mono">measurements/</span>).
              </p>
            </div>

            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Workload</th>
                    <th>Old Way</th>
                    <th>With Forgeway</th>
                    <th>Verified Difference</th>
                  </tr>
                </thead>
                <tbody>
                  {VERIFIED_BENCHMARKS.map((row) => (
                    <tr key={row.task}>
                      <td style={{ fontWeight: 650 }}>{row.task}</td>
                      <td className="mono" style={{ color: 'var(--text-muted)' }}>
                        {row.oldWay}
                      </td>
                      <td className="mono" style={{ color: 'var(--emerald)', fontWeight: 700 }}>
                        {row.forgeway}
                      </td>
                      <td>
                        <span className={`pill ${row.highlight ? 'pill-ok' : 'pill-info'} mono`}>{row.delta}</span>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            <div style={{ marginTop: 28 }}>
              <h3 style={{ margin: '0 0 6px', fontSize: 18 }}>Honest Limits (What Still Has Trade-Offs)</h3>
              <p style={{ margin: 0, fontSize: 14, color: 'var(--text-secondary)' }}>
                We publish every trade-off we encountered in our 12-stage real-software test harness so you know
                exactly how Forgeway behaves before adopting it.
              </p>
              <div className="limits-grid">
                {HONEST_LIMITS.map((item) => (
                  <div key={item.title} className="limit-card">
                    <h4>{item.title}</h4>
                    <p>{item.detail}</p>
                  </div>
                ))}
              </div>
            </div>
          </div>
        </section>

        {/* Comparison Table: Mocks vs Staging vs Forgeway */}
        <section className="section">
          <div className="container">
            <div className="section-header">
              <div className="eyebrow">
                <span>End the False Choice</span>
              </div>
              <h2 className="section-title">Stop choosing between fast mocks and broken staging.</h2>
            </div>

            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Capability</th>
                    <th>Mocked Unit Tests</th>
                    <th>Shared Staging / pg_dump</th>
                    <th style={{ color: 'var(--emerald)' }}>Forgeway</th>
                  </tr>
                </thead>
                <tbody>
                  <tr>
                    <td style={{ fontWeight: 650 }}>Environment Setup (10 GB DB)</td>
                    <td className="mono">Instant (fake DB)</td>
                    <td className="mono" style={{ color: 'var(--rose)' }}>
                      60.7 s+ · multi-GB disk
                    </td>
                    <td className="mono" style={{ color: 'var(--emerald)', fontWeight: 700 }}>
                      33 ms · 0.4 MB delta
                    </td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 650 }}>Catches N+1 SQL &amp; DDL Table Locks</td>
                    <td style={{ color: 'var(--rose)' }}>No (mocks ignore locks)</td>
                    <td style={{ color: 'var(--gold)' }}>Sometimes (dirty shared state)</td>
                    <td style={{ color: 'var(--emerald)', fontWeight: 650 }}>
                      Yes — PG wire proxy + sql-lint + pgroll
                    </td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 650 }}>Browser Visual Regression Flakiness</td>
                    <td style={{ color: 'var(--rose)' }}>7%–23% exact match</td>
                    <td style={{ color: 'var(--rose)' }}>High (clock + data drift)</td>
                    <td style={{ color: 'var(--emerald)', fontWeight: 650 }}>100/100 pixel-identical match</td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 650 }}>Parallel Teammate &amp; AI Agent Runs</td>
                    <td>Isolated but unrealistic</td>
                    <td style={{ color: 'var(--rose)' }}>Teammates collide on shared DB</td>
                    <td style={{ color: 'var(--emerald)', fontWeight: 650 }}>
                      50+ isolated Firecracker copies / 4 GB
                    </td>
                  </tr>
                  <tr>
                    <td style={{ fontWeight: 650 }}>Customer Data &amp; Egress Safety</td>
                    <td>Synthetic fixtures only</td>
                    <td style={{ color: 'var(--rose)' }}>Real PII &amp; live webhooks risk</td>
                    <td style={{ color: 'var(--emerald)', fontWeight: 650 }}>
                      Auto PII masking + HTTP 599 egress seal
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
          </div>
        </section>

        {/* Frictionless Quick Start */}
        <section id="quickstart" className="section">
          <div className="container">
            <div className="section-header">
              <div className="eyebrow">
                <span>Time to First Proof &lt; 5 Minutes</span>
              </div>
              <h2 className="section-title">Run locally, gate GitHub PRs, or wire into Claude Code.</h2>
              <p className="section-lead">
                Zero cloud account required. Apache-2.0 open source. Keeps your Git repo and plain{' '}
                <span className="mono">forgeway.toml</span> in charge.
              </p>
            </div>

            <div className="demo-shell">
              <div className="demo-topbar">
                <div className="scenario-pills" role="tablist" aria-label="Quick start modes">
                  {QUICKSTART_TABS.map((tab) => (
                    <button
                      key={tab.id}
                      type="button"
                      role="tab"
                      aria-selected={activeQuickstart === tab.id}
                      className={`scenario-btn ${activeQuickstart === tab.id ? 'active' : ''}`}
                      onClick={() => setActiveQuickstart(tab.id)}
                    >
                      {tab.label}
                    </button>
                  ))}
                </div>
                <CopyButton text={quickstartTab.code} label="Copy snippet" className="btn btn-primary btn-sm" />
              </div>

              <div className="demo-body">
                <p style={{ margin: '0 0 12px', fontSize: 14, color: 'var(--text-secondary)' }}>
                  {quickstartTab.description}
                </p>
                <pre className="code-block" style={{ marginTop: 0, fontSize: 13 }}>
                  {quickstartTab.code}
                </pre>
              </div>
            </div>
          </div>
        </section>

        {/* Final Conversion Banner */}
        <section className="section">
          <div className="container">
            <div className="cta-banner">
              <span className="pill pill-ok">Apache-2.0 Open Source · Zero Lock-In</span>
              <h2>Ship faster without hoping staging held up.</h2>
              <p>
                Fork your real app and Postgres database in 33 ms, catch SQL and CPU regressions before merge, and give
                your human teammates—and AI coding agents—cryptographic proof on every pull request.
              </p>
              <div style={{ display: 'flex', justifyContent: 'center', gap: 12, flexWrap: 'wrap' }}>
                <a
                  href="#demos"
                  className="btn btn-primary"
                  onClick={() => setActiveDemo('pr-gate')}
                >
                  Explore Interactive Demos
                </a>
                <a
                  href="#quickstart"
                  className="btn btn-secondary"
                  onClick={() => setActiveQuickstart('mcp')}
                >
                  Connect Claude Code / Cursor MCP
                </a>
              </div>
              <div
                className="mono"
                style={{ marginTop: 18, fontSize: 12, color: 'var(--text-muted)' }}
              >
                Self-verified via 12-stage real-software VM harness (Postgres 17 · Headless Chrome · OpenTofu)
              </div>
            </div>
          </div>
        </section>
      </main>

      <footer className="site-footer">
        <div className="container footer-inner">
          <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
            <img src="/icon.svg" alt="" width={22} height={22} style={{ borderRadius: 6 }} />
            <strong style={{ color: 'var(--text-primary)' }}>Forgeway</strong>
            <span>· Apache-2.0 License · Built in Rust</span>
          </div>
          <div style={{ display: 'flex', gap: 18, flexWrap: 'wrap' }}>
            <a href="#demos">Live Demos</a>
            <a href="#architecture">Split-Plane Engine</a>
            <a href="#benchmarks">Real Benchmarks</a>
            <a href="#quickstart">Quick Start</a>
            <a href={GITHUB_URL} target="_blank" rel="noreferrer">
              GitHub
            </a>
            <a href={DOCS_URL} target="_blank" rel="noreferrer">
              Docs
            </a>
            <a href={RELEASES_URL} target="_blank" rel="noreferrer">
              Releases
            </a>
            <a href={LICENSE_URL} target="_blank" rel="noreferrer">
              Apache-2.0
            </a>
          </div>
        </div>
      </footer>
    </div>
  );
}
