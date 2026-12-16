import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, mergeConfig, type Plugin } from "vite";
import web from "../web/vite.config.ts";

const mobileRoot = fileURLToPath(new URL(".", import.meta.url));
const daemonSrc = resolve(mobileRoot, "../../../crates/atman-daemon/src");

export default defineConfig(mergeConfig(web, {
  root: mobileRoot,
  base: "./",
  plugins: [
    {
      name: "atman-mobile-diagram-assets",
      async generateBundle() {
        const [mermaid, diagram, previewSandbox] = await Promise.all([
          readFile(resolve(daemonSrc, "preview_mermaid.min.js"), "utf8"),
          readFile(resolve(daemonSrc, "web_diagram.js"), "utf8"),
          readFile(resolve(daemonSrc, "web_preview_sandbox.js"), "utf8"),
        ]);
        this.emitFile({
          type: "asset",
          fileName: "assets/diagram.html",
          source: '<!doctype html><html><head><meta charset="utf-8"><title>Diagram renderer</title><script defer src="./mermaid.js"></script><script defer src="./diagram.js"></script></head><body></body></html>',
        });
        this.emitFile({ type: "asset", fileName: "assets/mermaid.js", source: mermaid });
        this.emitFile({ type: "asset", fileName: "assets/diagram.js", source: diagram });
        this.emitFile({
          type: "asset",
          fileName: "assets/preview-sandbox.html",
          source: '<!doctype html><html><head><meta charset="utf-8"><title>HTML preview</title><script defer src="./preview-sandbox.js"></script></head><body></body></html>',
        });
        this.emitFile({ type: "asset", fileName: "assets/preview-sandbox.js", source: previewSandbox });
      },
    } satisfies Plugin,
  ],
}));
