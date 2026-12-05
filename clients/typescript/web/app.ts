import "./styles.ts";
import { mount } from "svelte";
import Workbench from "./Workbench.svelte";
import { bindDeviceWorkbench } from "./device-workspace.ts";
import { bindWorkbench } from "./workspace.ts";

const target = document.querySelector("#app");
if (target === null) throw new Error("Missing workbench mount point");
mount(Workbench, { target, props: { onReady: target.getAttribute("data-auth") === "paired" ? bindDeviceWorkbench : bindWorkbench } });
