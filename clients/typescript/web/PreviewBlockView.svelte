<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import type { Dtos, JsonValue } from "../src/index.ts";
  import AnswerText from "./AnswerText.svelte";
  import DiagramReader from "./DiagramReader.svelte";
  import ImageZoom from "./ImageZoom.svelte";
  import MermaidViewer from "./MermaidViewer.svelte";
  import { readDiagramPalette } from "./diagram-renderer.ts";
  import {
    decodePreviewImageBlob,
    defaultPreviewFieldValue,
    discreteIntegerScale,
    formatNumberDisplay,
    getPreviewInteractiveState,
    mountHtmlPreviewStage,
    parseBlockControls,
    parseBlockWidgets,
    setPreviewInteractiveState,
    smartNumberStep,
    splitUnifiedDiff,
    type HtmlPreviewStageHandle,
    type PreviewControlField,
    type PreviewControlSpec,
    type PreviewControlStatus,
  } from "./preview-blocks.ts";
  import { observeTheme } from "./theme.ts";

  const QUICK_SUBMIT_DEBOUNCE_MS = 450;

  let {
    block,
    title = "preview",
    stateKey,
    interactionToken,
    oninteract,
  }: {
    block: Dtos["PreviewBlockDto"];
    title?: string;
    stateKey?: string | undefined;
    interactionToken?: string | undefined;
    oninteract?: ((
      action: string,
      payload: Readonly<Record<string, JsonValue>>,
    ) => Promise<Dtos["FlowPreviewInteractResponse"]>) | undefined;
  } = $props();

  let dark = $state(false);
  let openDiagram = $state(false);
  let openHtmlModal = $state(false);
  let htmlDialog = $state<HTMLDialogElement>();
  let htmlShowSource = $state(false);
  let htmlTall = $state(false);
  let htmlCopied = $state(false);
  let htmlInlineHost = $state<HTMLDivElement>();
  let htmlModalHost = $state<HTMLDivElement>();
  let htmlMeasuredHeight = $state<number>();
  let htmlInlineStage: HtmlPreviewStageHandle | undefined;
  let htmlModalStage: HtmlPreviewStageHandle | undefined;
  let diffMode = $state<"unified" | "split">("unified");
  let diffFileIndex = $state(0);
  let imageActual = $state(false);
  let imageZoom = $state(false);
  let imageOpener: HTMLElement | undefined;
  let imageUrl = $state<string>();
  let imageError = $state<string>();
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  $effect(() => observeTheme((_choice, theme) => { dark = theme === "dark"; }));

  const payload = $derived((block.payload ?? {}) as Record<string, unknown>);
  const markdownText = $derived(block.kind === "markdown" && typeof payload.content === "string" ? payload.content : "");
  const mermaidSource = $derived(block.kind === "mermaid" && typeof payload.source === "string" ? payload.source : "");
  const htmlFragment = $derived(block.kind === "html" && typeof payload.fragment === "string" ? payload.fragment : "");
  const htmlInlineHeight = $derived(
    htmlTall
      ? "min(72vh, 48rem)"
      : htmlMeasuredHeight
        ? `${Math.max(150, Math.min(520, htmlMeasuredHeight + 12))}px`
        : "18rem",
  );
  const diffPatch = $derived(block.kind === "diff" && typeof payload.patch_text === "string" ? payload.patch_text : "");
  const diffFiles = $derived(diffPatch ? splitUnifiedDiff(diffPatch) : []);
  const activeDiff = $derived(diffFiles[Math.min(diffFileIndex, Math.max(0, diffFiles.length - 1))]);
  const controls = $derived(parseBlockControls(payload));
  const widgets = $derived(parseBlockWidgets(payload));
  const interactive = $derived(controls.length > 0 && Boolean(interactionToken) && Boolean(oninteract));
  const mermaidNodeClick = $derived(interactive && controls.some((ctrl) => ctrl.action === "node_click"));
  const quickControls = $derived(
    controls.filter((ctrl) => ctrl.fields.length === 0 && !(block.kind === "mermaid" && ctrl.action === "node_click")),
  );
  const formControls = $derived(controls.filter((ctrl) => ctrl.fields.length > 0));

  const resolvedStateKey = $derived(stateKey ?? block.id);
  let mounted = true;
  let loadedStateKey: string | undefined;
  let selectedFormIdx = $state(0);
  const activeFormControl = $derived(formControls[Math.min(selectedFormIdx, Math.max(0, formControls.length - 1))]);
  let fieldValues = $state<Record<string, JsonValue>>({});
  let numberDrafts = $state<Record<string, string>>({});
  let numberBadInput = $state<Record<string, boolean>>({});
  let controlStatuses = $state<Record<string, PreviewControlStatus>>({});
  let lastSubmittedAt: Record<string, number> = {};
  let latestHtmlStatusKey = $state<string>();

  function fieldKey(action: string, fieldName: string): string {
    return `${block.id}:${action}:${fieldName}`;
  }

  function statusNotice(status: PreviewControlStatus | undefined, label?: string): { tone: "ok" | "error"; text: string } | undefined {
    if (!status || status.state === "sending") return undefined;
    if (status.state === "sent") {
      const suffix = status.delivery === "at_boundary" ? "nudged" : "queued";
      return { tone: "ok", text: label ? `✓ ${label} ${suffix}` : `✓ ${suffix}` };
    }
    return { tone: "error", text: status.text };
  }

  const mermaidNotice = $derived(statusNotice(controlStatuses["node_click"], "node_click"));
  const htmlNotice = $derived(
    latestHtmlStatusKey ? statusNotice(controlStatuses[latestHtmlStatusKey], latestHtmlStatusKey) : undefined,
  );

  function persistInteractiveState(key = resolvedStateKey): void {
    const persistedNumbers: Record<string, string> = {};
    for (const [fieldKey, draft] of Object.entries(numberDrafts)) {
      persistedNumbers[fieldKey] = numberBadInput[fieldKey] ? "" : draft;
    }
    setPreviewInteractiveState(key, {
      selectedFormIdx,
      fieldValues: { ...fieldValues },
      numberDrafts: persistedNumbers,
      controlStatuses: { ...controlStatuses },
      lastSubmittedAt: { ...lastSubmittedAt },
    });
  }

  function clearControlError(action: string): void {
    if (controlStatuses[action]?.state === "error") {
      const next = { ...controlStatuses };
      delete next[action];
      controlStatuses = next;
    }
  }

  function setFieldValue(key: string, value: JsonValue, action: string): void {
    fieldValues[key] = value;
    clearControlError(action);
    persistInteractiveState();
  }

  function setNumberValue(key: string, value: number, action: string): void {
    delete numberBadInput[key];
    fieldValues[key] = value;
    numberDrafts[key] = String(value);
    clearControlError(action);
    persistInteractiveState();
  }

  function clearNumberValue(key: string, action: string): void {
    delete numberBadInput[key];
    delete fieldValues[key];
    numberDrafts[key] = "";
    clearControlError(action);
    persistInteractiveState();
  }

  function stepDiscreteNumber(
    key: string,
    lo: number,
    hi: number,
    delta: number,
    action: string,
  ): void {
    const existing = fieldValues[key];
    const base = typeof existing === "number" && Number.isFinite(existing) ? Math.round(existing) : undefined;
    const next = base === undefined ? (delta > 0 ? lo : hi) : Math.max(lo, Math.min(hi, base + delta));
    setNumberValue(key, next, action);
  }

  $effect(() => {
    const keyForState = resolvedStateKey;
    const switching = loadedStateKey !== keyForState;
    const cached = switching ? getPreviewInteractiveState(keyForState) : undefined;
    const prevFields = switching ? (cached?.fieldValues ?? {}) : untrack(() => fieldValues);
    const prevNumbers = switching ? (cached?.numberDrafts ?? {}) : untrack(() => numberDrafts);
    const seeded: Record<string, JsonValue> = {};
    const seededNumbers: Record<string, string> = {};
    for (const ctrl of controls) {
      for (const field of ctrl.fields) {
        const key = fieldKey(ctrl.action, field.name);
        const existing = prevFields[key];
        const hasPriorNumberDraft = field.kind === "number" && prevNumbers[key] !== undefined;
        const value = existing !== undefined
          ? existing
          : hasPriorNumberDraft
            ? undefined
            : defaultPreviewFieldValue(field);
        if (value !== undefined) seeded[key] = value;
        if (field.kind === "number") {
          const existingDraft = prevNumbers[key];
          seededNumbers[key] = existingDraft !== undefined
            ? existingDraft
            : typeof value === "number"
              ? String(value)
              : "";
        }
      }
    }
    if (switching) {
      loadedStateKey = keyForState;
      selectedFormIdx = cached?.selectedFormIdx ?? 0;
      controlStatuses = cached ? { ...cached.controlStatuses } : {};
      lastSubmittedAt = cached ? { ...cached.lastSubmittedAt } : {};
      numberBadInput = {};
      latestHtmlStatusKey = undefined;
    }
    fieldValues = seeded;
    numberDrafts = seededNumbers;
    if (controls.length > 0) {
      setPreviewInteractiveState(keyForState, {
        selectedFormIdx: untrack(() => selectedFormIdx),
        fieldValues: { ...seeded },
        numberDrafts: { ...seededNumbers },
        controlStatuses: { ...untrack(() => controlStatuses) },
        lastSubmittedAt: { ...lastSubmittedAt },
      });
    }
  });

  function updateStatusForKey(cardKey: string, action: string, status: PreviewControlStatus): void {
    const cached = getPreviewInteractiveState(cardKey);
    if (cached) {
      setPreviewInteractiveState(cardKey, {
        ...cached,
        controlStatuses: { ...cached.controlStatuses, [action]: status },
      });
    }
    if (mounted && resolvedStateKey === cardKey) {
      controlStatuses = { ...controlStatuses, [action]: status };
      persistInteractiveState(cardKey);
    }
  }

  async function dispatchInteraction(
    action: string,
    actionPayload: Readonly<Record<string, JsonValue>>,
    fromHtml = false,
  ): Promise<Dtos["FlowPreviewInteractResponse"]> {
    if (!oninteract || !interactionToken) {
      throw new Error("Interactive controls are only active inline inside a live session conversation.");
    }
    const cardKey = resolvedStateKey;
    if (fromHtml) latestHtmlStatusKey = action;
    updateStatusForKey(cardKey, action, { state: "sending" });
    try {
      const receipt = await oninteract(action, actionPayload);
      updateStatusForKey(cardKey, action, {
        state: "sent",
        delivery: receipt.delivery === "at_boundary" ? "at_boundary" : "next_turn",
      });
      return receipt;
    } catch (err) {
      const msg = err instanceof Error && err.message ? err.message : "Could not send preview interaction.";
      updateStatusForKey(cardKey, action, { state: "error", text: msg });
      throw err;
    }
  }

  function submitDeclaredControl(ctrl: PreviewControlSpec): void {
    if (controlStatuses[ctrl.action]?.state === "sending") return;
    if (ctrl.fields.length === 0) {
      const now = Date.now();
      const prev = lastSubmittedAt[ctrl.action] ?? 0;
      if (now - prev < QUICK_SUBMIT_DEBOUNCE_MS) return;
      lastSubmittedAt[ctrl.action] = now;
      persistInteractiveState();
    }
    const setError = (text: string) => {
      controlStatuses = { ...controlStatuses, [ctrl.action]: { state: "error", text } };
      persistInteractiveState();
    };
    const out: Record<string, JsonValue> = {};
    for (const field of ctrl.fields) {
      const key = fieldKey(ctrl.action, field.name);
      const labelText = field.label ?? field.name;
      if (field.kind === "number") {
        if (numberBadInput[key]) {
          setError(`${labelText} must be a valid number.`);
          return;
        }
        const raw = (numberDrafts[key] ?? "").trim();
        if (raw === "") {
          if (!field.required) continue;
          setError(`${labelText} is required.`);
          return;
        }
        const num = Number(raw);
        if (!Number.isFinite(num)) {
          setError(`${labelText} must be a valid number.`);
          return;
        }
        if (field.min !== undefined && num < field.min) {
          setError(`${labelText} must be >= ${field.min}.`);
          return;
        }
        if (field.max !== undefined && num > field.max) {
          setError(`${labelText} must be <= ${field.max}.`);
          return;
        }
        out[field.name] = discreteIntegerScale(field.min, field.max) ? Math.round(num) : num;
      } else if (field.kind === "multi_select") {
        const current = fieldValues[key];
        const list = Array.isArray(current) ? current.filter((v): v is string => typeof v === "string") : [];
        if (field.min !== undefined && list.length < field.min) {
          setError(`${labelText} requires at least ${field.min} selection(s).`);
          return;
        }
        if (field.max !== undefined && list.length > field.max) {
          setError(`${labelText} allows at most ${field.max} selection(s).`);
          return;
        }
        if (!field.required && list.length === 0) continue;
        out[field.name] = list;
      } else if (field.kind === "single_select") {
        const val = typeof fieldValues[key] === "string" ? (fieldValues[key] as string) : "";
        if (!val) {
          if (!field.required) continue;
          setError(`${labelText} is required.`);
          return;
        }
        out[field.name] = val;
      } else if (field.kind === "text") {
        const val = typeof fieldValues[key] === "string" ? (fieldValues[key] as string) : "";
        if (!field.required && val === "") continue;
        out[field.name] = val;
      } else {
        out[field.name] = fieldValues[key] === true;
      }
    }
    void dispatchInteraction(ctrl.action, out).catch(() => {});
  }

  function toggleMultiOption(action: string, field: PreviewControlField, opt: string): void {
    const key = fieldKey(action, field.name);
    const current = fieldValues[key];
    const list = Array.isArray(current) ? current.filter((v): v is string => typeof v === "string") : [];
    if (list.includes(opt)) {
      setFieldValue(key, list.filter((item) => item !== opt), action);
      return;
    }
    if (field.max !== undefined && list.length >= field.max) {
      controlStatuses = {
        ...controlStatuses,
        [action]: { state: "error", text: `${field.label ?? field.name} allows at most ${field.max} selection(s).` },
      };
      persistInteractiveState();
      return;
    }
    setFieldValue(key, [...list, opt], action);
  }

  function handleMermaidNodeClick(node: { nodeId: string; label: string }): void {
    if (!mermaidNodeClick || controlStatuses["node_click"]?.state === "sending") return;
    void dispatchInteraction("node_click", { node_id: node.nodeId, label: node.label }).catch(() => {});
  }

  $effect(() => {
    if (block.kind !== "image") {
      imageUrl = undefined;
      imageError = undefined;
      return;
    }
    const b64 = typeof payload.image_base64 === "string" ? payload.image_base64 : "";
    const mime = typeof payload.media_type === "string" ? payload.media_type : undefined;
    if (!b64) {
      imageError = "Image payload is missing.";
      return;
    }
    try {
      const blob = decodePreviewImageBlob(b64, mime);
      const url = URL.createObjectURL(blob);
      imageUrl = url;
      imageError = undefined;
      return () => {
        URL.revokeObjectURL(url);
        if (imageUrl === url) imageUrl = undefined;
      };
    } catch {
      imageError = "Image data could not be decoded.";
    }
  });

  $effect(() => {
    if (block.kind !== "html" || htmlShowSource || !htmlFragment || !htmlInlineHost) return;
    const initialDark = untrack(() => dark);
    const handle = mountHtmlPreviewStage(htmlInlineHost, {
      fragment: htmlFragment,
      dark: initialDark,
      palette: readDiagramPalette(initialDark),
      title: untrack(() => title),
      onHeight(h) { htmlMeasuredHeight = h; },
      onInteract: (action, data) => dispatchInteraction(action, data, true),
    });
    htmlInlineStage = handle;
    return () => {
      if (htmlInlineStage === handle) htmlInlineStage = undefined;
      handle.destroy();
    };
  });

  $effect(() => {
    if (block.kind === "html" && htmlFragment) {
      htmlInlineStage?.update(htmlFragment, dark, readDiagramPalette(dark));
      htmlModalStage?.update(htmlFragment, dark, readDiagramPalette(dark));
    }
  });

  $effect(() => {
    if (!openHtmlModal || block.kind !== "html" || !htmlFragment || !htmlModalHost) return;
    const initialDark = untrack(() => dark);
    const handle = mountHtmlPreviewStage(htmlModalHost, {
      fragment: htmlFragment,
      dark: initialDark,
      palette: readDiagramPalette(initialDark),
      title: untrack(() => title),
      onInteract: (action, data) => dispatchInteraction(action, data, true),
    });
    htmlModalStage = handle;
    return () => {
      if (htmlModalStage === handle) htmlModalStage = undefined;
      handle.destroy();
    };
  });

  $effect(() => {
    if (openHtmlModal && htmlDialog && !htmlDialog.open) {
      htmlDialog.showModal();
    }
  });

  onDestroy(() => {
    mounted = false;
    if (controls.length > 0) persistInteractiveState();
    if (copyTimer) clearTimeout(copyTimer);
  });

  async function copyHtml() {
    if (!htmlFragment) return;
    try {
      await navigator.clipboard.writeText(htmlFragment);
      htmlCopied = true;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => { htmlCopied = false; }, 1600);
    } catch { /* Clipboard optional. */ }
  }
</script>

<div class="preview-block" data-kind={block.kind}>
  {#if widgets.length > 0}
    <div class="preview-widgets" role="region" aria-label="Inline preview widgets">
      {#each widgets as widget, idx (idx)}
        {#if widget.kind === "kpi"}
          <div class="widget-section">
            {#if widget.title}<div class="widget-title">{widget.title}</div>{/if}
            <div class="widget-kpi-grid">
              {#each widget.items as item, itemIdx (itemIdx)}
                <div class="widget-kpi" data-tone={item.tone}>
                  <span class="kpi-label">{item.label}</span>
                  <strong class="kpi-value">{item.value}</strong>
                  {#if item.note}<span class="kpi-note">{item.note}</span>{/if}
                </div>
              {/each}
            </div>
          </div>
        {:else if widget.kind === "progress"}
          {@const pct = Math.max(0, Math.min(100, Math.round((widget.value / widget.max) * 100)))}
          <div class="widget-progress" data-tone={widget.tone}>
            <div class="progress-head">
              <span>{widget.label}</span>
              <span>{pct}%{#if widget.note} · {widget.note}{/if}</span>
            </div>
            <div class="progress-track" role="progressbar" aria-valuenow={widget.value} aria-valuemin={0} aria-valuemax={widget.max} aria-label={widget.label}>
              <div class="progress-fill" style={`width:${pct}%`}></div>
            </div>
          </div>
        {:else if widget.kind === "checklist"}
          <div class="widget-section">
            {#if widget.title}<div class="widget-title">{widget.title}</div>{/if}
            <ul class="widget-checklist">
              {#each widget.items as item, itemIdx (itemIdx)}
                <li data-status={item.status}>
                  <span class="check-glyph" aria-hidden="true">{item.status === "done" ? "✓" : item.status === "running" ? "◐" : item.status === "warn" ? "!" : item.status === "error" ? "✗" : "○"}</span>
                  <span class="check-label">{item.label}</span>
                  {#if item.note}<span class="check-note">{item.note}</span>{/if}
                </li>
              {/each}
            </ul>
          </div>
        {/if}
      {/each}
    </div>
  {/if}
  {#if block.kind === "markdown"}
    {#if markdownText.trim()}
      <div class="preview-markdown">
        <AnswerText text={markdownText} />
      </div>
    {/if}
  {:else if block.kind === "mermaid"}
    <MermaidViewer
      source={mermaidSource}
      {dark}
      mode="inline"
      title={title}
      onexpand={() => { openDiagram = true; }}
      onnodeclick={mermaidNodeClick ? handleMermaidNodeClick : undefined}
    />
    {#if openDiagram}
      <DiagramReader
        source={mermaidSource}
        {dark}
        close={() => { openDiagram = false; }}
        onnodeclick={mermaidNodeClick ? handleMermaidNodeClick : undefined}
        notice={mermaidNotice}
      />
    {/if}
  {:else if block.kind === "diff"}
    <div class="preview-diff">
      <div class="preview-toolbar">
        {#if diffFiles.length > 1}
          <select aria-label="Select diff file" bind:value={diffFileIndex}>
            {#each diffFiles as file, idx (file.name + idx)}
              <option value={idx}>{file.name} (+{file.added} −{file.removed})</option>
            {/each}
          </select>
        {:else if activeDiff}
          <span class="diff-file-name">{activeDiff.name}</span>
        {/if}
        {#if activeDiff}
          <span class="diff-counts">
            <span class="diff-add-count">+{activeDiff.added}</span>
            <span class="diff-del-count">−{activeDiff.removed}</span>
          </span>
        {/if}
        <span class="toolbar-actions">
          <button type="button" aria-pressed={diffMode === "unified"} onclick={() => { diffMode = "unified"; }}>Unified</button>
          <button type="button" aria-pressed={diffMode === "split"} onclick={() => { diffMode = "split"; }}>Split</button>
        </span>
      </div>

      {#if activeDiff && diffMode === "unified"}
        <div class="diff-scroll" role="region" aria-label="Unified diff">
          <table class="diff-table">
            <tbody>
              {#each activeDiff.unified as row}
                <tr class="diff-row" data-diff={row.kind}>
                  <td class="ln">{row.oldLine ?? ""}</td>
                  <td class="ln">{row.newLine ?? ""}</td>
                  <td class="sign">{row.kind === "add" ? "+" : row.kind === "del" ? "−" : row.kind === "hunk" ? "@@" : " "}</td>
                  <td class="code">{row.text}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if activeDiff && diffMode === "split"}
        <div class="diff-scroll" role="region" aria-label="Split diff">
          <table class="diff-table split">
            <tbody>
              {#each activeDiff.split as row}
                {#if row.kind === "hunk"}
                  <tr class="diff-row" data-diff="hunk"><td colspan="4" class="code">{row.hunkText}</td></tr>
                {:else}
                  <tr class="diff-row">
                    <td class="ln" data-diff={row.left?.kind}>{row.left?.line ?? ""}</td>
                    <td class="code" data-diff={row.left?.kind}>{row.left?.text ?? ""}</td>
                    <td class="ln" data-diff={row.right?.kind}>{row.right?.line ?? ""}</td>
                    <td class="code" data-diff={row.right?.kind}>{row.right?.text ?? ""}</td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <pre class="preview-raw">{diffPatch || "Empty diff."}</pre>
      {/if}
    </div>
  {:else if block.kind === "image"}
    <div class="preview-image">
      <div class="preview-toolbar">
        <span class="toolbar-label">{typeof payload.media_type === "string" ? payload.media_type : "image"}</span>
        <span class="toolbar-actions">
          <button type="button" aria-pressed={!imageActual} onclick={() => { imageActual = false; }}>Fit</button>
          <button type="button" aria-pressed={imageActual} onclick={() => { imageActual = true; }}>1:1</button>
          {#if imageUrl}
            <button type="button" onclick={(e) => { imageOpener = e.currentTarget; imageZoom = true; }}>Zoom</button>
            <a class="toolbar-link" href={imageUrl} download={`${block.id}.png`}>Download</a>
          {/if}
        </span>
      </div>
      {#if imageError}
        <p class="preview-error" role="status">{imageError}</p>
      {:else if imageUrl}
        <div class="image-stage" class:actual={imageActual}>
          <button type="button" class="image-trigger" aria-label="Enlarge preview image"
            onclick={(e) => { imageOpener = e.currentTarget; imageZoom = true; }}>
            <img src={imageUrl} alt={title} decoding="async" />
          </button>
        </div>
      {/if}
    </div>
    {#if imageZoom && imageUrl}
      <ImageZoom src={imageUrl} {title} onclose={() => { imageZoom = false; imageOpener?.focus(); }} />
    {/if}
  {:else if block.kind === "html"}
    <div class="preview-html">
      <div class="preview-toolbar">
        <span class="toolbar-label">sandboxed html · opaque origin</span>
        <span class="toolbar-actions">
          <button type="button" aria-pressed={htmlShowSource} onclick={() => { htmlShowSource = !htmlShowSource; }}>
            {htmlShowSource ? "Preview" : "Source"}
          </button>
          {#if !htmlShowSource}
            <button type="button" aria-pressed={htmlTall} onclick={() => { htmlTall = !htmlTall; }}>
              {htmlTall ? "Compact" : "Tall"}
            </button>
          {/if}
          <button type="button" onclick={copyHtml}>{htmlCopied ? "Copied" : "Copy"}</button>
          <button type="button" aria-label="Expand HTML preview" title="Fullscreen" onclick={() => { openHtmlModal = true; }}>⤢</button>
        </span>
      </div>
      {#if htmlShowSource}
        <pre class="preview-raw">{htmlFragment}</pre>
      {:else}
        <div class="preview-html-host" class:tall={htmlTall} style:height={htmlInlineHeight} bind:this={htmlInlineHost}></div>
      {/if}
    </div>
    {#if openHtmlModal}
      <dialog class="html-fullscreen" bind:this={htmlDialog} aria-label={title} onclose={() => { openHtmlModal = false; }}>
        <header>
          <strong>▣　{title}</strong>
          <span class="html-dialog-actions">
            {#if htmlNotice}
              <span class="controls-receipt" data-tone={htmlNotice.tone} role="status">{htmlNotice.text}</span>
            {/if}
            <button type="button" aria-label="Close HTML preview" onclick={() => htmlDialog?.close()}>×</button>
          </span>
        </header>
        <div class="preview-html-host full" bind:this={htmlModalHost}></div>
      </dialog>
    {/if}
  {:else}
    <pre class="preview-raw">{JSON.stringify(block.payload, null, 2)}</pre>
  {/if}

  {#if interactive}
    <div class="preview-controls-bar" role="region" aria-label="Interactive preview controls">
      {#if mermaidNodeClick || quickControls.length > 0}
        <div class="controls-quick-actions">
          {#if mermaidNodeClick}
            <span class="controls-hint">◇ Click a diagram node to send it to the Flow</span>
            {#if mermaidNotice}
              <span class="control-inline-status" data-tone={mermaidNotice.tone} role="status">{mermaidNotice.text}</span>
            {/if}
          {/if}
          {#each quickControls as ctrl (ctrl.action)}
            {@const ctrlStatus = controlStatuses[ctrl.action]}
            {@const ctrlNotice = statusNotice(ctrlStatus)}
            <span class="control-action-item">
              <button
                type="button"
                class="control-submit"
                disabled={ctrlStatus?.state === "sending"}
                onclick={() => submitDeclaredControl(ctrl)}
              >
                ▸ {ctrlStatus?.state === "sending" ? "Sending…" : ctrl.label}
              </button>
              {#if ctrlNotice}
                <span class="control-inline-status" data-tone={ctrlNotice.tone} role="status">{ctrlNotice.text}</span>
              {/if}
            </span>
          {/each}
        </div>
      {/if}
      {#if activeFormControl}
        {@const formStatus = controlStatuses[activeFormControl.action]}
        {@const formNotice = statusNotice(formStatus)}
        <div class="controls-form-section">
          {#if formControls.length > 1}
            <div class="controls-tabs" role="tablist" aria-label="Preview forms">
              {#each formControls as ctrl, idx (ctrl.action)}
                <button
                  type="button"
                  role="tab"
                  aria-selected={selectedFormIdx === idx}
                  onclick={() => { selectedFormIdx = idx; persistInteractiveState(); }}
                >
                  {ctrl.label}
                </button>
              {/each}
            </div>
          {/if}
          <form
            class="controls-form"
            novalidate
            onsubmit={(e) => {
              e.preventDefault();
              submitDeclaredControl(activeFormControl);
            }}
          >
            {#each activeFormControl.fields as field (field.name)}
              {@const key = fieldKey(activeFormControl.action, field.name)}
              {@const labelText = field.label ?? field.name}
              <div class="control-field" data-field-kind={field.kind}>
                {#if field.kind === "confirm"}
                  <label class="control-check">
                    <input
                      type="checkbox"
                      checked={fieldValues[key] === true}
                      onchange={(e) => { setFieldValue(key, e.currentTarget.checked, activeFormControl.action); }}
                    />
                    <span>{labelText}</span>
                  </label>
                {:else if field.kind === "single_select"}
                  {@const selectedVal = typeof fieldValues[key] === "string" ? (fieldValues[key] as string) : (field.required ? (field.options[0] ?? "") : "")}
                  {#if field.options.length <= 6}
                    <div class="control-single" role="radiogroup" aria-label={labelText}>
                      <span class="control-caption">{labelText}</span>
                      <div class="control-chips">
                        {#each field.options as opt (opt)}
                          <button
                            type="button"
                            role="radio"
                            aria-checked={selectedVal === opt}
                            onclick={() => {
                              const next = !field.required && selectedVal === opt ? "" : opt;
                              setFieldValue(key, next, activeFormControl.action);
                            }}
                          >
                            {opt}
                          </button>
                        {/each}
                      </div>
                    </div>
                  {:else}
                    <label class="control-label">
                      <span>{labelText}</span>
                      <select
                        required={field.required}
                        value={selectedVal}
                        onchange={(e) => { setFieldValue(key, e.currentTarget.value, activeFormControl.action); }}
                      >
                        {#if !field.required}
                          <option value="">(optional)</option>
                        {/if}
                        {#each field.options as opt (opt)}
                          <option value={opt}>{opt}</option>
                        {/each}
                      </select>
                    </label>
                  {/if}
                {:else if field.kind === "multi_select"}
                  {@const selectedList = Array.isArray(fieldValues[key]) ? (fieldValues[key] as JsonValue[]) : []}
                  {@const rangeHint = field.min !== undefined && field.max !== undefined
                    ? ` (${field.min}–${field.max})`
                    : field.min !== undefined
                      ? ` (min ${field.min})`
                      : field.max !== undefined
                        ? ` (max ${field.max})`
                        : ""}
                  <div class="control-multi" role="group" aria-label={labelText}>
                    <span class="control-caption">{labelText}{rangeHint}</span>
                    <div class="control-chips">
                      {#each field.options as opt (opt)}
                        <button
                          type="button"
                          aria-pressed={selectedList.includes(opt)}
                          onclick={() => toggleMultiOption(activeFormControl.action, field, opt)}
                        >
                          {opt}
                        </button>
                      {/each}
                    </div>
                  </div>
                {:else if field.kind === "number"}
                  {@const discrete = discreteIntegerScale(field.min, field.max)}
                  {@const step = smartNumberStep(field.min, field.max)}
                  {@const currentNum = typeof fieldValues[key] === "number" && Number.isFinite(fieldValues[key] as number) ? (fieldValues[key] as number) : undefined}
                  {#if discrete}
                    {@const hi = discrete.lo + discrete.count - 1}
                    <div class="control-discrete-number" role="group" aria-label={labelText}>
                      <span class="control-caption">{labelText}</span>
                      <span class="control-pips-row">
                        <button
                          type="button"
                          class="control-step-btn"
                          aria-label={`Decrease ${labelText}`}
                          onclick={() => stepDiscreteNumber(key, discrete.lo, hi, -1, activeFormControl.action)}
                        >−</button>
                        <span class="control-pips">
                          {#each Array.from({ length: discrete.count }, (_, idx) => discrete.lo + idx) as pip (pip)}
                            <button
                              type="button"
                              class="control-pip"
                              data-filled={currentNum !== undefined && currentNum >= pip ? "true" : undefined}
                              aria-pressed={currentNum === pip}
                              onclick={() => setNumberValue(key, pip, activeFormControl.action)}
                            >
                              {pip}
                            </button>
                          {/each}
                        </span>
                        <button
                          type="button"
                          class="control-step-btn"
                          aria-label={`Increase ${labelText}`}
                          onclick={() => stepDiscreteNumber(key, discrete.lo, hi, 1, activeFormControl.action)}
                        >+</button>
                        <span class="control-number-readout">
                          {currentNum !== undefined
                            ? (discrete.lo === 0 || discrete.lo === 1 ? `${formatNumberDisplay(currentNum)} / ${hi}` : formatNumberDisplay(currentNum))
                            : "—"}
                        </span>
                        {#if !field.required && currentNum !== undefined}
                          <button
                            type="button"
                            class="control-clear-btn"
                            aria-label={`Clear ${labelText}`}
                            title="Clear"
                            onclick={() => clearNumberValue(key, activeFormControl.action)}
                          >×</button>
                        {/if}
                      </span>
                    </div>
                  {:else}
                    <label class="control-label">
                      <span>{labelText}</span>
                      <span class="control-number-group">
                        {#if field.min !== undefined && field.max !== undefined}
                          <input
                            type="range"
                            min={field.min}
                            max={field.max}
                            step={step}
                            data-unset={currentNum === undefined ? "true" : undefined}
                            value={currentNum ?? field.min}
                            oninput={(e) => {
                              const n = Number(e.currentTarget.value);
                              if (Number.isFinite(n)) setNumberValue(key, n, activeFormControl.action);
                            }}
                            onchange={(e) => {
                              const n = Number(e.currentTarget.value);
                              if (Number.isFinite(n)) setNumberValue(key, n, activeFormControl.action);
                            }}
                          />
                        {/if}
                        <input
                          type="number"
                          min={field.min}
                          max={field.max}
                          step={field.min !== undefined && field.max !== undefined ? step : "any"}
                          required={field.required}
                          aria-invalid={numberBadInput[key] ? "true" : undefined}
                          placeholder={field.required ? undefined : "optional"}
                          value={numberDrafts[key] ?? ""}
                          oninput={(e) => {
                            const badInput = Boolean(e.currentTarget.validity?.badInput);
                            clearControlError(activeFormControl.action);
                            if (badInput) {
                              numberBadInput[key] = true;
                              delete fieldValues[key];
                              persistInteractiveState();
                              return;
                            }
                            delete numberBadInput[key];
                            const raw = e.currentTarget.value;
                            numberDrafts[key] = raw;
                            if (raw.trim() === "") {
                              delete fieldValues[key];
                            } else {
                              const n = Number(raw);
                              if (Number.isFinite(n)) fieldValues[key] = n;
                              else delete fieldValues[key];
                            }
                            persistInteractiveState();
                          }}
                        />
                      </span>
                    </label>
                  {/if}
                {:else if field.multiline}
                  <label class="control-label">
                    <span>{labelText}</span>
                    <textarea
                      rows="2"
                      required={field.required}
                      placeholder={field.placeholder}
                      value={typeof fieldValues[key] === "string" ? (fieldValues[key] as string) : ""}
                      oninput={(e) => { setFieldValue(key, e.currentTarget.value, activeFormControl.action); }}
                    ></textarea>
                  </label>
                {:else}
                  <label class="control-label">
                    <span>{labelText}</span>
                    <input
                      type="text"
                      required={field.required}
                      placeholder={field.placeholder}
                      value={typeof fieldValues[key] === "string" ? (fieldValues[key] as string) : ""}
                      oninput={(e) => { setFieldValue(key, e.currentTarget.value, activeFormControl.action); }}
                    />
                  </label>
                {/if}
              </div>
            {/each}
            <span class="control-action-item">
              <button type="submit" class="control-submit" disabled={formStatus?.state === "sending"}>
                ▸ {formStatus?.state === "sending" ? "Sending…" : activeFormControl.label}
              </button>
              {#if formNotice}
                <span class="control-inline-status" data-tone={formNotice.tone} role="status">{formNotice.text}</span>
              {/if}
            </span>
          </form>
        </div>
      {/if}
    </div>
  {:else if controls.length > 0}
    <div class="preview-controls-bar" role="status">
      <span class="controls-hint">◇ Interactive controls ({controls.map((c) => c.label).join(" · ")}) run inline inside the session conversation</span>
    </div>
  {/if}
</div>

<style>
  .preview-block { min-width: 0; color: var(--fg); }
  .preview-markdown { padding: .6lh 1.5ch; background: var(--surface); }
  .preview-toolbar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .4ch 1ch; padding: .28lh 1ch; border-bottom: 1px solid var(--line); background: var(--band); color: var(--muted); font-size: var(--fs-xs); }
  .preview-toolbar select { max-width: 55%; padding: .15lh .5ch; border: 1px solid var(--line); background: var(--surface); color: var(--fg); font: inherit; }
  .toolbar-label, .diff-file-name { color: var(--fg); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .toolbar-actions { display: inline-flex; flex-wrap: wrap; align-items: center; gap: .25ch; }
  .toolbar-actions button, .toolbar-link { padding: .1lh .7ch; border: 0; border-radius: 0; background: transparent; color: var(--muted); font: inherit; text-decoration: none; cursor: pointer; }
  .toolbar-actions button:is(:hover, :focus-visible), .toolbar-actions button[aria-pressed="true"], .toolbar-link:is(:hover, :focus-visible) { color: var(--accent); background: var(--work-hover); }

  .diff-counts { display: inline-flex; gap: .6ch; }
  .diff-add-count { color: var(--diff-add); }
  .diff-del-count { color: var(--diff-del); }
  .diff-scroll { max-height: 26lh; overflow: auto; overscroll-behavior-x: contain; background: var(--code-bg); }
  .diff-table { width: 100%; border-collapse: collapse; font-size: var(--fs-xs); line-height: 1.45; }
  .diff-table td { padding: 0 .6ch; vertical-align: top; }
  .diff-table td.ln { width: 4ch; text-align: end; color: var(--muted); user-select: none; border-inline-end: 1px solid var(--line); }
  .diff-table td.sign { width: 2ch; text-align: center; user-select: none; color: var(--muted); }
  .diff-table td.code { white-space: pre; }
  .diff-row[data-diff="add"], .diff-table td[data-diff="add"] { background: var(--diff-add-bg); color: var(--diff-add); }
  .diff-row[data-diff="del"], .diff-table td[data-diff="del"] { background: var(--diff-del-bg); color: var(--diff-del); }
  .diff-row[data-diff="hunk"] { background: var(--band); color: var(--muted); }
  .diff-table.split td.code { width: 46%; }

  .image-stage { padding: .6lh 1ch; overflow: auto; background: var(--code-bg); text-align: center; }
  .image-trigger { display: inline-block; padding: 0; border: 0; border-radius: 0; background: transparent; cursor: zoom-in; max-width: 100%; }
  .image-stage img { display: block; max-width: 100%; max-height: 28lh; height: auto; }
  .image-stage.actual img { max-width: none; max-height: none; }

  .preview-html-host { width: 100%; height: 16rem; background: var(--bg); }
  .preview-html-host.tall { height: min(68vh, 44rem); }
  .preview-html-host.full { height: calc(min(84vh, 56rem) - 2.6rem); }
  .preview-html-host :global(iframe.preview-html-frame) { display: block; width: 100%; height: 100%; border: 0; background: var(--bg); }
  dialog.html-fullscreen { width: min(86rem, 96vw); max-width: 96vw; padding: 0; color: var(--fg); background: var(--bg); border: 1px solid var(--console-border); }
  dialog.html-fullscreen > header { display: flex; align-items: center; justify-content: space-between; gap: 1ch; padding: .5lh 1ch .5lh 2ch; border-bottom: 1px solid var(--line); background: var(--band); }
  dialog.html-fullscreen > header strong { color: var(--heading); }
  .html-dialog-actions { display: inline-flex; align-items: center; gap: 1ch; }
  dialog.html-fullscreen > header button { padding: .15lh .8ch; border: 0; background: transparent; color: var(--muted); cursor: pointer; }
  dialog.html-fullscreen > header button:is(:hover, :focus-visible) { color: var(--fg); background: var(--work-hover); }

  .preview-raw { margin: 0; padding: .6lh 1.2ch; max-height: 24lh; overflow: auto; overscroll-behavior-x: contain; background: var(--code-bg); font-size: var(--fs-xs); white-space: pre; }
  .preview-error { margin: 0; padding: .6lh 1.2ch; color: var(--danger); font-size: var(--fs-xs); }

  .preview-controls-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .5lh 1.2ch; padding: .45lh 1.2ch; border-top: 1px solid var(--line); background: var(--band); font-size: var(--fs-xs); }
  .preview-controls-bar:first-child, .preview-widgets + .preview-controls-bar { border-top: 0; }
  .controls-hint { color: var(--muted); }
  .controls-form-section { display: flex; flex-wrap: wrap; align-items: center; gap: .45lh 1ch; flex: 1 1 20rem; min-width: 0; }
  .controls-quick-actions, .controls-tabs, .control-chips, .control-pips-row, .control-pips { display: flex; flex-wrap: wrap; align-items: center; gap: .4ch .6ch; }
  .control-pips { gap: .25ch; }
  .control-action-item { display: inline-flex; flex-wrap: wrap; align-items: center; gap: .5ch; }
  .control-inline-status { color: var(--success); font-size: var(--fs-xs); }
  .control-inline-status[data-tone="error"] { color: var(--danger); }
  .controls-tabs button, .control-chips button, .control-step-btn, .control-clear-btn, .control-pip { padding: .14lh .8ch; border: 1px solid var(--line); border-radius: 0; background: var(--surface); color: var(--muted); font: inherit; cursor: pointer; }
  .control-pip { min-inline-size: 2.6ch; padding: .14lh .55ch; text-align: center; font-variant-numeric: tabular-nums; }
  .control-pip[data-filled="true"] { border-color: var(--accent); color: var(--accent); background: var(--tab-on); }
  .control-pip[aria-pressed="true"] { border-color: var(--accent); background: var(--accent); color: var(--on-accent); font-weight: 700; }
  .control-step-btn, .control-clear-btn { min-inline-size: 2.6ch; padding: .14lh .55ch; text-align: center; }
  .control-number-readout { color: var(--heading); font-weight: 600; font-variant-numeric: tabular-nums; padding-inline: .25ch; }
  .controls-tabs button[aria-selected="true"], .control-chips button[aria-pressed="true"], .control-chips button[aria-checked="true"], .controls-tabs button:is(:hover, :focus-visible), .control-chips button:is(:hover, :focus-visible), .control-step-btn:is(:hover, :focus-visible), .control-clear-btn:is(:hover, :focus-visible), .control-pip:not([aria-pressed="true"]):is(:hover, :focus-visible) { border-color: var(--accent); color: var(--accent); background: var(--work-hover); }
  .controls-form { display: flex; flex-wrap: wrap; align-items: center; gap: .45lh 1.2ch; flex: 1; min-width: 0; }
  .control-field { display: inline-flex; align-items: center; min-width: 0; }
  .control-label, .control-check, .control-multi, .control-single, .control-discrete-number { display: inline-flex; flex-wrap: wrap; align-items: center; gap: .35ch .6ch; color: var(--fg); }
  .control-label > span:first-child, .control-caption { color: var(--muted); }
  .control-label select, .control-label input[type="text"], .control-label input[type="number"], .control-label textarea { padding: .15lh .6ch; border: 1px solid var(--line); border-radius: 0; background: var(--surface); color: var(--fg); font: inherit; }
  .control-label textarea { min-inline-size: 20ch; resize: vertical; }
  .control-label input[type="number"] { width: 9ch; }
  .control-number-group { display: inline-flex; align-items: center; gap: .5ch; }
  .control-number-group input[type="range"][data-unset="true"] { opacity: 0.45; }
  .control-submit { padding: .18lh 1ch; border: 1px solid var(--accent); border-radius: 0; background: var(--surface); color: var(--accent); font: inherit; font-weight: 600; cursor: pointer; }
  .control-submit:is(:hover, :focus-visible):not(:disabled) { background: var(--work-hover); color: var(--heading); }
  .control-submit:disabled { opacity: .55; cursor: default; }
  .controls-receipt { color: var(--success); margin-inline-start: auto; }
  .controls-receipt[data-tone="error"] { color: var(--danger); }

  .preview-widgets { display: flex; flex-direction: column; gap: .55lh; padding: .55lh 1.2ch; border-bottom: 1px solid var(--line); background: var(--surface); font-size: var(--fs-xs); }
  .preview-widgets:last-child { border-bottom: 0; }
  .widget-section { display: flex; flex-direction: column; gap: .3lh; }
  .widget-title { color: var(--muted); font-weight: 600; text-transform: uppercase; letter-spacing: .04em; }
  .widget-kpi-grid { display: flex; flex-wrap: wrap; gap: .45lh .8ch; }
  .widget-kpi { display: flex; flex-direction: column; gap: .1lh; padding: .3lh .9ch; border: 1px solid var(--line); background: var(--band); min-inline-size: 11ch; }
  .kpi-label, .kpi-note, .check-note { color: var(--muted); }
  .kpi-value { color: var(--heading); font-size: var(--fs); }
  .widget-kpi[data-tone="accent"] .kpi-value { color: var(--accent); }
  .widget-kpi[data-tone="success"] .kpi-value { color: var(--success); }
  .widget-kpi[data-tone="warn"] .kpi-value { color: var(--warn); }
  .widget-kpi[data-tone="error"] .kpi-value { color: var(--danger); }
  .widget-progress { display: flex; flex-direction: column; gap: .25lh; }
  .progress-head { display: flex; justify-content: space-between; gap: 1ch; color: var(--fg); }
  .progress-track { height: .45rem; background: var(--band); border: 1px solid var(--line); overflow: hidden; }
  .progress-fill { height: 100%; background: var(--accent); }
  .widget-progress[data-tone="success"] .progress-fill { background: var(--success); }
  .widget-progress[data-tone="warn"] .progress-fill { background: var(--warn); }
  .widget-progress[data-tone="error"] .progress-fill { background: var(--danger); }
  .widget-checklist { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: .2lh; }
  .widget-checklist li { display: flex; align-items: baseline; gap: .7ch; color: var(--fg); }
  .check-glyph { width: 1.5ch; text-align: center; color: var(--muted); }
  .widget-checklist li[data-status="done"] .check-glyph { color: var(--success); }
  .widget-checklist li[data-status="running"] .check-glyph { color: var(--accent); }
  .widget-checklist li[data-status="warn"] .check-glyph { color: var(--warn); }
  .widget-checklist li[data-status="error"] .check-glyph { color: var(--danger); }

  @media (pointer: coarse) {
    .controls-tabs button,
    .control-chips button,
    .control-pip,
    .control-step-btn,
    .control-clear-btn,
    .control-submit {
      min-block-size: 40px;
      min-inline-size: 40px;
    }
    .control-check {
      min-block-size: 40px;
    }
    .control-label select,
    .control-label input[type="text"],
    .control-label input[type="number"],
    .control-label textarea {
      min-block-size: 40px;
      font-size: max(1rem, 16px);
    }
  }
</style>
