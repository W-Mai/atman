// Only the sandbox receives Mermaid source. The workbench displays the result as a passive image.
type Renderer = { iframe: HTMLIFrameElement; port: MessagePort };
let renderer: Renderer | undefined;
let queue = Promise.resolve();
let retirement: ReturnType<typeof setTimeout> | undefined;

function retire() {
  renderer?.port.close();
  renderer?.iframe.remove();
  renderer = undefined;
}

function receive(port: MessagePort): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Diagram renderer timed out")), 12000);
    port.onmessage = ({data}) => { clearTimeout(timer); resolve(data); };
  });
}

async function draw(source: string, dark: boolean, signal: AbortSignal): Promise<Blob> {
  signal.throwIfAborted();
  clearTimeout(retirement);
  try {
    if (!renderer) {
      const iframe = document.createElement("iframe");
      iframe.className = "diagram-renderer";
      iframe.setAttribute("aria-hidden", "true");
      iframe.setAttribute("sandbox", "allow-scripts");
      iframe.title = "Diagram renderer";
      iframe.tabIndex = -1;
      const {port1, port2} = new MessageChannel();
      renderer = {iframe, port: port1};
      const ready = receive(port1);
      iframe.addEventListener("load", () => iframe.contentWindow?.postMessage("atman-diagram", "*", [port2]), {once: true});
      iframe.src = new URL("./assets/diagram.html", location.href).href;
      document.body.append(iframe);
      if (await ready !== true) throw new Error("Diagram renderer unavailable");
    }
    signal.throwIfAborted();
    const response = receive(renderer.port);
    renderer.port.postMessage({source, dark});
    const svg = await response;
    if (typeof svg !== "string") throw new Error("Diagram could not be rendered");
    return new Blob([svg], {type: "image/svg+xml"});
  } catch (error) {
    retire();
    throw error;
  } finally {
    retirement = setTimeout(retire, 30000);
  }
}

export function renderDiagram(source: string, dark: boolean, signal: AbortSignal): Promise<Blob> {
  if (source.length > 32768) return Promise.reject(new Error("Diagram too large for preview"));
  const result = queue.then(() => draw(source, dark, signal));
  queue = result.then(() => {}, () => {});
  return result;
}
