import { cleanup, render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import {
  buildForkObjectGraph,
  computeForkGraphLayout,
  ForksView,
} from '../components/ForksView';
import {
  computeNiceUpperBound,
  formatAxisTick,
  formatNodeLabel,
  LatencyComparisonChart,
  solveLatencyChartGeometry,
} from '../components/charts/LatencyComparisonChart';
import type {
  AwsEmulatorStatus,
  ForkHandle,
  ForkObjectKind,
  ForkTopologyGraph,
  WorkloadProfile,
} from '../types';

interface Aabb {
  label: string;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function intersectionArea(a: Aabb, b: Aabb): number {
  const dx = Math.max(0, Math.min(a.x2, b.x2) - Math.max(a.x1, b.x1));
  const dy = Math.max(0, Math.min(a.y2, b.y2) - Math.max(a.y1, b.y1));
  return dx * dy;
}

function textAabb(
  label: string,
  x: number,
  baselineY: number,
  text: string,
  anchor: 'start' | 'middle' | 'end',
  charWidth = 6.3,
  ascent = 9.0,
  descent = 2.2
): Aabb {
  const width = text.length * charWidth;
  let x1 = x;
  if (anchor === 'middle') x1 = x - width / 2;
  else if (anchor === 'end') x1 = x - width;
  return {
    label,
    x1,
    y1: baselineY - ascent,
    x2: x1 + width,
    y2: baselineY + descent,
  };
}

function circleAabb(label: string, cx: number, cy: number, outerRadius: number): Aabb {
  return {
    label,
    x1: cx - outerRadius,
    y1: cy - outerRadius,
    x2: cx + outerRadius,
    y2: cy + outerRadius,
  };
}

function assertContainedInViewport(box: Aabb, width: number, height: number, context: string) {
  expect(
    Number.isFinite(box.x1) && Number.isFinite(box.x2),
    `${context} finite X (${box.label})`
  ).toBe(true);
  expect(
    Number.isFinite(box.y1) && Number.isFinite(box.y2),
    `${context} finite Y (${box.label})`
  ).toBe(true);
  expect(box.x1, `${context} ${box.label} x1 >= 0`).toBeGreaterThanOrEqual(0);
  expect(box.y1, `${context} ${box.label} y1 >= 0`).toBeGreaterThanOrEqual(0);
  expect(box.x2, `${context} ${box.label} x2 <= ${width}`).toBeLessThanOrEqual(width);
  expect(box.y2, `${context} ${box.label} y2 <= ${height}`).toBeLessThanOrEqual(height);
}

function assertPairwiseDisjoint(boxes: Aabb[], context: string) {
  for (let i = 0; i < boxes.length; i++) {
    for (let j = i + 1; j < boxes.length; j++) {
      const area = intersectionArea(boxes[i], boxes[j]);
      if (area > 0) {
        throw new Error(
          `${context}: AABB collision (${area.toFixed(2)} px^2) between ${boxes[i].label} [${boxes[i].x1.toFixed(1)},${boxes[i].y1.toFixed(1)}..${boxes[i].x2.toFixed(1)},${boxes[i].y2.toFixed(1)}] and ${boxes[j].label} [${boxes[j].x1.toFixed(1)},${boxes[j].y1.toFixed(1)}..${boxes[j].x2.toFixed(1)},${boxes[j].y2.toFixed(1)}]`
        );
      }
    }
  }
}

function makeWorkload(p50: number, p95: number, p99: number, max: number): WorkloadProfile {
  return {
    label: 'wl',
    origin: 'http://127.0.0.1:4100',
    total_requests: 100,
    total_errors: 0,
    error_rate: 0,
    p50_ms: p50,
    p95_ms: p95,
    p99_ms: p99,
    max_ms: max,
    throughput_rps: 200,
    peak_rss_mb: 48,
    estimated_cpu_cores_used: 0.25,
    sql_queries_total: 4,
    endpoints: [],
  };
}

function verifyLatencyGeometryInvariants(
  base: WorkloadProfile,
  cand: WorkloadProfile,
  context: string
) {
  const g = solveLatencyChartGeometry(base, cand);
  const axisTickBoxes: Aabb[] = g.ticks.map((t, idx) =>
    textAabb(`tick-${idx}`, g.padLeft - 8, t.y + 4, t.label, 'end', 6.1, 8.5, 2.0)
  );
  for (const tb of axisTickBoxes) {
    assertContainedInViewport(tb, g.svgWidth, g.svgHeight, context);
  }
  assertPairwiseDisjoint(axisTickBoxes, `${context}:axisTicks`);

  const allLabelBoxes: Aabb[] = [...axisTickBoxes];

  for (const pt of g.points) {
    const baseCircle = circleAabb(`${pt.key}:baseCircle`, pt.cx, pt.yBase, 3.5 + 0.8);
    const candCircle = circleAabb(`${pt.key}:candCircle`, pt.cx, pt.yCand, 4.2 + 0.7);
    const baseLabel = textAabb(
      `${pt.key}:baseLabel`,
      pt.baseLabelX,
      pt.baseLabelY,
      pt.baseLabelText,
      pt.baseAnchor,
      6.3,
      9.0,
      2.0
    );
    const candLabel = textAabb(
      `${pt.key}:candLabel`,
      pt.candLabelX,
      pt.candLabelY,
      pt.candLabelText,
      pt.candAnchor,
      6.4,
      9.0,
      2.0
    );
    const groupLabel = textAabb(
      `${pt.key}:groupLabel`,
      pt.cx,
      pt.groupLabelY,
      pt.label,
      'middle',
      6.5,
      9.0,
      2.0
    );
    const deltaLabel = textAabb(
      `${pt.key}:deltaLabel`,
      pt.cx,
      pt.deltaLabelY,
      pt.deltaLabelText,
      'middle',
      6.2,
      8.5,
      2.0
    );

    for (const box of [baseCircle, candCircle, baseLabel, candLabel, groupLabel, deltaLabel]) {
      assertContainedInViewport(box, g.svgWidth, g.svgHeight, context);
    }

    assertPairwiseDisjoint(
      [baseLabel, candLabel, groupLabel, deltaLabel],
      `${context}:${pt.key}:labels`
    );
    expect(
      intersectionArea(baseLabel, baseCircle),
      `${context}:${pt.key}:baseLabel-vs-baseCircle`
    ).toBe(0);
    expect(
      intersectionArea(baseLabel, candCircle),
      `${context}:${pt.key}:baseLabel-vs-candCircle`
    ).toBe(0);
    expect(
      intersectionArea(candLabel, baseCircle),
      `${context}:${pt.key}:candLabel-vs-baseCircle`
    ).toBe(0);
    expect(
      intersectionArea(candLabel, candCircle),
      `${context}:${pt.key}:candLabel-vs-candCircle`
    ).toBe(0);

    allLabelBoxes.push(baseLabel, candLabel, groupLabel, deltaLabel);
  }

  assertPairwiseDisjoint(allLabelBoxes, `${context}:allLabels`);
}

function verifyForkTopologyGeometryInvariants(graph: ForkTopologyGraph, context: string) {
  const layout = computeForkGraphLayout(graph);

  const headerBoxes: Aabb[] = [
    textAabb('hdr:SNAPSHOT', layout.colXs[0], 20, 'SNAPSHOT', 'start', 6.8, 9.5, 2.5),
    textAabb('hdr:SANDBOX', layout.colXs[1], 20, 'SANDBOX', 'start', 6.8, 9.5, 2.5),
    textAabb('hdr:SERVICES', layout.colXs[2], 20, 'SERVICES', 'start', 6.8, 9.5, 2.5),
  ];
  for (const h of headerBoxes) {
    assertContainedInViewport(h, layout.svgW, layout.svgH, context);
  }
  assertPairwiseDisjoint(headerBoxes, `${context}:headers`);

  const nodeBoxes: Aabb[] = [];
  for (const [id, pos] of layout.posMap.entries()) {
    const nb: Aabb = {
      label: `node:${id}`,
      x1: pos.x,
      y1: pos.y,
      x2: pos.x + pos.w,
      y2: pos.y + pos.h,
    };
    assertContainedInViewport(nb, layout.svgW, layout.svgH, context);
    nodeBoxes.push(nb);

    const chipBox: Aabb = {
      label: `chip:${id}`,
      x1: pos.x + 10,
      y1: pos.y + 10,
      x2: pos.x + 10 + 104,
      y2: pos.y + 26,
    };
    const dotBox = circleAabb(`dot:${id}`, pos.x + pos.w - 14, pos.y + 18, 3.5);
    const titleBox = textAabb(
      `title:${id}`,
      pos.x + 12,
      pos.y + 42,
      'W'.repeat(23),
      'start',
      7.2,
      10,
      3
    );
    const subBox = textAabb(
      `sub:${id}`,
      pos.x + 12,
      pos.y + 58,
      'W'.repeat(29),
      'start',
      6.1,
      8.5,
      2.5
    );
    for (const child of [chipBox, dotBox, titleBox, subBox]) {
      expect(
        child.x1 >= nb.x1 && child.x2 <= nb.x2,
        `${context} ${child.label} inside node X`
      ).toBe(true);
      expect(
        child.y1 >= nb.y1 && child.y2 <= nb.y2,
        `${context} ${child.label} inside node Y`
      ).toBe(true);
    }
    assertPairwiseDisjoint([chipBox, dotBox, titleBox, subBox], `${context}:intra-${id}`);
  }

  const pillBoxes: Aabb[] = layout.edgeLayouts
    .filter((e) => e.pill !== null)
    .map((e) => ({
      label: `pill:${e.key}`,
      x1: e.pill!.x,
      y1: e.pill!.y,
      x2: e.pill!.x + e.pill!.w,
      y2: e.pill!.y + e.pill!.h,
    }));

  for (const pb of pillBoxes) {
    assertContainedInViewport(pb, layout.svgW, layout.svgH, context);
  }

  assertPairwiseDisjoint([...headerBoxes, ...nodeBoxes, ...pillBoxes], `${context}:global`);
}

describe('Mathematical 2D Bounding-Box Non-Overlap Proofs (SVG Geometry)', () => {
  it('proves LatencyComparisonChart 2D AABB disjointness and viewport containment across 400+ extremal, pixel-swept, and randomized distributions', () => {
    const boundaryCases: Array<[string, WorkloadProfile, WorkloadProfile]> = [
      ['all-zeros', makeWorkload(0, 0, 0, 0), makeWorkload(0, 0, 0, 0)],
      [
        'sub-millisecond-ties',
        makeWorkload(0.01, 0.02, 0.04, 0.05),
        makeWorkload(0.01, 0.02, 0.04, 0.05),
      ],
      [
        'identical-midrange',
        makeWorkload(12.4, 24.8, 41.2, 80.0),
        makeWorkload(12.4, 24.8, 41.2, 80.0),
      ],
      [
        'huge-tail-spike',
        makeWorkload(0.15, 0.4, 1.2, 95_000),
        makeWorkload(0.18, 0.42, 240_000, 350_000),
      ],
      ['inverted-improvement', makeWorkload(45, 110, 280, 520), makeWorkload(5, 11, 18, 25)],
      [
        'non-finite-and-negative',
        makeWorkload(Number.NaN, -15, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY),
        makeWorkload(-0.5, Number.NaN, 12.5, Number.POSITIVE_INFINITY),
      ],
    ];

    for (const [name, base, cand] of boundaryCases) {
      verifyLatencyGeometryInvariants(base, cand, `boundary:${name}`);
    }

    for (let step = 0; step <= 80; step++) {
      const ratio = step / 80;
      verifyLatencyGeometryInvariants(
        makeWorkload(100, 60, 25, 2),
        makeWorkload(
          100 * (1 - ratio * 0.45),
          60 * (1 + ratio * 0.5),
          25 + step * 0.6,
          step * 0.5
        ),
        `vgap-sweep:${step}`
      );
      verifyLatencyGeometryInvariants(
        makeWorkload(
          100 * (1 - ratio * 0.45),
          60 * (1 + ratio * 0.5),
          25 + step * 0.6,
          step * 0.5
        ),
        makeWorkload(100, 60, 25, 2),
        `vgap-sweep-rev:${step}`
      );
    }

    const rng = mulberry32(0x51a7e1);
    for (let i = 0; i < 250; i++) {
      const scaleA = Math.pow(10, rng() * 6 - 2);
      const scaleB = rng() < 0.25 ? scaleA : Math.pow(10, rng() * 6 - 2);
      const gen = (s: number) => {
        const vals = [rng() * s, rng() * s, rng() * s, rng() * s].sort((a, b) => a - b);
        return makeWorkload(vals[0], vals[1], vals[2], vals[3]);
      };
      verifyLatencyGeometryInvariants(gen(scaleA), gen(scaleB), `random:${i}`);
    }

    const { container } = render(
      <LatencyComparisonChart
        baseline={makeWorkload(100, 74, 12, 0)}
        candidate={makeWorkload(82, 61, 12.2, 0)}
      />
    );
    const svgTexts = Array.from(container.querySelectorAll('svg text'));
    expect(svgTexts.length).toBeGreaterThanOrEqual(21);
    for (const el of svgTexts) {
      expect(Number.isFinite(Number(el.getAttribute('x')))).toBe(true);
      expect(Number.isFinite(Number(el.getAttribute('y')))).toBe(true);
    }
    cleanup();
  });

  it('proves ForksView 2D AABB disjointness across 300+ multi-fork, AWS-emulator, dense fan-in, skip-column, and reverse-column topologies', () => {
    const rng = mulberry32(0xf04c77);

    for (let trial = 0; trial < 220; trial++) {
      const forkCount = 1 + Math.floor(rng() * 10);
      const forks: ForkHandle[] = [];
      for (let k = 0; k < forkCount; k++) {
        const sharedSrc = rng() < 0.6;
        const srcDir = sharedSrc
          ? '/var/lib/makefast/golden-pg17'
          : `/volumes/very-long-snapshot-origin-${k}/golden-cluster-${k}`;
        forks.push({
          fork_id:
            rng() < 0.3
              ? `fork-pr-${100 + k}-with-very-long-branch-identifier-segment`
              : `fork-twin-${k}`,
          created_at_utc: '2026-12-23T01:00:00Z',
          source_dir: srcDir,
          fork_dir: `/tmp/forks/fork-${k}`,
          backend_used: k % 2 === 0 ? 'apfs_clone' : 'btrfs',
          duration_ms: rng() < 0.2 ? 1_250_000 : Math.floor(rng() * 400),
          physical_delta_bytes: 4096,
          logical_bytes: 16_777_216,
          db_port: rng() < 0.75 ? 54320 + k : null,
          virtual_time_offset_sec: 0,
          network_sealed: rng() < 0.8,
          egress_stub_endpoint: rng() < 0.5 ? `http://127.0.0.1:${61000 + k}` : null,
          masking: null,
        });
      }

      const emuCount = Math.floor(rng() * 5);
      const awsEmulator: AwsEmulatorStatus | null =
        emuCount === 0
          ? null
          : {
              running: true,
              endpoint: 'http://127.0.0.1:4566',
              region: 'us-east-1',
              updated_at_utc: '2026-12-23T01:00:00Z',
              total_requests: 24,
              total_errors: 0,
              snapshot_count: 1,
              services: ['s3', 'sqs', 'dynamodb', 'secretsmanager']
                .slice(0, emuCount)
                .map((service) => ({
                  service,
                  resources: 2,
                  requests: 6,
                  detail: 'active',
                })),
            };

      const graph = buildForkObjectGraph({ forks, awsEmulator });
      verifyForkTopologyGeometryInvariants(graph, `fork-graph:${trial}`);
    }

    const kinds: ForkObjectKind[] = [
      'source_snapshot',
      'cow_volume',
      'service',
      'database',
      'egress_seal',
      'cloud_dependency',
    ];
    for (let dagIdx = 0; dagIdx < 80; dagIdx++) {
      const nodeCount = 3 + Math.floor(rng() * 12);
      const nodes = Array.from({ length: nodeCount }, (_, idx) => ({
        object_id: `n-${idx}`,
        fork_id: `f-${idx % 3}`,
        name: `node-long-service-title-${idx}-xyz`,
        kind: kinds[Math.floor(rng() * kinds.length)],
        parent_id: null,
        source_label: '/src',
        status: `healthy-long-status-descriptor-${idx}-127.0.0.1`,
        endpoint_or_path: '/path',
        metadata: {},
      }));

      const edgeCount = 4 + Math.floor(rng() * 16);
      const edges = [];
      for (let e = 0; e < edgeCount; e++) {
        const fromIdx = Math.floor(rng() * nodeCount);
        const toIdx =
          dagIdx % 2 === 0 && e < Math.min(8, nodeCount)
            ? nodeCount - 1
            : Math.floor(rng() * nodeCount);
        if (fromIdx === toIdx) continue;
        edges.push({
          from_id: `n-${fromIdx}`,
          to_id: `n-${toIdx}`,
          relation:
            e % 3 === 0
              ? 'replicates-synchronously-over-tls'
              : e % 3 === 1
                ? ':65432'
                : 'outbound',
        });
      }

      verifyForkTopologyGeometryInvariants({ nodes, edges }, `custom-dag:${dagIdx}`);
    }

    const sampleForks: ForkHandle[] = [0, 1, 2].map((k) => ({
      fork_id: `fork-dom-${k}`,
      created_at_utc: '2026-12-23T01:00:00Z',
      source_dir: '/golden/pg17',
      fork_dir: `/forks/${k}`,
      backend_used: 'apfs_clone',
      duration_ms: 14 + k,
      physical_delta_bytes: 0,
      logical_bytes: 1_048_576,
      db_port: 55400 + k,
      virtual_time_offset_sec: 0,
      network_sealed: true,
      egress_stub_endpoint: 'http://127.0.0.1:61200',
      masking: null,
    }));
    const { container } = render(<ForksView forks={sampleForks} onDestroyFork={() => {}} />);
    expect(
      container.querySelectorAll('[data-testid="fork-edge-pill"]').length
    ).toBeGreaterThanOrEqual(6);
    cleanup();
  });

  it('enforces exact boundary formatting laws on formatAxisTick, formatNodeLabel, and ForkGraphLayout multi-row vertical centering', () => {
    expect(formatAxisTick(0, 2)).toBe('0ms');
    expect(formatAxisTick(0.25, 2)).toBe('0.25ms');
    expect(formatAxisTick(2.5, 1)).toBe('2.5ms');
    expect(formatAxisTick(25, 0)).toBe('25ms');
    expect(formatAxisTick(9_999, 0)).toBe('9999ms');
    expect(formatAxisTick(10_000, 0)).toBe('10.0s');
    expect(formatAxisTick(99_900, 0)).toBe('99.9s');
    expect(formatAxisTick(100_000, 0)).toBe('100s');

    expect(formatNodeLabel(0.125)).toBe('0.13ms');
    expect(formatNodeLabel(12.34)).toBe('12.3ms');
    expect(formatNodeLabel(250.6)).toBe('251ms');
    expect(formatNodeLabel(9_999)).toBe('9999ms');
    expect(formatNodeLabel(10_000)).toBe('10.0s');
    expect(formatNodeLabel(100_000)).toBe('100s');
    expect(computeNiceUpperBound(-50).scaleMax).toBeGreaterThan(0);

    const fiveCol2Nodes = Array.from({ length: 5 }, (_, i) => ({
      object_id: `db-${i}`,
      fork_id: `f-${i}`,
      name: `postgres:${5432 + i}`,
      kind: 'database' as const,
      parent_id: null,
      source_label: '/s',
      status: 'ok',
      endpoint_or_path: '/db',
      metadata: {},
    }));
    const twoCol1Nodes = Array.from({ length: 2 }, (_, i) => ({
      object_id: `vol-${i}`,
      fork_id: `f-${i}`,
      name: `vol-${i}`,
      kind: 'cow_volume' as const,
      parent_id: null,
      source_label: '/s',
      status: 'ok',
      endpoint_or_path: '/vol',
      metadata: {},
    }));
    const layout = computeForkGraphLayout({
      nodes: [...twoCol1Nodes, ...fiveCol2Nodes],
      edges: [],
    });
    // padTop(38) + 5 * nodeH(68) + 4 * rowGap(22) + padBottom(26) = 38 + 340 + 88 + 26 = 492
    expect(layout.svgH).toBe(492);
    // Column 1 has 2 nodes -> totalH = 2*68 + 1*22 = 158 -> startY = round((492 - 158) / 2) = 167
    expect(layout.posMap.get('vol-0')?.y).toBe(167);
    expect(layout.posMap.get('vol-1')?.y).toBe(167 + 68 + 22);
    // Column 2 has 5 nodes -> startY = padTop = 38, bottom node ends at 492 - 26 = 466
    expect(layout.posMap.get('db-0')?.y).toBe(38);
    const lastDb = layout.posMap.get('db-4')!;
    expect(lastDb.y + lastDb.h + 26).toBe(492);
  });
});
