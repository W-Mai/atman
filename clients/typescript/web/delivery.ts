import type { Dtos } from "../src/index.ts";

export type DeliveryCard = Readonly<{
  kind: "child" | "watcher" | "process" | "preview";
  label: string;
  time: string;
  body: string;
}>;

export type RuntimeUserMessageClass =
  | Readonly<{ kind: "normal" }>
  | Readonly<{ kind: "hidden" }>
  | Readonly<{ kind: "delivery"; card: DeliveryCard }>;

const ENTRY_HEADER = "Runtime entry invocation.";
const NATIVE_DELIVERY_HEADER = "Runtime inbox delivery.";
const LEGACY_WATCH_HEADER = "Watcher notifications";
const LEGACY_CHILD_HEADER = "Child-agent results";
const PREVIEW_INTERNAL_KEYS = new Set(["request_id", "project_id", "block_id"]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asString(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function nonEmptyField(obj: Record<string, unknown>, keys: readonly string[]): string {
  for (const key of keys) {
    const val = obj[key];
    if (typeof val === "string") {
      const trimmed = val.trim();
      if (trimmed) return trimmed;
    }
  }
  return "";
}

function formatPreviewPayloadValue(val: unknown): string {
  if (val === null) return "null";
  if (typeof val === "boolean" || typeof val === "number") return String(val);
  if (typeof val === "string") return val;
  if (
    Array.isArray(val) &&
    val.every((item) => typeof item === "string" || typeof item === "number" || typeof item === "boolean")
  ) {
    return val.map((item) => String(item)).join(", ");
  }
  try {
    return JSON.stringify(val) ?? "{}";
  } catch {
    return "{}";
  }
}

function formatPreviewPayloadBody(payload: unknown, topic: string, action: string): string {
  if (isRecord(payload)) {
    const entries = Object.entries(payload).filter(([key]) => !PREVIEW_INTERNAL_KEYS.has(key));
    if (entries.length > 0) {
      return entries.map(([key, val]) => `${key}: ${formatPreviewPayloadValue(val)}`).join("\n");
    }
    return topic ? `Topic: ${topic}` : action;
  }
  if (payload === undefined || payload === null) {
    return topic ? `Topic: ${topic}` : action;
  }
  try {
    return JSON.stringify(payload, null, 2) ?? String(payload);
  } catch {
    return String(payload);
  }
}

function oneLine(text: string): string {
  return text.replace(/[\x00-\x1f\x7f]/g, " ").replace(/\s+/g, " ").trim();
}

function truncateInline(text: string, maxChars: number): string {
  const cleaned = oneLine(text);
  const chars = Array.from(cleaned);
  return chars.length <= maxChars ? cleaned : `${chars.slice(0, maxChars).join("")}…`;
}

function shortRemoteTail(handle: string): string {
  const cleaned = oneLine(handle).replace(/^@+/, "");
  const colon = cleaned.indexOf(":");
  const withoutHost = colon >= 0 ? cleaned.slice(colon + 1).trim() : cleaned;
  const tail = withoutHost.split("/").pop() ?? withoutHost;
  return Array.from(tail).slice(0, 8).join("");
}

function displayRemoteTarget(hostRaw: string, handleRaw: string): string {
  const host = oneLine(hostRaw).replace(/^@+/, "");
  const handle = oneLine(handleRaw).replace(/^@+/, "");
  if (!handle) return host ? `@${host}` : "";
  if (handle.includes(":")) return `@${handle}`;
  return host ? `@${host}:${handle}` : handle;
}

function stripControlKeepNewlines(text: string): string {
  return text
    .replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "")
    .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g, "");
}

function clock(iso: unknown): string {
  if (typeof iso !== "string" || !iso) return "";
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return "";
  const date = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function shortId(value: unknown): string {
  return typeof value === "string" ? value.slice(0, 8) : "";
}

function joined(parts: readonly string[]): string {
  return parts.filter(Boolean).join(" · ");
}

function trimBody(text: string): string {
  const lines = text.replace(/\r\n?/g, "\n").split("\n");
  while (lines.length && !lines[0]!.trim()) lines.shift();
  return lines.join("\n").trimEnd();
}

function processName(source: unknown): string {
  if (!isRecord(source)) return "";
  return [asString(source.kind), asString(source.handle)].filter(Boolean).join(" ");
}

function messageTextConcat(message: unknown): string | undefined {
  if (!isRecord(message) || !Array.isArray(message.parts)) return undefined;
  let out = "";
  for (const part of message.parts) {
    if (isRecord(part) && part.kind === "text" && typeof part.text === "string") {
      out += part.text;
    }
  }
  return out;
}

function escapeLiteralMarkdown(body: string): string {
  return body
    .split("\n")
    .map((line) => {
      let leading = true;
      let out = "";
      for (const ch of line) {
        if (leading && ch === " ") out += "\u00a0";
        else if (leading && ch === "\t") out += "\u00a0\u00a0\u00a0\u00a0";
        else {
          leading = false;
          out += /^[!"#$%&'()*+,\-./:;<=>?@[\\\]^_`{|}~]$/.test(ch) ? `\\${ch}` : ch;
        }
      }
      return out;
    })
    .join("\n");
}

function parseNativeDelivery(envelope: unknown): DeliveryCard | undefined {
  if (!isRecord(envelope) || !isRecord(envelope.request)) return undefined;
  const payload = envelope.request.payload;
  if (!isRecord(payload) || !isRecord(payload.data)) return undefined;
  const data = payload.data;
  const accepted = clock(envelope.accepted_at);
  switch (payload.kind) {
    case "flow_event": {
      const content = data.content;
      if (!isRecord(content)) return undefined;
      const sourceFlow = isRecord(data.source) && isRecord(data.source.flow) ? data.source.flow : undefined;
      const who = shortId(sourceFlow?.instance_id);
      switch (content.kind) {
        case "final_answer": {
          const body = messageTextConcat(content.message);
          if (body === undefined) return undefined;
          return {
            kind: "child",
            label: joined(["child result", who]),
            time: accepted,
            body: trimBody(body),
          };
        }
        case "turn_completed":
          return {
            kind: "watcher",
            label: joined(["child turn completed", who]),
            time: accepted,
            body: "The watched turn completed.",
          };
        case "instance_closed":
          return {
            kind: "watcher",
            label: joined(["child closed", who]),
            time: accepted,
            body: "The watched flow closed.",
          };
        default:
          return undefined;
      }
    }
    case "process_event": {
      const content = data.content;
      if (!isRecord(content)) return undefined;
      const signal = asString(content.signal);
      if (!signal) return undefined;
      const name = processName(content.source ?? data.source);
      const time = clock(content.observed_at) || accepted;
      if (signal === "matched") {
        if (!Array.isArray(content.matches)) return undefined;
        const body = content.matches
          .map((item) => {
            if (!isRecord(item)) return "";
            const place = [
              typeof item.row === "number" ? `row ${item.row}` : "",
              typeof item.col === "number" ? `col ${item.col}` : "",
            ]
              .filter(Boolean)
              .join(" · ");
            const text = asString(item.text);
            return place ? `${text}\n${place}` : text;
          })
          .join("\n");
        return {
          kind: "watcher",
          label: oneLine(joined(["watch match", name])),
          time,
          body: trimBody(body),
        };
      }
      const word = signal.replace(/_/g, " ");
      const count = Array.isArray(content.subscriptions) ? content.subscriptions.length : 0;
      const position = typeof content.position === "number" ? `position ${content.position}` : "";
      const watchers = `${count} watcher${count === 1 ? "" : "s"}`;
      return {
        kind: "process",
        label: oneLine(joined([`process ${word}`, name])),
        time,
        body: joined([`signal ${word}`, watchers, position]),
      };
    }
    case "timer": {
      const content = data.content;
      if (!isRecord(content)) return undefined;
      const time = clock(data.due_at) || accepted;
      switch (content.kind) {
        case "process_watch_expired":
          return {
            kind: "watcher",
            label: oneLine(joined(["watch expired", processName(content.source)])),
            time,
            body: `No match for ${asString(content.pattern) || "the pattern"} before the deadline.`,
          };
        case "flow_watch_expired":
          return {
            kind: "watcher",
            label: "watch expired",
            time,
            body: "No matching event arrived before the deadline.",
          };
        default:
          return undefined;
      }
    }
    case "internal": {
      const content = isRecord(data.content) ? data.content : data;
      if (content.kind === "preview_interaction") {
        const action = asString(content.action).trim() || "interact";
        const topic = nonEmptyField(content, ["topic_title", "title", "topic_id"]);
        const body = formatPreviewPayloadBody(content.payload, topic, action);
        return {
          kind: "preview",
          label: oneLine(joined(["preview", action, topic])),
          time: accepted,
          body: trimBody(body),
        };
      }
      return undefined;
    }
    case "watcher": {
      const content = isRecord(data.content) ? data.content : undefined;
      if (!content) return undefined;
      const kind = asString(content.kind);
      const rawHandle = nonEmptyField(content, ["handle", "target"]);
      const explicitHost = oneLine(asString(content.host)).replace(/^@+/, "");
      const host =
        explicitHost ||
        (() => {
          const stripped = rawHandle.replace(/^@+/, "");
          const colon = stripped.indexOf(":");
          return colon > 0 ? oneLine(stripped.slice(0, colon)) : "";
        })();
      const hostChip = host ? `@${host}` : "";
      const handleTail = shortRemoteTail(rawHandle);
      const target = displayRemoteTarget(host, rawHandle);
      const sourceKind = oneLine(asString(content.source_kind));
      const pattern = oneLine(asString(content.pattern));

      if (kind === "remote_final_answer") {
        const answer = asString(content.answer);
        return {
          kind: "child",
          label: oneLine(joined(["remote reply", hostChip, handleTail])),
          time: accepted,
          body: trimBody(answer || "(empty reply)"),
        };
      }
      if (kind === "remote_interaction_waiting") {
        const hint =
          stripControlKeepNewlines(asString(content.hint)).trim() ||
          "Remote flow is waiting for approval or form input.";
        const approvals = Array.isArray(content.approvals)
          ? content.approvals.length
          : typeof content.approvals === "number" && content.approvals > 0
            ? Math.floor(content.approvals)
            : 0;
        const waitingForms = Array.isArray(content.waiting_forms)
          ? content.waiting_forms.length
          : typeof content.waiting_forms === "number" && content.waiting_forms > 0
            ? Math.floor(content.waiting_forms)
            : 0;
        const compactReview = content.compact_review !== null && content.compact_review !== undefined;
        const details: string[] = [];
        if (approvals > 0) details.push(`${approvals} ${approvals === 1 ? "approval" : "approvals"}`);
        if (waitingForms > 0) details.push(`${waitingForms} ${waitingForms === 1 ? "form" : "forms"}`);
        if (compactReview) details.push("compact review");
        if (target) details.push(`target: ${target}`);
        return {
          kind: "watcher",
          label: oneLine(joined(["remote waiting", hostChip, handleTail])),
          time: accepted,
          body: trimBody(details.length > 0 ? `${hint}\n${details.join(" · ")}` : hint),
        };
      }
      if (kind === "remote_watch_matched") {
        const mergedCount =
          typeof content.merged_count === "number" && Number.isFinite(content.merged_count)
            ? Math.max(0, Math.floor(content.merged_count))
            : 0;
        const exitCode =
          typeof content.exit_code === "number" && Number.isFinite(content.exit_code)
            ? Math.trunc(content.exit_code)
            : undefined;
        const gapDetected = content.gap_detected === true;
        const label = oneLine(
          joined([
            "watch match",
            hostChip,
            sourceKind,
            handleTail,
            pattern ? `/${truncateInline(pattern, 28)}/` : "",
            mergedCount > 1 ? `×${mergedCount} coalesced` : "",
            exitCode !== undefined ? `exit ${exitCode}` : "",
            gapDetected ? "⚠ gap detected" : "",
          ]),
        );

        const maxMatchLines = 12;
        const maxMatchLineChars = 240;
        const allMatches: string[] = Array.isArray(content.matches)
          ? content.matches
              .filter((item): item is string => typeof item === "string")
              .flatMap((entry) => stripControlKeepNewlines(entry).replace(/\r\n?/g, "\n").split("\n"))
              .map((line) => line.trimEnd())
              .filter((line) => line.trim().length > 0)
          : [];
        const bodyLines: string[] = [];
        if (allMatches.length === 0) {
          bodyLines.push(
            exitCode !== undefined
              ? `Remote ${sourceKind || "target"} exited with code ${exitCode}.`
              : "Remote watch condition matched.",
          );
        } else {
          for (const line of allMatches.slice(0, maxMatchLines)) {
            const chars = Array.from(line);
            bodyLines.push(
              chars.length > maxMatchLineChars ? `${chars.slice(0, maxMatchLineChars).join("")}…` : line,
            );
          }
          if (allMatches.length > maxMatchLines) {
            const extra = allMatches.length - maxMatchLines;
            bodyLines.push(`… +${extra} more ${extra === 1 ? "match" : "matches"}`);
          }
        }
        const footerLines: string[] = [];
        const metaLine = joined([target ? `target: ${target}` : "", pattern ? `pattern: ${pattern}` : ""]);
        if (metaLine) footerLines.push(metaLine);
        if (gapDetected) {
          footerLines.push(
            "⚠ gap detected: viewport turned over or connection dropped between polls; intermediate output may have been missed.",
          );
        }
        const body =
          footerLines.length > 0 ? `${bodyLines.join("\n")}\n\n${footerLines.join("\n")}` : bodyLines.join("\n");
        return {
          kind: "watcher",
          label,
          time: accepted,
          body: trimBody(body),
        };
      }
      if (kind === "remote_watch_expired") {
        const lines = [
          pattern
            ? `No match for ${pattern} before the deadline.`
            : "Watch expired before any matching event arrived.",
        ];
        if (target) lines.push(`target: ${target}`);
        return {
          kind: "watcher",
          label: oneLine(joined(["watch expired", hostChip, handleTail])),
          time: accepted,
          body: trimBody(lines.join("\n")),
        };
      }
      if (kind === "remote_watch_source_closed") {
        const closedRaw = nonEmptyField(content, ["target", "handle"]);
        const closedTarget = displayRemoteTarget(host, closedRaw);
        const closedTail = shortRemoteTail(closedRaw);
        const reason =
          oneLine(asString(content.reason)) || "Remote watch target closed or became unavailable.";
        const meta = joined([
          closedTarget ? `target: ${closedTarget}` : "",
          pattern ? `pattern: ${pattern}` : "",
        ]);
        return {
          kind: "watcher",
          label: oneLine(joined(["watch closed", hostChip, sourceKind, closedTail])),
          time: accepted,
          body: trimBody(meta ? `${reason}\n${meta}` : reason),
        };
      }
      const summary = asString(content.summary) || asString(content.text) || JSON.stringify(content, null, 2);
      return {
        kind: "watcher",
        label: oneLine(joined(["watch", kind.replace(/_/g, " ") || "event", hostChip])),
        time: accepted,
        body: trimBody(summary),
      };
    }
    default:
      return undefined;
  }
}

function parseLegacyWatch(text: string): DeliveryCard | undefined {
  const split = text.indexOf("\n\n");
  if (split < 0) return undefined;
  const body = text.slice(split + 2).trim();
  if (!body) return undefined;
  const events = body.split("\n").filter((line) => line.startsWith("[watcher ")).length;
  return {
    kind: "watcher",
    label: events > 1 ? `watch notifications · ${events}` : "watch notification",
    time: "",
    body: trimBody(body),
  };
}

function parseLegacyChild(text: string): DeliveryCard | undefined {
  const split = text.indexOf("\n");
  if (split < 0) return undefined;
  let parsed: unknown;
  try {
    parsed = JSON.parse(text.slice(split + 1));
  } catch {
    return undefined;
  }
  if (!Array.isArray(parsed) || parsed.length === 0) return undefined;
  if (parsed.length === 1) {
    const item = parsed[0];
    if (!isRecord(item) || typeof item.handle !== "string" || typeof item.answer !== "string") return undefined;
    return {
      kind: "child",
      label: oneLine(joined(["child result", oneLine(item.handle)])),
      time: "",
      body: trimBody(item.answer),
    };
  }
  const sections: string[] = [];
  for (const item of parsed) {
    if (!isRecord(item) || typeof item.handle !== "string" || typeof item.answer !== "string") return undefined;
    sections.push(`**${escapeLiteralMarkdown(oneLine(item.handle))}**\n\n${trimBody(item.answer)}`);
  }
  return {
    kind: "child",
    label: `child results · ${parsed.length}`,
    time: "",
    body: sections.join("\n\n"),
  };
}

export function classifyRuntimeUserMessage(item: Dtos["ConversationItem"]): RuntimeUserMessageClass {
  if (item.body.kind !== "message" || item.body.role !== "user") {
    return { kind: "normal" };
  }
  const text = item.body.parts.flatMap((part) => (part.kind === "text" ? [part.text] : [])).join("");
  const trimmed = text.trim();
  const jsonPart = trimmed.startsWith("!nudge ") ? trimmed.slice("!nudge ".length).trim() : trimmed;
  if (jsonPart.startsWith("{") && jsonPart.includes("\"preview_interaction\"")) {
    try {
      const parsed = JSON.parse(jsonPart);
      if (isRecord(parsed) && parsed.type === "preview_interaction") {
        const action = asString(parsed.action).trim() || "interact";
        const topic = nonEmptyField(parsed, ["topic_title", "title", "topic_id"]);
        const body = formatPreviewPayloadBody(parsed.payload, topic, action);
        return {
          kind: "delivery",
          card: {
            kind: "preview",
            label: oneLine(joined(["preview", action, topic])),
            time: "",
            body: trimBody(body),
          },
        };
      }
    } catch { /* Not preview interaction JSON. */ }
  }
  if (item.user_turn) {
    return { kind: "normal" };
  }
  if (text.startsWith(ENTRY_HEADER)) {
    const split = text.indexOf("\n");
    if (split >= 0) {
      try {
        const parsed = JSON.parse(text.slice(split + 1));
        if (isRecord(parsed)) return { kind: "hidden" };
      } catch { /* Treat malformed non-JSON text as normal text. */ }
    }
  }
  if (text.startsWith(NATIVE_DELIVERY_HEADER)) {
    const split = text.indexOf("\n");
    if (split >= 0) {
      try {
        const parsed = JSON.parse(text.slice(split + 1));
        if (isRecord(parsed)) {
          const card = parseNativeDelivery(parsed);
          return card ? { kind: "delivery", card } : { kind: "hidden" };
        }
      } catch { /* Not valid envelope JSON. */ }
    }
  }
  if (text.startsWith(LEGACY_WATCH_HEADER)) {
    const card = parseLegacyWatch(text);
    if (card) return { kind: "delivery", card };
  }
  if (text.startsWith(LEGACY_CHILD_HEADER)) {
    const card = parseLegacyChild(text);
    if (card) return { kind: "delivery", card };
  }
  return { kind: "normal" };
}
