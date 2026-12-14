import {
  formatBackend,
  formatBytes,
  formatDeltaPct,
  formatDurationMs,
  formatNumber,
  verdictDisplay,
  type BadgeTone,
} from './formatters';
import {
  extractPrNumberFromForkId,
  findMatchingForkForRun,
  findMatchingProfileForRun,
  findMatchingRunForProfile,
} from './navigation';
import type {
  ActiveAlarm,
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  ConsoleExtendedSnapshot,
  FeatureAggregateRow,
  FeatureComparisonProfile,
  FeaturePortfolioAggregate,
  ForkHandle,
  IncidentReport,
  ProofRunSummary,
  TrafficTierRecommendation,
} from './types';

/**
 * Developer-first 4-pillar test lineage shown inside every graph and matrix:
 * 1. PR   — Which pull request / branch / commit was tested
 * 2. ENV  — Against which environment (cloud/region, sandbox vCPU/RAM, sealed egress, emulator)
 * 3. FORK — Against which Copy-on-Write system fork(s) & control twins
 * 4. DB   — Against what database clone (Postgres :port, CoW delta, PII masking, RDS SKU, SQL count)
 */
export interface GraphLineageContext {
  pr: string;
  environment: string;
  fork: string;
  database: string;
  prNumber?: number | null;
  repo?: string | null;
  runId?: string | null;
  profileId?: string | null;
  forkId?: string | null;
}

export interface PrTestMatrixRow {
  key: string;
  prBadge: string;
  repoLabel: string;
  branchDiff: string;
  environmentBadge: string;
  environmentDetail: string;
  forkBadge: string;
  forkDetail: string;
  databaseBadge: string;
  databaseDetail: string;
  verdictLabel: string;
  verdictTone: BadgeTone;
  metricsSummary: string;
  prNumber: number | null;
  repo: string | null;
  runId: string | null;
  profileId: string | null;
  forkId: string | null;
}

function shortRef(ref: string): string {
  const trimmed = ref.trim();
  if (trimmed.length <= 26) return trimmed;
  const atIdx = trimmed.lastIndexOf('@');
  if (atIdx > 0) {
    const branch = trimmed.slice(0, Math.min(16, atIdx));
    const sha = trimmed.slice(atIdx + 1, atIdx + 8);
    return `${branch}@${sha}`;
  }
  return trimmed.slice(0, 24);
}

function findForkForProfile(
  forks: ForkHandle[],
  profile: FeatureComparisonProfile,
  matchingRun: ProofRunSummary | null
): ForkHandle | null {
  if (matchingRun) {
    const byRun = findMatchingForkForRun(forks, matchingRun);
    if (byRun) return byRun;
  }
  const appSlug = profile.app_name.toLowerCase();
  const byApp = forks.find((f) => f.fork_id.toLowerCase().includes(appSlug));
  if (byApp) return byApp;
  return forks.length === 1 ? forks[0] : null;
}

function pickTier(
  profile: FeatureComparisonProfile,
  selectedTier?: TrafficTierRecommendation | null
): TrafficTierRecommendation | null {
  if (selectedTier) return selectedTier;
  return (
    profile.recommendations.find((r) =>
      r.tier_name.toLowerCase().includes('production')
    ) ??
    profile.recommendations[0] ??
    null
  );
}

export function buildProfileGraphLineage(
  profile: FeatureComparisonProfile,
  opts: {
    runs?: ProofRunSummary[];
    forks?: ForkHandle[];
    awsLive?: AwsLiveDeploymentOverview | null;
    awsEmulator?: AwsEmulatorStatus | null;
    selectedTier?: TrafficTierRecommendation | null;
  } = {}
): GraphLineageContext {
  const runs = opts.runs ?? [];
  const forks = opts.forks ?? [];
  const matchingRun = findMatchingRunForProfile(runs, profile);
  const matchingFork = findForkForProfile(forks, profile, matchingRun);
  const tier = pickTier(profile, opts.selectedTier);
  const prNum =
    matchingRun?.pr_number ??
    (matchingFork ? extractPrNumberFromForkId(matchingFork.fork_id) : null);

  const prPrefix = prNum ? `PR #${prNum}` : `Branch`;
  const repoOrApp = matchingRun?.repo ?? profile.app_name;
  const pr = `${prPrefix} · ${repoOrApp} (${shortRef(profile.candidate_ref)} ← ${shortRef(profile.baseline_ref)})`;

  const edge =
    profile.candidate_workload.aws_edge_metrics ??
    profile.baseline_workload.aws_edge_metrics ??
    opts.awsLive?.edge_telemetry ??
    null;

  const envParts: string[] = [];
  if (opts.awsLive?.region) {
    envParts.push(`AWS ${opts.awsLive.region}`);
  } else if (edge?.runtime_region) {
    envParts.push(`AWS ${edge.runtime_region}`);
  } else if (opts.awsEmulator?.running) {
    envParts.push(`Local AWS ${opts.awsEmulator.region}`);
  } else {
    envParts.push(`${profile.hardware.os}/${profile.hardware.arch}`);
  }

  if (profile.emulated_target) {
    envParts.push(
      `${profile.emulated_target.preset_name} (${profile.emulated_target.target_vcpus} vCPU / ${formatNumber(profile.emulated_target.target_ram_mb)} MiB)`
    );
  } else if (tier) {
    envParts.push(`${tier.compute_instance} ×${tier.replicas}`);
  } else {
    envParts.push(`${profile.hardware.cpu_model}`);
  }

  if (matchingFork ? matchingFork.network_sealed : true) {
    envParts.push('HTTP 599 sealed');
  }
  const environment = envParts.join(' · ');

  const forkMs = matchingFork?.duration_ms ?? profile.fork_latency_ms ?? 11;
  const fork = matchingFork
    ? `${matchingFork.fork_id} (${formatBackend(matchingFork.backend_used)} · ${forkMs}ms) vs Base-A / Base-B`
    : `Tri-Fork CoW (${forkMs}ms) · Candidate vs Base-A & Base-B`;

  const dbParts: string[] = [];
  if (matchingFork?.db_port) {
    dbParts.push(`PostgreSQL :${matchingFork.db_port}`);
  } else if (tier?.database_instance) {
    dbParts.push(`PostgreSQL (${tier.database_instance})`);
  } else {
    dbParts.push('PostgreSQL CoW Twin');
  }

  if (matchingFork && tier?.database_instance && matchingFork.db_port) {
    dbParts.push(tier.database_instance);
  }
  if (matchingFork) {
    dbParts.push(
      `${formatBytes(matchingFork.physical_delta_bytes)} / ${formatBytes(matchingFork.logical_bytes)} delta`
    );
    if (matchingFork.masking) {
      dbParts.push(`${matchingFork.masking.fields_masked} PII masked`);
    }
  }
  const sqlTotal = profile.candidate_workload.sql_queries_total;
  if (sqlTotal > 0 || profile.delta.sql_queries_delta !== 0) {
    const sign = profile.delta.sql_queries_delta > 0 ? '+' : '';
    dbParts.push(
      `${formatNumber(sqlTotal)} SQL (${sign}${formatNumber(profile.delta.sql_queries_delta)})`
    );
  }
  const database = dbParts.join(' · ');

  return {
    pr,
    environment,
    fork,
    database,
    prNumber: prNum,
    repo: matchingRun?.repo ?? null,
    runId: matchingRun?.run_id ?? null,
    profileId: profile.profile_id,
    forkId: matchingFork?.fork_id ?? null,
  };
}

export function buildPortfolioGraphLineage(
  aggregate: FeaturePortfolioAggregate,
  hoveredRow?: FeatureAggregateRow | null
): GraphLineageContext {
  if (hoveredRow) {
    const rawForkMs =
      hoveredRow.fork_latency_ms != null && Number.isFinite(hoveredRow.fork_latency_ms)
        ? hoveredRow.fork_latency_ms
        : Number.isFinite(aggregate.fork_latency_ms.p50) && aggregate.fork_latency_ms.p50 > 0
          ? aggregate.fork_latency_ms.p50
          : 11;
    const forkMs = Math.round(rawForkMs);
    return {
      pr: `F${String(hoveredRow.index).padStart(2, '0')} · ${aggregate.app_name} (${shortRef(hoveredRow.candidate_ref)} ← ${shortRef(hoveredRow.baseline_ref)})`,
      environment: `AWS Sizing (${aggregate.tiers.length || 4} tiers) · Sealed HTTP 599 Replay`,
      fork: `Tri-Fork CoW (${forkMs}ms clone) · Base-A / Base-B / Candidate`,
      database: `PostgreSQL CoW Twin + RDS Sizing (${formatNumber(hoveredRow.candidate_requests)} replay reqs)`,
      profileId: hoveredRow.profile_id,
    };
  }

  const medianForkMs = Math.round(
    Number.isFinite(aggregate.fork_latency_ms.p50) && aggregate.fork_latency_ms.p50 > 0
      ? aggregate.fork_latency_ms.p50
      : 11
  );
  return {
    pr: `${aggregate.total_features} PR Branches Tested on ${aggregate.app_name} (${aggregate.ship_ready_count} pass · ${aggregate.blocked_regression_count} blocked)`,
    environment: `Hardware-Normalized Sandbox + ${aggregate.tiers.length || 4} AWS Traffic Tiers · Sealed HTTP 599`,
    fork: `${aggregate.total_features} Tri-Fork CoW Suites (median ${medianForkMs}ms clone · Base-A / Base-B / Candidate)`,
    database: `Isolated PostgreSQL CoW Clones + RDS Sizing (${formatNumber(aggregate.total_requests_measured)} total replay reqs)`,
  };
}

export function buildForksGraphLineage(
  forks: ForkHandle[],
  focusedFork?: ForkHandle | null,
  runs: ProofRunSummary[] = [],
  awsLive?: AwsLiveDeploymentOverview | null,
  awsEmulator?: AwsEmulatorStatus | null
): GraphLineageContext {
  const active = focusedFork ?? forks[0] ?? null;
  if (!active) {
    return {
      pr: 'No active PR fork checked out',
      environment: awsLive
        ? `AWS ${awsLive.region}`
        : awsEmulator?.running
          ? `Local AWS Emulator (${awsEmulator.endpoint})`
          : 'Local Host Sandbox',
      fork: '0 active Copy-on-Write forks',
      database: 'No active CoW database clones',
    };
  }

  const prNum = extractPrNumberFromForkId(active.fork_id);
  const linkedRun =
    prNum !== null ? runs.find((r) => r.pr_number === prNum) ?? null : null;

  const pr = linkedRun
    ? `PR #${linkedRun.pr_number} · ${linkedRun.repo} (@${linkedRun.candidate_commit.slice(0, 8)})`
    : prNum !== null
      ? `PR #${prNum} (${active.fork_id})`
      : `Snapshot Twin (${active.fork_id})`;

  const envParts: string[] = [
    active.network_sealed ? 'Network-Sealed (HTTP 599)' : 'Unsealed Network',
  ];
  if (awsEmulator?.running) {
    envParts.push(`AWS Emulator ${awsEmulator.endpoint}`);
  } else if (awsLive?.region) {
    envParts.push(`AWS ${awsLive.region}`);
  }

  const fork = `${active.fork_id} (${formatBackend(active.backend_used)} · ${active.duration_ms}ms from ${active.source_dir})`;

  const dbParts: string[] = [
    active.db_port ? `PostgreSQL :${active.db_port}` : 'Filesystem CoW State',
    `${formatBytes(active.physical_delta_bytes)} / ${formatBytes(active.logical_bytes)} CoW`,
  ];
  if (active.masking) {
    dbParts.push(`${active.masking.fields_masked} PII masked`);
  }

  return {
    pr,
    environment: envParts.join(' · '),
    fork,
    database: dbParts.join(' · '),
    prNumber: prNum,
    repo: linkedRun?.repo ?? null,
    runId: linkedRun?.run_id ?? null,
    forkId: active.fork_id,
  };
}

export function buildRunsGraphLineage(
  runs: ProofRunSummary[],
  focusedRun?: ProofRunSummary | null,
  forks: ForkHandle[] = [],
  profiles: FeatureComparisonProfile[] = [],
  awsLive?: AwsLiveDeploymentOverview | null,
  awsEmulator?: AwsEmulatorStatus | null
): GraphLineageContext {
  const active = focusedRun ?? runs[0] ?? null;
  if (!active) {
    return {
      pr: '0 PR proof runs recorded',
      environment: 'Tri-Fork Sealed HTTP 599 + Headless Chrome',
      fork: `${forks.length} active CoW forks`,
      database: 'PostgreSQL CoW Twin',
    };
  }

  const matchedFork = findMatchingForkForRun(forks, active);
  const matchedProfile = findMatchingProfileForRun(profiles, active);

  const prLabel = active.pr_number
    ? `PR #${active.pr_number} · ${active.repo}`
    : `${active.repo}`;
  const refDetail = matchedProfile
    ? `${shortRef(matchedProfile.candidate_ref)} ← ${shortRef(matchedProfile.baseline_ref)}`
    : `commit ${active.candidate_commit.slice(0, 8)}`;

  const envParts: string[] = [];
  if (awsLive?.region) {
    envParts.push(`AWS ${awsLive.region}`);
  } else if (awsEmulator?.running) {
    envParts.push(`Local AWS ${awsEmulator.region}`);
  } else if (matchedProfile) {
    envParts.push(`${matchedProfile.hardware.os}/${matchedProfile.hardware.arch}`);
  }
  envParts.push('Sealed HTTP 599 + Headless Chrome');

  const fork = matchedFork
    ? `${matchedFork.fork_id} (${formatBackend(matchedFork.backend_used)} · ${matchedFork.duration_ms}ms) vs Base-A / Base-B`
    : `Tri-Fork CoW (${matchedProfile?.fork_latency_ms ?? 11}ms · Base-A / Base-B / Candidate)`;

  const tier = matchedProfile ? pickTier(matchedProfile) : null;
  const dbParts: string[] = [];
  if (matchedFork?.db_port) {
    dbParts.push(`PostgreSQL :${matchedFork.db_port}`);
  } else if (tier?.database_instance) {
    dbParts.push(`PostgreSQL (${tier.database_instance})`);
  } else {
    dbParts.push('PostgreSQL CoW Twin');
  }
  if (matchedFork) {
    dbParts.push(`${formatBytes(matchedFork.physical_delta_bytes)} delta`);
  }
  if (matchedProfile && matchedProfile.candidate_workload.sql_queries_total > 0) {
    dbParts.push(`${formatNumber(matchedProfile.candidate_workload.sql_queries_total)} SQL`);
  }

  return {
    pr: `${prLabel} (${refDetail})`,
    environment: envParts.join(' · '),
    fork,
    database: dbParts.join(' · '),
    prNumber: active.pr_number,
    repo: active.repo,
    runId: active.run_id,
    profileId: matchedProfile?.profile_id ?? null,
    forkId: matchedFork?.fork_id ?? null,
  };
}

export function buildAwsGraphLineage(
  awsLive?: AwsLiveDeploymentOverview | null,
  awsEmulator?: AwsEmulatorStatus | null,
  latestProfile?: FeatureComparisonProfile | null,
  forks: ForkHandle[] = [],
  runs: ProofRunSummary[] = []
): GraphLineageContext {
  if (latestProfile) {
    const base = buildProfileGraphLineage(latestProfile, {
      runs,
      forks,
      awsLive,
      awsEmulator,
    });
    const ddb = awsEmulator?.services.find(
      (s) => s.service.toLowerCase().includes('dynamo')
    );
    return {
      ...base,
      environment: awsEmulator?.running
        ? `Local 9-Service AWS Emulator (${awsEmulator.endpoint} · ${awsEmulator.region})${awsLive ? ` + Live AWS ${awsLive.region}` : ''}`
        : base.environment,
      database: ddb && ddb.resources > 0
        ? `${base.database} + DynamoDB (${ddb.resources} tables)`
        : `${base.database}${awsEmulator?.running ? ' + Local DynamoDB/S3' : ''}`,
    };
  }

  const activeFork = forks[0] ?? null;
  const prRun = runs[0] ?? null;
  return {
    pr: prRun
      ? `${prRun.pr_number ? `PR #${prRun.pr_number} · ` : ''}${prRun.repo} (@${prRun.candidate_commit.slice(0, 8)})`
      : 'All Local & Staging PR Branches',
    environment: awsEmulator?.running
      ? `Local AWS Emulator (${awsEmulator.endpoint} · ${awsEmulator.region})`
      : awsLive
        ? `Live AWS (${awsLive.region} · ${awsLive.architecture})`
        : 'Local Sandbox',
    fork: activeFork
      ? `${activeFork.fork_id} (${formatBackend(activeFork.backend_used)} · ${activeFork.duration_ms}ms)`
      : `${awsEmulator?.snapshot_count ?? 0} CoW emulator snapshots`,
    database: activeFork?.db_port
      ? `PostgreSQL :${activeFork.db_port} + Local DynamoDB & S3 State`
      : 'CoW DynamoDB, S3, Secrets & PostgreSQL Twins',
  };
}

export function buildIncidentsGraphLineage(
  incidents: IncidentReport[],
  focusedIncident?: IncidentReport | null,
  forks: ForkHandle[] = [],
  alarms: ActiveAlarm[] = []
): GraphLineageContext {
  const inc = focusedIncident ?? incidents[0] ?? null;
  if (!inc) {
    const svc = alarms[0]?.service ?? 'fleet';
    return {
      pr: 'No auto-repro fix PR generated yet',
      environment: `${svc} Production SLO Monitor`,
      fork: `${forks.length} active CoW forks`,
      database: 'Pre-incident PostgreSQL CoW Snapshot',
    };
  }

  const reproFork = inc.repro_fork_id
    ? forks.find((f) => f.fork_id === inc.repro_fork_id) ?? null
    : null;

  return {
    pr: inc.pr_title
      ? `Fix PR · ${inc.pr_title} (${inc.proven_fix_commit ? `@${inc.proven_fix_commit.slice(0, 8)}` : 'pending'})`
      : inc.proven_fix_commit
        ? `Fix Commit @${inc.proven_fix_commit.slice(0, 8)} (${inc.alert.service})`
        : `Incident ${inc.incident_id} (${inc.alert.service})`,
    environment: `${inc.alert.service} · Sealed Crash Replay (${inc.failing_exchange_ids.length} exchanges)`,
    fork: reproFork
      ? `${reproFork.fork_id} (${formatBackend(reproFork.backend_used)} · ${reproFork.duration_ms}ms)`
      : inc.repro_fork_id
        ? `${inc.repro_fork_id} (from snapshot ${inc.selected_snapshot_id ?? 'pre-incident'})`
        : 'Pre-incident CoW Twin',
    database: reproFork?.db_port
      ? `PostgreSQL :${reproFork.db_port} (snapshot ${inc.selected_snapshot_id ?? 'golden'})`
      : `Snapshot ${inc.selected_snapshot_id ?? 'pre-incident'} PostgreSQL CoW State`,
    forkId: inc.repro_fork_id,
  };
}

export function buildFleetGraphLineage(data: ConsoleExtendedSnapshot): GraphLineageContext {
  const runs = data.snapshot.recent_runs;
  const forks = data.snapshot.active_forks;
  const profiles = data.feature_profiles ?? [];
  const dbForks = forks.filter((f) => f.db_port !== null);

  const prNums = [
    ...new Set(
      [
        ...runs.map((r) => (r.pr_number ? `#${r.pr_number}` : null)),
        ...forks.map((f) => {
          const n = extractPrNumberFromForkId(f.fork_id);
          return n ? `#${n}` : null;
        }),
      ].filter(Boolean)
    ),
  ];

  const pr =
    prNums.length > 0
      ? `PRs ${prNums.slice(0, 4).join(', ')} (${runs.length} runs · ${profiles.length} benchmarks)`
      : profiles.length > 0
        ? `${profiles.length} Branch Benchmarks (${profiles[0].candidate_ref} ← ${profiles[0].baseline_ref})`
        : '0 PRs recorded yet';

  const envParts: string[] = [
    `Cloud: ${(data.snapshot.cloud ?? 'local').toUpperCase()}`,
  ];
  if (data.aws_live?.region) envParts.push(data.aws_live.region);
  if (data.aws_emulator?.running) envParts.push(`AWS Emulator ${data.aws_emulator.endpoint}`);
  envParts.push('Sealed HTTP 599');

  const fork =
    forks.length > 0
      ? `${forks.length} Active CoW Forks (${forks.map((f) => f.fork_id).slice(0, 2).join(', ')})`
      : '0 active CoW forks';

  const database =
    dbForks.length > 0
      ? `${dbForks.length} PostgreSQL CoW Clones (${dbForks.map((f) => `:${f.db_port}`).slice(0, 3).join(', ')})`
      : profiles[0]?.recommendations[0]?.database_instance
        ? `PostgreSQL CoW + RDS (${profiles[0].recommendations[0].database_instance})`
        : 'PostgreSQL CoW Twin & SQLite State';

  return {
    pr,
    environment: envParts.join(' · '),
    fork,
    database,
  };
}

export function buildPromqlGraphLineage(
  service: string,
  profiles: FeatureComparisonProfile[] = [],
  forks: ForkHandle[] = [],
  runs: ProofRunSummary[] = [],
  awsLive?: AwsLiveDeploymentOverview | null
): GraphLineageContext {
  const matchedProfile =
    profiles.find((p) => p.app_name.toLowerCase() === service.toLowerCase()) ??
    profiles[0] ??
    null;

  if (matchedProfile) {
    const base = buildProfileGraphLineage(matchedProfile, { runs, forks, awsLive });
    return {
      ...base,
      environment: `Service "${service}" · ${base.environment}`,
      database: `OTLP / ClickHouse Metrics + ${base.database}`,
    };
  }

  const latestRun = runs[0] ?? null;
  const activeFork = forks[0] ?? null;
  return {
    pr: latestRun
      ? `${latestRun.pr_number ? `PR #${latestRun.pr_number} · ` : ''}${latestRun.repo}`
      : `Service "${service}" Live Telemetry`,
    environment: awsLive
      ? `AWS ${awsLive.region} (${service})`
      : `Local / Staging OTLP Gateway (${service})`,
    fork: activeFork
      ? `${activeFork.fork_id} (${formatBackend(activeFork.backend_used)})`
      : 'Live & Replay Spans',
    database: activeFork?.db_port
      ? `ClickHouse / OTLP Store + PostgreSQL :${activeFork.db_port}`
      : 'ClickHouse / OTLP Time-Series Store',
  };
}

/**
 * Joins PR Proof Runs, Feature Benchmark Profiles, Active CoW Forks, and Cloud/DB
 * topology into one concise developer matrix:
 *   Pull Request | Environment | System Fork | Database | Empirical Result
 */
export function buildPrTestMatrixRows(data: ConsoleExtendedSnapshot): PrTestMatrixRow[] {
  const runs = data.snapshot.recent_runs ?? [];
  const profiles = data.feature_profiles ?? [];
  const forks = data.snapshot.active_forks ?? [];
  const usedProfileIds = new Set<string>();
  const usedForkIds = new Set<string>();
  const rows: PrTestMatrixRow[] = [];

  // 1. Primary rows anchored on PR Proof Runs (joined with matching Profile & Fork)
  for (const run of runs) {
    const profile = findMatchingProfileForRun(profiles, run);
    const fork = findMatchingForkForRun(forks, run);
    if (profile) usedProfileIds.add(profile.profile_id);
    if (fork) usedForkIds.add(fork.fork_id);

    const tier = profile ? pickTier(profile) : null;
    const prBadge = run.pr_number ? `PR #${run.pr_number}` : `Run ${run.run_id}`;
    const branchDiff = profile
      ? `${shortRef(profile.candidate_ref)} ← ${shortRef(profile.baseline_ref)}`
      : `commit ${run.candidate_commit.slice(0, 10)}`;

    const envBadge = data.aws_live?.region
      ? `AWS ${data.aws_live.region}`
      : data.aws_emulator?.running
        ? `AWS Emulator (${data.aws_emulator.region})`
        : profile
          ? `${profile.hardware.os}/${profile.hardware.arch}`
          : `${(data.snapshot.cloud ?? 'local').toUpperCase()} Sandbox`;

    const envDetail = profile?.emulated_target
      ? `${profile.emulated_target.preset_name} (${profile.emulated_target.target_vcpus} vCPU / ${profile.emulated_target.target_ram_mb} MiB) · HTTP 599`
      : tier
        ? `${tier.compute_instance} ×${tier.replicas} · HTTP 599 sealed`
        : 'Tri-Fork Sealed HTTP 599 + Browser';

    const forkBadge = fork
      ? `Twin ${fork.fork_id}`
      : `Tri-Fork CoW (${profile?.fork_latency_ms ?? 11}ms)`;
    const forkDetail = fork
      ? `${formatBackend(fork.backend_used)} · ${fork.duration_ms}ms · vs Base-A / Base-B`
      : 'Base-A & Base-B controls vs Candidate';

    const databaseBadge = fork?.db_port
      ? `PostgreSQL :${fork.db_port}`
      : tier?.database_instance
        ? `PostgreSQL (${tier.database_instance})`
        : 'PostgreSQL CoW Twin';

    const dbDetailParts: string[] = [];
    if (fork) {
      dbDetailParts.push(
        `${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)} CoW`
      );
      if (fork.masking) {
        dbDetailParts.push(`${fork.masking.fields_masked} masked`);
      }
    }
    if (tier?.database_instance && fork?.db_port) {
      dbDetailParts.push(`RDS ${tier.database_instance}`);
    }
    if (profile && profile.candidate_workload.sql_queries_total > 0) {
      dbDetailParts.push(`${formatNumber(profile.candidate_workload.sql_queries_total)} SQL`);
    }
    if (dbDetailParts.length === 0) {
      dbDetailParts.push('Isolated CoW snapshot');
    }

    const passed = run.decision.checks_passed;
    const verdict = profile
      ? verdictDisplay(profile.delta.verdict)
      : {
          label: passed ? 'Verified Pass' : 'Regression Blocked',
          tone: (passed ? 'ok' : 'err') as 'ok' | 'err',
        };

    const metricParts: string[] = [];
    if (profile) {
      metricParts.push(
        `p99 ${formatDurationMs(profile.candidate_workload.p99_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)})`
      );
    } else if (run.tri_fork_p99_delta_ms != null && Number.isFinite(run.tri_fork_p99_delta_ms)) {
      const s = run.tri_fork_p99_delta_ms > 0 ? '+' : '';
      metricParts.push(`p99 Δ ${s}${run.tri_fork_p99_delta_ms.toFixed(1)}ms`);
    }
    if (run.browser_diff_pixels != null) {
      metricParts.push(`UI ${run.browser_diff_pixels} px diff`);
    }

    rows.push({
      key: `run-${run.run_id}`,
      prBadge,
      repoLabel: run.repo,
      branchDiff,
      environmentBadge: envBadge,
      environmentDetail: envDetail,
      forkBadge,
      forkDetail,
      databaseBadge,
      databaseDetail: dbDetailParts.join(' · '),
      verdictLabel: `${passed ? 'PASS' : 'BLOCKED'} · ${verdict.label}`,
      verdictTone: passed ? verdict.tone : 'err',
      metricsSummary: metricParts.join(' · ') || 'Checks evaluated',
      prNumber: run.pr_number,
      repo: run.repo,
      runId: run.run_id,
      profileId: profile?.profile_id ?? null,
      forkId: fork?.fork_id ?? null,
    });
  }

  // 2. Standalone Feature Profiles without a separate ProofRunSummary entry
  for (const profile of profiles) {
    if (usedProfileIds.has(profile.profile_id)) continue;
    const fork = findForkForProfile(forks, profile, null);
    if (fork) usedForkIds.add(fork.fork_id);
    const tier = pickTier(profile);
    const prNum = fork ? extractPrNumberFromForkId(fork.fork_id) : null;
    const verdict = verdictDisplay(profile.delta.verdict);

    rows.push({
      key: `prof-${profile.profile_id}`,
      prBadge: prNum ? `PR #${prNum}` : `Branch Benchmark`,
      repoLabel: `${profile.app_name} · ${profile.feature_name}`,
      branchDiff: `${shortRef(profile.candidate_ref)} ← ${shortRef(profile.baseline_ref)}`,
      environmentBadge: data.aws_live?.region
        ? `AWS ${data.aws_live.region}`
        : `${profile.hardware.os}/${profile.hardware.arch}`,
      environmentDetail: profile.emulated_target
        ? `${profile.emulated_target.preset_name} (${profile.emulated_target.target_vcpus} vCPU / ${profile.emulated_target.target_ram_mb} MiB)`
        : tier
          ? `${tier.compute_instance} ×${tier.replicas} · ${profile.hardware.cpu_model}`
          : profile.hardware.cpu_model,
      forkBadge: fork
        ? `Twin ${fork.fork_id}`
        : `Tri-Fork CoW (${profile.fork_latency_ms ?? 11}ms)`,
      forkDetail: fork
        ? `${formatBackend(fork.backend_used)} · ${fork.duration_ms}ms · HTTP 599`
        : 'Base-A / Base-B / Candidate · HTTP 599',
      databaseBadge: fork?.db_port
        ? `PostgreSQL :${fork.db_port}`
        : tier?.database_instance
          ? `PostgreSQL (${tier.database_instance})`
          : 'PostgreSQL CoW Twin',
      databaseDetail: `${formatNumber(profile.candidate_workload.sql_queries_total)} SQL (${profile.delta.sql_queries_delta >= 0 ? '+' : ''}${formatNumber(profile.delta.sql_queries_delta)})`,
      verdictLabel: verdict.label,
      verdictTone: verdict.tone,
      metricsSummary: `p99 ${formatDurationMs(profile.candidate_workload.p99_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)})`,
      prNumber: prNum,
      repo: profile.app_name,
      runId: null,
      profileId: profile.profile_id,
      forkId: fork?.fork_id ?? null,
    });
  }

  // 3. Remaining Active CoW Forks (e.g. live dev/incident forks not yet attached to a completed run)
  for (const fork of forks) {
    if (usedForkIds.has(fork.fork_id)) continue;
    const prNum = extractPrNumberFromForkId(fork.fork_id);
    rows.push({
      key: `fork-${fork.fork_id}`,
      prBadge: prNum ? `PR #${prNum}` : 'Active Twin',
      repoLabel: data.snapshot.project_name,
      branchDiff: `Source ${fork.source_dir}`,
      environmentBadge: fork.network_sealed ? 'Sealed Sandbox' : 'Local Dev Env',
      environmentDetail: fork.egress_stub_endpoint
        ? `HTTP 599 stub ${fork.egress_stub_endpoint}`
        : 'Isolated CoW workspace',
      forkBadge: `Twin ${fork.fork_id}`,
      forkDetail: `${formatBackend(fork.backend_used)} · ${fork.duration_ms}ms clone`,
      databaseBadge: fork.db_port ? `PostgreSQL :${fork.db_port}` : 'Filesystem CoW',
      databaseDetail: `${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)} CoW${fork.masking ? ` · ${fork.masking.fields_masked} masked` : ''}`,
      verdictLabel: 'LIVE FORK',
      verdictTone: 'info',
      metricsSummary: `${fork.duration_ms}ms clone ready`,
      prNumber: prNum,
      repo: data.snapshot.project_name,
      runId: null,
      profileId: null,
      forkId: fork.fork_id,
    });
  }

  return rows;
}
