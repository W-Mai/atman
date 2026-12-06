/** The queue button that opened the approval review; focus returns to it when the review closes. */
export const reviewTrigger: { element: HTMLElement | undefined } = { element: undefined };

/** The review does not take the focus when the message box was edited within this time. */
export const focusQuietMs = 2000;
/** A decision key that arrives this soon after the review opened is ignored. */
export const keyQuietMs = 700;

/**
 * Guards against an accidental decision while the person is typing. This deliberately differs from the terminal,
 * where the approval bar takes the keys at once (key_handler.rs:1069): in the web the review opens by itself while
 * someone may be typing the next message, and a letter such as `a` would then allow the call.
 * Click and Enter on a button are never delayed. `now` is injectable so the tests run on a fake clock.
 */
export function decisionQuiet(now: () => number = () => performance.now()) {
  let edited = Number.NEGATIVE_INFINITY;
  return {
    /** The message box changed. */
    edited(): void { edited = now(); },
    /** True when a review that just opened may take the focus. */
    mayFocus(): boolean { return now() - edited >= focusQuietMs; },
    /** Call when a review opens; `keyReady()` says whether a decision key may count yet. */
    opened(): { keyReady(): boolean } {
      const at = now();
      return { keyReady: () => now() - at >= keyQuietMs };
    },
  };
}

/** The clock the message box and the review share. */
export const quiet = decisionQuiet();
