import "./theme.ts";
import { mount } from "svelte";
import Workbench from "./Workbench.svelte";
import { bindDeviceWorkbench } from "./device-workspace.ts";
import { bindWorkbench } from "./workspace.ts";
import "./tokens.css";
import "./app.css";
import "./controls.css";
import "./rail.css";
import "./shell.css";

const target = document.querySelector("#app");
if (target === null) throw new Error("Missing workbench mount point");
mount(Workbench, { target, props: { onReady: target.getAttribute("data-auth") === "paired" ? bindDeviceWorkbench : bindWorkbench } });
