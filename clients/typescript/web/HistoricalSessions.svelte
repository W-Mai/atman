<script lang="ts">
  import {tick} from "svelte";
  import type {AtmanClient,Dtos} from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";
  import MessagePages, {type MessageReader} from "./MessagePages.svelte";
  let {opened, recovered, recordedText}: {recordedText:()=>boolean; opened:(api:AtmanClient,flow:Dtos["FlowAddress"])=>void; recovered:()=>void} = $props();
  type Source = Dtos["HistoricalSession"];
  type Owner = Dtos["HistoryPartition"];
  type MessageSource = Omit<Dtos["HistoricalMessageQuery"], "position">;
  let dialog: HTMLDialogElement;
  let filter = $state<HTMLInputElement>();
  let query = $state("");
  let catalog = $state.raw<Dtos["IndexedHistoryPage"]>();
  let index = $state.raw<Dtos["IndexedHistoryReview"]>();
  let history = $state.raw<Dtos["HistoricalSessionReview"]>();
  let expanded = $state.raw<MessageSource>();
  let selected = $state.raw<Source>();
  let indexed = $state(false);
  let busy = $state("");
  let problem = $state("");
  let api:AtmanClient | undefined;
  let connection:AbortSignal;
  let pending:AbortController | undefined;
  let retry:(()=>void) | undefined;

  export function show(client:AtmanClient, signal:AbortSignal, source?:Source) {
    dismiss();
    api=client; connection=signal; indexed=!source; selected=source; query=""; catalog=index=history=undefined;
    dialog.showModal();
    if(source) void review(source); else {void list();void tick().then(()=>filter?.focus());}
  }
  export function dismiss() {
    expanded=undefined;
    pending?.abort(); pending=undefined; api=undefined; busy=""; problem=""; retry=undefined;
    if(dialog?.open) dialog.close();
  }
  async function read<T>(run:(client:AtmanClient,signal:AbortSignal)=>Promise<T>, install:(result:T,client:AtmanClient)=>void, again:()=>void, activity="Reading history…") {
    if(!api) return;
    pending?.abort();
    const client=api, request=new AbortController(), signal=AbortSignal.any([request.signal,connection]);
    pending=request; busy=activity; problem=""; retry=again;
    try {
      const result=await run(client,signal);
      if (pending===request && client===api && !signal.aborted) install(result,client);
    } catch(error) {
      if (pending===request && !signal.aborted) problem=error instanceof Error ? error.message : "History unavailable";
    } finally {if(pending===request){pending=undefined;busy="";}}
  }
  function list(offset=0) {
    expanded=undefined;
    selected=undefined;history=index=undefined;
    const term=query.trim();
    if (catalog?.query !== term) offset=0;
    const request={query:term,offset,revision:offset ? catalog?.revision ?? null : null};
    void read((c,s)=>c.indexedHistory(request,{signal:s}),page=>catalog=page,()=>list());
  }
  function pick(row:Dtos["IndexedHistoryEntry"]) {
    void read((c,s)=>c.reviewIndex(row.source,{signal:s}),result=>index=result,()=>pick(row));
  }
  function recover() {
    const original=index;if(!original) return;
    void read((c,s)=>c.recoverIndex(original,{signal:s}),result=>{
      recovered();void review({kind:"archive",session:result.session});
    },recover,"Recovering archive…");
  }
  function review(source:Source,owner?:Owner,offset=0,partitionOffset=0,digest?:string) {
    expanded=undefined;
    selected=source;
    const request={source,owner:owner ?? null,offset,partition_offset:partitionOffset,digest:digest ?? null};
    void read((c,s)=>c.reviewHistoricalSession(request,{signal:s}),result=>history=result,()=>review(source,owner));
  }
  function resume() {
    const original=history;if(!original?.destination)return;
    void read((c,s)=>c.continueHistoricalSession(original,{signal:s}),(result,client)=>{dismiss();opened(client,result.flow);},resume,"Opening continuation…");
  }
  function ownerName(o:Owner) {return o.kind==="agent" ? o.owner : o.kind==="spawned_run" ? o.run_id : o.kind==="default" ? "Default" : "Unassigned";}
  function same(a:Owner,b:Owner) {return a.kind===b.kind && ownerName(a)===ownerName(b);}
  function page(offset:number,part:number,owner=history?.owner) {
    if(history) review(history.source,owner,offset,part,history.digest);
  }
  function toggleMessage(message:number) {
    if (!history) return;
    expanded = expanded?.message === message ? undefined : {source:history.source,owner:history.owner,digest:history.digest,message};
  }
  const readMessage: MessageReader<MessageSource> = async (source,position,signal) => {
    if (!api) throw new Error("Session history closed");
    const {role, kind, text, next} = await api.historicalMessage({...source,position},{signal:AbortSignal.any([signal,connection]), recordedText:recordedText()});
    return {state:"ready", role, kind, position, text, next:next ?? null};
  };
</script>
<dialog bind:this={dialog} aria-label="Session history" onclose={() => {if(!dialog.open)dismiss();}}>
  <header><h2>{selected ? "Historical Session" : index ? "Review indexed history" : "Indexed history"}</h2><button aria-label="Close history" onclick={dismiss}>×</button></header>
  {#if problem}<p role="alert">{problem}</p><button disabled={!!busy} onclick={()=>retry?.()}>Retry</button>{/if}
  {#if busy}<p role="status"><WorkMark running/> {busy}</p>{/if}
  {#if selected}
    {#if history}
      <h3>{history.title}</h3>
      <small>{selected.kind==="archive" ? "Read-only archive" : "Original log"} · {history.records} records · {history.context_messages} context messages</small>
      {#if history.partition_count > 1 || history.owner.kind !== "default"}<nav aria-label="History partitions">
        {#each history.partitions as part}<button disabled={!!busy} aria-pressed={same(part.owner,history.owner)} onclick={()=>page(0,history!.partition_offset,part.owner)}>{ownerName(part.owner)} · {part.records}</button>{/each}
        {#if history.partition_offset}<button disabled={!!busy} onclick={()=>page(history!.offset,history!.partition_offset-32)}>Previous partitions</button>{/if}
        {#if history.partition_offset+32<history.partition_count}<button disabled={!!busy} onclick={()=>page(history!.offset,history!.partition_offset+32)}>More partitions</button>{/if}
      </nav>{/if}
      {#if history.omitted_records}<p>{history.omitted_records} records could not be parsed into conversation context.</p>{/if}
      {#if history.context_messages}
        <section class="entries" aria-label="Retained context">
          {#each history.preview as item,i}
            {@const message = history.context_messages-history.offset-history.preview.length+i}
            <div><strong>{item.role}</strong>
              {#if item.truncated}
                <button aria-expanded={expanded?.message === message} disabled={!!busy} onclick={()=>toggleMessage(message)}>
                  {expanded?.message === message ? "Close reader" : "Read message"}
                </button>
              {/if}
              {#if expanded?.message === message}
                {#key expanded}<MessagePages locator={expanded} read={readMessage} active={true}/>{/key}
              {:else}<pre>{item.text}{item.truncated ? "…" : ""}</pre>{/if}
            </div>
          {/each}
        </section>
        {#if history.context_messages>12}<nav aria-label="Context pages">
          <button disabled={!!busy || history.offset+12>=history.context_messages} onclick={()=>page(history!.offset+12,history!.partition_offset)}>Earlier</button>
          <button disabled={!!busy || history.offset===0} onclick={()=>page(Math.max(0,history!.offset-12),history!.partition_offset)}>Later</button>
        </nav>{/if}
      {/if}
      {#if history.destination}<p>Continue in an independent Session with the retained context. Execution starts with your next message.</p>
        <button disabled={!!busy} onclick={resume}>Open independent conversation</button>
      {:else}<p>This partition has no resumable conversation context.</p>{/if}
    {/if}
    {#if indexed}<button disabled={!!busy} onclick={()=>list(catalog?.offset)}>Back to indexed history</button>{/if}
  {:else if index}
    <small>{index.source.session}</small>
    <p>{index.records} retained records · {index.gaps} missing sequence numbers · {index.missing_images} missing images · {index.missing_outputs} missing tool outputs</p>
    <section class="entries" aria-label="Index preview">{#each index.preview as text}<pre>{text}</pre>{/each}</section>
    <p>Recover this partial snapshot into a separate read-only archive.</p>
    <nav><button disabled={!!busy} onclick={recover}>Recover archive</button><button disabled={!!busy} onclick={()=>{index=undefined;problem="";}}>Back to results</button></nav>
  {:else}
    <form onsubmit={e=>{e.preventDefault();list();}}><input bind:this={filter} type="search" bind:value={query} maxlength="256" aria-label="Filter indexed history" placeholder="Find a Session or project…"/><button>Find</button></form>
    {#if catalog}
      <section class="entries" aria-label="Indexed Sessions">{#each catalog.entries as row}
        <button class="row" disabled={!!busy} onclick={()=>pick(row)}><span>{row.title}</span><small>{row.project ?? "Outside project"} · {row.messages} messages</small></button>
      {:else}<p>No indexed Sessions match this search.</p>{/each}</section>
      {#if catalog.total>32}<nav><button disabled={!!busy || !catalog.offset} onclick={()=>list(catalog!.offset-32)}>Previous</button>
        <span>{catalog.offset+1}–{catalog.offset+catalog.entries.length} / {catalog.total}</span><button disabled={!!busy || catalog.offset+32>=catalog.total} onclick={()=>list(catalog!.offset+32)}>Next</button></nav>{/if}
    {/if}
  {/if}
</dialog>
<style>
  dialog { width:min(78ch,95vw); max-height:88dvh; overflow:auto; background:var(--bg); color:var(--fg); border:1px solid var(--console-border); padding:1lh 2ch; font:inherit; }
  dialog::backdrop {background:var(--scrim);} header, nav, form {display:flex; align-items:center; gap:1ch; flex-wrap:wrap;}
  header {justify-content:space-between;} h2,h3,p {margin:.55lh 0;} input {min-width:12ch;flex:1;}
  .entries {max-height:40dvh; overflow:auto; overscroll-behavior:contain; margin:.5lh 0;}
  .entries > div {padding:.5lh 1ch;border-bottom:1px dotted var(--work-rail);} .row {display:grid;text-align:start;width:100%;padding:.5lh 1ch;}
  pre {font:inherit;white-space:pre-wrap;overflow-wrap:anywhere;margin:.3lh 0;} small {color:var(--work-meta);overflow-wrap:anywhere;}
  button[aria-pressed="true"] {color:var(--accent);}
</style>
