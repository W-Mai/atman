<script lang="ts">
  import { tick, type Snippet } from "svelte";

  type Surface = "overview" | "activity";
  type Activity = {
    capability: "activity.read";
    state: "idle" | "busy" | "unavailable";
    responseNeeded?: boolean;
    content: Snippet<[visible: boolean]>;
  };

  let { open, compact, blocked, availableTarget, primaryLabel, setOpen, overviewContent, activity, showOverview }: {
    open: boolean;
    compact: boolean;
    blocked: boolean;
    availableTarget: boolean;
    primaryLabel: string;
    setOpen: (open: boolean) => void;
    overviewContent: Snippet;
    showOverview: (visible: boolean) => void;
    activity?: Activity | undefined;
  } = $props();

  let surface = $state<Surface>("overview");
  let overviewTrigger: HTMLButtonElement;
  let transcriptTrigger: HTMLButtonElement;
  let activityTrigger = $state<HTMLButtonElement>();
  let activityPane = $state<HTMLDivElement>();
  let available = $derived(activity?.capability === "activity.read");
  let selected = $derived(available && surface === "activity" ? "activity" : "overview");
  let attention = $derived(activity?.state === "busy" && (!open || selected !== "activity"));
  let activityLabel = $derived(attention ? activity?.responseNeeded ? "Activity · requests" : "Activity · work running" : "Activity");
  const id = $props.id();

  $effect(() => showOverview(open && selected === "overview" && !blocked));

  $effect.pre(() => {
    if (available) return;
    const focused = document.activeElement;
    const restore = focused === activityTrigger || activityPane?.contains(focused);
    if (surface === "activity") surface = "overview";
    if (restore) void tick().then(() => {
      if (!blocked) overviewTrigger?.focus({ preventScroll: true });
    });
  });

  let externalTrigger: HTMLButtonElement | undefined;

  export async function openActivity(trigger?: HTMLButtonElement): Promise<void> {
    if (!available || blocked) return;
    externalTrigger = trigger;
    surface = "activity";
    setOpen(true);
    await tick();
    if (!open || blocked || selected !== "activity" || externalTrigger !== trigger) return;
    const approvals = activityPane?.querySelector<HTMLElement>("[data-approval-region]");
    if (approvals) approvals.focus();
    else activityTrigger?.focus({ preventScroll: true });
  }

  export async function close(returnFocus = false): Promise<void> {
    const origin = selected;
    const source = externalTrigger;
    externalTrigger = undefined;
    setOpen(false);
    if (!returnFocus) return;
    await tick();
    if (!open && !blocked) {
      const trigger = origin === "activity" && available ? activityTrigger : overviewTrigger;
      const restore = source?.isConnected && !source.closest("[hidden], [inert]") ? source : compact ? transcriptTrigger : trigger;
      restore?.focus({ preventScroll: true });
    }
  }

  function activate(next: Surface) {
    if (next !== selected) externalTrigger = undefined;
    if (open && selected === next) {
      if (!compact) void close(true);
      return;
    }
    surface = next;
    setOpen(true);
  }
</script>

<div class="focus-rail" inert={blocked}>
  <div class="focus-controls" role="group" aria-label="Focus panel view" hidden={!availableTarget && !activity}>
    <button bind:this={transcriptTrigger} type="button" class="focus-back" hidden={!compact} aria-pressed={!open} onclick={() => close(true)}>
      {primaryLabel}
    </button>
    <button bind:this={overviewTrigger} data-command="overview" type="button" class="focus-trigger" aria-expanded={open && selected === "overview"}
      aria-controls={`${id}-overview`} aria-label="Overview" title="Overview" onclick={() => activate("overview")}>
      <span class="focus-initial" aria-hidden="true">≡</span>
      <span class="focus-label">Overview</span>
    </button>
    {#if available}
      <button bind:this={activityTrigger} data-command="activity" type="button" class="focus-trigger" aria-expanded={open && selected === "activity"}
        aria-controls={`${id}-activity`} aria-label={activityLabel} title={activityLabel} onclick={() => activate("activity")}>
        <span class="focus-initial" aria-hidden="true">⣿</span>
        <span class="focus-label">Activity</span>
        {#if attention}
          {#if activity?.responseNeeded}<span class="attention urgent" aria-hidden="true">!</span>
          {:else}<span class="attention loading-mark" aria-hidden="true"></span>{/if}
        {/if}
      </button>
    {/if}
  </div>

  <div class="overview" hidden={!open}>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (Allow keyboard scrolling of the independent region.) -->
    <div id={`${id}-overview`} class="focus-content" role="region" aria-label="Overview" tabindex="0" hidden={selected !== "overview"}>
      {@render overviewContent()}
    </div>
    {#if activity && available}
      <div bind:this={activityPane} id={`${id}-activity`} class="focus-content" role="region" aria-label="Activity" hidden={selected !== "activity"}>
        {@render activity.content(open && selected === "activity" && !blocked)}
      </div>
    {/if}
  </div>
</div>

<style>
  .focus-content { min-height: 0; height: 100%; overflow: auto; overscroll-behavior: contain; }
  .attention { position: absolute; inset-inline: 0; bottom: .08rem; margin: auto; line-height: 1; font-size: var(--fs-xs); text-align: center; }
  .attention.urgent { color: var(--warn); font-weight: 700; }
</style>
