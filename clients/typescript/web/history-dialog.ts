import { flushSync, mount, unmount } from "svelte";
import ConversationHistory from "./ConversationHistory.svelte";
import { HistoryController } from "./history-controller.ts";

export function historyDialog(storage: Storage | undefined, signal: AbortSignal) {
  const dialog = document.createElement("dialog");
  dialog.className = "history-dialog";
  dialog.setAttribute("aria-labelledby", "history-title");
  document.body.append(dialog);
  let panel: ReturnType<typeof present> | undefined;
  function present() {
    return mount(ConversationHistory, { target: dialog, props: {
      dispatch: action => controller.dispatch(action), hide: () => controller.hide(),
    } });
  }
  const controller = new HistoryController((view, restore) => {
    if (view) {
      panel ??= present();
      flushSync(() => panel?.update(view));
      if (!dialog.open) dialog.showModal();
    } else {
      if (dialog.open) dialog.close();
      if (restore?.isConnected && !restore.closest("[inert]")) restore.focus({ preventScroll: true });
    }
  }, storage);
  dialog.addEventListener("cancel", event => {
    event.preventDefault();
    controller.hide();
  }, { signal });
  return { controller, destroy: () => {
    controller.disconnect();
    if (panel) void unmount(panel);
    dialog.remove();
  } };
}
