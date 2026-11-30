import { cursorId } from "../src/index.ts";
import type { Dtos, FlowClient } from "../src/index.ts";

export async function includesReceipt(flow: FlowClient, shown: Dtos["FlowCursor"], receipt: Dtos["FlowCursor"], signal: AbortSignal): Promise<boolean> {
  if (shown.journal_id !== receipt.journal_id || shown.sequence < receipt.sequence) return false;
  if (shown.sequence === receipt.sequence) return cursorId(shown) === cursorId(receipt);
  const { result } = await flow.events({ after: receipt, limit: 1 }, { signal });
  return result.batches[0]?.receipt.sequence === receipt.sequence + 1;
}

export async function confirmQuestionBring(label: string, branch: string, answer: string, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return false;
  const dialog = document.createElement("dialog");
  dialog.setAttribute("aria-label", "Source branch changed");
  const form = document.createElement("form");
  form.className = "dialog-form";
  const title = document.createElement("h2");
  title.textContent = "Source branch changed";
  const destination = document.createElement("p");
  destination.className = "dialog-copy";
  destination.textContent = `Add this answer as a quote in ${label} · ${branch.slice(0, 8)}?`;
  destination.title = branch;
  const preview = document.createElement("blockquote");
  preview.className = "dialog-copy question-quote-preview";
  preview.textContent = answer;
  const actions = document.createElement("div");
  actions.className = "dialog-actions";
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.textContent = "Cancel";
  cancel.autofocus = true;
  const approve = document.createElement("button");
  approve.type = "submit";
  approve.className = "primary";
  approve.textContent = "Add quote";
  actions.append(cancel, approve);
  form.append(title, destination, preview, actions);
  dialog.append(form);
  document.body.append(dialog);
  const abort = () => dialog.close();
  cancel.addEventListener("click", abort);
  form.addEventListener("submit", (event) => { event.preventDefault(); dialog.close("approved"); });
  signal.addEventListener("abort", abort, { once: true });
  try {
    return await new Promise<boolean>((resolve) => {
      dialog.addEventListener("close", () => resolve(!signal.aborted && dialog.returnValue === "approved"), { once: true });
      dialog.showModal();
    });
  } finally {
    signal.removeEventListener("abort", abort);
    dialog.remove();
  }
}
