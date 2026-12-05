<script lang="ts">
  import { diffPreviewRows, pickColumns, type Card, type Seg } from "./tool-card.ts";

  let { card }: { card: Card } = $props();

  // The terminal shows ten rows of a card; the rest opens with one control.
  const PREVIEW = 10;
  let expanded = $state(false);
  let boxWidth = $state(0);
  let rulerWidth = $state(0);
  const chars = $derived(boxWidth > 0 && rulerWidth > 0 ? Math.max(8, Math.floor(boxWidth / (rulerWidth / 20))) : 96);

  const text = (parts: readonly Seg[]) => parts.map(part => part.text).join("");

  // Table: the header variant that fits, the columns that fit, and which rows show.
  const table = $derived(card.kind === "table" ? card : undefined);
  const columns = $derived(table ? pickColumns(table.columns, table.rows, chars - 4) : []);
  const header = $derived.by(() => {
    if (!table) return undefined;
    const room = chars - 4;
    const width = (variant: { subject?: string; count: string }) =>
      2 + table.heading.length + (variant.subject ? 1 + variant.subject.length : 0) + 1 + variant.count.length;
    return table.headers.find(variant => width(variant) <= room) ?? table.headers.at(-1);
  });
  const tableRows = $derived(table ? (expanded ? table.rows : table.rows.slice(0, PREVIEW - 1)) : []);
  const diffRows = $derived.by(() => {
    if (card.kind !== "diff") return [];
    return expanded ? card.lines : diffPreviewRows(card.lines).map(at => card.lines[at]!);
  });
  const summaryRows = $derived(card.kind === "summary" ? (expanded ? card.rows : card.rows.slice(0, PREVIEW)) : []);
  const textLines = $derived(card.kind === "text" ? (expanded ? card.lines : card.lines.slice(0, PREVIEW)) : []);

  const total = $derived(
    card.kind === "table" ? card.rows.length : card.kind === "diff" ? card.lines.length
      : card.kind === "summary" ? card.rows.length : card.lines.length);
  const shown = $derived(
    card.kind === "table" ? tableRows.length : card.kind === "diff" ? diffRows.length
      : card.kind === "summary" ? summaryRows.length : textLines.length);
  // Details under table rows are part of the expanded card too.
  const hasDetails = $derived(card.kind === "table" && card.rows.some(row => row.details.length > 0));
  const limit = $derived(card.kind === "table" ? PREVIEW - 1 : card.kind === "diff" ? 15 : PREVIEW);
  const foldable = $derived(total > limit || hasDetails);
  const hidden = $derived(total - shown);
  const noun = $derived(card.kind === "table" ? "row" : "line");
  const grid = $derived(columns.map(column => `${column.width}ch`).join(" "));
</script>

<div class="tool-card" data-kind={card.kind} data-failed={card.failed || undefined} bind:clientWidth={boxWidth}>
  <span class="ruler" aria-hidden="true" bind:clientWidth={rulerWidth}>00000000000000000000</span>
  {#if card.kind === "summary"}
    <div class="head">
      <span class="t-{card.tone}" aria-hidden="true">{card.glyph}</span>
      <strong class="t-{card.tone}">{card.heading}</strong>
      {#if card.subject}<span class="subject">{card.subject}</span>{/if}
      <span class="right">{#each card.right as part}<span class="t-{part.tone}" class:b={part.bold}>{part.text}</span>{/each}</span>
    </div>
    <div class="body">
      {#each summaryRows as row}
        <div class="line">{#each row as part}<span class="t-{part.tone}" class:b={part.bold}>{part.text}</span>{/each}{#if row.length === 0 || text(row) === ""}&nbsp;{/if}</div>
      {/each}
    </div>
  {:else if card.kind === "table"}
    <div class="head">
      <span class="t-accent" aria-hidden="true">◇</span>
      <strong class="t-accent">{card.heading}</strong>
      {#if header?.subject}<span class="subject">{header.subject}</span>{/if}
      <span class="right t-meta">{header?.count ?? ""}</span>
    </div>
    {#if card.rows.length === 0}
      <div class="body"><div class="line t-meta">{card.empty}</div></div>
    {:else}
      <div class="grid labels" style:grid-template-columns={grid} aria-hidden="true">
        {#each columns as column}<span class="t-subtle" class:end={card.columns[column.index]!.align === "right"}>{card.columns[column.index]!.label}</span>{/each}
      </div>
      {#each tableRows as row}
        <div class="grid row" style:grid-template-columns={grid}>
          {#each columns as column}
            <span class="cell" class:end={card.columns[column.index]!.align === "right"}>{#each row.cells[column.index] ?? [] as part}<span class="t-{part.tone}" class:b={part.bold}>{part.text}</span>{/each}</span>
          {/each}
        </div>
        {#if expanded}
          {#each row.details as field}
            <div class="detail"><span class="t-meta">{field.label}</span><span class="t-{field.tone ?? 'value'}">{field.value}</span></div>
          {/each}
        {/if}
      {/each}
      {#each card.facts as field}
        <div class="detail fact"><span class="t-meta">{field.label}</span><span class="t-{field.tone ?? 'value'}">{field.value}</span></div>
      {/each}
    {/if}
  {:else if card.kind === "diff"}
    <div class="head">
      <span class="t-accent" aria-hidden="true">◇</span>
      <strong class="t-accent">diff</strong>
      <span class="subject">{card.title}</span>
      <span class="right t-meta">{card.lines.filter(line => line.kind === "add").length} added · {card.lines.filter(line => line.kind === "del").length} removed</span>
    </div>
    <div class="diff" role="region" aria-label="Diff {card.title}">
      {#each diffRows as line}
        <div class="diff-line" data-kind={line.kind}>
          <span class="num" aria-hidden="true">{line.old ?? ""}</span>
          <span class="num" aria-hidden="true">{line.new ?? ""}</span>
          <span class="mark" aria-hidden="true">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : ""}</span>
          <code>{line.text}</code>
        </div>
      {/each}
    </div>
  {:else}
    <div class="body text" class:failed={card.failed}>
      {#each textLines as line}<div class="line">{line || " "}</div>{/each}
      {#if card.clipped}<div class="line t-meta">… output clipped</div>{/if}
    </div>
  {/if}
  {#if foldable}
    <button type="button" class="fold" aria-expanded={expanded} onclick={() => { expanded = !expanded; }}>
      {#if expanded}▲ collapse{:else if hidden > 0}▼ {hidden} more {hidden === 1 ? noun : noun + "s"} — expand{:else}▼ full details — expand{/if}
    </button>
  {/if}
</div>

<style>
  .tool-card { position: relative; min-inline-size: 0; background: var(--surface); font: var(--fs)/1.5 var(--atman-mono); }
  .tool-card[data-failed] { border-inline-start: 3px solid var(--danger); }
  .ruler { position: absolute; visibility: hidden; white-space: pre; pointer-events: none; }
  .head { display: flex; align-items: baseline; gap: 1ch; min-block-size: var(--row-h); padding: 0.5rem 2ch; min-inline-size: 0; }
  .head .subject { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-inline-size: 0; color: var(--fg); }
  .head .right { margin-inline-start: auto; white-space: pre; flex: none; }
  .body { padding: 0 2ch 0.5rem; }
  .line { white-space: pre-wrap; overflow-wrap: anywhere; }
  .body.text.failed .line { color: var(--danger); }
  .grid { display: grid; column-gap: 2ch; padding-inline: 2ch; align-items: center; }
  .grid.labels { font-size: var(--fs-xs); min-block-size: 1.5rem; }
  .grid.row { min-block-size: var(--row-h); }
  .grid.row:hover { background: var(--hover); }
  .cell, .labels > span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-inline-size: 0; }
  .end { text-align: end; }
  .detail { display: grid; grid-template-columns: 8ch minmax(0, 1fr); padding: 0 2ch 0 4ch; font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .detail.fact { padding-inline-start: 2ch; }
  .diff { overflow-x: auto; padding-block-end: 0.25rem; }
  .diff-line { display: grid; grid-template-columns: 5ch 5ch 2ch minmax(0, 1fr); padding-inline-end: 2ch; font-size: var(--fs-xs); }
  .diff-line code { font: inherit; white-space: pre-wrap; overflow-wrap: anywhere; }
  .num { text-align: end; padding-inline-end: 1ch; color: var(--faint); }
  .mark { text-align: center; }
  .diff-line[data-kind="add"] { background: var(--diff-add-bg); color: var(--diff-add-fg); }
  .diff-line[data-kind="del"] { background: var(--diff-remove-bg); color: var(--diff-remove-fg); }
  .diff-line[data-kind="meta"], .diff-line[data-kind="hunk"] { color: var(--muted); }
  .fold { display: block; inline-size: 100%; min-block-size: var(--row-h); text-align: start; padding-inline: 2ch; color: var(--muted); background: transparent; }
  .fold:not(:disabled):hover { background: var(--hover); color: var(--fg); }
  .b { font-weight: 700; }
  .t-value { color: var(--fg); }
  .t-meta { color: var(--muted); }
  .t-subtle { color: var(--faint); }
  .t-accent { color: var(--accent); }
  .t-success { color: var(--success); }
  .t-warn { color: var(--warn); }
  .t-error { color: var(--danger); }
</style>
