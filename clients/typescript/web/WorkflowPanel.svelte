<script lang="ts">
  import { flushSync, onDestroy, onMount, untrack, tick } from "svelte";
  import { ClientError, RemoteError, type Dtos } from "../src/index.ts";
  import { fitMetrics, metricNumber, workflowMetrics, workflowBlocks, workflowShows, type WorkflowObservation, type WorkflowReview } from "./workflow.ts";
  import WorkflowPanel from "./WorkflowPanel.svelte";
  import WorkMark from "./WorkMark.svelte";

  let { observation, active, visible = true, anchor, workflowReview, reader }: {
    visible?: boolean;
    reader?: {initial: ReadingState; close: () => void};
    workflowReview: WorkflowReview; observation: WorkflowObservation; active: boolean; anchor?: (node: HTMLElement) => void;
  } = $props();

  type Node = Dtos["ConversationWorkflowNode"];
  type Report = Extract<Dtos["ReadConversationWorkflowResponse"], { state: "ready" }>;
  type Section = "Source" | "Arguments" | "Result" | "Permission";
  type ReadingState = {
    structure: boolean; lanes: boolean; metrics: boolean; collapsed: Set<string>;
    groups: string[]; closedGroups: string[]; selected: string | undefined; section: Section; sourceDetails: boolean;
    report: Report | undefined; sampledAt: number;
  };
  const seed = untrack(() => reader?.initial);
  const sections = { Arguments: "{ }", Result: "↳", Permission: "!", Source: "#" } as const;
  const sectionNames = Object.keys(sections) as Section[];
  const statusGlyph = { pending: "○", running: "⠋", ok: "✓", error: "×", cancelled: "⊘", empty: "·" };
  const approvalGlyph = {pending: "◷", approved: "✓", denied: "⊘"};
  const statusName = { pending: "Pending", running: "Running", ok: "Completed", error: "Failed", cancelled: "Cancelled", empty: "Empty" };
  let shown = $state(true);
  let onScreen = $state(false);
  let structure = $state(seed?.structure ?? false);
  let lanes = $state(seed?.lanes ?? false);
  let metrics = $state(seed?.metrics ?? false);
  let wide = $state(false);
  let treeColumns = $state(0);
  let opened = $state.raw<ReadingState>();
  let opener: HTMLButtonElement | undefined;
  const fullscreen = $derived(!!reader);
  let pageVisible = $state(document.visibilityState === "visible");
  const presented = $derived(active && pageVisible && !opened && (fullscreen || (visible && onScreen)));
  let modal = $state<HTMLDialogElement>();
  let inspector = $state<HTMLElement>();
  let slot = $state<HTMLDivElement>();
  let collapsed = $state.raw(seed?.collapsed ?? new Set<string>());
  let groups = $state.raw<string[]>(seed?.groups ?? []);
  let closedGroups = $state.raw<string[]>(seed?.closedGroups ?? []);
  let selected = $state<string | undefined>(seed?.selected);
  let section = $state<Section>(seed?.section ?? "Source");
  let sourceDetails = $state(seed?.sourceDetails ?? false);
  let report = $state.raw<Report | undefined>(seed?.report);
  let notice = $state("");
  let noticeRetryable = $state(true);
  let busy = $state(false);
  let retry = $state(0);
  let offset = $state(0);
  let received = "";
  let loadedMode = "";
  let issued: AbortController | undefined;
  let busyTimer: ReturnType<typeof setTimeout> | undefined;
  let attempts = 0;
  let sampledAt = $state(seed?.sampledAt ?? 0);
  let now = $state(seed ? Date.now() : 0);
  onDestroy(() => clearTimeout(busyTimer));
  const requestedNode = $derived(report?.supports_inspection ? selected : undefined);
  const compact = $derived(!structure && !fullscreen && !groups.length && !collapsed.size && !lanes);
  const mode = $derived(JSON.stringify([structure, compact, groups, closedGroups, structure ? null : requestedNode]));
  const version = $derived(observation.locator.source.cursor.digest);
  const desired = $derived(shown ? JSON.stringify([mode, version, offset, retry, requestedNode]) : JSON.stringify(["heading", version, retry]));
  let heading = $state.raw<{version:string; summary:Report["summary"]}>();
  const blocks = $derived(workflowBlocks(report?.rows ?? [], collapsed, lanes && report?.rows.length === report?.total ? treeColumns : 0));
  let shortcut = $state.raw<{node: Node; digest: string}>();
  const detail = $derived(report?.inspector?.node.id === selected ? report?.inspector : undefined);
  const inspected = $derived(detail?.node ?? report?.rows.find(row => !row.completed_group && row.id === selected) ??
    (report?.last_tool?.id === selected ? report?.last_tool : undefined) ??
    (shortcut?.digest === version && shortcut.node.id === selected ? shortcut.node : undefined));
  const review = $derived(active && report?.locator.source.cursor.digest === version && detail?.pending_user_request
    ? workflowReview(detail.pending_user_request) : undefined);
  const foldedPath = $derived(!!inspected && !workflowShows(blocks, inspected.id));
  const stats = $derived(heading?.summary ?? report?.summary);
  let columns = $state(0);
  let headerBudget = $state(0);
  const metricsView = $derived(stats && workflowMetrics(stats));
  const headerFields = $derived(metricsView ? fitMetrics(metricsView.fields, headerBudget) : []);
  const footerFields = $derived(metricsView ? fitMetrics(metricsView.fields, columns - 2) : []);
  function measureHeader(node: HTMLElement) {
    const title = node.querySelector(".heading")!;
    const controls = node.querySelector("nav")!;
    const observer = new ResizeObserver(() => {
      const cell = parseFloat(getComputedStyle(node).columnGap);
      if (!(cell > 0)) return;
      const width = node.getBoundingClientRect().width;
      columns = Math.floor(width / cell);
      // Two flex gaps and the metrics button’s two columns of internal padding.
      headerBudget = Math.floor((width - title.getBoundingClientRect().width - controls.getBoundingClientRect().width) / cell) - 4;
    });
    for (const element of [node, title, controls]) observer.observe(element);
    return { destroy: () => observer.disconnect() };
  }

  let animateHere = $state(false);
  onMount(() => {
    const preference = matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => {
      pageVisible = document.visibilityState === "visible";
      animateHere = !preference.matches && pageVisible;
    };
    update();
    preference.addEventListener("change", update);
    document.addEventListener("visibilitychange", update);
    return () => { preference.removeEventListener("change", update); document.removeEventListener("visibilitychange", update); };
  });
  let displayed = $state.raw<readonly number[]>([]);
  let previous: readonly number[] = [];
  let sourceKey = "";
  let motionFrame = 0;
  let moving = false;
  onDestroy(() => cancelAnimationFrame(motionFrame));
  $effect(() => {
    const current = stats;
    const enabled = presented && animateHere && observation.animateMetrics && current?.status === "running";
    if (!metricsView) return;
    const key = observation.key + "/" + metricsView.policy;
    const next = metricsView.values;
    if (key === sourceKey && moving === enabled && next.every((n, i) => n === previous[i])) return;
    cancelAnimationFrame(motionFrame);
    const start = untrack(() => displayed);
    const animate = enabled && moving && key === sourceKey && next.every((n, i) => n >= previous[i]!);
    moving = !!enabled;
    sourceKey = key;
    previous = next;
    if (!animate) { displayed = next; return; }
    const began = performance.now();
    function draw(now: number) {
      const t = Math.min(1, (now - began) / 320);
      displayed = next.map((value, i) => Math.round(value - (value - start[i]!) * (1 - t) ** 3));
      if (t < 1) motionFrame = requestAnimationFrame(draw);
    }
    motionFrame = requestAnimationFrame(draw);
  });

  const measurements = $derived(stats ? [["Nodes",stats.nodes],["Tools",stats.tools],["Calls",stats.calls],["Input",stats.input],["Output",stats.output],["Cache read",stats.cache_read],["Added",stats.insertions],["Removed",stats.deletions]] as const : []);

  $effect(() => {
    if (!presented || stats?.status !== "running") return;
    const timer = setInterval(() => now = Date.now(), 1000);
    return () => clearInterval(timer);
  });

  function observe(element: HTMLElement) {
    const observer = new IntersectionObserver(([entry]) => { onScreen = entry?.isIntersecting ?? false; }, { rootMargin: "160px" });
    const receive = (event: Event) => {
      const detail = (event as CustomEvent<{node: Node; digest: string}>).detail;
      if (!active || opened || detail.digest !== version) return;
      shown = true;
      if (selected === detail.node.id) { selected = undefined; shortcut = undefined; return; }
      element.scrollIntoView({block:"nearest"});
      void inspect(detail.node, detail.digest);
    };
    element.addEventListener("atman-workflow-tool", receive);
    observer.observe(element);
    return { destroy: () => { observer.disconnect(); element.removeEventListener("atman-workflow-tool", receive); } };
  }
  function measure(element: HTMLElement) {
    const tree = element.querySelector<HTMLElement>(".tree")!;
    const viewport = element.closest<HTMLElement>("dialog, .content");
    const observer = new ResizeObserver(() => {
      const style = getComputedStyle(element);
      wide = style.getPropertyValue("--workflow-wide").trim() === "1";
      // The row gap is one character; only the graph column is available to its branches.
      const cell = parseFloat(style.rowGap);
      treeColumns = cell > 0 ? Math.floor(tree.clientWidth / cell) : 0;
      if (viewport) {
        const headerOffset = viewport.classList.contains("content") ? 40 : 0;
        const available = (viewport instanceof HTMLDialogElement ? parseFloat(getComputedStyle(viewport).maxHeight) : viewport.clientHeight) - headerOffset;
        if (available > 0) element.style.setProperty("--workflow-viewport", available + "px");
      }
    });
    observer.observe(element);
    observer.observe(tree);
    if (viewport) observer.observe(viewport);
    return { destroy: () => observer.disconnect() };
  }

  function scrollInspector(node: HTMLElement) {
    const wheel = (event: WheelEvent) => {
      if (!wide || event.ctrlKey || event.shiftKey || !event.deltaY || !(event.target instanceof Element)) return;
      const body = node.querySelector<HTMLElement>(".detail-content");
      if (!body || body.contains(event.target) || body.scrollHeight <= body.clientHeight) return;
      const unit = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? parseFloat(getComputedStyle(body).lineHeight)
        : event.deltaMode === WheelEvent.DOM_DELTA_PAGE ? body.clientHeight : 1;
      event.preventDefault();
      body.scrollTop += event.deltaY * unit;
    };
    node.addEventListener("wheel", wheel, {passive:false});
    return {destroy: () => node.removeEventListener("wheel", wheel)};
  }

  // Allow one in-flight snapshot to finish as the journal grows, then catch up to the newest receipt.
  $effect(() => {
    const key = desired;
    if (!presented) return;
    const timer = setTimeout(() => { if (key === desired) void refresh(); }, report ? 120 : 0);
    return () => clearTimeout(timer);
  });
  $effect(() => {
    if (!presented) return;
    return () => { issued?.abort(); issued = undefined; busy = false; };
  });

  async function refresh() {
    if (!presented || issued || received === desired) return;
    const headerOnly = !shown;
    if (headerOnly && (heading?.version ?? report?.locator.source.cursor.digest) === version) return;
    const key = desired, layout = mode, source = version, inspect = requestedNode;
    clearTimeout(busyTimer);
    const request = new AbortController();
    issued = request;
    busy = true;
    notice = "";
    noticeRetryable = true;
    // Append only to rows from exactly the same snapshot and presentation.
    const start = report?.locator.source.cursor.digest === source && loadedMode === layout ? offset : 0;
    try {
      const result = await observation.read(headerOnly ? {locator:observation.locator,structure:false,compact:true,offset:0,expanded_groups:[],
        ...(report?.supports_summary_only ? {summary_only:true} : {})} : { locator: observation.locator, structure, compact,
        expanded_groups: groups, offset: start, ...(closedGroups.length && report?.supports_inspection ? {collapsed_groups:closedGroups} : {}), ...(inspect ? { inspect } : {}) }, request.signal);
      if (request.signal.aborted || headerOnly !== !shown || (!headerOnly && (layout !== mode || inspect !== requestedNode))) return;
      received = key;
      if (result.state === "ready") {
        attempts = 0;
        sampledAt = now = Date.now();
        if (headerOnly) { heading = {version:source, summary:result.summary}; return; }
        heading = undefined;
        const previous = start ? report?.rows.slice(0, start) ?? [] : [];
        report = previous.length ? { ...result, rows: [...previous, ...result.rows] } : result;
        loadedMode = layout;
        if (start !== offset) offset = start;
      } else {
        if (result.state === "capacity" && result.kind === "readers_busy" && attempts < 3) {
          busyTimer = setTimeout(() => { if (presented && desired === key) retry++; }, 300 * 2 ** attempts++);
        }
        notice = result.state === "capacity" ? result.kind === "readers_busy" ? "Host is busy." : "Workflow exceeds the host read limit."
          : result.state === "source_changed" ? "Conversation changed." : "Workflow unavailable.";
        noticeRetryable = result.state !== "unavailable";
      }
    } catch (error) {
      if (!request.signal.aborted) {
        if ((error instanceof RemoteError && error.code === -32601) || (error instanceof ClientError && error.kind === "capability")) {
          notice = "Workflow unavailable on this host.";
          noticeRetryable = false;
        } else {
          notice = error instanceof Error ? error.message : "Workflow unavailable.";
          noticeRetryable = true;
        }
        received = key;
      }
    } finally {
      if (issued === request) {
        issued = undefined;
        busy = false;
        if (presented && key !== desired) void refresh();
      }
    }
  }

  function toggleStructure(element: HTMLElement) {
    anchor?.(element); structure = !shown || !structure; shown = true; offset = 0;
  }
  function groupOpen(node: Node) {
    if (closedGroups.includes(node.id)) return false;
    return groups.includes(node.id) || node.group_open === true;
  }
  function toggleNode(node: Node, element: HTMLElement) {
    anchor?.(element);
    if (node.completed_group) {
      if (groupOpen(node)) {
        groups = groups.filter(id => id !== node.id);
        if (report?.supports_inspection) closedGroups = [...closedGroups.slice(-63), node.id];
      } else {
        closedGroups = closedGroups.filter(id => id !== node.id);
        if (groups.length < 64) groups = [...groups, node.id];
      }
      offset = 0;
    } else {
      const next = new Set(collapsed);
      if (!next.delete(node.id)) next.add(node.id);
      collapsed = next;
    }
  }
  async function inspect(node: Node, digest = report?.locator.source.cursor.digest ?? version, tab?: Section) {
    selected = node.id;
    shortcut = {node, digest};
    section = tab ?? (node.permission === "Denied" || node.permission === "Pending" ? "Permission"
      : node.status === "error" ? "Result" : node.kind === "ToolCall" ? "Arguments" : "Source");
    await tick();
    if (!wide) inspector?.scrollIntoView({ block: "nearest" });
  }
  function expand(trigger: HTMLButtonElement) {
    if (reader || !modal || modal.open) return;
    opener = trigger;
    flushSync(() => { opened = {structure, lanes, metrics, collapsed, groups, closedGroups, selected, section, sourceDetails, sampledAt,
      report: report?.locator.source.cursor.digest === version ? report : undefined}; });
    modal.showModal();
  }

  function returnTarget() {
    return opener?.isConnected && !opener.closest("[inert], [hidden]") ? opener :
      slot?.closest("article.work")?.querySelector<HTMLButtonElement>(".work-toggle");
  }

  const readerReview: WorkflowReview = id => workflowReview(id) && (() => {
    const review = workflowReview(id);
    const trigger = returnTarget();
    if (!review || !trigger || !active) return;
    modal?.close();
    review(trigger);
  });
  function badgeClick(node: Node, trigger: HTMLButtonElement) {
    const id = node.approval_badge?.pending_user_request;
    const live = active && report?.locator.source.cursor.digest === version && id ? workflowReview(id) : undefined;
    if (live) void reviewPermission(trigger, live);
    else void inspect(node, undefined, "Permission");
  }
  function reviewPermission(trigger: HTMLButtonElement, open = review) {
    open?.(trigger);
  }
  function closeModal() {
    if (modal?.open) return;
    opened = undefined;
    if (active && !document.querySelector("dialog:modal")) returnTarget()?.focus({preventScroll: true});
    opener = undefined;
  }
  $effect(() => { if (!active && opened && modal?.open) modal.close(); });
  function identity(value: string) {
    const chars = Array.from(value);
    return sourceDetails || chars.length <= 19 ? value : chars.slice(0,8).join("") + "…" + chars.slice(-8).join("");
  }
  function toggleMetrics() { metrics = !shown || !metrics; shown = true; }
  function seconds(s: number) {
    if (s < 60) return s + "s";
    if (s < 3600) return Math.floor(s / 60) + "m" + s % 60 + "s";
    if (s < 86400) return Math.floor(s / 3600) + "h" + Math.floor(s % 3600 / 60) + "m";
    return Math.floor(s / 86400) + "d" + Math.floor(s % 86400 / 3600) + "h";
  }
  function elapsed(ms: number, precise = false) {
    return ms < 1000 ? ms + "ms" : precise ? (ms / 1000).toFixed(3) + "s" : seconds(Math.floor(ms / 1000));
  }
</script>

{#snippet line(node: Node, base = 0)}
  {@const group = node.completed_group > 0}
  {@const expanded = group ? groupOpen(node) : !collapsed.has(node.id)}
  {@const branch = group || node.has_children}
  {@const wire = " " + node.connector.slice(base * 2)}
  <div class="node" class:current={node.current ?? false} class:selected={!group && inspected?.id === node.id}>
    <span class="wire" aria-hidden="true">{branch ? wire.slice(0, -1) : wire}</span>
    {#if branch}
      <button class="branch" title={expanded ? "Hide descendants" : "Show descendants"} aria-label={(expanded ? "Collapse " : "Expand ") + node.label}
        aria-expanded={expanded} onclick={e => toggleNode(node, e.currentTarget)}>{expanded ? "−" : "+"}</button>
    {:else}<span class="spacer"></span>{/if}
    <button class="pick" tabindex={group ? -1 : 0} title={group ? "Completed operations" : node.kind + " · " + statusName[node.status] + " · " + node.label}
      onclick={e => group ? toggleNode(node, e.currentTarget) : inspect(node)}>
      <span class="glyph" data-status={node.status} aria-label={statusName[node.status]}>
        {#if node.status === "running"}<WorkMark running={presented} />{:else}{statusGlyph[node.status]}{/if}
      </span>
      <span class="label">{#if group}{node.completed_group}<span class="visually-hidden"> completed</span>{:else}{node.label}{/if}</span>
    </button>
    {#if !group}
      {@const badge = node.approval_badge}
      {#if badge}
        {@const label = (badge.grouped ? "Grouped permission" : "Permission") + " · " + badge.state}
        <button class="audit" data-approval={badge.state} title={label} aria-label={label + " · " + node.label}
          onclick={e => badgeClick(node, e.currentTarget)}>{approvalGlyph[badge.state]}{badge.grouped ? "Ⓖ" : ""}</button>
      {/if}
      {#if node.elapsed_ms != null}<button class="time" tabindex="-1" title={elapsed(node.elapsed_ms, true)} onclick={() => inspect(node)}>{elapsed(node.elapsed_ms)}</button>{/if}
    {/if}
  </div>
{/snippet}

{#snippet outline(items: ReturnType<typeof workflowBlocks>, base = 0)}
  {#each items as block ("row" in block ? (block.row.completed_group ? "group:" : "node:") + block.row.id : "lanes:" + block.key)}
    {#if "row" in block}{@render line(block.row, base)}
    {:else}
      <div class="lanes" style:grid-template-columns={'repeat(' + block.lanes.length + ', minmax(0, 1fr))'}>
        {#each block.lanes as column}<div>{@render outline(column, block.baseDepth)}</div>{/each}
      </div>
      {#if block.join}<span class="wire" aria-hidden="true"> └─┴─</span>{/if}
    {/if}
  {/each}
{/snippet}

{#snippet counters(footer: boolean)}
  {@const fields = footer ? footerFields : headerFields}
  {#if metricsView && fields.length}
    <button class="totals" class:footer tabindex="-1" title="Workflow metrics" onclick={toggleMetrics}>
      {#each fields as field (field.index)}
        {@const n = displayed[field.index] ?? metricsView.values[field.index]!}
        <span class="counter" data-metric={field.index}>{field.glyph}<span style:inline-size={field.width + "ch"}>{metricNumber(n, field.width, field.index === 2 && metricsView.rate, displayed[0] ?? metricsView.values[0]!)}</span></span>
      {/each}
    </button>
  {/if}
{/snippet}

{#snippet panel()}
  <section class="workflow-panel" aria-label="Workflow">
    <header use:measureHeader>
      <button class="heading" aria-label={shown ? "Hide workflow" : "Show workflow"} aria-expanded={shown} title="Show / hide workflow" onclick={e => { if (e.shiftKey && !fullscreen) expand(e.currentTarget); else { anchor?.(e.currentTarget); shown = !shown; } }}>
        <span class="dot" data-status={stats?.status}><WorkMark running={!!stats && stats.status === "running" && presented} /></span>
        <strong>workflow</strong>{#if stats}<span class="clock">{seconds(stats.elapsed_secs + (stats.status === "running" ? Math.max(0, Math.floor((now - sampledAt) / 1000)) : 0))}</span>{/if}
      </button>
      {@render counters(false)}
      <nav aria-label="Workflow controls">
        <button title="Metrics" aria-label="Workflow metrics" aria-pressed={metrics} onclick={toggleMetrics}>∑</button>
        <button title="Overview / complete structure" aria-label="Complete structure" aria-pressed={structure} onclick={e => toggleStructure(e.currentTarget)}>{structure ? "┆" : "≡"}</button>
        <button title="Outline / parallel lanes" aria-label="Parallel lanes" aria-pressed={lanes} onclick={() => { lanes = !shown || !lanes; shown = true; }}>{lanes ? "╂" : "⇄"}</button>
        {#if reader}<button aria-label="Close workflow window" title="Close" onclick={reader.close}>×</button>
        {:else}<button class="expand" aria-label="Open workflow window" title="Open workflow window" onclick={e => expand(e.currentTarget)}>↗</button>{/if}
      </nav>
    </header>
    {#if shown}
      {#if metrics && stats}
        <dl class="metrics" aria-label="Workflow metrics">
          {#each measurements as [name, value]}
            <div><dt>{name}</dt><dd>{value.toLocaleString()}</dd></div>
          {/each}
        </dl>
      {/if}
      {#if notice}<p role="status">{notice}{#if noticeRetryable} <button onclick={() => retry++}>Retry</button>{/if}</p>
      {:else if !report}<p role="status"><span class="loading-mark" aria-hidden="true"></span>Reading workflow…</p>
      {:else if !stats?.nodes}<p>No recorded workflow nodes.</p>{/if}
      {#if report}
        <div class="body" class:inspecting={!!inspected} use:measure>
          <div class="tree">
            {@render outline(blocks)}
            {#if report.total > report.rows.length}
              {#if compact}<button class="more" tabindex="-1" title="Show complete structure" onclick={e => toggleStructure(e.currentTarget)}>⋯ {report.total - report.rows.length}</button>
              {:else}<button class="more" disabled={busy} onclick={() => offset = report?.rows.length ?? 0}>More nodes ↓</button>{/if}
            {/if}
          </div>
          {#if inspected}
            <aside bind:this={inspector} use:scrollInspector aria-label="Workflow node details">
              <div class="detail-head"><strong>{inspected.label}</strong><button title="Close inspector" aria-label="Close node details" onclick={() => selected = undefined}>×</button></div>
              {#if foldedPath}<span class="field">+ folded path</span>{/if}
              <nav class="tabs" aria-label="Node details">
                {#each sectionNames as name}
                  {#if name !== "Permission" || inspected.permission}
                    <button aria-label={name} title={name} aria-pressed={section === name} onclick={() => section = name}>{sections[name]}</button>
                  {/if}
                {/each}
              </nav>
              {#key inspected.id + section}
                <div class="detail-content">
                  {#if section === "Source"}
                    <dl>
                      <div><dt>kind</dt><dd>{inspected.kind}</dd></div>
                      <div><dt>state</dt><dd>{statusName[inspected.status]}</dd></div>
                      {#if inspected.parallel}<div><dt>mode</dt><dd>Parallel</dd></div>{/if}
                      {#if inspected.elapsed_ms != null}<div><dt>time</dt><dd>{elapsed(inspected.elapsed_ms, true)}</dd></div>{/if}
                      {#if detail}
                        {#each detail.fields as field}
                          {#if sourceDetails || field.kind !== "timestamp"}
                            <div><dt>{field.name}</dt><dd>{field.kind === "identity" ? identity(field.value) : field.value}</dd></div>
                          {/if}
                        {/each}
                      {:else}
                        {#if inspected.model}<div><dt>Model</dt><dd>{inspected.model}</dd></div>{/if}
                        <div><dt>node</dt><dd>{identity(inspected.id)}</dd></div>
                      {/if}
                    </dl>
                    <button aria-label="Recorded identities and timestamps" title="Recorded identities and timestamps" aria-expanded={sourceDetails}
                      onclick={() => sourceDetails = !sourceDetails}>{sourceDetails ? "− #" : "+ #"}</button>
                  {:else}<span class="field">{section === "Permission" ? "Permission audit" : section === "Arguments" ? "Recorded arguments" : "Recorded result"}</span><pre>{(section === "Arguments" ? inspected.arguments : section === "Result" ? inspected.result : [inspected.permission, inspected.permission_detail].filter(Boolean).join("\n")) || "—"}</pre>
                    {#if section === "Permission" && review}
                      <button aria-label="Review current permission" title="Review current permission" onclick={e => reviewPermission(e.currentTarget)}>! ↗</button>
                    {/if}
                  {/if}
                </div>
              {/key}
            </aside>
          {/if}
        </div>
        {@render counters(true)}
      {/if}
    {/if}
  </section>
{/snippet}

{#if reader}
  {@render panel()}
{:else}
  <div class="workflow-slot" data-workflow-slot bind:this={slot} use:observe>{@render panel()}</div>
  <dialog bind:this={modal} aria-label="Workflow window" onclose={closeModal}>
    {#if opened}
      <WorkflowPanel {observation} {active} reader={{initial: opened, close: () => modal?.close()}}
        workflowReview={readerReview} />
    {/if}
  </dialog>
{/if}

<style>
  .totals { display: flex; flex: none; column-gap: 2ch; }
  .totals.footer { margin-top: .4lh; }
  .counter { display: inline-flex; font-variant-numeric: tabular-nums; }
  .counter > span { text-align: end; }
  .counter[data-metric="3"] { color: var(--success); }
  .counter[data-metric="4"] { color: var(--danger); }
  .workflow-slot { min-width: 0; }
  .workflow-panel { container-type: inline-size; padding: .55lh 0; font: inherit; color: var(--fg); }
  header, nav, .heading, .detail-head, .node, .pick { display: flex; align-items: baseline; }
  header { position: relative; isolation: isolate; align-items: center; gap: 1ch; margin-bottom: .4lh; }
  nav { flex: none; }
  button { font: inherit; color: var(--work-meta); background: transparent; border: 0; padding: 0 1ch; }
  button:is(:hover,:focus-visible), button[aria-pressed="true"], .selected { background: var(--work-hover); color: var(--fg); }
  header nav { margin-inline-start: auto; }
  header .totals { flex: 0 1 auto; min-width: 0; overflow: clip; }
  .counter { flex: none; }
  header nav, header .totals { position: relative; z-index: 1; }
  .heading::after { content: ""; position: absolute; inset: 0; }
  .heading { flex: none; min-width: 0; gap: 1.5ch; text-align: start; align-self: stretch; }
  .heading strong { color: var(--fg); }
  .clock { inline-size: 7ch; text-align: end; }
  .clock, .time { font-variant-numeric: tabular-nums; color: var(--work-meta); }
  .dot { color: var(--work-meta); }
  [data-status="running"] { color: var(--accent); }
  .dot[data-status="ok"] { color: var(--success); }
  [data-status="error"], .audit[data-approval="denied"] { color: var(--danger); }
  .audit[data-approval="pending"] { color: var(--warn); }
  .audit { flex: none; }
  [data-status="cancelled"] { color: var(--warn); }
  .body { --workflow-wide: 0; display: grid; min-width: 0; gap: 1ch; }
  .tree { min-width: 0; }
  .node { min-width: 0; min-height: 1.45em; }
  .wire { white-space: pre; flex: 0 1 auto; min-width: 0; overflow: hidden; color: var(--work-rail); }
  .branch { box-sizing: border-box; flex: 0 0 3ch; }
  .spacer { flex: 0 0 2ch; }
  .pick { flex: 1; min-width: 0; gap: 1ch; padding-inline-start: 0; text-align: start; color: var(--work-title); }
  .current .label { font-weight: bold; color: var(--fg); }
  .selected .label { color: var(--accent); }
  .node:not(.current) .glyph { --work-dot: var(--work-meta); }
  .glyph[data-status="ok"] { color: var(--workflow-done); }
  .glyph[data-status="error"] { color: var(--danger); }
  .label, .detail-head strong { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
  .glyph { color: var(--work-meta); flex: none; }
  .time { flex: 0 0 7ch; text-align: end; padding: 0 1ch; white-space: nowrap; }
  .lanes { display: grid; } .lanes > div { min-width: 0; border-inline-end: 1px solid var(--work-rail); }
  aside { min-width: 0; border-inline-start: 1px dotted var(--work-rail); padding-inline-start: 1ch; align-self: start; }
  .detail-head { justify-content: space-between; }
  .tabs { flex-wrap: wrap; }
  .tabs { gap: 1ch; padding-bottom: .25lh; border-bottom: 1px solid var(--work-rail); }
  .field { color: var(--work-meta); }
  .detail-content dl > div { display:grid; grid-template-columns:7ch minmax(0,1fr); align-items:baseline; }
  .detail-content dd { min-width:0; font-variant-numeric:tabular-nums; }

  pre { white-space: pre-wrap; overflow-wrap: anywhere; font: inherit; }
  pre, dl, dd, p { margin: 0; }
  dl > div { display: flex; gap: 1ch; } dt, p, .more { color: var(--work-meta); }
  dt { flex: none; } dd { overflow-wrap: anywhere; }
  .metrics { display: flex; flex-wrap: wrap; gap: 0 2ch; padding: .5lh 1ch; }
  .more { margin-top: .35lh; }
  dialog { color: var(--fg); background: var(--bg); border: 1px solid var(--work-rail); padding: 1ch; width: min(110ch, 96vw); max-height: 90dvh; overflow: auto; font: var(--fs)/1.45 var(--atman-mono); --workflow-sticky-top: 0px; }
  dialog::backdrop { background: var(--scrim); }
  @container (width < 56ch) { .heading strong { display: none; } }
  @container (width < 24ch) { .clock { display: none; } }
  @container (min-width: 100ch) {
    .body { --workflow-wide: 1; }
    .body.inspecting { grid-template-columns: minmax(0, 1fr) clamp(30ch, 33.333%, 42ch); column-gap: 3ch; }
    aside { position: sticky; top: var(--workflow-sticky-top, var(--row-h)); display:flex; flex-direction:column; max-height:var(--workflow-viewport, 90dvh); }
    aside > :not(.detail-content) { flex:none; }
    .detail-content { min-height:0; overflow:auto; overscroll-behavior:contain; }
  }
  @media (pointer: coarse) { button { min-height: 2rem; } .pick, .branch { align-items: center; } }
</style>
