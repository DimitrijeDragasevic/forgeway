"""The restore-load plots, against the achieved load, as standalone SVGs (no
libraries, so the restore VM needs nothing installed):

- "first": each copy's time to first answer;
- "wait": each copy's vCPU run-queue wait up to its first answer, as the
  guest's scheduler counted it (blind to the host holding the vCPU off a core).

svg(points, subtitle, fig) takes one point per copy: {"panel", "step", "rep",
"copy", "x", "y"}, where x is the step's achieved load figure (checks.py) and
y the copy's figure in ms, or None for a copy that did not answer. Each panel
is one arm and load kind; its x axis is the achieved figure, never the
requested step. Copies are dots; each step's median is a diamond, joined in
order of achieved load. In the "first" plot a copy that did not answer is a
cross in a band above the plot, so a failure is never dropped from view. The
y axis is logarithmic: the "first" plot draws the slow-copy line at
checks.SLOW_MS, and the "wait" plot draws a wait below its floor at the
floor, since a log axis has no zero. Every mark carries a <title>, which a
browser shows on hover."""
import math
import statistics
from xml.sax.saxutils import escape

import checks

PANELS = (("invm-cpu", "Load in the restore VM: CPU", "busy vCPUs achieved in the restore VM (load and other work)"),
          ("invm-mem", "Load in the restore VM: memory", "memory in use, % of the VM's (achieved)"),
          ("beside-cpu", "Load in VMs beside it: CPU", "achieved demand: busy vCPUs in the load VMs (/proc/stat)"))
# Per figure: the restore row's field it plots, its heading, the reference
# line (ms) or None, the floor (ms) a log axis draws smaller values at, and
# whether a copy that did not answer is drawn.
FIGURES = {
    "first": {"field": "total_ms", "line": checks.SLOW_MS, "floor": None, "none_band": True,
              "title": "Time to first answer (ms, log scale) against the achieved load"},
    "wait": {"field": "vcpu_wait_ms", "line": None, "floor": 0.01, "none_band": False,
             "title": "vCPU run-queue wait to first answer, in the guest (ms, log scale) against the achieved load"},
}
PW, PH = 300, 300  # one panel's plot area
ML, MT, MB, GAP = 56, 124, 64, 24  # margins and the gap between panels
BAND = 22  # the no-answer band above the plot area
STYLE = """
svg { --surface: #fcfcfb; --ink: #0b0b0b; --ink2: #52514e; --muted: #898781; --grid: #e1e0d9;
      --axis: #c3c2b7; --s1: #2a78d6; --s2: #eb6834; --bad: #d03b3b; }
@media (prefers-color-scheme: dark) {
  svg { --surface: #1a1a19; --ink: #f0efec; --ink2: #c3c2b7; --muted: #898781; --grid: #2c2c2a;
        --axis: #383835; --s1: #3987e5; --s2: #d95926; --bad: #d03b3b; }
}
.bg { fill: var(--surface); } text { font: 12px system-ui, -apple-system, sans-serif; fill: var(--ink2); }
.title { font-size: 14px; font-weight: 600; fill: var(--ink); } .h1 { font-size: 16px; font-weight: 600; fill: var(--ink); }
.tick { fill: var(--muted); font-size: 11px; } .grid { stroke: var(--grid); stroke-width: 1; }
.axis { stroke: var(--axis); stroke-width: 1; } .slow { stroke: var(--muted); stroke-width: 1; stroke-dasharray: 4 3; }
.copy { fill: var(--s1); fill-opacity: 0.55; stroke: var(--surface); stroke-width: 1; }
.median { fill: var(--s2); stroke: var(--surface); stroke-width: 2; } .mline { stroke: var(--s2); stroke-width: 2; fill: none; }
.none { stroke: var(--bad); stroke-width: 2; }
"""


def y_range(ys, line=checks.SLOW_MS, floor=None):
    """From the decade below the smallest value (or the floor) to the first
    1-3-10 step above the largest value and the reference line, with a little
    room above."""
    v = [max(y, floor) if floor else y for y in ys if y is not None and (y > 0 or floor)]
    v += [line] if line else []
    v = v or [floor or 1.0]
    lo, top = 10.0 ** math.floor(math.log10(min(v))), max(v) * 1.05
    d = 10.0 ** math.floor(math.log10(top))
    return lo, next(t for t in (d, 3 * d, 10 * d) if t >= top)


def y_ticks(lo, hi):
    out, d = [], lo
    while d <= hi * 1.0001:
        out += [t for t in (d, 3 * d) if t <= hi * 1.0001]
        d *= 10
    return out


def x_range(xs):
    return 0.0, max([1.0] + [x for x in xs if x is not None]) * 1.1


def nice_ticks(hi, n=5):
    raw = hi / n
    step = 10 ** math.floor(math.log10(raw))
    step *= next(m for m in (1, 2, 2.5, 5, 10) if m * step >= raw)
    return [i * step for i in range(int(hi / step) + 1)]


def _n(v):
    return f"{v:g}" if v < 1000 else f"{v / 1000:g}k"


def medians(points):
    """Per step: the median achieved figure over its repeats and the median
    y over its answered copies, in order of achieved load."""
    by = {}
    for p in points:
        by.setdefault(p["step"], []).append(p)
    out = []
    for step, ps in by.items():
        xs = [p["x"] for p in ps]
        ys = [p["y"] for p in ps if p["y"] is not None]
        if ys:
            out.append((statistics.median(xs), statistics.median(ys), step, len(ys)))
    return sorted(out)


def panel(ox, key, title, xlabel, points, lo, hi, fig):
    """One panel's SVG elements, with its plot area's top left at (ox, MT) and
    the y axis from lo to hi ms (shared by every panel, so they compare)."""
    f = FIGURES[fig]
    pts = [p for p in points if p["panel"] == key and p["x"] is not None and (f["none_band"] or p["y"] is not None)]
    x0, x1 = x_range(p["x"] for p in pts)
    sx = lambda x: ox + (x - x0) / (x1 - x0) * PW  # noqa: E731
    llo, lspan = math.log10(lo), math.log10(hi) - math.log10(lo)
    sy = lambda y: MT + PH - (math.log10(max(y, lo)) - llo) / lspan * PH  # noqa: E731
    e = [f'<text class="title" x="{ox}" y="{MT - BAND - 14}">{escape(title)}</text>']
    for t in y_ticks(lo, hi):
        y = sy(t)
        e.append(f'<line class="grid" x1="{ox}" x2="{ox + PW}" y1="{y:.1f}" y2="{y:.1f}"/>')
        e.append(f'<text class="tick" x="{ox - 6}" y="{y + 4:.1f}" text-anchor="end">{_n(t)}</text>')
    for t in nice_ticks(x1):
        x = sx(t)
        e.append(f'<line class="axis" x1="{x:.1f}" x2="{x:.1f}" y1="{MT + PH}" y2="{MT + PH + 4}"/>')
        e.append(f'<text class="tick" x="{x:.1f}" y="{MT + PH + 17}" text-anchor="middle">{t:g}</text>')
    e.append(f'<line class="axis" x1="{ox}" x2="{ox + PW}" y1="{MT + PH}" y2="{MT + PH}"/>')
    if f["line"]:
        ys = sy(f["line"])
        e.append(f'<line class="slow" x1="{ox}" x2="{ox + PW}" y1="{ys:.1f}" y2="{ys:.1f}"/>')
        e.append(f'<text class="tick" x="{ox + 4}" y="{ys - 4:.1f}">slow: {f["line"]} ms</text>')
    if f["none_band"]:
        e.append(f'<text class="tick" x="{ox + 4}" y="{MT - BAND / 2 + 4:.1f}">no answer</text>')
    e.append(f'<text x="{ox + PW / 2}" y="{MT + PH + 40}" text-anchor="middle">{escape(xlabel)}</text>')
    for p in pts:
        x = sx(p["x"])
        tip = f"{p['step']} rep {p['rep']} copy {p['copy']}: achieved {p['x']:.2f}, "
        if p["y"] is None:
            yb = MT - BAND / 2
            e.append(f'<g class="none" data-copy="{p["step"]}/{p["rep"]}/{p["copy"]}"><title>{escape(tip)}no answer'
                     f'</title><line x1="{x - 4:.1f}" x2="{x + 4:.1f}" y1="{yb - 4:.1f}" y2="{yb + 4:.1f}"/>'
                     f'<line x1="{x - 4:.1f}" x2="{x + 4:.1f}" y1="{yb + 4:.1f}" y2="{yb - 4:.1f}"/></g>')
        else:
            e.append(f'<circle class="copy" data-copy="{p["step"]}/{p["rep"]}/{p["copy"]}" cx="{x:.1f}" '
                     f'cy="{sy(p["y"]):.1f}" r="4"><title>{escape(tip)}{p["y"]:.3g} ms</title></circle>')
    med = medians(pts)
    if len(med) > 1:
        path = " ".join(f"{sx(x):.1f},{sy(y):.1f}" for x, y, _, _ in med)
        e.append(f'<polyline class="mline" points="{path}"/>')
    for x, y, step, n in med:
        cx, cy = sx(x), sy(y)
        e.append(f'<path class="median" data-step="{escape(step)}" d="M{cx:.1f},{cy - 6:.1f} L{cx + 6:.1f},{cy:.1f} '
                 f'L{cx:.1f},{cy + 6:.1f} L{cx - 6:.1f},{cy:.1f} Z"><title>{escape(step)}: median {y:.3g} ms over '
                 f'{n} copies at achieved {x:.2f}</title></path>')
    if not pts:
        e.append(f'<text x="{ox + PW / 2}" y="{MT + PH / 2}" text-anchor="middle">no copies</text>')
    return e


def svg(points, subtitle="", fig="first"):
    f = FIGURES[fig]
    keys = [k for k, _, _ in PANELS if any(p["panel"] == k for p in points)] or [PANELS[0][0]]
    w = ML + len(keys) * PW + (len(keys) - 1) * (GAP + ML) + 24
    h = MT + PH + MB
    floor = f" A wait below {f['floor']:g} ms is drawn at {f['floor']:g} ms." if f["floor"] else ""
    e = [f'<rect class="bg" width="{w}" height="{h}"/>',
         f'<text class="h1" x="16" y="24">{escape(f["title"])}</text>',
         f'<text x="16" y="44">{escape(subtitle + floor)}</text>',
         # The legend: two series, each named beside its mark.
         f'<circle class="copy" cx="{w - 250}" cy="20" r="4"/><text x="{w - 240}" y="24">a copy</text>',
         f'<path class="median" d="M{w - 170},14 L{w - 164},20 L{w - 170},26 L{w - 176},20 Z"/>'
         f'<text x="{w - 158}" y="24">median of a step</text>']
    lo, hi = y_range((p["y"] for p in points if p["x"] is not None), f["line"], f["floor"])
    for i, k in enumerate(keys):
        _, title, xlabel = next(p for p in PANELS if p[0] == k)
        e += panel(ML + i * (PW + GAP + ML), k, title, xlabel, points, lo, hi, fig)
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" role="img" '
            f'aria-label="{escape(f["title"])}">\n<style>{STYLE}</style>\n'
            + "\n".join(e) + "\n</svg>\n")


def points_from(rows, fig="first"):
    """A plot's points from checks.analyse's restore rows (warm-up left out).
    For "wait", a copy without a wait reading (no answer, or a missing
    reading) is left out."""
    field = FIGURES[fig]["field"]
    out = []
    for r, d, figs in rows:
        if r.get("arm") == "warmup" or not figs:
            continue
        answered = (r.get("probe") or {}).get("ok")
        if answered and d is None:
            continue  # its window failed a check; the run is rejected anyway
        y = d.get(field) if answered else None
        if y is None and not FIGURES[fig]["none_band"]:
            continue
        p = {"panel": figs["panel"], "step": r.get("step"), "rep": r.get("rep"), "copy": r.get("copy"),
             "x": figs.get("x"), "y": y}
        out.append(p)
        # The in-VM baseline (no load) is the start of both in-VM panels: on
        # the memory panel it stands at the memory the VM used without a load.
        if r.get("arm") == "invm" and r.get("step") == "none":
            out.append(dict(p, panel="invm-mem", x=figs.get("mem_used_pct")))
    return out
