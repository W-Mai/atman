<script module lang="ts">
  import type { Dtos } from "../src/index.ts";
  type Locator = Dtos["ConversationMessageLocator"];
  type Position = Dtos["ConversationTextPosition"];
  type Result = Dtos["ReadConversationMessageResponse"];
  type Seek = Dtos["ConversationTextSeek"];
  type Ready = Pick<Extract<Result,{state:"ready"}>, "state" | "position" | "role" | "kind" | "text" | "next" | "extent">;
  type PageResult = Ready | Exclude<Result,{state:"ready"}>;
  type Target = {position: Position; seek?: Seek};
  export type MessageReader<Source = Locator> = (locator: Source, position: Position, signal: AbortSignal, seek?: Seek) => Promise<PageResult>;
</script>
<script lang="ts" generics="Source">
  import { tick, untrack } from "svelte";
  let {locator, read, active}: {locator?: Source | undefined; read?: MessageReader<Source> | undefined; active: boolean} = $props();
  const labels = {text:"Message", quote:"Quote", thinking:"Thinking", tool_call:"Tool call", tool_preview:"Tool output preview", tool_output:"Tool output", image:"Image"};
  const first: Position = {part:0, offset:0};
  let onScreen = $state(false);
  let targets = $state.raw<readonly Target[]>([{position: first}]);
  let index = $state(0);
  let retry = $state(0);
  let busyRetries = 0;
  let loaded = $state.raw<{source: Source; target: Target; page: Ready}>();
  const target = $derived(targets[index]!);
  const displayed = $derived(loaded?.source === locator ? loaded : undefined);
  const shown = $derived(displayed?.target === target ? displayed.page : undefined);
  let error = $state("");
  let busy = $state(false);
  const extent = $derived(shown?.extent);
  const partExtent = $derived(displayed?.target.position.part === target.position.part ? displayed.page.extent : undefined);
  const seekable = $derived(partExtent != null && partExtent.bytes > 8192);
  let jumping = $state(false);
  let byte = $state<number>();
  let byteInput: HTMLInputElement | undefined = $state();
  let jumpButton: HTMLButtonElement | undefined = $state();
  const validByte = $derived(byte !== undefined && Number.isSafeInteger(byte) && byte >= 0 && extent != null && byte < extent.bytes);

  function observe(node: HTMLElement) {
    const observer = new IntersectionObserver(([entry]) => {onScreen = !!entry?.isIntersecting;}, {rootMargin:"120px"});
    observer.observe(node);
    return {destroy:() => observer.disconnect()};
  }
  $effect(() => {
    const source = locator, at = target;
    void retry;
    if (!source || !read || !onScreen || !active) return;
    if (untrack(() => shown !== undefined)) {
      busy = false; error = ""; return;
    }
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    busy = true;
    error = "";
    void read(source, at.position, controller.signal, at.seek).then(result => {
      if (controller.signal.aborted) return;
      if (result.state === "ready") {
        busyRetries = 0;
        loaded = {source, target:at, page:result};
      } else if (result.state === "capacity" && result.kind === "readers_busy" && busyRetries < 3) {
        timer = setTimeout(() => retry++, 250 * 2 ** busyRetries++);
      } else {
        error = result.state === "source_changed" ? "The conversation changed. Reopen the message."
          : result.state === "capacity" ? "The host could not read this page yet."
          : result.state === "invalid_range" ? "That position is outside this message part." : "Message text unavailable.";
      }
    }).catch(problem => {if (!controller.signal.aborted) error = problem instanceof Error ? problem.message : "Could not read the message.";})
      .finally(() => {if (!controller.signal.aborted && timer === undefined) busy = false;});
    return () => {clearTimeout(timer); controller.abort();};
  });
  function go(position: Position, seek?: Seek) {
    if (busy) return;
    jumping = false;
    const next = targets[index + 1];
    if (!next || next.seek !== seek || next.position.part !== position.part || next.position.offset !== position.offset) {
      targets = [...targets.slice(0, index + 1), {position, ...(seek === undefined ? {} : {seek})}];
    }
    index++;
  }

  async function openJump() {
    if (busy || !extent) return;
    byte = extent.start;
    jumping = true;
    await tick();
    byteInput?.select();
  }
  async function closeJump() {
    jumping = false;
    await tick();
    jumpButton?.focus();
  }
  function cancelJump(event: KeyboardEvent) {
    if (event.key !== "Escape") return;
    event.preventDefault();
    event.stopPropagation();
    void closeJump();
  }
</script>
<section class="message-pages" use:observe aria-label="Long message">
  {#if locator && read}
    <header><span>{displayed ? displayed.page.role + " · " + labels[displayed.page.kind] : "Message"}</span>
      <nav aria-label="Message pages">
        <button aria-label="Previous message page" disabled={busy || index === 0} onclick={() => { jumping = false; index--; }}>←</button>
        {#if partExtent && seekable}
          <span>Part {target.position.part + 1} · Byte {partExtent.start.toLocaleString()} / {partExtent.bytes.toLocaleString()}</span>
        {:else}
          <span>Page {index+1}</span>
        {/if}
        <button aria-label="Next message page" disabled={busy || !shown?.next || !!error} onclick={() => { if (shown?.next) go(shown.next); }}>→</button>
        {#if seekable}
          <button type="button" disabled={busy || !extent} aria-expanded={jumping} bind:this={jumpButton} onclick={() => jumping ? closeJump() : openJump()}>Jump…</button>
          <button type="button" aria-label="End of message part" disabled={busy || shown?.next?.part !== target.position.part}
            onclick={() => go({part:target.position.part, offset:0}, "end")}>End</button>
        {/if}
      </nav>
    </header>
    {#if jumping && extent}
      <form aria-label="Jump to byte" onsubmit={event => {
        event.preventDefault();
        if (validByte && byte !== undefined) go({part: target.position.part, offset: byte}, "byte");
      }}>
        <label>Byte offset <input type="number" min="0" max={extent.bytes - 1} step="1" required bind:value={byte} bind:this={byteInput} onkeydown={cancelJump} /></label>
        <button disabled={!validByte || busy} onkeydown={cancelJump}>Go</button>
      </form>
    {/if}
    {#if error}<p role="status">{error} <button onclick={() => {busyRetries = 0; retry++;}}>Retry</button></p>
    {:else if shown}
      <pre>{shown.text || (shown.kind === "image" ? "Image attachment" : "No display text.")}</pre>
    {:else}<p role="status" class="reading"><span class="loading-mark" aria-hidden="true"></span>Reading message…</p>{/if}
  {:else}<p>Message exceeds the browser page limit.</p>{/if}
</section>
<style>
  .message-pages { min-width: 0; padding: .5lh 1ch; border-inline-start: 1px dotted var(--work-rail); }
  header, nav, form { display: flex; flex-wrap: wrap; align-items: center; gap: 1ch; }
  header { justify-content: space-between; color: var(--muted); }
  header > span { text-transform: capitalize; }
  button { padding: .1lh 1ch; }
  p { color: var(--muted); }
  .reading { min-block-size: 3lh; }
  form { margin-block-start: .5lh; }
  input { inline-size: 12ch; }
  pre { margin: .5lh 0 0; max-height: 26lh; overflow: auto; font: inherit; white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
