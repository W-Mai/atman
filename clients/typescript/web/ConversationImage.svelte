<script lang="ts">
  import { untrack } from "svelte";
  import { imageBlob, type ImageObservation } from "./conversation-image.ts";
  import { formatBytes } from "./composer-images.ts";
  import ImageZoom from "./ImageZoom.svelte";

  let { target, active, visible }: {
    target: ImageObservation | undefined;
    active: boolean;
    visible: boolean;
  } = $props();

  const isNativeShell = "Capacitor" in globalThis;
  // The thumbnail is read once the tile scrolls into view, so a long history does not fetch every image at open.
  let open = $state(false);
  let zoom = $state(false);
  let opener: HTMLElement | undefined;
  let size = $state(0);
  function watch(node: HTMLElement) {
    const observer = new IntersectionObserver(entries => { if (entries.some(entry => entry.isIntersecting)) open = true; });
    observer.observe(node);
    return () => observer.disconnect();
  }
  let url = $state<string>();
  let pending = $state(false);
  let notice = $state<{ text: string; retry: boolean }>();
  let attempts = $state(0);
  const key = $derived(target?.key);

  $effect(() => {
    if (!open || !active || !visible || key === undefined) return;
    const observedKey = key;
    const attempt = attempts;
    const observation = new AbortController();
    const isCurrent = () => !observation.signal.aborted && open && active && visible &&
      attempts === attempt && key === observedKey;
    const selected = untrack(() => target);
    if (!selected) return;
    let owned: string | undefined;
    pending = true;
    void selected.read(observation.signal).then(result => {
      if (!isCurrent()) return;
      switch (result.state) {
        case "ready":
          const blob = imageBlob(result);
          size = blob.size;
          owned = URL.createObjectURL(blob);
          url = owned;
          break;
        case "byte_limit":
          notice = { text: `Image exceeds the ${result.allowed / (1024 * 1024)} MiB read limit.`, retry: false };
          break;
        case "source_changed":
          notice = { text: "Conversation changed. Refresh to read this image.", retry: false };
          break;
        case "content_changed":
          notice = { text: "Stored image changed.", retry: true };
          break;
        case "capacity":
          notice = "kind" in result && result.kind === "readers_busy"
            ? { text: "Image readers are busy.", retry: true }
            : { text: "Conversation read limit reached.", retry: false };
          break;
        case "readers_busy":
          notice = { text: "Image readers are busy.", retry: true };
          break;
        case "retired":
          notice = { text: "This question has ended.", retry: false };
          break;
        case "unavailable":
          notice = { text: "Image unavailable.", retry: true };
          break;
      }
    }).catch(() => {
      if (isCurrent()) notice = { text: "Could not read image.", retry: true };
    }).finally(() => {
      if (isCurrent()) pending = false;
    });
    return () => {
      observation.abort();
      if (owned) URL.revokeObjectURL(owned);
      url = undefined;
      pending = false;
      notice = undefined;
    };
  });

  function decodeError(node: Element): void {
    if (url === undefined || node.getAttribute("src") !== url) return;
    URL.revokeObjectURL(url);
    url = undefined;
    notice = { text: "Image could not be displayed.", retry: true };
  }
</script>

{#if target}
  <div class="image-tile" aria-busy={pending} {@attach watch}>
    <button type="button" class="tile-open" disabled={!url} aria-haspopup="dialog" aria-label="Enlarge image" title="Enlarge"
      onclick={(event) => { opener = event.currentTarget; zoom = true; }}>
      {#if url}
        <img src={url} alt="Conversation attachment" decoding="async" onerror={(event) => decodeError(event.currentTarget)} />
      {:else}
        <span class="thumb-empty" aria-hidden="true">▣</span>
      {/if}
      <span class="tile-text">
        <span class="tile-name">[image]</span>
        <span class="tile-size" role="status">{#if notice}{notice.text}{:else if pending}Reading image…{:else if size}{formatBytes(size)}{:else}Image{/if}</span>
      </span>
    </button>
    {#if notice?.retry}<button type="button" class="tile-action" onclick={() => attempts += 1}>Retry</button>{/if}
    {#if url && !isNativeShell}<a class="tile-action" href={url} target="_blank" rel="noopener noreferrer" aria-label="Open original image" title="Open original image">↗</a>{/if}
  </div>
  {#if zoom && url}
    <ImageZoom src={url} title="Image" onclose={() => { zoom = false; opener?.focus(); }} />
  {/if}
{:else}
  <p class="entry-muted">Image attachment</p>
{/if}

<style>
  .entry-muted { color: var(--muted); }
  /* The same flat tile as in the composer: thumbnail, number, size, then the actions. */
  .image-tile { display: flex; align-items: stretch; inline-size: fit-content; max-inline-size: min(34ch, 100%); background: var(--band); color: var(--muted); font: var(--fs-xs)/1.45 var(--atman-mono); }
  .tile-open { display: flex; align-items: center; gap: 1ch; min-inline-size: 0; padding: 0; border: 0; border-radius: 0; background: transparent; color: var(--fg); font: inherit; text-align: start; }
  .tile-open:disabled { color: var(--muted); }
  .tile-open img, .thumb-empty { flex: none; inline-size: 48px; block-size: 48px; object-fit: cover; background: var(--code-bg); }
  .thumb-empty { display: grid; place-items: center; color: var(--faint); }
  .tile-text { display: grid; min-inline-size: 0; padding-inline-end: 1ch; }
  .tile-size { color: var(--faint); }
  .tile-action { display: grid; place-items: center; padding-inline: 1.5ch; border: 0; border-radius: 0; background: transparent; color: var(--accent); font: inherit; text-decoration: none; }
  .tile-open:not(:disabled):is(:hover, :focus-visible), .tile-action:is(:hover, :focus-visible) { background: var(--work-hover); }
</style>
