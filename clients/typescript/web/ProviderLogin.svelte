<script lang="ts">
  import {onMount, tick} from "svelte";
  import type {Dtos} from "../src/index.ts";
  import type { ProviderLoginFlow } from "./host-settings.ts";
  import WorkMark from "./WorkMark.svelte";
  let {flow, scope, current, back, refreshed}: {flow:ProviderLoginFlow;scope:string;current:()=>boolean;back:()=>void;refreshed:()=>void} = $props();
  let attempt = $state.raw<Dtos["ProviderLoginAttempt"]>();
  let name = $state("Codex"), problem = $state(""), busy = $state(false), ready = $state(false);
  let input = $state<HTMLInputElement>();
  let requestId:string | undefined;
  let pending:AbortController | undefined;
  let timer:ReturnType<typeof setTimeout> | undefined;
  let installed:string | undefined;
  let freshForm = false;
  const waiting = $derived(attempt?.status.state === "waiting" || attempt?.status.state === "exchanging");
  async function sync(start = false) {
    if (pending || !current()) return;
    if (start) freshForm=false;
    clearTimeout(timer);
    const call = new AbortController();
    pending = call; busy = true; problem = "";
    try {
      const result = start ? await flow.startProviderLogin?.(scope,requestId ??= crypto.randomUUID(),name.trim(),{signal:call.signal})
        : await flow.providerLoginStatus?.(scope,{signal:call.signal});
      if (!result) return;
      if (pending !== call || !current()) return;
      attempt = result.attempt ?? undefined;
      if (attempt) {name = attempt.name; requestId = undefined;}
      ready = true;
      if (attempt?.status.state === "installed" && installed !== attempt.request_id) {
        installed = attempt.request_id;
        refreshed();
      }
      if (waiting && !document.hidden) timer = setTimeout(() => void sync(),1200);
    } catch (err) {
      if (pending === call && !call.signal.aborted) problem = err instanceof Error ? err.message : "Could not read sign-in status";
    } finally {if (pending === call) {pending=undefined;busy=false;}}
  }
  onMount(() => {
    void sync().then(tick).then(() => {if (!attempt && !problem && input?.isConnected) input.focus();});
    const visibility = () => { clearTimeout(timer); if (!document.hidden && (!freshForm || waiting)) void sync(); };
    document.addEventListener("visibilitychange",visibility);
    return () => {clearTimeout(timer); pending?.abort(); pending=undefined; document.removeEventListener("visibilitychange",visibility);};
  });
  function another() { freshForm=true; attempt=undefined;requestId=undefined;problem="";void tick().then(()=>input?.focus()); }
</script>
<nav><button onclick={back}>‹ Providers</button><strong>Account sign-in</strong></nav>
{#if problem}<p role="alert">{problem}</p><button disabled={busy} onclick={()=>sync()}>Check sign-in</button>{/if}
{#if attempt}
  <p>{attempt.name}</p>
  {#if attempt.status.state === "waiting"}
    <p><WorkMark running/> Waiting for authorization</p>
    <a href={attempt.status.authorization_url} target="_blank" rel="noopener noreferrer">Open authorization page ↗</a>
    <p>Complete sign-in in a browser on the machine running this host. You can close this panel and reopen it to check progress.</p>
  {:else if attempt.status.state === "exchanging"}
    <p role="status"><WorkMark running/> Connecting the account and discovering models…</p>
  {:else if attempt.status.state === "installed"}
    <p role="status">Account connected · {attempt.status.models} models</p>
    <button disabled={busy} onclick={another}>Sign in to another account</button>
  {:else}
    <p role="status">Sign-in did not complete.</p><button disabled={busy} onclick={another}>Start again</button>
  {/if}
{:else if ready}
  <form onsubmit={e=>{e.preventDefault();if(!busy && name.trim()) void sync(true);}}>
    <label>Account name<input bind:this={input} bind:value={name} oninput={()=>requestId=undefined} maxlength="256" required disabled={busy}/></label>
    <button disabled={busy || !name.trim()}>Start sign-in</button>
  </form>
{:else if !problem}<p role="status"><WorkMark running/> Reading sign-in status…</p>{/if}
<style>
  nav, form {display:flex;align-items:center;gap:1ch;flex-wrap:wrap}
  label {display:grid;gap:.25lh} form {align-items:end;margin-top:1lh}
  p {margin:.65lh 0} a {color:var(--accent)}
</style>
