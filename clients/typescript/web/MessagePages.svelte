<script module lang="ts">
  import type { Dtos } from "../src/index.ts";
  type Locator = Dtos["ConversationMessageLocator"];
  type Position = Dtos["ConversationTextPosition"];
  type Result = Dtos["ReadConversationMessageResponse"];
  type Ready = Pick<Extract<Result,{state:"ready"}>, "state" | "position" | "role" | "kind" | "text" | "next">;
  type PageResult = Ready | Exclude<Result,{state:"ready"}>;
  export type MessageReader<Source = Locator> = (locator: Source, position: Position, signal: AbortSignal) => Promise<PageResult>;
</script>
<script lang="ts" generics="Source">
  import { untrack } from "svelte";
  let {locator, read, active}: {locator?: Source | undefined; read?: MessageReader<Source> | undefined; active: boolean} = $props();
  const labels = {text:"Message", quote:"Quote", thinking:"Thinking", tool_call:"Tool call", tool_preview:"Tool output preview", tool_output:"Tool output", image:"Image"};
  const first: Position = {part:0, offset:0};
  let onScreen = $state(false);
  let positions = $state.raw<Position[]>([first]);
  let index = $state(0);
  let retry = $state(0);
  let busyRetries = 0;
  let loaded = $state.raw<{source: Source; page: Ready}>();
  const shown = $derived(loaded?.source === locator ? loaded?.page : undefined);
  let error = $state("");
  let busy = $state(false);
  const position = $derived(positions[index]!);

  function observe(node: HTMLElement) {
    const observer = new IntersectionObserver(([entry]) => {onScreen = !!entry?.isIntersecting;}, {rootMargin:"120px"});
    observer.observe(node);
    return {destroy:() => observer.disconnect()};
  }
  $effect(() => {
    const source = locator, at = position;
    void retry;
    if (!source || !read || !onScreen || !active) return;
    if (untrack(() => shown?.position.part === at.part && shown.position.offset === at.offset)) {
      busy = false; error = ""; return;
    }
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    busy = true;
    error = "";
    void read(source, at, controller.signal).then(result => {
      if (controller.signal.aborted) return;
      if (result.state === "ready") {
        busyRetries = 0;
        loaded = {source, page:result};
      } else if (result.state === "capacity" && result.kind === "readers_busy" && busyRetries < 3) {
        timer = setTimeout(() => retry++, 250 * 2 ** busyRetries++);
      } else {
        error = result.state === "source_changed" ? "The conversation changed. Reopen the message."
          : result.state === "capacity" ? "The host could not read this page yet." : "Message text unavailable.";
      }
    }).catch(problem => {if (!controller.signal.aborted) error = problem instanceof Error ? problem.message : "Could not read the message.";})
      .finally(() => {if (!controller.signal.aborted && timer === undefined) busy = false;});
    return () => {clearTimeout(timer); controller.abort();};
  });
  function next() {
    if (!shown?.next || busy) return;
    if (!positions[index+1]) positions = [...positions, shown.next];
    index++;
  }
</script>
<section class="message-pages" use:observe aria-label="Long message">
  {#if locator && read}
    <header><span>{shown ? shown.role + " · " + labels[shown.kind] : "Message"}</span>
      <nav aria-label="Message pages">
        <button aria-label="Previous message page" disabled={busy || index === 0} onclick={() => index--}>←</button>
        <span>Page {index+1}</span>
        <button aria-label="Next message page" disabled={busy || !shown?.next || !!error} onclick={next}>→</button>
      </nav>
    </header>
    {#if error}<p role="status">{error} <button onclick={() => {busyRetries = 0; retry++;}}>Retry</button></p>
    {:else if shown && shown.position.part === position.part && shown.position.offset === position.offset}
      <pre>{shown.text || (shown.kind === "image" ? "Image attachment" : "No display text.")}</pre>
    {:else}<p role="status">Reading message…</p>{/if}
  {:else}<p>Message exceeds the browser page limit.</p>{/if}
</section>
<style>
  .message-pages { min-width: 0; padding: .5lh 1ch; border-inline-start: 1px dotted var(--work-rail); }
  header, nav { display: flex; align-items: center; gap: 1ch; }
  header { justify-content: space-between; color: var(--muted); }
  header > span { text-transform: capitalize; }
  button { padding: .1lh 1ch; }
  p { color: var(--muted); }
  pre { margin: .5lh 0 0; max-height: 26lh; overflow: auto; font: inherit; white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
