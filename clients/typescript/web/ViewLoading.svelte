<script lang="ts">
  import { onMount } from "svelte";
  let { title, phase }: { title: string; phase: string } = $props();
  let panel: HTMLElement;
  let elapsed = $state("0.0s");
  onMount(() => {
    const started = performance.now();
    let visible = false;
    let timer: ReturnType<typeof setInterval> | undefined;
    const update = () => { elapsed = ((performance.now() - started) / 1000).toFixed(1) + "s"; };
    const observe = () => {
      clearInterval(timer);
      if (visible && !document.hidden) { update(); timer = setInterval(update, 100); }
    };
    const observer = new IntersectionObserver(([entry]) => { visible = !!entry?.isIntersecting; observe(); });
    observer.observe(panel);
    document.addEventListener("visibilitychange", observe);
    return () => { observer.disconnect(); clearInterval(timer); document.removeEventListener("visibilitychange", observe); };
  });
</script>

<div class="loading-view" bind:this={panel}>
  <header><strong>{title}</strong><time aria-hidden="true">{elapsed}</time></header>
  <p role="status"><span class="loading-mark" aria-hidden="true"></span>{phase}</p>
</div>

<style>
  .loading-view { width: min(calc(100% - 4ch), 52ch); align-self: center; margin-block: auto; color: var(--muted); font: var(--fs-xs)/1.5 var(--atman-mono); }
  header { display: flex; align-items: baseline; justify-content: space-between; gap: 2ch; }
  strong { color: var(--fg); font-weight: 500; }
  time { font-variant-numeric: tabular-nums; }
  p { margin: 1lh 0 0; }
</style>
