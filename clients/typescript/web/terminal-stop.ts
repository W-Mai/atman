/**
 * Stopping a terminal takes two presses, as in the terminal UI (`request_task_kill` and
 * `kill_arm_expired` in crates/atman-tui/src/app.rs): the first arms the control and says so, the
 * second within two seconds stops. A press on another terminal, or after the time has passed, arms
 * again. The window is the terminal UI's, not a web choice: nothing in the page needs longer, and the
 * armed state is announced (`role="status"`) so it is not only a change of label.
 */
export const ARM_MS = 2000;

export interface Armed {
  readonly task: string;
  readonly at: number;
}

/** What a press does, and the armed state to keep afterwards. */
export function press(armed: Armed | undefined, task: string, now: number): { readonly act: "arm" | "stop"; readonly armed: Armed | undefined } {
  if (armed && armed.task === task && now - armed.at <= ARM_MS && now >= armed.at) return { act: "stop", armed: undefined };
  return { act: "arm", armed: { task, at: now } };
}

/** The label of the stop control for the current state. */
export function stopLabel(armed: Armed | undefined, task: string, now: number): string {
  return armed && armed.task === task && now - armed.at <= ARM_MS ? "Press again to stop" : "Stop";
}
