// Isolated HTML preview renderer running inside <iframe sandbox="allow-scripts"> with its own locked-down CSP.
// Receives the HTML fragment and Atman theme tokens exclusively over the parent-owned MessagePort.
window.addEventListener("message", function connect(event) {
  if (event.source !== parent || event.data !== "atman-preview-html" || !event.ports[0]) return;
  window.removeEventListener("message", connect);
  const port = event.ports[0];

  const baseStyle = document.createElement("style");
  document.head.appendChild(baseStyle);

  const root = document.createElement("div");
  root.id = "atman-preview-root";
  document.body.appendChild(root);

  let currentTheme = Object.freeze({ dark: false });
  let nextInteractSeq = 1;
  const pendingInteracts = new Map();

  Object.defineProperty(window, "atman", {
    configurable: false,
    enumerable: true,
    writable: false,
    value: Object.freeze({
      get theme() {
        return currentTheme;
      },
      send(action, payload) {
        return new Promise((resolve, reject) => {
          if (typeof action !== "string" || !action.trim()) {
            reject(new Error("window.atman.send requires a non-empty action string"));
            return;
          }
          const safePayload =
            payload === undefined || payload === null
              ? {}
              : typeof payload === "object" && !Array.isArray(payload)
                ? payload
                : null;
          if (!safePayload) {
            reject(new Error("window.atman.send payload must be a plain object"));
            return;
          }
          const reqId = `req_${nextInteractSeq++}`;
          const timer = setTimeout(() => {
            if (pendingInteracts.delete(reqId)) {
              reject(new Error("Preview interaction timed out"));
            }
          }, 15000);
          pendingInteracts.set(reqId, { resolve, reject, timer });
          port.postMessage({
            type: "interact",
            reqId,
            action: action.trim(),
            payload: safePayload,
          });
        });
      },
    }),
  });

  function applyTheme(dark, p) {
    document.documentElement.style.colorScheme = dark ? "dark" : "light";
    const bg = (p && p.bg) || (dark ? "#141619" : "#f7f7f6");
    const surface = (p && p.surface) || (dark ? "#1c1f24" : "#ffffff");
    const panel = (p && p.panel) || (dark ? "#22262d" : "#f1f1ef");
    const band = (p && p.band) || (dark ? "#191c20" : "#ecece9");
    const fg = (p && p.fg) || (dark ? "#e3e6eb" : "#1f2328");
    const muted = (p && p.muted) || (dark ? "#9098a3" : "#5c6470");
    const heading = (p && p.heading) || (dark ? "#f3f5f8" : "#111317");
    const accent = (p && p.accent) || (dark ? "#5ad1c5" : "#0b7c74");
    const line = (p && p.line) || (dark ? "#313741" : "#d5d8de");
    const warn = (p && p.warn) || (dark ? "#e5b567" : "#9a6700");
    const danger = (p && p.danger) || (dark ? "#e06c75" : "#cf222e");
    const success = (p && p.success) || (dark ? "#7bc96f" : "#1a7f37");
    const font = (p && p.font) || "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace";
    currentTheme = Object.freeze({
      dark: !!dark,
      bg,
      surface,
      panel,
      band,
      fg,
      muted,
      heading,
      accent,
      line,
      warn,
      danger,
      success,
      font,
    });
    baseStyle.textContent = [
      ":root{",
      `color-scheme:${dark ? "dark" : "light"};`,
      `--bg:${bg};--surface:${surface};--panel:${panel};--band:${band};`,
      `--fg:${fg};--muted:${muted};--heading:${heading};`,
      `--accent:${accent};--line:${line};--warn:${warn};--danger:${danger};--success:${success};--font:${font};`,
      "}",
      "html,body{margin:0;padding:12px;background:var(--bg);color:var(--fg);font:13px/1.55 var(--font);overflow-wrap:anywhere;}",
      "a{color:var(--accent);}pre,code{font-family:var(--font);}",
    ].join("");
  }

  let resizeRaf = 0;
  let lastReportedHeight = 0;
  function reportHeight() {
    if (resizeRaf) return;
    resizeRaf = requestAnimationFrame(() => {
      resizeRaf = 0;
      const rectHeight = root.getBoundingClientRect().height;
      const contentHeight = Math.max(rectHeight, root.scrollHeight);
      const h = Math.ceil(Math.max(contentHeight + 24, 120));
      if (h > 0 && h !== lastReportedHeight) {
        lastReportedHeight = h;
        port.postMessage({ type: "rendered", height: h });
      }
    });
  }

  if (typeof ResizeObserver === "function") {
    const ro = new ResizeObserver(() => reportHeight());
    ro.observe(root);
  }

  function clearFragmentStyles() {
    for (const node of Array.from(document.head.querySelectorAll("[data-atman-fragment-style]"))) {
      node.remove();
    }
  }

  function renderFragment(fragment) {
    clearFragmentStyles();
    root.replaceChildren();
    lastReportedHeight = 0;

    const parsed = new DOMParser().parseFromString(fragment, "text/html");
    const headScripts = [];
    for (const styleEl of Array.from(parsed.head.querySelectorAll("style"))) {
      const clone = document.createElement("style");
      clone.setAttribute("data-atman-fragment-style", "1");
      clone.textContent = styleEl.textContent || "";
      document.head.appendChild(clone);
    }
    for (const scriptEl of Array.from(parsed.head.querySelectorAll("script"))) {
      if (!scriptEl.getAttribute("src")) {
        headScripts.push(scriptEl);
      }
    }

    const scripts = [];
    for (const child of Array.from(parsed.body.childNodes)) {
      const imported = document.importNode(child, true);
      if (imported.nodeType === Node.ELEMENT_NODE) {
        const el = imported;
        if (el.tagName === "SCRIPT") {
          scripts.push({ placeholder: null, node: el });
          continue;
        }
        for (const s of Array.from(el.querySelectorAll("script"))) {
          const marker = document.createComment("atman-script");
          s.replaceWith(marker);
          scripts.push({ placeholder: marker, node: s });
        }
      }
      root.appendChild(imported);
    }

    // Re-create inline scripts (from <head> then <body>) so they execute inside this opaque-origin sandbox.
    for (const node of headScripts) {
      const exec = document.createElement("script");
      if (node.getAttribute("type")) exec.setAttribute("type", node.getAttribute("type"));
      exec.textContent = node.textContent || "";
      root.appendChild(exec);
    }
    for (const { placeholder, node } of scripts) {
      if (node.getAttribute("src")) continue; // External script URLs are never loaded.
      const exec = document.createElement("script");
      if (node.getAttribute("type")) exec.setAttribute("type", node.getAttribute("type"));
      exec.textContent = node.textContent || "";
      if (placeholder && placeholder.parentNode) {
        placeholder.replaceWith(exec);
      } else {
        root.appendChild(exec);
      }
    }

    reportHeight();
  }

  let lastFragment = null;
  port.onmessage = ({ data }) => {
    if (!data || typeof data !== "object") return;
    if (data.type === "interact_ack" && typeof data.reqId === "string") {
      const entry = pendingInteracts.get(data.reqId);
      if (entry) {
        pendingInteracts.delete(data.reqId);
        clearTimeout(entry.timer);
        if (data.ok) {
          entry.resolve(data.result);
        } else {
          entry.reject(new Error(typeof data.error === "string" ? data.error : "Interaction rejected"));
        }
      }
      return;
    }
    if (data.type !== "render") return;
    applyTheme(!!data.dark, data.palette);
    if (typeof data.fragment === "string" && data.fragment !== lastFragment) {
      lastFragment = data.fragment;
      renderFragment(data.fragment);
    }
  };

  port.postMessage({ type: "ready" });
});
