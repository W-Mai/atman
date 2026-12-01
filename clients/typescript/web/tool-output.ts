import type { Dtos } from "../src/index.ts";

export type ArtifactTarget = Readonly<{
  key: string;
  locator: Dtos["ConversationArtifactLocator"] | (Dtos["ConversationMessageLocator"] & {part: number});
  bytes: number;
}>;
export type ArtifactTargets = WeakMap<Dtos["ConversationPart"], ArtifactTarget>;
type ArtifactResponse = Dtos["ReadConversationArtifactResponse"];
export type OutputPage = Pick<Extract<ArtifactResponse, {state: "ready"}>, "state" | "content" | "offset" | "next_offset" | "total_bytes" | "has_more">;
type VerificationProgress = Extract<Dtos["ReadConversationArtifactResponse"], { state: "verifying" }>;
export type ReadArtifact = (
  target: ArtifactTarget, offset: number, signal: AbortSignal, progress: (value: VerificationProgress) => void,
) => Promise<OutputPage | Exclude<ArtifactResponse, {state: "ready" | "verifying"}>>;

export function recordArtifacts(targets: ArtifactTargets, page: Dtos["ConversationPage"], recorded = false, registered = true): void {
  for (const item of page.items) {
    if (item.body.kind !== "message") continue;
    for (const [index, part] of item.body.parts.entries()) {
      const ordinal = item.source_parts?.[index];
      if (part.kind !== "tool_result" || ordinal == null || !Number.isSafeInteger(ordinal) || ordinal < 0 || ordinal > 0xffffffff) continue;
      const artifact = part.artifact;
      // A registered result always uses its original artifact receipt.
      if (artifact ? !registered || item.body.role !== "tool" : !recorded || !part.preview_truncated || part.recorded_bytes == null) continue;
      const { source, head } = page;
      const bytes = artifact?.bytes ?? part.recorded_bytes!;
      const locator = { source, head, item: item.id, part: ordinal };
      targets.set(part, {
        key: JSON.stringify([source.flow.session_id, source.flow.instance_id, source.cursor.journal_id,
          source.branch, head.version, item.id.commit, item.id.fact, item.id.item, item.id.message, ordinal, artifact?.id, bytes]),
        locator: artifact ? {...locator, id: artifact.id} : locator, bytes,
      });
    }
  }
}

export function describeArtifact(result: Exclude<Dtos["ReadConversationArtifactResponse"], {state: "ready" | "verifying"}>) {
  switch (result.state) {
    case "verification_budget":
      return { text: `Output exceeds the ${(result.allowed / (1024 * 1024)).toLocaleString()} MiB verification limit.`, retry: false };
    case "capacity":
      return result.kind === "readers_busy"
        ? { text: "Output readers are busy.", retry: true }
        : { text: "Conversation read limit reached.", retry: false };
    case "source_changed": return { text: "Conversation changed. Refresh to read this output again.", retry: false };
    case "content_changed": return { text: "Stored output changed.", retry: true };
    case "invalid_range": return { text: "This output position is unavailable.", retry: false };
    case "unavailable": return { text: "Output is unavailable.", retry: true };
    case "verification_cancelled": return { text: "Reading paused.", retry: true };
  }
}

export async function readArtifactBlob(read: ReadArtifact, target: ArtifactTarget, signal: AbortSignal, status: (message: string) => void): Promise<Blob> {
  const chunks: string[] = [];
  let offset = 0;
  for (;;) {
    signal.throwIfAborted();
    const page = await read(target, offset, signal, progress => {
      status("Verifying output… " + Math.floor(100 * progress.verified_bytes / progress.total_bytes) + "%");
    });
    signal.throwIfAborted();
    if (page.state !== "ready") throw new Error(describeArtifact(page).text);
    if (page.total_bytes !== target.bytes) throw new Error("Output size changed.");
    chunks.push(page.content);
    if (!page.has_more) return new Blob(chunks, {type:"text/plain"});
    offset = page.next_offset;
    status("Reading output… " + Math.floor(100 * offset / page.total_bytes) + "%");
  }
}
