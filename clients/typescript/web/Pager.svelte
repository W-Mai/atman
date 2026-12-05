<script lang="ts">
  import { pageRange, pagerDisabled } from "./pager.ts";

  /** Prev / range / Next footer. Each button is three text lines tall, like the paging footer in the terminal UI. */
  let { offset, count, total, size, busy = false, label = "Pages", move }: {
    offset: number; count: number; total: number; size: number; busy?: boolean; label?: string; move: (offset: number) => void;
  } = $props();
  const range = $derived(pageRange(offset, count, total, size));
  const off = $derived(pagerDisabled(range, busy));
</script>

{#if range.visible}
  <nav class="pager" aria-label={label}>
    <button type="button" disabled={off.prev} onclick={() => range.prev !== undefined && move(range.prev)}>← Prev</button>
    <span aria-live="polite">{range.text}</span>
    <button type="button" disabled={off.next} onclick={() => range.next !== undefined && move(range.next)}>Next →</button>
  </nav>
{/if}

<style>
  .pager { display: grid; grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr); align-items: stretch; gap: 12px; }
  .pager button { min-block-size: 3lh; background: var(--band); }
  .pager span { display: grid; place-items: center; color: var(--muted); padding-inline: 2ch; }
</style>
