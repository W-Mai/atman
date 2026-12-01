import type { Dtos, FlowClient } from "../src/index.ts";

export type OverviewView = {
  key: string;
  snapshot: Dtos["FlowOverviewResponse"] | undefined;
  resources?: Dtos["FlowOverviewResourcesResponse"] | undefined;
  resourcesOnly?: true;
  manageGoal?: () => void;
  reading: boolean;
  failed: boolean;
};

type Target = { flow: FlowClient; label: string; resourcesOnly?: true };

export class FlowOverview {
  #target: Target | undefined;
  #view: OverviewView | undefined;
  #visible = false;
  #read: AbortController | undefined;
  #timer: ReturnType<typeof setTimeout> | undefined;
  #resourcesSupported = false;
  #resourcesRead: AbortController | undefined;
  #resourcesTimer: ReturnType<typeof setTimeout> | undefined;
  #dirty = false;
  readonly #present: (view: OverviewView | undefined) => void;

  constructor(present: (view: OverviewView | undefined) => void,
    private readonly goalAction?: (flow: FlowClient) => (() => void) | undefined) {
    this.#present = present;
  }

  resourcesSupported(value: boolean): void {
    this.#resourcesSupported = value;
    if (value) this.#refreshResources();
    else this.#cancelResources();
  }

  documentVisibilityChanged(): void {
    if (document.visibilityState === "hidden") this.#cancelResources();
    else this.#refreshResources();
  }

  select(target: Target | undefined): void {
    if (target === this.#target) return;
    this.#cancel();
    this.#target = target;
    const manageGoal = target && this.goalAction?.(target.flow);
    this.#install(target && { ...(manageGoal ? {manageGoal} : {}), key: `${target.flow.address.session_id}/${target.flow.address.instance_id}`,
      snapshot: undefined, reading: true, failed: false,
      ...(target.resourcesOnly ? { resourcesOnly: true } : {}) });
    this.refresh();
  }

  visible(value: boolean): void {
    if (this.#visible === value) return;
    this.#visible = value;
    if (value) this.refresh();
    else this.#cancel();
  }

  invalidate(flow: FlowClient): void {
    if (this.#target?.flow === flow) this.refresh();
  }

  refresh(): void {
    if (!this.#visible || !this.#target) return;
    this.#refreshResources();
    if (this.#target.resourcesOnly) return;
    this.#dirty = true;
    if (this.#read || this.#timer !== undefined) return;
    this.#timer = setTimeout(() => {
      this.#timer = undefined;
      void this.#fetch();
    }, 100);
  }

  #install(view: OverviewView | undefined): void {
    this.#view = view;
    this.#present(view);
  }

  #cancel(): void {
    clearTimeout(this.#timer);
    this.#timer = undefined;
    this.#read?.abort();
    this.#read = undefined;
    this.#dirty = false;
    this.#cancelResources();
  }

  #cancelResources(): void {
    clearTimeout(this.#resourcesTimer);
    this.#resourcesTimer = undefined;
    this.#resourcesRead?.abort();
    this.#resourcesRead = undefined;
  }

  #refreshResources(): void {
    const target = this.#target;
    if (!this.#resourcesSupported || !this.#visible || !target || document.visibilityState === "hidden" ||
        this.#resourcesRead || this.#resourcesTimer !== undefined) return;
    const read = new AbortController();
    this.#resourcesRead = read;
    void target.flow.overviewResources({ signal: read.signal }).then(
      ({ result }) => {
        if (this.#resourcesRead === read && this.#view) this.#install({ ...this.#view, resources: result,
          ...(target.resourcesOnly ? { reading: false, failed: false } : {}) });
      },
      () => {
        if (this.#resourcesRead !== read || !this.#view) return;
        if (target.resourcesOnly) this.#install({ ...this.#view, reading: false, failed: true });
        else if (this.#view.resources) this.#install({ ...this.#view, resources: undefined });
      },
    ).finally(() => {
      if (this.#resourcesRead !== read) return;
      this.#resourcesRead = undefined;
      // MCP connection state can change without a Flow journal event.
      this.#resourcesTimer = setTimeout(() => {
        this.#resourcesTimer = undefined;
        this.#refreshResources();
      }, 4000);
    });
  }

  async #fetch(): Promise<void> {
    const target = this.#target;
    if (!target || !this.#visible) return;
    const read = new AbortController();
    this.#read = read;
    this.#dirty = false;
    const view = this.#view!;
    const previous = view.snapshot;
    this.#install({ ...view, reading: true, failed: false });
    try {
      const { result } = await target.flow.overview({ signal: read.signal });
      if (this.#read !== read) return;
      if (previous && previous.cursor.journal_id === result.cursor.journal_id &&
          previous.cursor.sequence > result.cursor.sequence) {
        this.#install({ ...this.#view!, reading: false, failed: true });
        return;
      }
      this.#install({ ...this.#view!, snapshot: result, reading: false, failed: false });
    } catch {
      if (this.#read !== read) return;
      this.#install({ ...this.#view!, reading: false, failed: true });
    } finally {
      if (this.#read === read) {
        this.#read = undefined;
        if (this.#dirty) this.refresh();
      }
    }
  }
}
