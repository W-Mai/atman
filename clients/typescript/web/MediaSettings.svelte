<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import type { Dtos } from "../src/index.ts";
  import type { MediaSettingsFlow } from "./host-settings.ts";
  import LeaveReview from "./LeaveReview.svelte";
  import { changed, saveShortcut } from "./edit-guard.ts";
  import { afterRefusal, FIRST_FIELD, mediaDraft, mediaText, mediaTitle, savedNotice } from "./media-settings.ts";
  type Kind = Dtos["MediaKind"];
  let { flow, current }: { flow: MediaSettingsFlow; current: () => boolean } = $props();
  let page = $state.raw<Dtos["MediaCatalog"]>();
  let editing = $state<Kind>();
  let texts = $state<Record<string, string>>({});
  let clearKey = $state(false);
  let removing = $state(false);
  let review = $state(false);
  let busy = $state(false), problem = $state(""), notice = $state("");
  // What the host says about a save that went through but would not start the tool here.
  let warnings = $state<string[]>([]);
  let snapshot: unknown;
  let discard: (() => void) | undefined;
  let active: AbortController | undefined;
  let detail = $state<HTMLElement>(), form = $state<HTMLFormElement>(), alertLine = $state<HTMLElement>();
  // A refusal can land below a long form, so bring it into view.
  $effect(() => { if (problem && alertLine) alertLine.scrollIntoView({ block: "nearest" }); });
  const section = $derived(page?.sections.find(s => s.kind === editing));
  const groups = $derived.by(() => {
    const out: { name: string; fields: Dtos["MediaField"][] }[] = [];
    for (const field of section?.fields ?? []) {
      const last = out[out.length - 1];
      if (last && last.name === field.group) last.fields.push(field); else out.push({ name: field.group, fields: [field] });
    }
    return out;
  });
  const fields = () => ({ texts, clearKey });
  function cancel() { active?.abort(); active = undefined; }
  onDestroy(cancel);
  onMount(() => { void load(); });

  async function load() {
    if (!current()) return;
    cancel();
    const call = new AbortController(); active = call; busy = true; problem = "";
    try {
      const result = await flow.mediaSettings({ signal: call.signal });
      if (active === call && current()) page = result;
    } catch (e) {
      if (active === call && current()) problem = e instanceof Error ? e.message : "Cannot read media settings";
    } finally { if (active === call) { active = undefined; busy = false; } }
  }
  function open(kind: Kind) {
    const next = page?.sections.find(s => s.kind === kind);
    if (!next || busy) return;
    texts = Object.fromEntries(next.fields.map(f => [f.key, mediaText(next.values[f.key], f)]));
    clearKey = false; removing = false; review = false; problem = notice = ""; warnings = [];
    editing = kind; snapshot = structuredClone($state.snapshot(fields()));
    void tick().then(() => form?.querySelector<HTMLElement>(FIRST_FIELD)?.focus());
  }
  /** Run `then` now, or after the user decides what to do with unsaved edits. */
  export function leave(then: () => void) {
    if (busy && editing) return;
    if (editing && changed(snapshot, fields())) { review = true; discard = then; } else then();
  }
  function back() {
    leave(() => { editing = undefined; removing = false; problem = ""; void tick().then(() => detail?.focus()); });
  }
  function example() {
    if (!page || !section) return;
    texts = Object.fromEntries(section.fields.map(f => [f.key, mediaText(page!.video_example[f.key], f)]));
    problem = "";
  }
  async function apply(change: Dtos["MediaChange"], done: string): Promise<boolean> {
    if (!page || busy || !current()) return false;
    cancel();
    const call = new AbortController(); active = call; busy = true; problem = notice = ""; warnings = [];
    let reload = false;
    try {
      const receipt = await flow.editMediaSettings(page.scope, page.revision, change, { signal: call.signal });
      if (active !== call || !current()) return false;
      editing = undefined; removing = false; review = false; notice = done; warnings = [...(receipt.warnings ?? [])];
      busy = false; active = undefined;
      await load();
      if (page) notice = savedNotice(done, page.problems);
      return true;
    } catch (e) {
      if (active !== call || !current()) return false;
      const refusal = afterRefusal(e);
      problem = refusal.message;
      // The revision is spent: read the page again so the next save can go through. The form keeps its edits.
      reload = refusal.reload;
      return false;
    } finally {
      if (active === call) { active = undefined; busy = false; }
      if (reload && current()) { reload = false; const keep = problem; await load(); problem = problem || keep; }
    }
  }
  function save(): Promise<boolean> {
    if (!section) return Promise.resolve(false);
    try {
      return apply(mediaDraft(section, texts, clearKey), mediaTitle(section.kind) + " settings saved.");
    } catch (e) {
      problem = e instanceof Error ? e.message : "Check the fields";
      return Promise.resolve(false);
    }
  }
  function summary(s: Dtos["MediaSectionView"]) {
    if (!s.configured) return "Not set up";
    const model = s.values.model, where = s.values.provider ?? s.values.base_url;
    return [model, where].filter(v => typeof v === "string").join(" · ") || "Set up";
  }
</script>

{#if review}
  <LeaveReview what="these media settings" {busy}
    save={async () => { const done = discard; discard = undefined; review = false; if (await save()) done?.(); }}
    discard={() => { const done = discard; discard = undefined; review = false; snapshot = structuredClone($state.snapshot(fields())); done?.(); }}
    cancel={() => { review = false; discard = undefined; }}/>
{:else if !editing}
  {#if page}
    {#each page.problems as text}<p role="alert">{text}</p>{/each}
    <div class="rows" role="group" aria-label="Media generation">
      {#each page.sections as s}
        <button disabled={busy} onclick={() => open(s.kind)}><strong>{mediaTitle(s.kind)}</strong><span>{summary(s)}</span></button>
      {/each}
    </div>
    <p class="hint">A tool is offered only when its section is set up and its connection works. Settings are saved in config.toml and apply to new Sessions. Open Sessions keep their tools.</p>
  {/if}
{:else if section}
  <nav><button disabled={busy} onclick={back}>‹ Media generation</button><strong tabindex="-1" bind:this={detail}>{mediaTitle(section.kind)}</strong></nav>
  <form class="editor" bind:this={form} use:saveShortcut onsubmit={e => { e.preventDefault(); void save(); }}>
    <fieldset disabled={busy}>
      {#each groups as group}
        <p class="group">{group.name}</p>
        {#each group.fields as field}
          <label>{field.label}{field.required ? " *" : ""}
            {#if field.field_type === "choice"}
              <select bind:value={texts[field.key]}>
                <option value="">{field.default ? "Default (" + field.default + ")" : "Not set"}</option>
                {#each field.choices as choice}<option value={choice}>{choice}</option>{/each}
              </select>
            {:else if field.field_type === "bool"}
              <select bind:value={texts[field.key]}>
                <option value="">{field.default ? "Default (" + field.default + ")" : "Not set: the service decides"}</option>
                <option value="on">On</option>
                <option value="off">Off</option>
              </select>
            {:else if field.field_type === "map"}
              <textarea bind:value={texts[field.key]} rows="3" spellcheck="false" autocomplete="off" placeholder="key=value, one per line"></textarea>
            {:else if field.key === "body"}
              <textarea bind:value={texts[field.key]} rows="8" spellcheck="false" autocomplete="off" placeholder={field.default ?? "{ }"}></textarea>
            {:else if field.key === "provider"}
              <input bind:value={texts[field.key]} list="media-providers" spellcheck="false" placeholder="None"/>
            {:else}
              <input bind:value={texts[field.key]} spellcheck="false" autocomplete="off"
                inputmode={field.field_type === "number" || field.field_type === "int" ? "numeric" : field.field_type === "float" ? "decimal" : undefined}
                placeholder={field.default ?? (field.field_type === "list" ? "comma separated" : field.required ? "Required" : "")}/>
            {/if}
            <small>{field.help}{field.default ? " Default: " + field.default + "." : ""}{field.min != null && field.max != null ? " Range: " + field.min + " to " + field.max + "." : ""}</small>
          </label>
        {/each}
      {/each}
      <datalist id="media-providers">{#each page?.providers ?? [] as name}<option value={name}></option>{/each}</datalist>
      {#if section.has_api_key}
        <label class="switch"><input type="checkbox" bind:checked={clearKey}/>Remove the key stored in this section when saving</label>
        <small>A key is stored in config.toml. It is never shown here and stays unless you remove it.</small>
      {/if}
      {#if removing}
        <p>Remove the {mediaTitle(section.kind).toLowerCase()} section from config.toml?{section.has_api_key ? " The key stored in it is deleted too." : ""}</p>
        <nav><button type="button" disabled={busy} onclick={() => removing = false}>Cancel</button>
          <button type="button" disabled={busy} onclick={() => apply({action:"remove", kind:section.kind}, mediaTitle(section.kind) + " section removed.")}>Confirm removal</button></nav>
      {:else}
        <nav class="editor-actions"><button class="primary">Save</button>
          {#if section.kind === "video" && !section.configured}<button type="button" onclick={example}>Add from example</button>{/if}
          {#if section.configured}<button type="button" onclick={() => removing = true}>Remove…</button>{/if}</nav>
      {/if}
    </fieldset>
  </form>
{/if}
{#if busy}<p role="status"><span class="loading-mark" aria-hidden="true"></span>{editing ? "Saving…" : "Loading media settings…"}</p>{/if}
{#if problem}<p role="alert" bind:this={alertLine}>{problem}</p>{/if}{#if notice}<p role="status">{notice}</p>{/if}
{#each warnings as text}<p role="alert">{text}</p>{/each}

<style>
  nav, .switch { display:flex; flex-wrap:wrap; align-items:center; gap:1ch; margin-block:.35lh; }
  fieldset { border:0; padding:0; min-width:0; display:grid; gap:.4lh; }
  label:not(.switch) { display:grid; gap:.15lh; }
  input, select, textarea { min-width:0; font:inherit; color:var(--fg); background-color:var(--bg); border-radius:0; }
  small, .hint { color:var(--work-meta); }
  .group { margin-block:.6lh 0; color:var(--work-meta); text-transform:uppercase; border-block-end:1px dotted var(--work-rail); }
  .rows button { display:flex; flex-wrap:wrap; gap:1ch; justify-content:space-between; text-align:start; width:100%; border:0; padding:.35lh 1ch; }
  .rows span { color:var(--work-meta); }
  [role=alert] { color:var(--danger); overflow-wrap:anywhere; }
</style>
