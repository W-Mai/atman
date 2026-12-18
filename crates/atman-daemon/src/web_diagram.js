// Interactive sandboxed Mermaid renderer (opaque origin via sandbox="allow-scripts").
// Receives Mermaid source, theme tokens, and zoom/export commands exclusively over the parent-owned MessagePort.
window.addEventListener("message", function connect(event) {
  if (event.source !== parent || event.data !== "atman-diagram" || !event.ports[0]) return;
  window.removeEventListener("message", connect);
  const port = event.ports[0];

  const style = document.createElement("style");
  style.textContent = [
    "*, *::before, *::after { box-sizing: border-box; }",
    "html, body { margin: 0; padding: 0; width: 100%; height: 100%; overflow: hidden; background: transparent; user-select: none; -webkit-user-select: none; }",
    "#stage { position: relative; width: 100%; height: 100%; overflow: hidden; cursor: grab; touch-action: none; }",
    "#stage.dragging { cursor: grabbing; }",
    "#stage.inline-passive { touch-action: pan-y; }",
    "#canvas { position: absolute; left: 0; top: 0; transform-origin: 0 0; will-change: transform; }",
    "#canvas svg { display: block; max-width: none !important; }",
  ].join("\n");
  document.head.appendChild(style);

  const stage = document.createElement("div");
  stage.id = "stage";
  const canvas = document.createElement("div");
  canvas.id = "canvas";
  stage.appendChild(canvas);
  document.body.appendChild(stage);

  let renderSeq = 0;
  let naturalWidth = 0;
  let naturalHeight = 0;
  let scale = 1;
  let tx = 0;
  let ty = 0;
  let mode = "inline";
  let userMoved = false;
  let lastSvgMarkup = "";

  const MIN_SCALE = 0.25;
  const MAX_SCALE = 4;
  const PAD = 16;

  function applyTransform() {
    canvas.style.transform = "translate(" + tx + "px, " + ty + "px) scale(" + scale + ")";
  }

  function postScale() {
    port.postMessage({ type: "scale", scale: scale });
  }

  function fitToStage(allowUpscale) {
    if (!(naturalWidth > 0 && naturalHeight > 0)) return;
    const rect = stage.getBoundingClientRect();
    const availW = Math.max(120, rect.width - PAD * 2);
    const availH = Math.max(120, rect.height - PAD * 2);
    const fit = Math.min(availW / naturalWidth, availH / naturalHeight);
    scale = Math.max(MIN_SCALE, Math.min(allowUpscale ? 2 : 1, fit));
    tx = Math.round((rect.width - naturalWidth * scale) / 2);
    ty = Math.round((rect.height - naturalHeight * scale) / 2);
    applyTransform();
    postScale();
  }

  function zoomAt(nextScale, cx, cy) {
    const clamped = Math.max(MIN_SCALE, Math.min(MAX_SCALE, nextScale));
    if (Math.abs(clamped - scale) < 0.001) return;
    const ratio = clamped / scale;
    tx = cx - (cx - tx) * ratio;
    ty = cy - (cy - ty) * ratio;
    scale = clamped;
    userMoved = true;
    applyTransform();
    postScale();
  }

  function zoomCenter(factor) {
    const rect = stage.getBoundingClientRect();
    zoomAt(scale * factor, rect.width / 2, rect.height / 2);
  }

  // Pointer drag-to-pan and two-finger touch pinch-zoom.
  const pointers = new Map();
  let dragStart = null;
  let pinchStart = null;

  function pointerDistance() {
    const list = Array.from(pointers.values());
    if (list.length < 2) return null;
    const a = list[0], b = list[1];
    return {
      dist: Math.hypot(b.x - a.x, b.y - a.y),
      cx: (a.x + b.x) / 2,
      cy: (a.y + b.y) / 2,
    };
  }

  stage.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 && e.pointerType === "mouse") return;
    stage.setPointerCapture(e.pointerId);
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (pointers.size === 1) {
      dragStart = { x: e.clientX, y: e.clientY, tx: tx, ty: ty };
      stage.classList.add("dragging");
    } else if (pointers.size === 2) {
      dragStart = null;
      stage.classList.remove("dragging");
      const pinch = pointerDistance();
      if (pinch && pinch.dist > 0) {
        pinchStart = { dist: pinch.dist, scale: scale, cx: pinch.cx, cy: pinch.cy };
      }
    }
  });

  stage.addEventListener("pointermove", (e) => {
    if (!pointers.has(e.pointerId)) return;
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (pointers.size === 2 && pinchStart) {
      const pinch = pointerDistance();
      if (pinch && pinch.dist > 0) {
        const rect = stage.getBoundingClientRect();
        zoomAt(pinchStart.scale * (pinch.dist / pinchStart.dist), pinch.cx - rect.left, pinch.cy - rect.top);
      }
      return;
    }
    if (pointers.size === 1 && dragStart) {
      const dx = e.clientX - dragStart.x;
      const dy = e.clientY - dragStart.y;
      if (Math.abs(dx) > 2 || Math.abs(dy) > 2) userMoved = true;
      tx = dragStart.tx + dx;
      ty = dragStart.ty + dy;
      applyTransform();
    }
  });

  function resolveClickedNode(clientX, clientY) {
    const hit = document.elementFromPoint(clientX, clientY);
    if (!hit || typeof hit.closest !== "function") return null;
    const nodeEl = hit.closest(".node, .actor, g[data-id], .cluster");
    if (!nodeEl || !canvas.contains(nodeEl)) return null;
    const rawId = nodeEl.getAttribute("data-id") || nodeEl.id || "";
    const cleanId = rawId
      .replace(/^flowchart-/, "")
      .replace(/-\d+$/, "")
      .trim();
    const label = (nodeEl.textContent || "").replace(/\s+/g, " ").trim().slice(0, 160);
    if (!cleanId && !label) return null;
    return { nodeId: cleanId || label, label: label || cleanId };
  }

  let clickTimer = null;

  function endPointer(e, cancelled) {
    const start = dragStart;
    pointers.delete(e.pointerId);
    if (pointers.size < 2) pinchStart = null;
    if (pointers.size === 0) {
      dragStart = null;
      stage.classList.remove("dragging");
    }
    if (!cancelled && start && e.detail <= 1 && Math.hypot(e.clientX - start.x, e.clientY - start.y) < 6) {
      const clicked = resolveClickedNode(e.clientX, e.clientY);
      if (clicked) {
        if (clickTimer !== null) clearTimeout(clickTimer);
        clickTimer = setTimeout(() => {
          clickTimer = null;
          port.postMessage({ type: "node_click", nodeId: clicked.nodeId, label: clicked.label });
        }, 220);
      }
    }
  }
  stage.addEventListener("pointerup", (e) => endPointer(e, false));
  stage.addEventListener("pointercancel", (e) => endPointer(e, true));

  stage.addEventListener("dblclick", () => {
    if (clickTimer !== null) {
      clearTimeout(clickTimer);
      clickTimer = null;
    }
    userMoved = false;
    fitToStage(false);
  });

  stage.addEventListener("wheel", (e) => {
    // In inline document stream, only Ctrl/Meta+wheel zooms so regular scroll never traps the user.
    if (mode === "inline" && !e.ctrlKey && !e.metaKey) return;
    e.preventDefault();
    const rect = stage.getBoundingClientRect();
    const factor = Math.exp(-e.deltaY * 0.0022);
    zoomAt(scale * factor, e.clientX - rect.left, e.clientY - rect.top);
  }, { passive: false });

  window.addEventListener("resize", () => {
    if (!userMoved && naturalWidth > 0) fitToStage(false);
  });

  function cleanError(err) {
    const raw = (err && (err.str || err.message)) ? String(err.str || err.message) : "Diagram syntax could not be rendered.";
    return raw.replace(/\s+/g, " ").trim().slice(0, 400) || "Diagram syntax could not be rendered.";
  }

  function buildThemeVariables(dark, p) {
    if (!p || typeof p !== "object") {
      return dark
        ? { darkMode: true, fontFamily: "monospace", fontSize: "13px" }
        : { darkMode: false, fontFamily: "monospace", fontSize: "13px" };
    }
    return {
      darkMode: !!dark,
      background: p.codeBg || p.bg,
      fontFamily: p.font || "monospace",
      fontSize: "13px",
      primaryColor: p.surface || p.panel,
      primaryTextColor: p.fg,
      primaryBorderColor: p.accent,
      secondaryColor: p.panel || p.surface,
      secondaryTextColor: p.fg,
      secondaryBorderColor: p.line,
      tertiaryColor: p.band || p.panel,
      tertiaryTextColor: p.fg,
      tertiaryBorderColor: p.line,
      lineColor: p.muted || p.line,
      textColor: p.fg,
      mainBkg: p.surface || p.panel,
      nodeBorder: p.accent,
      clusterBkg: p.band || p.panel,
      clusterBorder: p.line,
      titleColor: p.heading || p.fg,
      edgeLabelBackground: p.codeBg || p.bg,
      actorBkg: p.surface || p.panel,
      actorBorder: p.accent,
      actorTextColor: p.fg,
      actorLineColor: p.line,
      signalColor: p.fg,
      signalTextColor: p.fg,
      labelBoxBkgColor: p.panel || p.surface,
      labelBoxBorderColor: p.line,
      labelTextColor: p.fg,
      noteBkgColor: p.panel || p.surface,
      noteTextColor: p.fg,
      noteBorderColor: p.warn || p.accent,
      activationBkgColor: p.band || p.panel,
      activationBorderColor: p.accent,
      sectionBkgColor: p.surface || p.panel,
      altSectionBkgColor: p.band || p.panel,
      gridColor: p.line,
      doneTaskBkgColor: p.surface || p.panel,
      activeTaskBkgColor: p.panel || p.surface,
      critBkgColor: p.panel || p.surface,
      critBorderColor: p.danger || p.warn,
      cScale0: p.accent,
      cScale1: p.success || p.accent,
      cScale2: p.warn || p.accent,
    };
  }

  function measureSvg(svgEl) {
    const vb = (svgEl.getAttribute("viewBox") || "").trim().split(/[ ,]+/).map(Number);
    let w = vb.length === 4 ? vb[2] : 0;
    let h = vb.length === 4 ? vb[3] : 0;
    if (!(w > 0 && h > 0 && Number.isFinite(w) && Number.isFinite(h))) {
      try {
        const box = svgEl.getBBox();
        if (box.width > 0 && box.height > 0) {
          w = box.width;
          h = box.height;
          svgEl.setAttribute("viewBox", [box.x, box.y, box.width, box.height].join(" "));
        }
      } catch { /* Fallback below. */ }
    }
    if (!(w > 0 && h > 0)) {
      const rect = svgEl.getBoundingClientRect();
      w = Math.max(200, rect.width || 480);
      h = Math.max(120, rect.height || 240);
    }
    return { width: Math.ceil(w), height: Math.ceil(h) };
  }

  let cancelStageWait = null;

  function waitForRenderableStage(seq) {
    if (cancelStageWait) {
      cancelStageWait();
      cancelStageWait = null;
    }
    return new Promise((resolve) => {
      function readyNow() {
        if (seq !== renderSeq) return true;
        const rect = stage.getBoundingClientRect();
        return rect.width > 1 && rect.height > 1;
      }
      if (readyNow()) {
        requestAnimationFrame(() => resolve(seq === renderSeq));
        return;
      }
      let settled = false;
      let interval = null;
      let ro = null;
      const finish = (ok) => {
        if (settled) return;
        settled = true;
        if (cancelStageWait === cancel) cancelStageWait = null;
        if (interval !== null) clearInterval(interval);
        if (ro) ro.disconnect();
        resolve(ok && seq === renderSeq);
      };
      const cancel = () => finish(false);
      cancelStageWait = cancel;
      if (typeof ResizeObserver === "function") {
        ro = new ResizeObserver(() => {
          if (readyNow()) requestAnimationFrame(() => finish(true));
        });
        ro.observe(stage);
      } else {
        interval = setInterval(() => {
          if (readyNow()) finish(true);
        }, 250);
      }
    });
  }

  port.onmessage = async ({ data }) => {
    if (!data || typeof data !== "object") return;
    if (data.type === "zoom") {
      if (data.action === "in") zoomCenter(1.25);
      else if (data.action === "out") zoomCenter(0.8);
      else if (data.action === "reset") {
        const rect = stage.getBoundingClientRect();
        scale = 1;
        tx = Math.round((rect.width - naturalWidth) / 2);
        ty = Math.round((rect.height - naturalHeight) / 2);
        userMoved = true;
        applyTransform();
        postScale();
      } else if (data.action === "fit") {
        userMoved = false;
        fitToStage(false);
      }
      return;
    }

    if (data.type === "export_svg") {
      port.postMessage({ type: "svg", svg: lastSvgMarkup });
      return;
    }

    if (data.type !== "render") return;
    const seq = ++renderSeq;
    try {
      const { source, dark, palette } = data;
      mode = data.mode === "fullscreen" ? "fullscreen" : "inline";
      stage.classList.toggle("inline-passive", mode === "inline");
      if (typeof source !== "string" || !source.trim() || source.length > 65536) {
        throw new Error("Mermaid source is empty or exceeds 64 KiB.");
      }
      document.documentElement.style.colorScheme = dark ? "dark" : "light";
      document.body.style.background = (palette && (palette.codeBg || palette.bg)) || "transparent";

      const canRender = await waitForRenderableStage(seq);
      if (!canRender || seq !== renderSeq) return;

      mermaid.initialize({
        startOnLoad: false,
        securityLevel: "strict",
        theme: "base",
        themeVariables: buildThemeVariables(dark, palette),
        maxEdges: 512,
        maxTextSize: 65536,
        htmlLabels: true,
        flowchart: { htmlLabels: true, curve: "linear", padding: 14, nodeSpacing: 36, rankSpacing: 44 },
        sequence: { mirrorActors: false, actorMargin: 44, boxMargin: 8 },
        secure: ["secure", "securityLevel", "startOnLoad", "maxTextSize", "maxEdges"],
      });

      const id = "atman-graph-" + seq;
      const result = await mermaid.render(id, source);
      if (seq !== renderSeq) return;
      const svgText = result.svg;
      if (!svgText || svgText.length > 4000000) {
        throw new Error("Rendered SVG exceeded size limit.");
      }

      canvas.innerHTML = svgText;
      const svgEl = canvas.querySelector("svg");
      if (!svgEl) throw new Error("Mermaid produced no SVG output.");
      if (typeof result.bindFunctions === "function") {
        try { result.bindFunctions(canvas); } catch { /* Optional interaction bindings. */ }
      }

      const dims = measureSvg(svgEl);
      naturalWidth = dims.width;
      naturalHeight = dims.height;
      svgEl.setAttribute("width", String(naturalWidth));
      svgEl.setAttribute("height", String(naturalHeight));
      svgEl.style.maxWidth = "none";

      // Capture clean standalone SVG for Download SVG.
      lastSvgMarkup = new XMLSerializer().serializeToString(svgEl);

      userMoved = false;
      // Notify parent first so inline container can size to naturalHeight, then fit cleanly.
      port.postMessage({ type: "rendered", width: naturalWidth, height: naturalHeight, scale: 1 });
      requestAnimationFrame(() => {
        if (seq === renderSeq) fitToStage(false);
      });
    } catch (err) {
      if (seq !== renderSeq) return;
      canvas.replaceChildren();
      lastSvgMarkup = "";
      naturalWidth = 0;
      naturalHeight = 0;
      // Remove any stray error element Mermaid may have appended to body.
      for (const child of Array.from(document.body.children)) {
        if (child !== stage) child.remove();
      }
      port.postMessage({ type: "error", message: cleanError(err) });
    }
  };

  port.postMessage({ type: "ready" });
});
