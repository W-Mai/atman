<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import type { Dtos, JsonValue } from "../src/index.ts";
  import PreviewBlockView from "./PreviewBlockView.svelte";
  import {
    getCachedPreviewBlock,
    interactPreviewWithRefresh,
    previewInteractiveStateKey,
    setCachedPreviewBlock,
    type InteractPreviewBlock,
    type PreviewBlockRef,
    type ReadPreviewBlock,
  } from "./preview-blocks.ts";

  let {
    ref,
    scope,
    read,
    interact,
    active,
    visible,
  }: {
    ref: PreviewBlockRef;
    scope?: string | undefined;
    read: ReadPreviewBlock;
    interact?: InteractPreviewBlock | undefined;
    active: boolean;
    visible: boolean;
  } = $props();

  let seen = $state(false);
  let collapsed = $state(false);
  let loaded = $state.raw<Dtos["FlowPreviewBlockResponse"] | undefined>(untrack(() => getCachedPreviewBlock(ref, scope)));
  let busy = $state(false);
  let error = $state<string>();
  let attempts = $state(0);
  let alive = true;
  const destroyController = new AbortController();

  onDestroy(() => {
    alive = false;
    destroyController.abort();
  });

  function watch(node: HTMLElement) {
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) seen = true;
      },
      { rootMargin: "200px 0px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }

  $effect(() => {
    const target = ref;
    const cacheScope = scope;
    const cached = getCachedPreviewBlock(target, cacheScope);
    if (cached) {
      loaded = cached;
      error = undefined;
      busy = false;
      return;
    }
    loaded = undefined;
    error = undefined;
    busy = false;
    if (!seen || !active || !visible || collapsed) return;
    attempts;
    const controller = new AbortController();
    busy = true;
    void read(target.projectId, target.topicId, target.blockId, controller.signal)
      .then((response) => {
        if (controller.signal.aborted) return;
        setCachedPreviewBlock(target, response, cacheScope);
        loaded = response;
      })
      .catch((err) => {
        if (controller.signal.aborted) return;
        error = err instanceof Error && err.message ? err.message : "Could not load preview artifact.";
      })
      .finally(() => {
        if (!controller.signal.aborted) busy = false;
      });
    return () => controller.abort();
  });

  const payloadTitle = $derived.by(() => {
    const raw = (loaded?.block.payload as Record<string, unknown> | undefined)?.title;
    return typeof raw === "string" && raw.trim() ? raw.trim() : undefined;
  });
  const heading = $derived(payloadTitle ?? ref.title ?? loaded?.topic_title ?? ref.topicId);
  const kind = $derived(loaded?.block.kind ?? ref.kind ?? "preview");
  const hasMarkdownContent = $derived.by(() => {
    if (!loaded || loaded.block.kind !== "markdown") return true;
    const raw = (loaded.block.payload as Record<string, unknown> | undefined)?.content;
    return typeof raw === "string" && raw.trim().length > 0;
  });
  const showKindBadge = $derived(!(kind === "markdown" && !hasMarkdownContent));

  async function handleInteract(
    action: string,
    payload: Readonly<Record<string, JsonValue>>,
  ): Promise<Dtos["FlowPreviewInteractResponse"]> {
    if (!interact || !loaded?.interaction_token) {
      throw new Error("Interactive controls are only active inline inside a live session conversation.");
    }
    const target = ref;
    const cacheScope = scope;
    return interactPreviewWithRefresh({
      target,
      scope: cacheScope,
      interactionToken: loaded.interaction_token,
      action,
      payload,
      interact,
      read,
      isAlive: () => alive,
      createRefreshSignal: () => destroyController.signal,
      onRefreshed: (refreshed) => {
        if (ref.projectId === target.projectId && ref.topicId === target.topicId && ref.blockId === target.blockId) {
          loaded = refreshed;
        }
      },
    });
  }
</script>

<section class="preview-card" aria-label={`Preview: ${heading}`} {@attach watch}>
  <header class="preview-card-head">
    <span class="preview-badge">{showKindBadge ? `▣ ${kind}` : "▣"}</span>
    <strong class="preview-title">{heading}</strong>
    <span class="preview-topic">{ref.topicId}</span>
    <span class="preview-head-actions">
      {#if error}
        <button type="button" onclick={() => { attempts += 1; }}>Retry</button>
      {/if}
      <button type="button" aria-expanded={!collapsed} onclick={() => { collapsed = !collapsed; }}>
        {collapsed ? "Expand" : "Collapse"}
      </button>
    </span>
  </header>

  {#if visible && !collapsed}
    {#if loaded}
      {@const token = loaded.interaction_token ?? undefined}
      <PreviewBlockView
        block={loaded.block}
        title={heading}
        stateKey={previewInteractiveStateKey(ref, scope)}
        interactionToken={token}
        oninteract={interact && token ? handleInteract : undefined}
      />
    {:else if error}
      <div class="preview-card-status error" role="status">{error}</div>
    {:else}
      <div class="preview-card-status" role="status">{busy ? "Loading preview…" : "Waiting to load preview…"}</div>
    {/if}
  {/if}
</section>

<style>
  .preview-card { margin-block: .35rem; border: 1px solid var(--line); border-inline-start: 2px solid var(--accent); background: var(--surface); min-width: 0; }
  .preview-card-head { display: flex; flex-wrap: wrap; align-items: center; gap: .5ch 1ch; padding: .3lh 1ch; border-bottom: 1px solid var(--line); background: var(--band); font-size: var(--fs-xs); }
  .preview-badge { color: var(--accent); font-weight: 700; text-transform: lowercase; }
  .preview-title { color: var(--heading); min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .preview-topic { color: var(--muted); flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .preview-head-actions { display: inline-flex; gap: .5ch; }
  .preview-head-actions button { padding: .1lh .7ch; border: 0; border-radius: 0; background: transparent; color: var(--muted); font: inherit; cursor: pointer; }
  .preview-head-actions button:is(:hover, :focus-visible) { color: var(--accent); background: var(--work-hover); }
  .preview-card-status { padding: .6lh 1.2ch; color: var(--muted); font-size: var(--fs-xs); }
  .preview-card-status.error { color: var(--danger); }
</style>
