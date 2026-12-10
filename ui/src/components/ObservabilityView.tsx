import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { fetchPromqlLabels, queryPromqlInstant, queryPromqlRange } from '../api';
import { Badge, formatDurationMs, formatNumber } from '../formatters';
import {
  escapePromqlLabelValue,
  findMatchingProfileForService,
  insertPromqlLabelMatcher,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildPromqlGraphLineage } from '../prLineage';
import type {
  ActiveAlarm,
  AwsLiveDeploymentOverview,
  FeatureComparisonProfile,
  ForkHandle,
  PersesDashboardSpec,
  PersesQuerySpec,
  PromqlMatrixSeries,
  PromqlVectorSample,
  ProofRunSummary,
  TelemetryConsoleSummary,
} from '../types';
import { PromqlTimeSeriesChart } from './charts/PromqlTimeSeriesChart';
import { ProtossRelicDeck } from './ProtossRelicDeck';

interface ObservabilityViewProps {
  dashboards: PersesDashboardSpec[];
  defaultService: string;
  telemetrySummary?: TelemetryConsoleSummary;
  bearerToken?: string;
  alarms?: ActiveAlarm[];
  profiles?: FeatureComparisonProfile[];
  activeForks?: ForkHandle[];
  recentRuns?: ProofRunSummary[];
  awsLive?: AwsLiveDeploymentOverview | null;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'observability' }> | null;
}

type QueryTemplateKind = 'error_rate' | 'p99_latency' | 'rps' | 'slo_burn';

interface RedPreset {
  id: string;
  label: string;
  unitHint: string;
  buildQuery: (service: string, windowRange: string) => string;
}

const RED_PRESETS: RedPreset[] = [
  {
    id: 'rps',
    label: 'Request Rate RPS',
    unitHint: ' rps',
    buildQuery: (svc, win) =>
      `sum(rate(http_requests_total{service="${escapePromqlLabelValue(svc)}"}[${win}]))`,
  },
  {
    id: 'error_rate',
    label: '5xx Error Rate %',
    unitHint: '%',
    buildQuery: (svc, win) => {
      const safe = escapePromqlLabelValue(svc);
      return `100 * sum(rate(http_requests_total{service="${safe}",status=~"5.."}[${win}])) / clamp_min(sum(rate(http_requests_total{service="${safe}"}[${win}])), 1e-9)`;
    },
  },
  {
    id: 'latency_quantiles',
    label: 'p50 / p95 / p99 Latency',
    unitHint: 'ms',
    buildQuery: (svc, win) =>
      `histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket{service="${escapePromqlLabelValue(svc)}"}[${win}]))) * 1000`,
  },
  {
    id: 'aws_lambda_edge',
    label: 'AWS Lambda RSS / Cache Hit',
    unitHint: '',
    buildQuery: (svc) =>
      `aws_cloudfront_cache_hit_ratio{service="${escapePromqlLabelValue(svc)}"}`,
  },
];

function buildPromQlPreview(
  service: string,
  template: QueryTemplateKind,
  windowRange: string
): string {
  const safeSvc = escapePromqlLabelValue(service.trim() || 'service');
  switch (template) {
    case 'error_rate':
      return `sum(rate(http_requests_total{service="${safeSvc}",status=~"5.."}[${windowRange}])) / clamp_min(sum(rate(http_requests_total{service="${safeSvc}"}[${windowRange}])), 1e-9)`;
    case 'p99_latency':
      return `histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket{service="${safeSvc}"}[${windowRange}])))`;
    case 'rps':
      return `sum(rate(http_requests_total{service="${safeSvc}"}[${windowRange}]))`;
    case 'slo_burn':
      return `(sum(rate(http_requests_total{service="${safeSvc}",status=~"5.."}[${windowRange}])) / clamp_min(sum(rate(http_requests_total{service="${safeSvc}"}[${windowRange}])), 1e-9)) / 0.001`;
  }
}

function inferUnitHint(expr: string): string {
  if (/histogram_quantile\(.*\)\s*\*\s*1000/i.test(expr)) return 'ms';
  if (/^\s*100\s*\*/.test(expr)) return '%';
  if (/rate\(http_requests_total/i.test(expr) && !/\//.test(expr)) return ' rps';
  return '';
}

export function extractPersesPanelQuery(q: PersesQuerySpec | undefined): string | null {
  if (!q) return null;
  const specObj = q.spec as unknown as {
    query?: unknown;
    sql?: unknown;
    spec?: { query?: unknown; sql?: unknown };
  };
  const candidate =
    specObj?.spec?.query ?? specObj?.spec?.sql ?? specObj?.query ?? specObj?.sql;
  return typeof candidate === 'string' && candidate.trim().length > 0 ? candidate : null;
}

const RANGE_SECONDS: Record<string, { spanSec: number; stepSec: number }> = {
  '15m': { spanSec: 900, stepSec: 30 },
  '1h': { spanSec: 3600, stepSec: 60 },
  '6h': { spanSec: 21600, stepSec: 300 },
  '24h': { spanSec: 86400, stepSec: 900 },
};

export function ObservabilityView({
  dashboards,
  defaultService,
  telemetrySummary,
  bearerToken,
  alarms = [],
  profiles = [],
  activeForks = [],
  recentRuns = [],
  awsLive,
  navigator,
  intent,
}: ObservabilityViewProps) {
  const [serviceOverride, setServiceOverride] = useState<string | null>(null);
  const [template, setTemplate] = useState<QueryTemplateKind>('error_rate');
  const [windowRange, setWindowRange] = useState('5m');

  const activeService = serviceOverride ?? defaultService;
  const promqlPreview = buildPromQlPreview(activeService, template, windowRange);

  const [customQuery, setCustomQuery] = useState<string>(() =>
    RED_PRESETS[0].buildQuery(defaultService.trim() || 'service', '5m')
  );
  const userEditedQueryRef = useRef(false);
  const [chartWindow, setChartWindow] = useState<string>('1h');
  const [unitHint, setUnitHint] = useState<string>(RED_PRESETS[0].unitHint);
  const [rangeSeries, setRangeSeries] = useState<PromqlMatrixSeries[]>([]);
  const [instantSamples, setInstantSamples] = useState<PromqlVectorSample[]>([]);
  const [labels, setLabels] = useState<string[]>([]);
  const [labelsOpen, setLabelsOpen] = useState(false);
  const [queryLoading, setQueryLoading] = useState(false);
  const [queryError, setQueryError] = useState<string | null>(null);
  const [lastExecutedQuery, setLastExecutedQuery] = useState<string>('');
  const lastIntentSeqRef = useRef<number | null>(null);
  const requestIdRef = useRef<number>(0);

  // Sync default query when real defaultService arrives from snapshot (if user hasn't edited query)
  useEffect(() => {
    if (!userEditedQueryRef.current && serviceOverride === null) {
      setCustomQuery(RED_PRESETS[0].buildQuery(defaultService.trim() || 'service', windowRange));
    }
  }, [defaultService, serviceOverride, windowRange]);

  const executePromql = useCallback(
    async (expr: string, nextUnitHint?: string, windowOverride?: string) => {
      const trimmed = expr.trim();
      if (!trimmed) {
        setQueryError('Enter a non-empty PromQL expression.');
        return;
      }
      const resolvedUnit = nextUnitHint !== undefined ? nextUnitHint : inferUnitHint(trimmed);
      setUnitHint(resolvedUnit);
      const reqId = ++requestIdRef.current;
      setQueryLoading(true);
      setQueryError(null);
      setLastExecutedQuery(trimmed);

      const effectiveWindow = windowOverride ?? chartWindow;
      const { spanSec, stepSec } = RANGE_SECONDS[effectiveWindow] ?? RANGE_SECONDS['1h'];
      const endSec = Math.floor(Date.now() / 1000);
      const startSec = endSec - spanSec;

      try {
        const [rangeRes, instantRes] = await Promise.all([
          queryPromqlRange(trimmed, startSec, endSec, stepSec, bearerToken),
          queryPromqlInstant(trimmed, bearerToken).catch(() => null),
        ]);

        // Guard against out-of-order responses from slower earlier queries
        if (reqId !== requestIdRef.current) return;

        const matrix = Array.isArray(rangeRes.data?.result) ? rangeRes.data.result : [];
        const vector = Array.isArray(instantRes?.data?.result) ? instantRes!.data.result : [];
        setInstantSamples(vector);

        if (matrix.length > 0) {
          setRangeSeries(matrix);
        } else if (vector.length > 0) {
          // Synthesize 2-point flat line from instant vector if range store has only instant samples
          setRangeSeries(
            vector.map((sample) => ({
              metric: sample.metric,
              values: [
                [startSec, sample.value[1]],
                [sample.value[0] || endSec, sample.value[1]],
              ],
            }))
          );
        } else {
          setRangeSeries([]);
        }
      } catch (err) {
        if (reqId !== requestIdRef.current) return;
        const msg = err instanceof Error ? err.message : String(err);
        setQueryError(msg);
        setRangeSeries([]);
        setInstantSamples([]);
      } finally {
        if (reqId === requestIdRef.current) {
          setQueryLoading(false);
        }
      }
    },
    [bearerToken, chartWindow]
  );

  // Respond to incoming cross-view drill-in intents (from Alarms, Feature Lab, AWS Cloud, Command Palette)
  useEffect(() => {
    if (!intent || intent.seq === lastIntentSeqRef.current) return;
    lastIntentSeqRef.current = intent.seq;

    const targetSvc = intent.service ?? defaultService;
    if (intent.service) {
      setServiceOverride(intent.service);
    }
    const expr =
      intent.promqlQuery ?? RED_PRESETS[0].buildQuery(targetSvc.trim() || 'service', windowRange);
    if (intent.promqlQuery || intent.service) {
      userEditedQueryRef.current = true;
      setCustomQuery(expr);
    }
    if (intent.autoRun) {
      void executePromql(expr, intent.unitHint ?? inferUnitHint(expr));
      scrollToElementId('live-promql-explorer');
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, defaultService, windowRange, executePromql, navigator]);

  // Load available Prometheus labels once when view mounts / token changes.
  useEffect(() => {
    let cancelled = false;
    void fetchPromqlLabels(bearerToken)
      .then((res) => {
        if (!cancelled && res.length > 0) setLabels(res);
      })
      .catch(() => {
        // Ignore when metrics backend is not mounted yet.
      });
    return () => {
      cancelled = true;
    };
  }, [bearerToken]);

  const services = telemetrySummary?.services ?? [];
  const promqlLineage = useMemo(() => {
    const raw = buildPromqlGraphLineage(
      activeService,
      profiles,
      activeForks,
      recentRuns,
      awsLive
    );
    const matchedProfile =
      profiles.find((p) => p.app_name.toLowerCase() === activeService.toLowerCase()) ??
      profiles[0] ??
      null;
    if (matchedProfile && !raw.runId && raw.pr.includes(`· ${matchedProfile.app_name} (`)) {
      const replacement =
        matchedProfile.feature_name.toLowerCase() !== activeService.toLowerCase()
          ? `· ${matchedProfile.feature_name} (`
          : '(';
      return {
        ...raw,
        pr: raw.pr.replace(`· ${matchedProfile.app_name} (`, replacement),
      };
    }
    return raw;
  }, [activeService, profiles, activeForks, recentRuns, awsLive]);

  const handleChartWindowChange = (nextWindow: string) => {
    setChartWindow(nextWindow);
    if (lastExecutedQuery) {
      void executePromql(lastExecutedQuery, undefined, nextWindow);
    }
  };

  const handleResetToDefaultPreset = () => {
    const safeSvc = activeService.trim() || 'service';
    const expr = RED_PRESETS[0].buildQuery(safeSvc, windowRange);
    userEditedQueryRef.current = true;
    setCustomQuery(expr);
    void executePromql(expr, RED_PRESETS[0].unitHint);
  };

  return (
    <section aria-label="Observability and Dashboards">
      <ProtossRelicDeck
        archetype="observability"
        imageSrc="/holo/protoss-argus-astrolabe.jpg"
        eyebrow="OPERATIONS · TELEMETRY & PROMQL"
        title="Service Golden Signals & Live PromQL"
        subtitle="OTLP spans, metrics, logs, and interactive PromQL range & instant query explorer"
        metrics={[
          {
            label: 'OTLP Spans',
            value: formatNumber(telemetrySummary?.total_spans ?? 0),
            sub: `${formatNumber(telemetrySummary?.total_metrics ?? 0)} metrics`,
            tone: 'cyan',
          },
          {
            label: 'Services',
            value: String(services.length),
            sub: 'SLO tracked',
            tone: 'gold',
          },
          {
            label: 'Dashboards',
            value: String(dashboards.length),
            sub: 'Perses specs',
            tone: 'cyan',
          },
        ]}
      />

      {/* Live Service SLO Telemetry Strip & Cards */}
      {telemetrySummary && (
        <div className="panel-card" data-testid="telemetry-slo-panel">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">LIVE OTLP TELEMETRY &amp; SERVICE SLOS</span>
              <h2 className="panel-card-title">Ingested Spans, Metrics &amp; Service Latency</h2>
              <p className="panel-card-subtitle">
                Real-time OpenTelemetry spans, error ratios, latency quantiles, and top failing routes
              </p>
            </div>
            <div className="meta-pills">
              <Badge label={`${formatNumber(telemetrySummary.total_spans)} spans`} tone="info" />
              <Badge label={`${formatNumber(telemetrySummary.total_metrics)} metrics`} tone="ok" />
              <Badge label={`${formatNumber(telemetrySummary.total_logs)} logs`} tone="neutral" />
            </div>
          </div>

          {services.length === 0 ? (
            <div className="empty">No service spans ingested yet.</div>
          ) : (
            <div className="slo-service-grid" data-testid="service-slo-cards">
              {services.map((svc) => {
                const errPct = svc.error_rate * 100;
                const tone = errPct >= 1 ? 'err' : errPct >= 0.1 ? 'warn' : 'ok';
                const svcAlarms = alarms.filter((a) => a.service === svc.service);
                const matchingProfile = findMatchingProfileForService(profiles, svc.service);

                return (
                  <div key={svc.service} className="slo-service-card">
                    <div className="slo-service-head">
                      <span className="strong mono">{svc.service}</span>
                      <Badge label={`${errPct.toFixed(2)}% err`} tone={tone} />
                    </div>
                    <div className="slo-service-metrics mono tabular">
                      <div>
                        <span className="tier-spec-label">Spans</span>
                        <div className="strong">{formatNumber(svc.total_spans)}</div>
                      </div>
                      <div>
                        <span className="tier-spec-label">p50</span>
                        <div>{formatDurationMs(svc.p50_ms)}</div>
                      </div>
                      <div>
                        <span className="tier-spec-label">p95</span>
                        <div>{formatDurationMs(svc.p95_ms)}</div>
                      </div>
                      <div>
                        <span className="tier-spec-label">p99</span>
                        <div className="strong">{formatDurationMs(svc.p99_ms)}</div>
                      </div>
                    </div>
                    {svc.top_failing_route && (
                      <div className="slo-failing-route mono">
                        {`Top failing: ${svc.top_failing_route}`}
                      </div>
                    )}
                    <div className="row-actions-inline" style={{ marginTop: '0.25rem' }}>
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() => {
                          setServiceOverride(svc.service);
                          const expr = RED_PRESETS[0].buildQuery(svc.service, windowRange);
                          userEditedQueryRef.current = true;
                          setCustomQuery(expr);
                          void executePromql(expr, RED_PRESETS[0].unitHint);
                          scrollToElementId('live-promql-explorer');
                        }}
                      >
                        Inspect Service in PromQL
                      </button>
                      {navigator && svcAlarms.length > 0 && (
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          onClick={() =>
                            navigator.navigate({
                              tab: 'alarms',
                              serviceFilter: svc.service,
                              reason: `Service ${svc.service} → Active Alarms (${svcAlarms.length})`,
                            })
                          }
                        >
                          {`Alarms (${svcAlarms.length}) →`}
                        </button>
                      )}
                      {navigator && matchingProfile && (
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          onClick={() =>
                            navigator.navigate({
                              tab: 'profiles',
                              profileId: matchingProfile.profile_id,
                              reason: `Service ${svc.service} → Feature Lab`,
                            })
                          }
                        >
                          Feature Lab →
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      {/* Live PromQL Time-Series Explorer */}
      <div id="live-promql-explorer" className="panel-card" data-testid="live-promql-explorer">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">LIVE PROMQL ENGINE</span>
            <h2 className="panel-card-title">Interactive PromQL Time-Series Explorer</h2>
            <p className="panel-card-subtitle">
              Query /api/v1/query_range &amp; /api/v1/query with 1-click RED presets or custom PromQL expressions
            </p>
          </div>
          <div className="meta-pills">
            {labels.length > 0 && (
              <button
                type="button"
                className="pill-btn-reset"
                aria-expanded={labelsOpen}
                onClick={() => setLabelsOpen((prev) => !prev)}
                title="Click to view and insert available metric labels"
              >
                <Badge label={`${labels.length} metric labels`} tone="neutral" />
              </button>
            )}
          </div>
        </div>

        {labelsOpen && labels.length > 0 && (
          <div className="label-tray" data-testid="promql-labels-tray">
            <span className="eyebrow-tag">CLICK LABEL TO ADD MATCHER</span>
            <div className="meta-pills">
              {labels.map((lbl) => (
                <button
                  key={lbl}
                  type="button"
                  className="btn-ghost-sm mono"
                  onClick={() => {
                    userEditedQueryRef.current = true;
                    setCustomQuery((prev) => insertPromqlLabelMatcher(prev, lbl));
                  }}
                >
                  {lbl}
                </button>
              ))}
            </div>
          </div>
        )}

        <div className="filter-pills" role="group" aria-label="RED PromQL presets" style={{ marginBottom: '0.75rem' }}>
          {RED_PRESETS.map((preset) => {
            const safeSvc = activeService.trim() || 'service';
            return (
              <button
                key={preset.id}
                type="button"
                className="filter-pill"
                onClick={() => {
                  const expr = preset.buildQuery(safeSvc, windowRange);
                  userEditedQueryRef.current = true;
                  setCustomQuery(expr);
                  void executePromql(expr, preset.unitHint);
                }}
              >
                {preset.label}
              </button>
            );
          })}
        </div>

        <div className="promql-run-bar">
          <input
            type="text"
            aria-label="PromQL Expression"
            className="promql-expr-input mono"
            placeholder="sum(rate(http_requests_total[5m]))"
            value={customQuery}
            onChange={(e) => {
              userEditedQueryRef.current = true;
              setCustomQuery(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                void executePromql(customQuery);
              }
            }}
          />
          <select
            aria-label="Chart Time Range"
            value={chartWindow}
            onChange={(e) => handleChartWindowChange(e.target.value)}
          >
            <option value="15m">Last 15m</option>
            <option value="1h">Last 1h</option>
            <option value="6h">Last 6h</option>
            <option value="24h">Last 24h</option>
          </select>
          <button
            type="button"
            className="btn-accent"
            disabled={queryLoading}
            onClick={() => void executePromql(customQuery)}
          >
            {queryLoading ? 'Running...' : 'Run Query'}
          </button>
          {navigator && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => navigator.copyText(customQuery, 'PromQL Query')}
            >
              Copy PromQL
            </button>
          )}
        </div>

        {instantSamples.length > 0 && (
          <div className="prom-instant-strip" data-testid="promql-instant-values">
            <span className="eyebrow-tag">INSTANT VECTOR</span>
            <div className="meta-pills">
              {instantSamples.slice(0, 6).map((s, idx) => {
                const labelName =
                  s.metric.service ?? s.metric.__name__ ?? Object.values(s.metric)[0] ?? `series_${idx + 1}`;
                const num = Number.parseFloat(s.value[1]);
                const formatted = Number.isFinite(num) ? num.toFixed(2) : s.value[1];
                return (
                  <Badge
                    key={`${labelName}-${idx}`}
                    label={`${labelName}: ${formatted}${unitHint}`}
                    tone="info"
                  />
                );
              })}
            </div>
          </div>
        )}

        <PromqlTimeSeriesChart
          series={rangeSeries}
          query={lastExecutedQuery || customQuery}
          loading={queryLoading}
          error={queryError}
          unitHint={unitHint}
          lineage={promqlLineage}
          navigator={navigator}
          onRetry={() => void executePromql(lastExecutedQuery || customQuery)}
          onResetPreset={handleResetToDefaultPreset}
        />

        {!queryLoading && !queryError && rangeSeries.length === 0 && (
          <div className="empty-actions" style={{ justifyContent: 'center', marginTop: '0.6rem' }}>
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => {
                const targetExpr = (lastExecutedQuery || customQuery).trim();
                setChartWindow('24h');
                void executePromql(targetExpr, undefined, '24h');
              }}
            >
              Expand Window to 24h &amp; Retry
            </button>
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={handleResetToDefaultPreset}
            >
              Try Default RPS Preset
            </button>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'aws',
                    reason: 'Observability → AWS Cloud & Edge',
                  })
                }
              >
                Check AWS Cloud &amp; Edge →
              </button>
            )}
          </div>
        )}
      </div>

      {/* PromQL Query Builder Preview */}
      <div className="panel-card" style={{ marginBottom: '1.25rem' }}>
        <div className="section-header">
          <h2 className="section-title">PromQL Query Builder Preview</h2>
          <div className="meta-pills">
            {serviceOverride !== null && defaultService && serviceOverride !== defaultService && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => setServiceOverride(null)}
              >
                Reset to {defaultService}
              </button>
            )}
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => {
                userEditedQueryRef.current = true;
                setCustomQuery(promqlPreview);
                void executePromql(promqlPreview, '');
                scrollToElementId('live-promql-explorer');
              }}
            >
              Run Builder Query
            </button>
          </div>
        </div>
        <div className="form-grid">
          <label className="field-label">
            Service Name
            <input
              type="text"
              aria-label="PromQL Service"
              placeholder="service-name"
              value={activeService}
              onChange={(e) => setServiceOverride(e.target.value)}
            />
          </label>
          <label className="field-label">
            SLI Signal
            <select
              aria-label="SLI Signal"
              value={template}
              onChange={(e) => setTemplate(e.target.value as QueryTemplateKind)}
            >
              <option value="error_rate">5xx Error Ratio</option>
              <option value="p99_latency">Latency p99 Quantile</option>
              <option value="rps">Request Throughput (RPS)</option>
              <option value="slo_burn">SLO Multi-Window Burn Rate</option>
            </select>
          </label>
          <label className="field-label">
            Rollup Window
            <select
              aria-label="Rollup Window"
              value={windowRange}
              onChange={(e) => setWindowRange(e.target.value)}
            >
              <option value="1m">1m</option>
              <option value="5m">5m</option>
              <option value="1h">1h</option>
            </select>
          </label>
        </div>
        <div className="code-preview" data-testid="promql-preview">
          {promqlPreview}
        </div>
      </div>

      {/* Perses Observability Dashboards with 1-Click Run in Chart */}
      <div className="section-header">
        <h2 className="section-title">Generated Perses Observability Dashboards</h2>
      </div>
      {dashboards.length === 0 ? (
        <div className="table-wrap">
          <div className="empty-with-actions">
            <div className="empty">No generated Perses dashboards.</div>
            <div className="empty-actions">
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => scrollToElementId('live-promql-explorer')}
              >
                Use Live PromQL Explorer ↑
              </button>
              {navigator && (
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'profiles',
                      reason: 'Observability → Feature Lab',
                    })
                  }
                >
                  Open Feature Lab →
                </button>
              )}
            </div>
          </div>
        </div>
      ) : (
        <div className="perses-dashboard-list" data-testid="perses-dashboards-list">
          {dashboards.map((dash) => {
            const panelEntries = Object.entries(dash.spec.panels ?? {});
            return (
              <div
                key={`${dash.metadata.project}-${dash.metadata.name}`}
                className="panel-card"
              >
                <div className="panel-card-header">
                  <div>
                    <span className="eyebrow-tag">{`${dash.metadata.project} • ${dash.metadata.name}`}</span>
                    <h3 className="panel-card-title">{dash.spec.display.name}</h3>
                  </div>
                  <Badge label={`Window: ${dash.spec.duration}`} tone="neutral" />
                </div>

                <div className="perses-panel-grid">
                  {panelEntries.map(([panelKey, panel]) => {
                    const resolvedQuery = extractPersesPanelQuery(panel.spec.queries?.[0]);
                    return (
                      <div key={panelKey} className="perses-panel-card">
                        <div className="perses-panel-head">
                          <span className="strong">{panel.spec.display.name}</span>
                          {resolvedQuery && (
                            <button
                              type="button"
                              className="btn-ghost-sm"
                              onClick={() => {
                                userEditedQueryRef.current = true;
                                setCustomQuery(resolvedQuery);
                                void executePromql(resolvedQuery);
                                scrollToElementId('live-promql-explorer');
                              }}
                            >
                              Run in Chart
                            </button>
                          )}
                        </div>
                        <div className="perses-panel-query mono">
                          {resolvedQuery ?? 'No query expression specified'}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}
