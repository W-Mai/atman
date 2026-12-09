import { ClientError } from "../src/index.ts";
import type { BrowserPushClient, WebPushStatus, WebPushUpdate } from "../src/index.ts";
import { notificationDialog } from "./notification-dialog.ts";

function keyBytes(encoded: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(atob(encoded.replace(/-/g, "+").replace(/_/g, "/")), char => char.charCodeAt(0));
}

function usesKey(subscription: PushSubscription | null, key: Uint8Array): boolean {
  const value = subscription?.options.applicationServerKey;
  return value != null && new Uint8Array(value).every((byte, index) => byte === key[index]) && value.byteLength === key.length;
}

export function bindBrowserNotifications(button: HTMLButtonElement, api: BrowserPushClient) {
  const lifetime = new AbortController();
  const options = { signal: lifetime.signal };
  const supported = "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
  const { dialog, message, enable, disable, close } = notificationDialog(button);

  let status: WebPushStatus | undefined;
  let registration: ServiceWorkerRegistration | undefined;
  let local: PushSubscription | null = null;
  let pending: WebPushUpdate | undefined;
  let changing = false;
  let preparing = false;
  let checking = false;
  let observation = 0;
  let failure = "";

  function render(): void {
    if (options.signal.aborted) return;
    button.hidden = status === undefined;
    const usable = status && usesKey(local, keyBytes(status.application_server_key));
    const denied = supported && Notification.permission === "denied";
    message.textContent = failure || (changing ? "Saving…" : preparing ? "Preparing browser…" :
      !supported ? "Install atman on a browser that supports Web Push." :
      denied ? "Notifications are blocked in this browser." :
      status?.enabled && usable ? "On" : status?.enabled ? "Browser subscription expired." : "Off");
    enable.textContent = pending ? "Retry" : "Turn on";
    enable.hidden = !pending && (!supported || Boolean(status?.enabled && usable));
    enable.disabled = changing || !status || (!pending && (!registration || denied));
    disable.hidden = !status?.enabled || Boolean(pending);
    disable.disabled = changing;
  }

  async function check(): Promise<void> {
    if (options.signal.aborted || changing || pending || checking) return;
    const observed = observation;
    checking = true;
    try {
      const result = await api.status(options);
      if (observation === observed) status = result;
    }
    catch (error) {
      if (observation === observed && error instanceof ClientError && error.status === 404) status = undefined;
    } finally {
      checking = false;
      render();
    }
  }

  async function prepare(): Promise<void> {
    if (!supported || preparing) return;
    const observed = observation;
    preparing = true;
    render();
    let timeout: ReturnType<typeof setTimeout> | undefined;
    try {
      const worker = await navigator.serviceWorker.register(
        new URL("./notification-worker.js", location.href).href,
      );
      registration = worker.active ? worker : await Promise.race([
        navigator.serviceWorker.ready,
        new Promise<never>((_, reject) => {
          timeout = setTimeout(() => reject(new Error("Worker did not activate")), 8_000);
        }),
      ]);
      const subscription = await registration.pushManager.getSubscription();
      if (observation === observed) local = subscription;
    } catch {
      if (observation === observed) failure = "Couldn’t prepare this browser. Close and try again.";
    } finally {
      clearTimeout(timeout);
      preparing = false;
      render();
    }
  }

  async function unsubscribe(signal?: AbortSignal): Promise<void> {
    if (!supported) return;
    const worker = await navigator.serviceWorker.getRegistration(new URL("./", location.href).href);
    if (worker?.active?.scriptURL !== new URL("./notification-worker.js", location.href).href) return;
    const subscription = await worker.pushManager.getSubscription();
    signal?.throwIfAborted();
    await subscription?.unsubscribe();
    local = null;
  }

  async function change(turnOn: boolean): Promise<void> {
    if (!status || changing || options.signal.aborted) return;
    observation += 1;
    changing = true;
    failure = "";
    render();
    try {
      if (!pending) {
        let subscription: WebPushUpdate["subscription"] = null;
        if (turnOn) {
          if (!registration) return;
          const permission = await Notification.requestPermission();
          options.signal.throwIfAborted();
          if (permission !== "granted") return;
          const application_server_key = status.application_server_key;
          const key = keyBytes(application_server_key);
          if (!status.enabled || !usesKey(local, key)) {
            if (local) await local.unsubscribe();
            options.signal.throwIfAborted();
            local = await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
          }
          if (!local) throw new Error("Browser subscription is missing");
          const { keys } = local.toJSON();
          if (!keys?.p256dh || !keys.auth) throw new Error("Browser subscription keys are missing");
          subscription = { endpoint: local.endpoint, p256dh: keys.p256dh, auth: keys.auth, application_server_key };
        }
        pending = { request_id: crypto.randomUUID(), expected_revision: status.revision, subscription };
      }
      options.signal.throwIfAborted();
      const command = pending;
      status = await api.update(command, options);
      if (command.subscription === null) await unsubscribe(options.signal);
      pending = undefined;
    } catch (error) {
      if (options.signal.aborted) return;
      const code = error instanceof ClientError ? error.status : undefined;
      if (code === 409) {
        pending = undefined;
        try { status = await api.status(options); } catch { /* Preserve the observed state. */ }
        failure = "Subscription changed. Check its current state.";
      } else {
        if (code !== undefined && code >= 400 && code < 500) pending = undefined;
        failure = pending ? "Couldn’t confirm the change." : "Couldn’t update notifications.";
      }
    } finally {
      changing = false;
      render();
    }
  }

  button.addEventListener("click", () => {
    if (!dialog.open) dialog.showModal();
    failure = "";
    void check();
    void prepare();
  }, options);
  enable.addEventListener("click", () => void change(true), options);
  disable.addEventListener("click", () => void change(false), options);
  close.addEventListener("click", () => dialog.close(), options);
  void check();
  async function beforeSignOut(): Promise<void> {
    if (status?.enabled) {
      await api.update({
        request_id: crypto.randomUUID(),
        expected_revision: status.revision,
        subscription: null,
      }, options).catch(() => {});
    }
    await unsubscribe().catch(() => {});
  }

  return {
    check,
    unsubscribe,
    beforeSignOut,
    destroy() { lifetime.abort(); dialog.remove(); button.hidden = true; },
  };
}
