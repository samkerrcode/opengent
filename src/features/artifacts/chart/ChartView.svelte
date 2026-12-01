<script lang="ts">
  // Draws a validated `chart.v1` spec as SVG. Every mark comes from the typed spec. Nothing
  // the model wrote is rendered as markup: titles and labels are text nodes.
  import type { ChartSpec } from "$lib/ipc/commands";
  import { buildModel, describe, visibleLabels } from "./model";
  import { band, linear, nearestIndex, niceTicks } from "./scale";
  import { compact, full, withUnit } from "./format";
  import { arcPath, areaPath, linePath, pieSlices, type Pt } from "./path";

  let { spec }: { spec: ChartSpec } = $props();

  // Measured by `bind:clientWidth`; 0 before layout (or while hidden) falls back to a default.
  let measured = $state(0);
  const width = $derived(measured > 0 ? measured : 560);
  let active = $state<number | null>(null);
  // The "View data" rows are built only while the table is open (up to 60,000 cells).
  let dataOpen = $state(false);

  const model = $derived(buildModel(spec));
  const label = $derived(describe(spec, model));
  const isPie = $derived(spec.type === "pie");
  const height = $derived(isPie ? 220 : 240);
  const color = (i: number) => `var(--chart-${(i % 8) + 1})`;

  // Layout: room for y tick labels on the left, x labels (and the axis title) below.
  const yTicks = $derived(niceTicks(model.yMin, model.yMax, 5));
  const yLabels = $derived(yTicks.ticks.map((t) => compact(t, yTicks.step)));
  const left = $derived(Math.min(80, 14 + Math.max(...yLabels.map((l) => l.length)) * 6.5) + (spec.y_label ? 16 : 0));
  const right = 12;
  const top = 10;
  const bottom = $derived(26 + (spec.x_label ? 16 : 0));
  const plot = $derived({ x0: left, x1: Math.max(left + 40, width - right), y0: top, y1: height - bottom });
  const y = $derived(linear(yTicks.domain, [plot.y1, plot.y0]));
  const bands = $derived(band(model.rows.length, [plot.x0, plot.x1], spec.type === "bar" ? 0.2 : 0));
  const xTicks = $derived(
    model.bands
      ? null
      : niceTicks(model.rows[0]?.x ?? 0, model.rows[model.rows.length - 1]?.x ?? 1, Math.max(2, Math.floor((plot.x1 - plot.x0) / 80))),
  );
  const x = $derived(xTicks ? linear(xTicks.domain, [plot.x0, plot.x1]) : null);
  const xAt = (row: number) => (x ? x(model.rows[row]?.x ?? 0) : bands.center(row));
  const rowXs = $derived(model.rows.map((_, i) => xAt(i)));
  const bandLabels = $derived(model.bands ? visibleLabels(model.rows.length, plot.x1 - plot.x0, 56) : []);
  const baseY = $derived(y(Math.min(Math.max(0, yTicks.domain[0]), yTicks.domain[1])));
  // Per series, its runs of points: lines and areas break at a missing value.
  const series = $derived(
    model.runs.map((runs) => runs.map((run) => run.map(([row, v]) => [xAt(row), y(v)] as Pt))),
  );
  const barWidth = $derived(model.names.length ? bands.width / model.names.length : 0);
  const dots = $derived(model.rows.length <= 40 || spec.type === "scatter");

  // Pie
  const slices = $derived(isPie ? pieSlices(model.rows.map((r) => r.cells[0]?.[0] ?? 0)) : []);
  const pie = $derived({ cx: Math.min(width / 2, 130), cy: height / 2, r: Math.max(20, height / 2 - 12) });

  const tip = $derived(active === null ? null : model.rows[active]);
  const tipText = $derived.by(() => {
    if (!tip) return "";
    if (isPie && active !== null) {
      const s = slices[active];
      return `${tip.label}: ${withUnit(full(s?.value ?? 0), spec.unit)} (${Math.round((s?.share ?? 0) * 1000) / 10}%)`;
    }
    const values = model.names
      .map((n, i) =>
        tip.cells[i]?.length
          ? `${n} ${tip.cells[i]!.map((v) => withUnit(full(v), spec.unit)).join(", ")}`
          : tip.missing[i]
            ? `${n} no value`
            : null,
      )
      .filter(Boolean);
    return `${tip.label}: ${values.join("; ") || "no values"}`;
  });

  function onMove(e: PointerEvent) {
    if (isPie || model.rows.length === 0) return;
    const svg = e.currentTarget as SVGSVGElement;
    const px = e.clientX - svg.getBoundingClientRect().left;
    if (px < plot.x0 - 8 || px > plot.x1 + 8) {
      active = null;
      return;
    }
    active = model.bands
      ? Math.min(model.rows.length - 1, Math.max(0, Math.floor((px - plot.x0) / (bands.step || 1))))
      : nearestIndex(rowXs, px);
  }

  function onKey(e: KeyboardEvent) {
    const n = model.rows.length;
    if (n === 0) return;
    const at = active ?? -1;
    const next =
      e.key === "ArrowRight" || e.key === "ArrowDown"
        ? Math.min(n - 1, at + 1)
        : e.key === "ArrowLeft" || e.key === "ArrowUp"
          ? Math.max(0, at < 0 ? 0 : at - 1)
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? n - 1
              : undefined;
    if (e.key === "Escape") active = null;
    if (next === undefined) return;
    e.preventDefault();
    active = next;
  }

  const tipLeft = $derived(
    active === null ? 0 : isPie ? pie.cx + pie.r + 16 : Math.min(Math.max(xAt(active) + 10, 0), Math.max(0, width - 200)),
  );
  const shortLabel = (l: string) => (l.length > 14 ? l.slice(0, 13) + "…" : l);
  const share = (v: number) => `${Math.round(v * 1000) / 10}%`;
  const source = $derived(spec.source.kind === "file" ? `${spec.source.path} · ${spec.source.rows} rows, as of when the chart was made` : null);
</script>

<figure class="chart">
  <figcaption>
    <span class="title">{spec.title}</span>
    {#if source}<span class="source" title="The data was copied when the chart was made; later edits to the file don't change it">{source}</span>{/if}
  </figcaption>

  {#if model.names.length > 1 || isPie}
    <ul class="legend" aria-hidden="true">
      {#if isPie}
        {#each model.rows as r, i (i)}
          <li><span class="sw" style:background={color(i)}></span>{r.label} <small>{share(slices[i]?.share ?? 0)}</small></li>
        {/each}
      {:else}
        {#each model.names as n, i (i)}
          <li><span class="sw" style:background={color(i)}></span>{n}</li>
        {/each}
      {/if}
    </ul>
  {/if}

  <!-- The plot is one keyboard stop: arrow keys step through the values, which a live
       region announces (the "View data" table below has them all). -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
  <div
    class="plot"
    bind:clientWidth={measured}
    tabindex="0"
    role="group"
    aria-label="{label} Arrow keys step through the values."
    onkeydown={onKey}
    onblur={() => (active = null)}
  >
    <svg
      {width}
      {height}
      viewBox="0 0 {width} {height}"
      aria-hidden="true"
      onpointermove={onMove}
      onpointerleave={() => (active = null)}
    >
      {#if isPie}
        {#each slices as s (s.index)}
          <!-- svelte-ignore a11y_no_static_element_interactions (pointer hover only; keys step through slices) -->
          <path
            d={arcPath(pie.cx, pie.cy, active === s.index ? pie.r + 4 : pie.r, s.start, s.end)}
            fill={color(s.index)}
            class="slice"
            onpointerenter={() => (active = s.index)}
          />
        {/each}
      {:else}
        <!-- grid and y axis -->
        {#each yTicks.ticks as t, i (i)}
          <line class="grid" x1={plot.x0} x2={plot.x1} y1={y(t)} y2={y(t)} />
          <text class="tick" x={plot.x0 - 6} y={y(t)} text-anchor="end" dominant-baseline="middle">{yLabels[i]}</text>
        {/each}
        {#if yTicks.domain[0] < 0 && yTicks.domain[1] > 0}
          <line class="zero" x1={plot.x0} x2={plot.x1} y1={y(0)} y2={y(0)} />
        {/if}
        <!-- x axis -->
        {#if xTicks && x}
          {#each xTicks.ticks as t, i (i)}
            {#if t >= xTicks.domain[0] && t <= xTicks.domain[1]}
              <text class="tick" x={x(t)} y={plot.y1 + 16} text-anchor="middle">{compact(t, xTicks.step)}</text>
            {/if}
          {/each}
        {:else}
          {#each bandLabels as i (i)}
            <text class="tick" x={bands.center(i)} y={plot.y1 + 16} text-anchor="middle">{shortLabel(model.rows[i]?.label ?? "")}</text>
          {/each}
        {/if}
        {#if spec.x_label}
          <text class="axis" x={(plot.x0 + plot.x1) / 2} y={height - 4} text-anchor="middle">{spec.x_label}</text>
        {/if}
        {#if spec.y_label || spec.unit}
          <text class="axis" transform="translate(11 {(plot.y0 + plot.y1) / 2}) rotate(-90)" text-anchor="middle">{spec.y_label ?? ""}{spec.unit ? ` (${spec.unit})` : ""}</text>
        {/if}

        {#if active !== null}
          {#if spec.type === "bar"}
            <rect class="hover-band" x={plot.x0 + active * bands.step} y={plot.y0} width={bands.step} height={plot.y1 - plot.y0} />
          {:else}
            <line class="guide" x1={xAt(active)} x2={xAt(active)} y1={plot.y0} y2={plot.y1} />
          {/if}
        {/if}

        {#each series as runs, si (si)}
          {#if spec.type === "bar"}
            {#each model.points[si] as [row, v], k (k)}
              <rect
                class="bar"
                x={bands.start(row) + si * barWidth}
                y={Math.min(y(v), baseY)}
                width={Math.max(1, barWidth - (model.names.length > 1 ? 1 : 0))}
                height={Math.max(1, Math.abs(y(v) - baseY))}
                fill={color(si)}
              />
            {/each}
          {:else}
            {#if spec.type === "area"}
              <path class="area" d={areaPath(runs, baseY)} fill={color(si)} />
            {/if}
            {#if spec.type !== "scatter"}
              <path class="line" d={linePath(runs)} stroke={color(si)} />
            {/if}
            <!-- No dot depends on the hovered row, so moving the pointer re-renders only
                 the highlight markers below, not every dot (up to 60,000 on a scatter). A
                 value alone between two gaps draws no line, so it always gets a dot. -->
            {#each runs as run, ri (ri)}
              {#if dots || run.length === 1}
                {#each run as [px, py], k (k)}
                  <circle cx={px} cy={py} r={spec.type === "scatter" ? 3.5 : 2.5} fill={color(si)} class="dot" />
                {/each}
              {/if}
            {/each}
          {/if}
        {/each}
        {#if tip && active !== null && spec.type !== "bar"}
          {#each tip.cells as values, si (si)}
            {#each values as v, k (k)}
              <circle cx={xAt(active)} cy={y(v)} r="4.5" fill={color(si)} class="dot active" />
            {/each}
          {/each}
        {/if}
      {/if}
    </svg>

    {#if tip && active !== null}
      <div class="tip" style:left="{tipLeft}px" style:top="{isPie ? pie.cy - 20 : plot.y0}px" aria-hidden="true">
        <div class="tlabel">{spec.x_label ? `${spec.x_label}: ` : ""}{tip.label}</div>
        {#if isPie}
          <div class="tval"><span class="sw" style:background={color(active)}></span>{withUnit(full(slices[active]?.value ?? 0), spec.unit)} <small>{share(slices[active]?.share ?? 0)}</small></div>
        {:else}
          {#each model.names as n, i (i)}
            {#if tip.cells[i]?.length}
              <div class="tval"><span class="sw" style:background={color(i)}></span>{n}: {tip.cells[i]!.map((v) => withUnit(full(v), spec.unit)).join(", ")}</div>
            {:else if tip.missing[i]}
              <div class="tval"><span class="sw" style:background={color(i)}></span>{n}: <span class="none">no value</span></div>
            {/if}
          {/each}
        {/if}
      </div>
    {/if}
    <span class="sr" aria-live="polite">{tipText}</span>
  </div>

  <details class="data" bind:open={dataOpen}>
    <summary>View data</summary>
    {#if dataOpen}<div class="scroll">
      <table>
        <thead>
          <tr>
            <th scope="col">{spec.x_label ?? (isPie ? "Slice" : "x")}</th>
            {#each model.names as n, i (i)}<th scope="col">{n}{spec.unit ? ` (${spec.unit})` : ""}</th>{/each}
          </tr>
        </thead>
        <tbody>
          {#each model.rows as r, ri (ri)}
            <tr>
              <th scope="row">{r.label}</th>
              {#each r.cells as c, i (i)}
                {#if c.length === 0 && r.missing[i]}<td class="none">no value</td>{:else}<td>{c.map(full).join(", ")}</td>{/if}
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>{/if}
  </details>
</figure>

<style>
  .chart {
    margin: 6px 0 10px;
    padding: 10px 12px 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-elevated);
    max-width: 760px;
  }
  figcaption {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 10px;
    margin-bottom: 4px;
  }
  .title {
    font-weight: 600;
    font-size: 13.5px;
  }
  .source {
    font-size: 11.5px;
    color: var(--fg-faint);
    overflow-wrap: anywhere;
  }
  .legend {
    list-style: none;
    margin: 2px 0 4px;
    padding: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 2px 12px;
    font-size: 12px;
    color: var(--fg-muted);
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .legend small {
    color: var(--fg-faint);
  }
  .sw {
    width: 9px;
    height: 9px;
    border-radius: 2px;
    flex: none;
    display: inline-block;
  }
  .plot {
    position: relative;
    border-radius: var(--radius-sm);
  }
  .plot:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }
  svg {
    display: block;
    overflow: visible;
  }
  .grid {
    stroke: var(--chart-grid);
    stroke-width: 1;
  }
  .zero {
    stroke: var(--border-strong);
  }
  .tick {
    font-size: 10.5px;
    fill: var(--fg-faint);
    font-variant-numeric: tabular-nums;
  }
  .axis {
    font-size: 11px;
    fill: var(--fg-muted);
  }
  .line {
    fill: none;
    stroke-width: 2;
    stroke-linejoin: round;
    stroke-linecap: round;
  }
  .area {
    opacity: 0.18;
  }
  .dot {
    stroke: var(--bg-elevated);
    stroke-width: 1;
  }
  .slice {
    stroke: var(--bg-elevated);
    stroke-width: 1.5;
  }
  .guide {
    stroke: var(--border-strong);
    stroke-dasharray: 3 3;
  }
  .hover-band {
    fill: var(--bg-hover);
  }
  .tip {
    position: absolute;
    pointer-events: none;
    max-width: 220px;
    padding: 6px 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--bg-elevated);
    box-shadow: var(--shadow-2);
    font-size: 12px;
    z-index: 1;
  }
  .tlabel {
    font-weight: 600;
    margin-bottom: 2px;
    overflow-wrap: anywhere;
  }
  .tval {
    display: flex;
    align-items: center;
    gap: 5px;
    font-variant-numeric: tabular-nums;
    overflow-wrap: anywhere;
  }
  .tval small,
  .none {
    color: var(--fg-faint);
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
    white-space: nowrap;
  }
  .data {
    margin-top: 4px;
    font-size: 12px;
  }
  .data summary {
    cursor: pointer;
    color: var(--fg-muted);
    width: max-content;
  }
  .scroll {
    max-height: 260px;
    overflow: auto;
    margin-top: 4px;
  }
  table {
    border-collapse: collapse;
    font-variant-numeric: tabular-nums;
  }
  th,
  td {
    padding: 2px 10px 2px 0;
    text-align: left;
    border-bottom: 1px solid var(--border);
    white-space: nowrap;
  }
  thead th {
    position: sticky;
    top: 0;
    background: var(--bg-elevated);
    color: var(--fg-muted);
    font-weight: 500;
  }
  tbody th {
    font-weight: 400;
  }
</style>
