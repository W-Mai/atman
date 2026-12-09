import "./styles.ts";
import { mount } from "svelte";
import Workbench from "./Workbench.svelte";
import { bindDeviceWorkbench } from "./device-workspace.ts";
import { bindWorkbench } from "./workspace.ts";

if (typeof globalThis.crypto !== "undefined" && typeof globalThis.crypto.randomUUID !== "function") {
  const bytes = new Uint8Array(16);
  const hex = (byte: number) => byte.toString(16).padStart(2, "0");
  Object.defineProperty(globalThis.crypto, "randomUUID", {
    configurable: true,
    value: () => {
      globalThis.crypto.getRandomValues(bytes);
      bytes[6] = (bytes[6]! & 0x0f) | 0x40;
      bytes[8] = (bytes[8]! & 0x3f) | 0x80;
      const parts = Array.from(bytes, hex);
      return `${parts.slice(0, 4).join("")}-${parts.slice(4, 6).join("")}-${parts.slice(6, 8).join("")}-${parts.slice(8, 10).join("")}-${parts.slice(10).join("")}`;
    },
  });
}

const target = document.querySelector("#app");
if (target === null) throw new Error("Missing workbench mount point");
mount(Workbench, { target, props: { onReady: target.getAttribute("data-auth") === "paired" ? bindDeviceWorkbench : bindWorkbench } });
