<script lang="ts" module>
  import type { AtmanClient } from "../src/index.ts";

  export type FlowHubConnection = {
    mountSessions: (container: HTMLElement, search: HTMLInputElement) => () => void;
    controls?: AtmanClient;
    composeControls?: boolean;
    signal: AbortSignal;
  };
</script>

<script lang="ts">
  import { tick } from "svelte";
  import ControlHistory from "./ControlHistory.svelte";
  import FlowMap from "./FlowMap.svelte";
  import type { FlowMapView } from "./flow-map.ts";

  let { connection, map, pending, open }:
    { connection: FlowHubConnection | undefined; map: FlowMapView | undefined; pending: boolean; open: boolean } = $props();

  let requested = $state<"flows" | "sessions" | "controls">();
  let showHistory = $state(false);
  const page = $derived(requested ?? (map ? "flows" : "sessions"));
  let root: HTMLElement | undefined = $state();
  let directory: HTMLElement | undefined = $state();
  let search: HTMLInputElement | undefined = $state();

  $effect(() => {
    if (open && page === "sessions" && connection && directory && search) return connection.mountSessions(directory, search);
  });

  export async function focus() {
    await tick();
    (page === "flows" ? root?.querySelector<HTMLElement>(".flow-map") : search ?? root?.querySelector<HTMLElement>("nav button[aria-current='page']"))
      ?.focus({ preventScroll: true });
  }

  export async function openTab(next: "sessions" | "flows" | "controls") {
    show(next);
    await tick();
    await focus();
  }

  function show(next: NonNullable<typeof requested>) {
    requested = next;
    if (next === "controls") showHistory = true;
    if (next === "flows") map?.refresh();
  }
</script>

<section class="flow-hub" aria-label="Flow Hub" bind:this={root}>
  <nav aria-label="Flow Hub views">
    {#if connection}<button type="button" aria-current={page === "sessions" ? "page" : undefined} onclick={() => show("sessions")}>Projects</button>{/if}
    <button type="button" aria-current={page === "flows" ? "page" : undefined} disabled={!map} onclick={() => show("flows")}>Flow Map</button>
    {#if connection?.controls}<button type="button" aria-current={page === "controls" ? "page" : undefined} onclick={() => show("controls")}>Control History</button>{/if}
  </nav>
  {#if page === "sessions" && connection}
    <div class="hub-directory">
      <input type="search" maxlength="256" aria-label="Search Projects and Sessions" placeholder="Find a Project or Session…" bind:this={search} />
      <div bind:this={directory} class="hub-sessions"></div>
    </div>
  {:else if open && page === "flows" && map}
    <FlowMap {...map} {pending} />
  {:else if open && page !== "controls"}
    <p role="status" class="map-unavailable">{pending ? "Loading Flows…" : "Select a Session to see its Flow Map."}</p>
  {/if}
  {#if showHistory && connection?.controls}
    <div class="hub-controls" hidden={page !== "controls"}>
      {#key connection}
        <ControlHistory source={connection.controls} signal={connection.signal} {map} compose={connection.composeControls === true} />
      {/key}
    </div>
  {/if}
</section>

<style>
  .flow-hub { display: grid; grid-template-rows: auto minmax(0, 1fr); min-inline-size: 0; min-block-size: 0; }
  nav { display: flex; gap: .25rem; padding: .55rem .8rem 0; overflow: auto; border-block-end: 1px solid var(--line); }
  nav button { flex: none; border: 0; border-radius: 0; border-block-end: 2px solid transparent; padding: .3rem .65rem; }
  nav [aria-current="page"] { color: var(--accent); border-block-end-color: currentColor; }
  .hub-directory { display: grid; grid-template-rows: auto minmax(0, 1fr); padding: .6rem 1rem 0; gap: .4rem; min-block-size: 0; }
  .hub-directory input { min-inline-size: 0; inline-size: min(24rem, 100%); }
  .hub-sessions { overflow: auto; min-block-size: 0; }
  .hub-controls { min-block-size: 0; display: grid; grid-template-rows: minmax(0, 1fr); }
  .hub-controls[hidden] { display: none; }
  .map-unavailable { color: var(--muted); margin: 1rem; }
</style>
