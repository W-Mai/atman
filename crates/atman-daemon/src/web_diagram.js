// Receive source only over the parent-owned port in this opaque-origin document.
window.addEventListener("message", function connect(event) {
  if (event.source !== parent || event.data !== "atman-diagram" || !event.ports[0]) return;
  window.removeEventListener("message", connect);
  const port = event.ports[0];
  port.onmessage = async ({data}) => {
    try {
      const {source, dark} = data;
      if (typeof source !== "string" || source.length > 32768) throw Error();
      mermaid.initialize({
        startOnLoad: false, securityLevel: "strict", theme: dark ? "dark" : "neutral",
        maxEdges: 256, maxTextSize: 32768, htmlLabels: false,
        flowchart: {htmlLabels: false}, fontFamily: "monospace",
        secure: ["secure", "securityLevel", "startOnLoad", "maxTextSize", "maxEdges", "htmlLabels", "flowchart"],
      });
      const {svg} = await mermaid.render("atman-graph", source);
      if (svg.length > 2000000) throw Error();
      const node = new DOMParser().parseFromString(svg, "image/svg+xml").documentElement;
      if (node.localName !== "svg") throw Error();
      const [, , width, height] = (node.getAttribute("viewBox") || "").trim().split(/[ ,]+/).map(Number);
      if (!(width > 0 && height > 0 && Number.isFinite(width) && Number.isFinite(height))) throw Error();
      node.setAttribute("width", String(width));
      node.setAttribute("height", String(height));
      port.postMessage(new XMLSerializer().serializeToString(node));
    } catch {
      port.postMessage(null);
    } finally {
      document.body.replaceChildren();
    }
  };
  port.postMessage(true);
});
