<script lang="ts">
  import { onDestroy } from "svelte";
  import type { AtmanClient, Dtos } from "../src/index.ts";
  import PreviewBlockView from "./PreviewBlockView.svelte";
  import WorkMark from "./WorkMark.svelte";

  let {
    api,
    projectRoot,
    current,
  }: {
    api: AtmanClient;
    projectRoot: string;
    current: () => boolean;
  } = $props();

  let topics = $state.raw<readonly Dtos["PreviewTopicSummaryDto"][]>([]);
  let projectId = $state<string>();
  let projectName = $state<string>();
  let selectedId = $state<string>();
  let topic = $state.raw<Dtos["ProjectPreviewTopicResponse"]>();
  let filter = $state("");
  let loadingTopics = $state(false);
  let loadingTopic = $state(false);
  let problem = $state("");
  let listController: AbortController | undefined;
  let topicController: AbortController | undefined;

  const filteredTopics = $derived(
    topics.filter((row) => {
      const q = filter.trim().toLowerCase();
      if (!q) return true;
      return row.title.toLowerCase().includes(q) || row.id.toLowerCase().includes(q);
    }),
  );

  onDestroy(() => {
    listController?.abort();
    topicController?.abort();
  });

  async function loadTopics() {
    if (!current()) return;
    listController?.abort();
    const controller = listController = new AbortController();
    loadingTopics = true;
    problem = "";
    try {
      const res = await api.listProjectPreviews(projectRoot, { signal: controller.signal });
      if (controller.signal.aborted || !current()) return;
      projectId = res.project_id ?? undefined;
      projectName = res.project_name ?? undefined;
      topics = res.topics;
      if (selectedId && topics.some((t) => t.id === selectedId)) {
        if (projectId) void loadTopic(projectId, selectedId);
      } else if (topics[0] && projectId) {
        selectedId = topics[0].id;
        void loadTopic(projectId, topics[0].id);
      } else {
        selectedId = undefined;
        topic = undefined;
      }
    } catch (err) {
      if (controller.signal.aborted) return;
      topics = [];
      projectId = undefined;
      projectName = undefined;
      selectedId = undefined;
      topic = undefined;
      problem = err instanceof Error && err.message ? err.message : "Could not load project previews.";
    } finally {
      if (listController === controller) loadingTopics = false;
    }
  }

  async function loadTopic(pid: string, tid: string) {
    if (!current()) return;
    topicController?.abort();
    const controller = topicController = new AbortController();
    selectedId = tid;
    loadingTopic = true;
    problem = "";
    try {
      const res = await api.readProjectPreviewTopic(pid, tid, { signal: controller.signal });
      if (controller.signal.aborted || !current()) return;
      topic = res;
    } catch (err) {
      if (controller.signal.aborted) return;
      topic = undefined;
      problem = err instanceof Error && err.message ? err.message : "Could not load preview topic.";
    } finally {
      if (topicController === controller) loadingTopic = false;
    }
  }

  $effect(() => {
    projectRoot;
    topicController?.abort();
    topics = [];
    projectId = undefined;
    projectName = undefined;
    selectedId = undefined;
    topic = undefined;
    void loadTopics();
  });
</script>

<div class="preview-browser">
  <div class="browser-bar">
    <input type="search" aria-label="Filter preview topics" placeholder="Filter preview topics…" bind:value={filter} />
    <button type="button" disabled={loadingTopics} onclick={() => void loadTopics()}>Refresh</button>
  </div>

  {#if problem}
    <p class="browser-error" role="alert">{problem}</p>
  {/if}

  {#if loadingTopics && topics.length === 0}
    <p class="browser-muted" role="status"><WorkMark running /> Loading previews…</p>
  {:else if topics.length === 0}
    <p class="browser-muted">No previews pushed for this project yet. Use <code>preview.push</code> in a conversation to publish Markdown, Mermaid, HTML, Diff, or Image artifacts inline.</p>
  {:else}
    <div class="topic-list" aria-label="Preview topics">
      {#each filteredTopics as row (row.id)}
        <button
          type="button"
          class="topic-row"
          aria-current={selectedId === row.id ? "true" : undefined}
          onclick={() => { if (projectId) void loadTopic(projectId, row.id); }}
        >
          <span class="topic-title">{row.title}</span>
          <span class="topic-meta">{row.block_count} {row.block_count === 1 ? "block" : "blocks"}</span>
        </button>
      {:else}
        <p class="browser-muted">No matching topics.</p>
      {/each}
    </div>

    {#if loadingTopic}
      <p class="browser-muted" role="status"><WorkMark running /> Loading topic…</p>
    {:else if topic}
      <section class="topic-detail" aria-label={topic.title}>
        <header class="topic-header">
          <strong>{topic.title}</strong>
          <small>{projectName ?? topic.project_id} · {topic.id} · {topic.blocks.length} {topic.blocks.length === 1 ? "block" : "blocks"}</small>
        </header>
        <div class="topic-blocks">
          {#each topic.blocks as block, idx (block.id)}
            {@const blockTitle = typeof (block.payload as Record<string, unknown> | undefined)?.title === "string" && String((block.payload as Record<string, unknown>).title).trim()
              ? String((block.payload as Record<string, unknown>).title).trim()
              : `${topic.title} #${idx + 1}`}
            <article class="topic-block">
              <div class="block-meta">
                <span class="block-kind">▣ {block.kind}</span>
                <span>#{idx + 1} · {block.id}</span>
              </div>
              <PreviewBlockView {block} title={blockTitle} />
            </article>
          {/each}
        </div>
      </section>
    {/if}
  {/if}
</div>

<style>
  .preview-browser { display: grid; gap: 10px; min-width: 0; }
  .browser-bar { display: flex; gap: 1ch; align-items: center; }
  .browser-bar input { flex: 1; min-width: 0; }
  .browser-muted { margin: 0; color: var(--muted); font-size: var(--fs-xs); }
  .browser-error { margin: 0; color: var(--danger); font-size: var(--fs-xs); }
  .topic-list { display: grid; gap: 2px; max-height: 14lh; overflow: auto; border: 1px solid var(--line); background: var(--surface); }
  .preview-browser .topic-row { display: flex; align-items: center; justify-content: space-between; gap: 1ch; width: 100%; padding: .35lh 1ch; border: 0; background: transparent; text-align: start; }
  .preview-browser .topic-row[aria-current="true"] { background: var(--tab-on); color: var(--accent); border-inline-start: 2px solid var(--accent); }
  .topic-title { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .topic-meta { color: var(--muted); font-size: var(--fs-xs); white-space: nowrap; }
  .topic-detail { display: grid; gap: 10px; min-width: 0; }
  .topic-header { display: grid; gap: 2px; padding-bottom: 6px; border-bottom: 1px solid var(--line); }
  .topic-header strong { color: var(--heading); }
  .topic-header small { color: var(--muted); font-size: var(--fs-xs); }
  .topic-blocks { display: grid; gap: 12px; min-width: 0; }
  .topic-block { border: 1px solid var(--line); background: var(--surface); min-width: 0; }
  .block-meta { display: flex; align-items: center; justify-content: space-between; padding: .25lh 1ch; border-bottom: 1px solid var(--line); background: var(--band); color: var(--muted); font-size: var(--fs-xs); }
  .block-kind { color: var(--accent); font-weight: 700; }
</style>
