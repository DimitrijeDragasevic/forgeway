import { useState } from 'react';
import { Badge } from '../formatters';
import type { PersesDashboardSpec } from '../types';

interface ObservabilityViewProps {
  dashboards: PersesDashboardSpec[];
  defaultService: string;
}

type QueryTemplateKind = 'error_rate' | 'p99_latency' | 'rps' | 'slo_burn';

function buildPromQlPreview(
  service: string,
  template: QueryTemplateKind,
  windowRange: string
): string {
  const safeSvc = service.trim() || 'service';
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

export function ObservabilityView({
  dashboards,
  defaultService,
}: ObservabilityViewProps) {
  const [serviceOverride, setServiceOverride] = useState<string | null>(null);
  const [template, setTemplate] = useState<QueryTemplateKind>('error_rate');
  const [windowRange, setWindowRange] = useState('5m');

  const activeService = serviceOverride ?? defaultService;
  const promqlPreview = buildPromQlPreview(activeService, template, windowRange);

  return (
    <section aria-label="Observability and Dashboards">
      <div className="panel-card" style={{ marginBottom: '1.25rem' }}>
        <div className="section-header">
          <h2 className="section-title">PromQL Query Builder Preview</h2>
          {serviceOverride !== null && defaultService && serviceOverride !== defaultService && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => setServiceOverride(null)}
            >
              Reset to {defaultService}
            </button>
          )}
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

      <div className="section-header">
        <h2 className="section-title">Generated Perses Observability Dashboards</h2>
      </div>
      <div className="table-wrap">
        {dashboards.length === 0 ? (
          <div className="empty">No generated Perses dashboards.</div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Dashboard Name</th>
                <th>Project</th>
                <th>Display Title</th>
                <th>Window</th>
                <th>Panel Specs &amp; Queries</th>
              </tr>
            </thead>
            <tbody>
              {dashboards.map((dash) => {
                const panelEntries = Object.entries(dash.spec.panels ?? {});
                return (
                  <tr key={`${dash.metadata.project}-${dash.metadata.name}`}>
                    <td className="mono">{dash.metadata.name}</td>
                    <td className="mono">{dash.metadata.project}</td>
                    <td>{dash.spec.display.name}</td>
                    <td className="mono">{dash.spec.duration}</td>
                    <td>
                      <div className="meta-pills">
                        {panelEntries.map(([panelKey, panel]) => {
                          const firstQuery = panel.spec.queries[0]?.spec.spec?.query;
                          return (
                            <Badge
                              key={panelKey}
                              label={
                                typeof firstQuery === 'string'
                                  ? `${panel.spec.display.name}: ${firstQuery}`
                                  : panel.spec.display.name
                              }
                            />
                          );
                        })}
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
