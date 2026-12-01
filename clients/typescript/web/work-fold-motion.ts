// Match WorkFoldState's member clock. Only the boundary member is partly visible.
export function workFoldMotion(clip: HTMLElement, initial: boolean, retain: (visible: boolean) => void, arriving: boolean) {
  const body = clip.firstElementChild as HTMLElement;
  let target = arriving || initial;
  let position = Number(target);
  let frame = 0;
  let resize: ResizeObserver | undefined;
  let mutations: MutationObserver | undefined;
  let motion: MediaQueryList | undefined;
  let candidates: HTMLElement[] = [];
  let members: HTMLElement[] = [];
  let ends: number[] = [];
  let dirty = false;
  let faded: HTMLElement | undefined;

  function observeMembers() {
    resize?.disconnect();
    resize?.observe(body);
    // Floating readers are outside document layout, including modal dialogs in the top layer.
    candidates = Array.from(body.children).filter((child): child is HTMLElement => {
      if (!(child instanceof HTMLElement) || child instanceof HTMLDialogElement) return false;
      const position = getComputedStyle(child).position;
      return position !== "fixed" && position !== "absolute";
    });
    for (const member of candidates) resize?.observe(member);
    dirty = true;
  }

  function measure() {
    members = candidates.filter(child => child.offsetHeight > 0);
    ends = members.map((_, index) => members[index + 1]?.offsetTop ?? body.offsetHeight);
    dirty = false;
  }

  function fade(member?: HTMLElement, fraction = 1) {
    if (faded !== member) faded?.style.removeProperty("opacity");
    faded = member;
    if (member) member.style.opacity = String(Math.ceil(fraction * 3) / 3);
  }

  function paint() {
    if (dirty) measure();
    const visible = position * ends.length;
    const index = Math.max(0, Math.ceil(visible) - 1);
    const fraction = visible - index;
    const start = ends[index - 1] ?? 0;
    const end = ends[index] ?? body.offsetHeight;
    clip.style.height = (ends.length ? start + (end - start) * fraction : end * position) + "px";
    fade(fraction > 0 && fraction < 1 ? members[index] : undefined, fraction);
  }

  function stop() {
    cancelAnimationFrame(frame);
    frame = 0;
    resize?.disconnect();
    mutations?.disconnect();
    motion?.removeEventListener("change", settle);
    fade();
    candidates = [];
    members = [];
    ends = [];
  }

  function settle() {
    stop();
    position = Number(target);
    clip.style.removeProperty("height");
    retain(target);
  }

  function update(open: boolean) {
    if (open === target) return;
    stop();
    target = open;
    motion = matchMedia("(prefers-reduced-motion: reduce)");
    if (motion.matches) { settle(); return; }
    retain(true);
    const invalidate = () => { dirty = true; };
    // Publication can resize two members in opposite directions while their total height stays fixed.
    resize ??= new ResizeObserver(invalidate);
    observeMembers();
    (mutations ??= new MutationObserver(observeMembers)).observe(body, {childList:true});
    motion.addEventListener("change", settle);
    dirty = true;
    paint();
    const from = position;
    const started = performance.now();
    const duration = Math.min(700, 400 + members.length * 40);
    const next = (now: number) => {
      const time = Math.max(0, Math.min(1, (now - started) / duration));
      if (time === 1) { settle(); return; }
      position = Number(target) + (from - Number(target)) * (1 - time) ** 3;
      paint();
      frame = requestAnimationFrame(next);
    };
    frame = requestAnimationFrame(next);
  }

  retain(target);
  update(initial);
  return { update, destroy: stop };
}
