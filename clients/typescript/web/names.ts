/**
 * Display names for Sessions and Flows. Panels show the name first and the short id as secondary text,
 * and pickers replace typed ids. Names come from `list_sessions` and `session.flows`; when the host
 * offers neither, `enabled` is false and every label falls back to the short id.
 */
import { getContext, setContext } from "svelte";
import { SvelteMap } from "svelte/reactivity";
import type { AtmanClient, Dtos } from "../src/index.ts";

export const shortId = (id: string): string => id.slice(-8);

/** "Title" with the short id after it, or only the short id when the name is unknown. */
export function labelWithId(name: string | null | undefined, id: string): string {
  const clean = name?.replace(/\s+/g, " ").trim();
  return clean ? `${clean} · ${shortId(id)}` : shortId(id);
}

export function sessionTitle(session: Pick<Dtos["SessionSummary"], "title" | "goal">): string | undefined {
  return (session.title?.trim() || session.goal?.trim() || undefined)?.replace(/\s+/g, " ");
}

/** Flows that can be a source or a target: registered, open to the host, not archived. */
export function usableFlows(rows: readonly Dtos["FlowListEntry"][]): Dtos["FlowListEntry"][] {
  return rows.filter(row => !row.historical && !row.archived && !row.unavailable);
}

export type NameSource = Pick<AtmanClient, "listSessions" | "session">;

export class Names {
  readonly sessions = new SvelteMap<string, string>();
  readonly flows = new SvelteMap<string, string>();
  readonly #asked = new Set<string>();
  constructor(readonly api: NameSource | undefined) {}

  get enabled(): boolean { return this.api !== undefined; }

  session(id: string): string | undefined {
    this.#ask("s/" + id, () => this.#session(id));
    return this.sessions.get(id);
  }
  flow(address: Dtos["FlowAddress"]): string | undefined {
    this.#ask("f/" + address.session_id, () => this.#flows(address.session_id));
    return this.flows.get(address.session_id + "/" + address.instance_id);
  }
  /** One line for a Flow: "Session title · Flow name", falling back to short ids. */
  flowLabel(address: Dtos["FlowAddress"]): string {
    const flow = this.flow(address), session = this.session(address.session_id);
    const left = session ?? "Session " + shortId(address.session_id);
    return flow ? `${left} · ${flow}` : `${left} · ${shortId(address.instance_id)}`;
  }
  sessionLabel(id: string): string { return this.session(id) ?? "Session " + shortId(id); }

  /** Sessions matching a search text, newest first as the host orders them. */
  async find(search: string, signal?: AbortSignal): Promise<{ id: string; title: string }[]> {
    if (!this.api) return [];
    const rows = await this.api.listSessions({ limit: 30, ...(search.trim() ? { search: search.trim() } : {}) }, signal ? { signal } : {});
    return rows.map(row => this.#remember(row));
  }
  /** Usable Flows of one Session, with names remembered for later labels. */
  async flowsOf(session: string, before?: string, signal?: AbortSignal): Promise<{ rows: Dtos["FlowListEntry"][]; next: string | undefined }> {
    if (!this.api) return { rows: [], next: undefined };
    const { result } = await this.api.session(session).flows({ limit: 32, ...(before ? { before } : {}) }, signal ? { signal } : {});
    for (const row of result.instances) if (row.entry) this.flows.set(row.flow.session_id + "/" + row.flow.instance_id, row.entry);
    return { rows: usableFlows(result.instances), next: result.next ?? undefined };
  }

  #remember(row: Dtos["SessionSummary"]): { id: string; title: string } {
    const title = sessionTitle(row);
    if (title) this.sessions.set(row.id, title);
    return { id: row.id, title: title ?? "Session " + shortId(row.id) };
  }
  #ask(key: string, run: () => Promise<void>) {
    if (!this.api || this.#asked.has(key)) return;
    this.#asked.add(key);
    // A failed read leaves the short id in place and allows one more attempt later.
    void run().catch(() => this.#asked.delete(key));
  }
  async #session(id: string) {
    if (!this.api) return;
    const rows = await this.api.listSessions({ limit: 200 });
    for (const row of rows) this.#remember(row);
    if (!this.sessions.has(id)) this.#asked.add("s/" + id);
  }
  async #flows(session: string) {
    await this.flowsOf(session);
  }
}

const key = Symbol("atman.names");
export function provideNames(names: Names): void { setContext(key, names); }
/** Names for the panel being drawn; an inert instance when none was provided. */
export function useNames(): Names { return getContext<Names | undefined>(key) ?? new Names(undefined); }
