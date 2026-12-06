<script lang="ts">
  /** One modal that shows an image at full size. Esc and the close button hand focus back to the opener. */
  let { src, title, onclose }: { src: string; title: string; onclose: () => void } = $props();
  let dialog: HTMLDialogElement;
  $effect(() => { dialog.showModal(); });
</script>

<dialog bind:this={dialog} class="image-zoom" aria-label={title} {onclose}
  onclick={(event) => { if (event.target === dialog) dialog.close(); }}>
  <header><span class="title">{title}</span><button type="button" aria-label="Close image" title="Close" onclick={() => dialog.close()}>×</button></header>
  <img {src} alt={title} />
</dialog>

<style>
  .image-zoom { max-inline-size: min(96vw, 1100px); max-block-size: 92dvh; padding: 0; border: 1px solid var(--console-border); background: var(--bg); color: var(--fg); font: var(--fs-xs) var(--atman-mono); }
  .image-zoom::backdrop { background: var(--scrim); }
  header { display: flex; align-items: center; justify-content: space-between; gap: 2ch; padding: 0 0 0 2ch; min-block-size: var(--row-h); background: var(--band); }
  .title { min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  header button { min-inline-size: var(--row-h); min-block-size: var(--row-h); border: 0; border-radius: 0; background: transparent; color: var(--muted); font: inherit; font-size: var(--fs-m); }
  header button:is(:hover, :focus-visible) { background: var(--hover); color: var(--fg); }
  img { display: block; max-inline-size: 100%; max-block-size: calc(92dvh - var(--row-h)); margin: 0 auto; object-fit: contain; }
</style>
