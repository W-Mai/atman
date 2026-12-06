<script lang="ts">
  import { untrack } from "svelte";
  import { formatBytes } from "./composer-images.ts";
  import ImageZoom from "./ImageZoom.svelte";
  import { isInlineImage, readMediaBlob, type MediaFile, type ReadMedia } from "./media-files.ts";

  let { file, read, active, visible }: { file: MediaFile; read: ReadMedia; active: boolean; visible: boolean } = $props();

  // A small picture is read once its tile scrolls into view, as an image in the conversation is.
  // Anything else is read when the person asks for the download.
  const inline = $derived(isInlineImage(file));
  let seen = $state(false);
  let zoom = $state(false);
  let opener: HTMLElement | undefined;
  let url = $state<string>();
  let busy = $state(false);
  let done = $state(0);
  let notice = $state<{ text: string; retry: boolean }>();
  let attempts = $state(0);
  let saving: AbortController | undefined;

  function watch(node: HTMLElement) {
    const observer = new IntersectionObserver(entries => { if (entries.some(entry => entry.isIntersecting)) seen = true; });
    observer.observe(node);
    return () => observer.disconnect();
  }

  const failure = (error: unknown) => ({
    text: error instanceof Error && error.message ? error.message : "Could not read the file.", retry: true,
  });

  $effect(() => {
    if (!inline || !seen || !active || !visible) return;
    attempts;
    const observation = new AbortController();
    let owned: string | undefined;
    busy = true;
    void readMediaBlob(read, untrack(() => file), observation.signal, bytes => { if (!observation.signal.aborted) done = bytes; })
      .then(blob => {
        if (observation.signal.aborted) return;
        owned = URL.createObjectURL(blob);
        url = owned;
      })
      .catch(error => { if (!observation.signal.aborted) notice = failure(error); })
      .finally(() => { if (!observation.signal.aborted) busy = false; });
    return () => {
      observation.abort();
      if (owned) URL.revokeObjectURL(owned);
      url = undefined; busy = false; notice = undefined; done = 0;
    };
  });

  $effect(() => () => saving?.abort());

  async function download() {
    if (busy) return;
    const request = saving = new AbortController();
    busy = true; done = 0; notice = undefined;
    try {
      const blob = await readMediaBlob(read, file, request.signal, bytes => { if (!request.signal.aborted) done = bytes; });
      const link = document.createElement("a");
      const href = URL.createObjectURL(blob);
      link.href = href;
      link.download = file.name;
      document.body.append(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(href), 60_000);
    } catch (error) {
      if (!request.signal.aborted) notice = failure(error);
    } finally {
      if (saving === request) { saving = undefined; busy = false; }
    }
  }

  function decodeError(node: Element): void {
    if (url === undefined || node.getAttribute("src") !== url) return;
    URL.revokeObjectURL(url);
    url = undefined;
    notice = { text: "Image could not be displayed.", retry: false };
  }

  const label = $derived(file.mime.split("/")[0] ?? "file");
  const status = $derived(notice?.text ?? (busy ? `Reading… ${formatBytes(done)} / ${formatBytes(file.bytes)}` : formatBytes(file.bytes)));
</script>

<div class="media-tile" aria-busy={busy} {@attach watch}>
  {#if inline}
    <button type="button" class="tile-open" disabled={!url} aria-haspopup="dialog" aria-label="Enlarge image" title="Enlarge"
      onclick={(event) => { opener = event.currentTarget; zoom = true; }}>
      {#if url}
        <img src={url} alt={file.name} decoding="async" onerror={(event) => decodeError(event.currentTarget)} />
      {:else}
        <span class="thumb-empty" aria-hidden="true">▣</span>
      {/if}
      <span class="tile-text">
        <span class="tile-name">{file.name}</span>
        <span class="tile-size" role="status">{status}</span>
      </span>
    </button>
    {#if notice?.retry}<button type="button" class="tile-action" onclick={() => attempts += 1}>Retry</button>{/if}
    {#if url}<a class="tile-action" href={url} download={file.name} aria-label="Download image" title="Download">↓</a>{/if}
  {:else}
    <span class="thumb-empty" aria-hidden="true">▣</span>
    <span class="tile-text">
      <span class="tile-name">{file.name}</span>
      <span class="tile-size" role="status">{label} · {status}</span>
    </span>
    <button type="button" class="tile-action" aria-disabled={busy || !active} aria-label="Download {file.name}"
      onclick={() => { if (active && !busy) void download(); }}>{notice?.retry ? "Retry" : "Download"}</button>
  {/if}
</div>
{#if zoom && url}
  <ImageZoom src={url} title={file.name} onclose={() => { zoom = false; opener?.focus(); }} />
{/if}

<style>
  /* The same flat tile as an image in the conversation: thumbnail, name and size, then the actions. */
  .media-tile { display: flex; align-items: stretch; inline-size: fit-content; max-inline-size: min(48ch, 100%); margin-block: 0.25rem; background: var(--band); color: var(--muted); font: var(--fs-xs)/1.45 var(--atman-mono); }
  .tile-open { display: flex; align-items: center; gap: 1ch; min-inline-size: 0; padding: 0; border: 0; border-radius: 0; background: transparent; color: var(--fg); font: inherit; text-align: start; }
  .tile-open:disabled { color: var(--muted); }
  .tile-open img, .thumb-empty { flex: none; inline-size: 48px; block-size: 48px; object-fit: cover; background: var(--code-bg); }
  .thumb-empty { display: grid; place-items: center; color: var(--faint); }
  .tile-text { display: grid; min-inline-size: 0; padding-inline: 1ch; align-content: center; }
  .tile-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--fg); }
  .tile-size { color: var(--faint); }
  .tile-action { display: grid; place-items: center; padding-inline: 1.5ch; border: 0; border-radius: 0; background: transparent; color: var(--accent); font: inherit; text-decoration: none; cursor: pointer; }
  .tile-action[aria-disabled="true"] { opacity: 0.5; cursor: default; }
  .tile-open:not(:disabled):is(:hover, :focus-visible), .tile-action:is(:hover, :focus-visible) { background: var(--work-hover); }
</style>
