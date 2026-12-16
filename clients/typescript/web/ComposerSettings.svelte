<script lang="ts">
  import { onDestroy, onMount, untrack } from "svelte";
  import { trustThemes, type Dtos } from "../src/generated.ts";
  import { filterModelRows, reasoningLabel, type ConsoleSettings } from "./composer-settings.ts";
  import type { PreferenceEditorView } from "./preference-editor.ts";

  type Snapshot = ConsoleSettings;
  type Origin = Dtos["ComposerPreferenceOrigin"];
  type Row = { name: string; value: string; origin?: Origin };

  type Edit = Dtos["ComposerPreferenceEdit"];
  type Section = "model" | "reasoning" | "trust_mode" | "escalation" | "theme";
  let { settings, browse, close, section, openTheme, setTheme, openProviders, preference, edit, check, retry, discard }: {
    settings: Snapshot;
    browse: (query: string, signal: AbortSignal) => Promise<Snapshot | undefined>;
    close: () => void;
    section: Section;
    openTheme: () => void;
    setTheme: (theme: Dtos["ComposerTrustTheme"]) => void;
    openProviders?: (() => void) | undefined;
    preference: PreferenceEditorView | undefined;
    edit: (revision: string, value: Edit) => string | undefined;
    check: () => void;
    retry: () => void;
    discard: () => void;
  } = $props();

  const titleId = $props.id();
  let dialog: HTMLDialogElement;
  let search = $state<HTMLInputElement>();
  let query = $state("");
  let phase = $state<"loading" | "ready" | "unavailable" | "failed" | "too_long">("loading");
  let observed = $state.raw<Snapshot>();
  let catalog = $state.raw<Dtos["ComposerModelCatalog"]>();
  let complete: Snapshot | undefined;
  type CatalogRow = Dtos["ComposerModelCatalog"]["rows"][number];
  const rowIdentity = (row: Pick<CatalogRow, "alias" | "provider" | "key">) => JSON.stringify([row.alias, row.provider, row.key]);
  let selectedId = $state("");
  let activeIndex = $derived(Math.max(0, catalog?.rows.findIndex(row => rowIdentity(row) === selectedId) ?? 0));
  let sent = $state<string | undefined>();
  let results = $state<HTMLDivElement>();
  let full = $state(false);
  let request: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const encoder = new TextEncoder();
  let details = $derived(fields(settings));
  let locked = $derived(!preference || preference.busy || preference.unsettled);
  const headings: Record<Section, string> = {
    model: "Browse Models", reasoning: "Reasoning", trust_mode: "Permissions", escalation: "Escalation", theme: "Permission label theme",
  };

  onMount(() => {
    // A menu anchored above the composer, as the terminal draws its compact menus (input_console.rs): not modal, no dimming.
    // A press outside it closes it, except on the composer's own controls, which switch it to their setting.
    dialog.show();
    const outside = (event: PointerEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target || dialog.contains(target) || target.closest(".input-console") || (sent && preference?.busy)) return;
      dismiss();
    };
    document.addEventListener("pointerdown", outside, true);
    onCleanup = () => document.removeEventListener("pointerdown", outside, true);
    if (search) search.focus();
    else (dialog.querySelector<HTMLButtonElement>('.choices button[aria-pressed="true"]:enabled') ??
      dialog.querySelector<HTMLButtonElement>(".choices button:enabled"))?.focus();
  });

  let onCleanup: (() => void) | undefined;
  onDestroy(() => onCleanup?.());

  let previousModelRevision: string | undefined;
  let initialized = false;
  $effect(() => {
    if (section !== "model") return;
    const modelRevision = settings.edit_revisions?.model;
    if (initialized && modelRevision === previousModelRevision) return;
    initialized = true;
    previousModelRevision = modelRevision;
    complete = undefined;
    untrack(() => schedule(query, 0));
  });

  $effect(() => {
    if (sent && preference?.applied === sent && !preference.busy) untrack(dismiss);
  });
  $effect(() => {
    const index = activeIndex;
    if (catalog?.rows.length) results?.querySelectorAll(".model-option")[index]?.scrollIntoView({ block: "nearest" });
  });

  onDestroy(retire);

  function retire(): void {
    clearTimeout(timer);
    timer = undefined;
    request?.abort();
    request = undefined;
  }

  function expand(): void {
    full = true;
    search?.focus({ preventScroll: true });
  }

  function dismiss(): void {
    retire();
    dialog.close();
    close();
  }

  function install(snapshot: Snapshot, rows: Dtos["ComposerModelCatalog"]): void {
    observed = snapshot;
    catalog = rows;
    const ready = snapshot.model.status === "ready" ? snapshot.model : undefined;
    const matchCurrent = (row: CatalogRow) => ready && row.key === ready.key && (row.alias || row.provider === ready.provider);
    selectedId = rows.rows.find(row => rowIdentity(row) === selectedId) ? selectedId
      : (rows.rows.find(matchCurrent) ?? rows.rows[0]) ? rowIdentity((rows.rows.find(matchCurrent) ?? rows.rows[0])!) : "";
    phase = "ready";
  }

  function schedule(value: string, delay = 100): void {
    retire();
    query = value;
    catalog = undefined;
    const term = value.trim();
    if (encoder.encode(term).byteLength > 256) {
      phase = "too_long";
      return;
    }
    if (complete?.catalog) {
      install(complete, { truncated: false, rows: filterModelRows(complete.catalog.rows, term) });
      return;
    }
    phase = "loading";
    const next = new AbortController();
    request = next;
    timer = setTimeout(async () => {
      timer = undefined;
      try {
        const result = await browse(term, next.signal);
        if (request !== next || next.signal.aborted) return;
        if (!result?.catalog) { phase = "unavailable"; return; }
        if (!term && !result.catalog.truncated) complete = result;
        install(result, result.catalog);
      } catch {
        if (request === next && !next.signal.aborted) phase = "failed";
      }
    }, delay);
  }

  function fields(snapshot: Snapshot): Row[] {
    const { model, trust, origins } = snapshot;
    const reasoning = model.status === "ready" ? model.reasoning : undefined;
    const selected = reasoning?.requested ?? reasoning?.configured;
    const effective = reasoning?.effective;
    const chosen = selected ? reasoningLabel(selected) : "Unavailable";
    const resolved = effective ? reasoningLabel(effective) : chosen;
    const rows: Row[] = [
      { name: "Model", value: model.status === "ready" ? model.model : model.status === "pending" ? "Pending" : "Unavailable", ...(origins ? { origin: origins.model } : {}) },
      { name: "Reasoning", value: reasoning?.available ? (resolved === chosen ? chosen : `${chosen} · effective ${resolved}`) : "Unavailable", ...(origins ? { origin: origins.reasoning } : {}) },
    ];
    if (trust) rows.push({ name: "Permissions", value: `${trust.icon} ${trust.name}`, ...(origins ? { origin: origins.trust_mode } : {}) });
    if (trust?.mode === "eager" && trust.escalation) {
      rows.push({ name: "Escalation", value: `${trust.escalation.icon} ${trust.escalation.name}`, ...(origins ? { origin: origins.escalation } : {}) });
    }
    return rows;
  }

  function originLabel(origin: Origin | undefined): string {
    return origin === "global" ? "Inherited" : origin === "session" ? "For this Session" : "Source unavailable";
  }

  function choose(value: Edit, snapshot = settings): void {
    const revKey = value.field === "eager_tier" || value.field === "eager_risk" ? "eager_policy" : value.field;
    const revision = snapshot.edit_revisions?.[revKey];
    if (!locked && revision && revision === settings.edit_revisions?.[revKey]) sent = edit(revision, value);
  }

  function navigate(event: KeyboardEvent): void {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape") {
      event.preventDefault();
      if (!sent || !preference?.busy) dismiss();
      return;
    }
    if (section !== "model") {
      if ((locked && section !== "theme") || !(event.target instanceof HTMLButtonElement) || !event.target.closest(".choices")) return;
      const keys = ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "PageUp", "PageDown"];
      if (!keys.includes(event.key)) return;
      event.preventDefault();
      const buttons = Array.from(dialog.querySelectorAll<HTMLButtonElement>(".choices button:enabled"));
      const step = event.key.endsWith("Left") || event.key.endsWith("Up") ? -1 : 1;
      if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        buttons[(buttons.indexOf(event.target) + step + buttons.length) % buttons.length]?.focus();
      } else {
        // Wrapped choice rows retain the focused column when moving vertically.
        const rows: HTMLButtonElement[][] = [];
        for (const button of buttons) {
          if (rows.at(-1)?.[0]?.offsetTop !== button.offsetTop) rows.push([]);
          rows.at(-1)!.push(button);
        }
        const row = rows.findIndex(line => line.includes(event.target as HTMLButtonElement));
        const column = rows[row]!.indexOf(event.target);
        const next = rows[(row + step + rows.length) % rows.length]!;
        next[Math.min(column, next.length - 1)]?.focus();
      }
      return;
    }
    if (event.target === search && (preference?.busy || preference?.unsettled)) return;
    if (event.target === search && event.key === "Tab" && !event.shiftKey && !full) {
      event.preventDefault();
      expand();
      return;
    }
    if (event.target === search && event.ctrlKey && event.key.toLowerCase() === "u") {
      event.preventDefault();
      schedule("", 0);
      return;
    }
    if (event.target !== search || preference?.busy || preference?.unsettled || !catalog?.rows.length || !observed || !results) return;
    const row = catalog.rows[activeIndex];
    if (event.key === "Enter" && row) {
      event.preventDefault();
      if (!event.repeat) choose({ field: "model", key: row.key }, observed);
      return;
    }
    if (!["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    let next: number;
    if (event.key === "Home") next = 0;
    else if (event.key === "End") next = catalog.rows.length - 1;
    else {
      const height = results.querySelector(".model-option")?.getBoundingClientRect().height || 1;
      const step = event.key.startsWith("Page") ? Math.max(1, Math.floor(results.clientHeight / height)) : 1;
      next = activeIndex + (event.key.endsWith("Up") ? -step : step);
    }
    selectedId = rowIdentity(catalog.rows[Math.max(0, Math.min(next, catalog.rows.length - 1))]!);
  }
</script>

<dialog class="model-browser" class:full bind:this={dialog} aria-labelledby={titleId}
  onkeydown={navigate}
  oncancel={(event) => { event.preventDefault(); if (!sent || !preference?.busy) dismiss(); }}>
  <header class="dialog-heading">
    <h2 id={titleId}>{headings[section]}</h2>
    <div class="heading-actions">
      {#if section === "trust_mode"}
        <button type="button" onclick={openTheme}>Theme…</button>
      {/if}
      {#if section === "model" && !full}
        <button type="button" disabled={preference?.busy} title="Expand model browser (Tab)" aria-label="Expand model browser" onclick={expand}>⋯</button>
      {/if}
      <button type="button" class="close" disabled={!!sent && preference?.busy} aria-label="Close settings" onclick={dismiss}>×</button>
    </div>
  </header>

  {#if section === "model"}
    <input type="search" bind:this={search} value={query} aria-label="Search models" placeholder="Search models or providers"
      role="combobox" aria-autocomplete="list" aria-expanded={phase === "ready"} aria-controls={titleId + "-list"}
      aria-activedescendant={catalog?.rows.length ? titleId + "-row-" + activeIndex : undefined}
      readonly={preference?.busy || preference?.unsettled}
      oninput={(event) => schedule(event.currentTarget.value)} />
    <div class="results" role="listbox" aria-label="Model directory" id={titleId + "-list"} bind:this={results} aria-busy={phase === "loading"}>
      {#if phase === "loading"}
        <p class="result-status" role="status">Loading models…</p>
      {:else if phase === "too_long"}
        <p class="result-status" role="status">Search is limited to 256 bytes.</p>
      {:else if phase === "failed"}
        <p class="result-status" role="status">Could not load models. <button type="button" onclick={() => schedule(query, 0)}>Retry</button></p>
      {:else if phase === "unavailable"}
        <p class="result-status" role="status">Model directory unavailable for this target.</p>
      {:else if !catalog?.rows.length}
        {#if query.trim()}
          <p class="result-status" role="status">No matching models.</p>
        {:else}
          <div class="empty-models" role="status">
            <p class="result-status">No models configured on this host.</p>
            {#if openProviders}
              <button type="button" class="primary" onclick={() => { const open = openProviders; dismiss(); open(); }}>Manage providers</button>
            {/if}
          </div>
        {/if}
      {:else}
        <div>
          {#each catalog.rows as row, index (rowIdentity(row))}
            {@const displayed = observed}
            {@const activeModel = displayed?.model.status === "ready" ? displayed.model : undefined}
            {@const isCurrent = Boolean(activeModel && row.key === activeModel.key && (row.alias || row.provider === activeModel.provider))}
            <button type="button" role="option" class="model-option" id={titleId + "-row-" + index}
              tabindex="-1" aria-selected={index === activeIndex}
              aria-disabled={locked || !displayed?.edit_revisions?.model || displayed.edit_revisions.model !== settings.edit_revisions?.model}
              onclick={() => { if (displayed) { selectedId = rowIdentity(row); choose({ field: "model", key: row.key }, displayed); } }}>
              <span class="model-key"><span class="model-check" aria-hidden="true">{isCurrent ? "✓ " : ""}</span>{row.key}</span>
              <span class="model-source">{row.alias ? row.model + " · " : ""}{row.provider}</span>
            </button>
          {/each}
        </div>
        {#if catalog.truncated}
          <p class="result-status" role="status">More matches available. Narrow the search.</p>
        {/if}
      {/if}
    </div>
  {:else if section === "reasoning" && settings.model.status === "ready"}
    {@const reasoning = settings.model.reasoning}
    <div class="choices" aria-label="Reasoning choices">
      <button type="button" disabled={locked} aria-pressed={reasoning.requested == null}
          onclick={() => choose({ field: "reasoning", value: { kind: "model_default" } })}>Model default</button>
      {#each reasoning.choices.filter(choice => choice.type !== "provider_default") as choice (JSON.stringify(choice))}
        <button type="button" disabled={locked} aria-pressed={JSON.stringify(choice) === JSON.stringify(reasoning.requested)}
          onclick={() => choose({ field: "reasoning", value: { kind: "selection", selection: choice } })}>{reasoningLabel(choice)}</button>
      {/each}
    </div>
  {:else if section === "theme"}
    <div class="choices theme-choices" aria-label="Permission label themes">
      {#each trustThemes as row (row.theme)}
        <button type="button" aria-pressed={row.theme === settings.trust?.theme} onclick={() => setTheme(row.theme)}>
          <strong>{row.theme}</strong><span>{row.modes.map(mode => mode.icon + " " + mode.name).join(" / ")}</span>
        </button>
      {/each}
    </div>
  {:else if section === "trust_mode"}
    <div class="choices" aria-label="Permission modes">
      {#each settings.trust_choices?.modes ?? [] as mode (mode.mode)}
        <button type="button" disabled={locked} title={mode.description} aria-pressed={mode.mode === settings.trust?.mode}
          onclick={() => choose({ field: "trust_mode", value: mode.mode })}>{mode.icon} {mode.name}</button>
      {/each}
    </div>
  {:else if section === "escalation" && settings.trust?.mode === "eager"}
    <div class="choices" aria-label="Escalation policies">
      {#each settings.trust_choices?.escalations ?? [] as escalation (escalation.policy)}
        <button type="button" disabled={locked} aria-pressed={escalation.policy === settings.trust.escalation?.policy}
          onclick={() => choose({ field: "escalation", value: escalation.policy })}>{escalation.icon} {escalation.name}</button>
      {/each}
    </div>
  {:else}
    <p role="status" class="result-status">This setting is unavailable.</p>
  {/if}
  {#if preference?.message && section !== "theme"}
    <div class="preference-state">
      <span role="status">{preference.message}</span>
      {#if preference.unsettled && !preference.busy}<button type="button" onclick={check}>Check status</button>{/if}
      {#if preference.retryable}<button type="button" onclick={retry}>Retry original change</button>{/if}
      {#if preference.unsettled && !preference.busy}<button type="button" onclick={discard}>Discard</button>{/if}
    </div>
  {/if}
  <details class="setting-details">
    <summary>Current settings</summary>
    <dl class="settings" aria-label="Current settings">
      {#each details as field (field.name)}
        <div class="setting">
          <dt>{field.name}</dt>
          <dd class="value">{field.value}</dd>
          <dd class="origin" class:local={field.origin === "session" || settings.question}>{settings.question ? "This question" : originLabel(field.origin)}</dd>
        </div>
      {/each}
    </dl>
  </details>
</dialog>

<style>
  .model-browser {
    position: fixed; z-index: 6; background: var(--panel); color: var(--fg); border: 1px solid var(--line); inset: auto auto 6rem 50%; translate: -50% 0;
    inline-size: min(34rem, calc(100vw - 2rem));
    max-block-size: min(32rem, calc(100dvh - 7rem));
    padding: 1rem;
    overflow: auto;
    border-radius: 0;
    font: var(--fs-xs)/1.4 var(--atman-mono);
  }

  .model-browser[open] { display: grid; gap: 0.7rem; }
  @supports (position-area: top) {
    @media (min-height: 36rem) and (min-width: 624px) {
      .model-browser { position-anchor: --active-console; position-area: top; inset: auto; translate: none; margin: 0 auto .85rem; max-block-size: min(32rem, calc(100dvh - 7rem)); }
    }
  }
  .model-browser.full {
    position-area: none; inset: 0; translate: none; margin: auto;
    inline-size: min(52rem, calc(100vw - 2rem)); max-block-size: calc(100dvh - 2rem);
  }
  .model-browser.full .results { block-size: min(27rem, 50dvh); }
  .heading-actions { display: flex; gap: .3rem; }
  .heading-actions button { padding: .15rem .55rem; }
  .setting-details { color: var(--muted); }
  .setting-details summary { cursor: pointer; padding: .3rem .45rem; }
  .setting-details summary:hover { background: var(--hover); }
  .model-option:focus-visible { background: var(--hover); outline-offset: -1px; }
  .dialog-heading h2 { margin: 0; font-size: var(--fs); }
  .settings { display: grid; gap: 0.35rem; border-block: 1px solid var(--line); padding-block: 0.65rem; margin: 0; }
  .setting { display: grid; grid-template-columns: minmax(0, 7.5rem) minmax(0, 1fr) max-content; gap: 0.45rem; align-items: baseline; }
  .setting dd { margin: 0; }
  .setting dt, .origin, .model-source, .result-status { color: var(--muted); }
  .value, .model-key, .model-source { overflow-wrap: anywhere; }
  .origin { font-size: var(--fs-xs); }
  .origin.local { color: var(--accent); }
  input { min-inline-size: 0; inline-size: 100%; }
  .results { block-size: min(13rem, 27dvh); overflow: auto; scrollbar-gutter: stable; }
  .model-option[aria-selected="true"] { color: var(--heading); background: var(--hover); box-shadow: inset 2px 0 var(--accent); }
  .model-option { inline-size: 100%; display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 0.5rem; align-items: baseline; padding: 0.36rem 0.45rem; border: 0; border-block-end: 1px solid var(--line); text-align: start; font: inherit; }
  .model-source { text-align: end; max-inline-size: 20ch; }
  .model-check { color: var(--accent); font-weight: 700; }
  .result-status { margin: 0; padding: 0.4rem 0.45rem; }
  .empty-models { display: grid; justify-items: start; gap: 0.5rem; padding: 0.4rem 0.45rem; }
  .empty-models .result-status { padding: 0; }
  .choices, .preference-state { display: flex; flex-wrap: wrap; gap: .35rem; align-items: center; }
  .choices button, .preference-state button { padding: .25rem .5rem; font: inherit; }
  .theme-choices { display:grid; align-items:stretch; }
  .theme-choices button { display:grid; grid-template-columns:8ch 1fr; align-items:baseline; gap:1ch; text-align:start; }
  .theme-choices span { color:var(--muted); }
  .choices button[aria-pressed="true"] { color: var(--accent); }

  @media (max-width: 440px) {
    .setting { grid-template-columns: minmax(0, 1fr) max-content; }
    .setting .value { grid-column: 1 / -1; grid-row: 2; }
    .setting { grid-template-rows: auto auto; row-gap: 0.05rem; }
  }
</style>
