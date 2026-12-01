<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { prefersReducedMotion } from "svelte/motion";
  import type { Dtos } from "../src/index.ts";
  import { projectReasoning, questionEffort, reasoningLabel } from "./composer-settings.ts";

  type Choice = Dtos["ComposerReasoning"];
  type Click = MouseEvent & { currentTarget: HTMLButtonElement };
  let { meter, requested, binding, editable, writable, open, select }: {
    meter: NonNullable<ReturnType<typeof projectReasoning>>;
    requested: Choice | null;
    binding: number;
    editable: boolean;
    writable: boolean;
    open: (event: Click) => void;
    select: (event: Click, choice: Choice) => void;
  } = $props();

  const cells = Array.from({ length: 8 }, (_, i) => i);
  let pointer = $state<number>();
  let focus = $state<number>();
  let feedback = $state(false);
  let amount = $state(untrack(() => meter.filled));
  let tabVisible = $state(document.visibilityState === "visible");
  let frame = 0;
  let expire: ReturnType<typeof setTimeout>;
  let previous: string | undefined;
  const selection = $derived(questionEffort(requested ?? undefined) ?? "");
  const target = $derived(meter.filled);
  const hovered = $derived(pointer ?? focus);
  const choice = $derived(hovered !== undefined ? meter.stops[hovered] : undefined);
  const preview = $derived(choice && questionEffort(choice) !== selection ? choice : undefined);
  const displayed = $derived(preview && hovered !== undefined ? meter.fill(hovered) : amount);
  const peak = $derived(preview ? meter.fill(hovered!) === 8 : target === 8 && !meter.marker);
  const hint = $derived(meter.label + (preview ? " → " + reasoningLabel(preview) : ""));
  const hintId = $props.id();

  export function showFeedback() {
    clearTimeout(expire);
    feedback = true;
    expire = setTimeout(() => feedback = false, 1100);
  }
  $effect(() => {
    const next = target, key = selection;
    const animate = tabVisible && !prefersReducedMotion.current;
    cancelAnimationFrame(frame);
    const changed = previous !== undefined && previous !== key;
    previous = key;
    if (changed && tabVisible) showFeedback();
    if (!animate || !changed || next === 0) { amount = next; return; }
    const from = untrack(() => amount);
    const began = performance.now();
    function draw(now: number) {
      const t = Math.min(1, Math.max(0, (now - began) / 180));
      amount = next - (next - from) * (1 - t) ** 3;
      if (t < 1) frame = requestAnimationFrame(draw);
    }
    if (next !== from) frame = requestAnimationFrame(draw);
  });
  onDestroy(() => { cancelAnimationFrame(frame); clearTimeout(expire); });
</script>

<svelte:document onvisibilitychange={() => { tabVisible = document.visibilityState === "visible"; if (!tabVisible) { feedback = false; pointer = focus = undefined; } }}/>
<div class="reasoning" role="group" aria-label="Reasoning" aria-describedby={hintId} data-peak={peak}
    onpointerleave={() => pointer = undefined} onfocusout={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) focus = undefined; }}>
  {#if editable}
    <button type="button" class="meter-menu" data-command="reasoning" data-binding={binding} aria-label="Reasoning level" aria-haspopup="dialog"
      onpointerenter={e => { if (e.pointerType !== "touch") pointer = -1; }} onfocus={() => focus = -1} onclick={open}>⋯</button>
  {:else}<span class="meter-menu">⋯</span>{/if}
  <div class="meter" data-preview={!!preview}>
    <span class="track" aria-hidden="true">
      {#each cells as i}
        <span class:lit={displayed > i} style:--cell={i}>{displayed >= i+1 ? "━" : displayed >= i+.5 ? "╾" : requested?.type === "auto" && !preview ? "┄" : "─"}</span>
      {/each}
      {#if meter.marker && !preview}<span class="marker">{meter.marker}</span>{/if}
    </span>
    {#if editable}
      {#each meter.targets as stop (stop.index)}
        {@const item = meter.stops[stop.index]!}
        <button type="button" class="meter-stop" data-binding={binding} style:flex-grow={stop.cells}
          aria-label={"Set reasoning to " + reasoningLabel(item)} disabled={!writable} aria-pressed={meter.selected === stop.index}
          onpointerenter={e => { if (e.pointerType !== "touch") pointer = stop.index; }} onfocus={() => focus = stop.index}
          onclick={e => { showFeedback(); select(e, item); }}></button>
      {/each}
    {/if}
  </div>
  <span class="hint" id={hintId} role="tooltip" hidden={!tabVisible || (hovered === undefined && !feedback)}>{hint}</span>
</div>

<style>
  .reasoning { position:relative; display:inline-flex; align-items:center; flex:none; inline-size:12ch; }
  .meter-menu, .meter-stop { box-sizing:border-box; border:0; background:transparent; color:var(--muted); padding:0; font:inherit; }
  .meter-menu { inline-size:3ch; text-align:center; }
  .meter { position:relative; display:flex; inline-size:8ch; }
  .meter, button { min-block-size:1.8rem; }
  .reasoning:is(:hover,:focus-within) { background:var(--work-hover); }
  .track { z-index:2; display:flex; position:absolute; inset-inline:0; inset-block-start:50%; transform:translateY(-50%); color:var(--faint); pointer-events:none; }
  .track > span { width:1ch; text-align:center; }
  .track .marker { position:absolute; left:2ch; width:3ch; background:var(--bg); }
  .reasoning:is(:hover,:focus-within) .marker { background:var(--work-hover); }
  .lit { color:var(--accent); }
  [data-peak="true"] .lit { color:transparent; background:var(--reasoning-peak) calc(-1ch * var(--cell)) center / 8ch 100% no-repeat; background-clip:text; }
  [data-preview="true"] .lit { opacity:.62; }
  .meter-stop { min-width:0; flex-basis:0; z-index:1; }
  .meter-stop:not(:disabled):is(:hover,:active) { background:transparent; }
  .meter-stop:focus-visible { outline-offset:-1px; }
  .hint { position:absolute; z-index:2; bottom:100%; left:0; width:max-content; max-width:min(60ch,80vw); padding:.25lh 1ch;
    background:var(--surface); color:var(--fg); overflow-wrap:anywhere; line-height:1.4; pointer-events:none; }
  @media (pointer:coarse) { .meter, button { min-block-size:44px; } }
</style>
