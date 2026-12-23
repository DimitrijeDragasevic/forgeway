import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { ForksView } from '../components/ForksView';
import { ProofRunsView } from '../components/ProofRunsView';
import type { ForkHandle, ReplayTimelineSession } from '../types';

describe('Design System & Core Views', () => {
  it('enforces Noir & Gold design tokens with zero legacy blue or Three.js references', async () => {
    // @ts-expect-error node:fs is available in the Vitest runner
    const fs = await import(/* @vite-ignore */ 'node:fs');
    const css = fs.readFileSync('src/styles.css', 'utf8') as string;
    expect(css).toContain('#050506');
    expect(css).toContain('#f5c518');
    expect(css).toContain('flat-primary-nav');
    expect(css).toContain('container-type: inline-size');
    expect(css).toContain('@container console');
    expect(css).not.toMatch(/#090d16|#0b1220|#5b8cff|#38bdf8|#2563eb/i);
    expect(css).not.toMatch(/three\.js/i);
  });

  it('defines CSS rules for every layout class used across all TSX components (zero orphaned TSX selectors)', async () => {
    // @ts-expect-error node:fs is available in the Vitest runner
    const fs = await import(/* @vite-ignore */ 'node:fs');
    // @ts-expect-error node:path is available in the Vitest runner
    const path = await import(/* @vite-ignore */ 'node:path');
    const css = fs.readFileSync('src/styles.css', 'utf8') as string;
    const definedClasses = new Set(
      Array.from(css.matchAll(/\.([a-zA-Z][a-zA-Z0-9_-]*)/g), (m) => m[1])
    );

    const tsxFiles = [
      'src/App.tsx',
      'src/formatters.tsx',
      'src/components/CommandPalette.tsx',
      'src/components/FeatureProfileView.tsx',
      'src/components/ForksView.tsx',
      'src/components/JourneyContextBar.tsx',
      'src/components/ProofRunsView.tsx',
      'src/components/charts/CiWaterfallChart.tsx',
      'src/components/charts/LatencyComparisonChart.tsx',
    ];

    const missing: string[] = [];
    for (const rel of tsxFiles) {
      const src = fs.readFileSync(path.resolve(rel), 'utf8') as string;
      for (const m of src.matchAll(/className="([^"]+)"/g)) {
        for (const cls of m[1].split(/\s+/).filter(Boolean)) {
          if (!definedClasses.has(cls)) {
            missing.push(`${rel}:${cls}`);
          }
        }
      }
      for (const m of src.matchAll(/className=\{`([^`]+)`\}/g)) {
        const staticPart = m[1].replace(/\$\{[^}]*\}/g, ' ');
        for (const cls of staticPart.split(/\s+/).filter(Boolean)) {
          if (/^[a-z][a-z0-9-]*$/.test(cls) && !cls.endsWith('-') && !definedClasses.has(cls)) {
            missing.push(`${rel}:${cls}`);
          }
        }
        for (const expr of m[1].matchAll(/\$\{([^}]*)\}/g)) {
          for (const lit of expr[1].matchAll(/[?:]\s*['"]([a-z][a-z0-9-]{2,})['"]/g)) {
            for (const cls of lit[1].split(/\s+/).filter(Boolean)) {
              if (!cls.endsWith('-') && !definedClasses.has(cls)) {
                missing.push(`${rel}:${cls}`);
              }
            }
          }
        }
      }
    }
    expect(missing).toEqual([]);
  });

  it('keeps shell minimal with 3 tabs, Search palette, and Settings drawer', () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(JSON.stringify({ error: 'offline' }), { status: 500 }))
    );

    render(<App />);
    expect(screen.getByRole('tab', { name: 'Changes' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Sandboxes' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Traces' })).toBeInTheDocument();
    expect(screen.queryByRole('tab', { name: 'AI' })).not.toBeInTheDocument();
    expect(screen.queryByTestId('ops-nav-toggle')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Open Search' }));
    expect(screen.getByRole('dialog', { name: 'Search' })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('dialog', { name: 'Search' })).not.toBeInTheDocument();

    vi.unstubAllGlobals();
  });

  it('renders Sandboxes map and inspector with plain labels', () => {
    const forks: ForkHandle[] = [
      {
        fork_id: 'pg-twin-pr-103',
        created_at_utc: '2026-12-17T12:00:00Z',
        source_dir: '/data/golden',
        fork_dir: '/data/forks/pg-twin-pr-103',
        backend_used: 'apfs_clone',
        duration_ms: 210,
        physical_delta_bytes: 0,
        logical_bytes: 40_000_000,
        db_port: 63692,
        virtual_time_offset_sec: 0,
        network_sealed: true,
        egress_stub_endpoint: 'http://127.0.0.1:63690',
        masking: { files_scanned: 2, fields_masked: 1, secrets_scrubbed: 1, seeded_accounts: [] },
      },
    ];

    render(<ForksView forks={forks} onDestroyFork={vi.fn()} />);

    expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
    expect(screen.getByTestId('fork-object-inspector')).toBeInTheDocument();
    expect(screen.getByTestId('fork-object-node-db:pg-twin-pr-103')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('fork-object-node-db:pg-twin-pr-103'));
    expect(screen.getByTestId('fork-object-inspector')).toHaveTextContent('postgres:63692');
  });

  it('renders Traces waterfall with nested span collapse, SQL inspector, and CPU hot functions', () => {
    const sessions: ReplayTimelineSession[] = [
      {
        session_id: 'sess-nested',
        title: 'Checkout trace',
        source: 'recorded_corpus',
        created_at_utc: '2026-12-17T12:00:00Z',
        pii_scrubbed: true,
        total_duration_ms: 42,
        nodes: [],
        hops: [
          {
            hop_id: 'h1',
            seq: 1,
            offset_ms: 0,
            duration_ms: 42,
            recorded_at_utc: '2026-12-17T12:00:00Z',
            from_node: 'client',
            to_node: 'api',
            protocol: 'HTTP',
            method: 'POST',
            route: '/api/checkout',
            status: 200,
            sql_queries: 1,
            span_id: 'span-root',
            depth: 0,
            child_count: 1,
            request_headers: { 'content-type': 'application/json' },
            response_preview: '{"ok":true}',
          },
          {
            hop_id: 'h2',
            seq: 2,
            offset_ms: 8,
            duration_ms: 14,
            recorded_at_utc: '2026-12-17T12:00:00Z',
            from_node: 'api',
            to_node: 'postgres',
            protocol: 'SQL',
            method: 'SQL',
            route: 'SELECT * FROM orders',
            sql_statement: 'SELECT * FROM orders WHERE id = $1',
            status: 200,
            sql_queries: 1,
            span_id: 'span-sql',
            parent_span_id: 'span-root',
            depth: 1,
            child_count: 0,
          },
        ],
        cpu_profile: {
          sampler: 'v8',
          sample_rate_hz: 1000,
          total_samples: 120,
          total_cpu_ms: 35.4,
          gc_ms: 2.1,
          hot_functions: [
            {
              symbol: 'serializeOrder',
              file: 'src/orders.ts',
              line: 42,
              self_ms: 14.2,
              total_ms: 18.0,
              self_pct: 40.1,
              total_pct: 50.8,
              samples: 48,
            },
          ],
        },
      },
    ];

    render(<ProofRunsView runs={[]} replaySessions={sessions} />);

    expect(screen.getByTestId('replay-hop-row-h1')).toHaveAttribute('data-depth', '0');
    expect(screen.getByTestId('replay-hop-row-h2')).toHaveAttribute('data-depth', '1');
    expect(screen.getByTestId('replay-cpu-profile')).toHaveTextContent('serializeOrder');

    // Click SQL child span
    fireEvent.click(screen.getByTestId('replay-hop-row-h2'));
    expect(screen.getByTestId('replay-sql-statement')).toHaveTextContent(
      'SELECT * FROM orders WHERE id = $1'
    );

    // Collapse root span hides child
    fireEvent.click(screen.getByTestId('trace-toggle-span-root'));
    expect(screen.queryByTestId('replay-hop-row-h2')).not.toBeInTheDocument();
  });
});
