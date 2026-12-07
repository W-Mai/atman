import type { Dtos } from "../src/index.ts";

/** Pure helpers of the media settings page, kept apart so they can be tested without a browser. */

/** What the page focuses when a section opens: its first field, whatever element it is. */
export const FIRST_FIELD = "input, select, textarea";

export function mediaTitle(kind: Dtos["MediaKind"]): string {
  return kind === "image" ? "Image" : kind === "audio" ? "Audio" : "Video";
}

/** A stored value as the text of its input. Lists are comma separated, key=value lines are one per line, a flag is on or off. */
export function mediaText(value: Dtos["MediaValue"] | undefined, field?: Pick<Dtos["MediaField"], "field_type">): string {
  if (value === undefined) return "";
  if (typeof value === "boolean") return value ? "on" : "off";
  if (typeof value === "string") return value;
  if (typeof value === "number") return String(value);
  return value.join(field?.field_type === "map" ? "\n" : ", ");
}

/** The number a field asks for, or the plain reason it cannot be sent. The range is the host's, sent with the field. */
function mediaNumber(field: Dtos["MediaField"], text: string): number {
  const whole = field.field_type === "number" || field.field_type === "int";
  const shape = whole ? /^-?\d+$/ : /^-?(\d+\.?\d*|\.\d+)(e[-+]?\d+)?$/i;
  const number = Number(text);
  if (!shape.test(text) || !Number.isFinite(number) || (whole && !Number.isSafeInteger(number)) || (field.field_type === "number" && number < 0)) {
    throw new Error(`${field.label} must be a ${whole ? "whole number" : "number"}.`);
  }
  const { min, max } = field;
  if ((min !== undefined && min !== null && number < min) || (max !== undefined && max !== null && number > max)) {
    throw new Error(min !== undefined && min !== null && max !== undefined && max !== null
      ? `${field.label} must be between ${min} and ${max}.`
      : min !== undefined && min !== null ? `${field.label} must be at least ${min}.` : `${field.label} must be at most ${max}.`);
  }
  return number;
}

/**
 * The change a form asks for. Empty fields are left out so the host keeps its default, and a stored key stays
 * unless `clearKey` is set. Throws a plain message for the first field that cannot be sent.
 */
export function mediaDraft(section: Dtos["MediaSectionView"], texts: Readonly<Record<string, string>>, clearKey: boolean): Dtos["MediaChange"] {
  const values: Record<string, Dtos["MediaValue"]> = {};
  for (const field of section.fields) {
    const text = (texts[field.key] ?? "").trim();
    if (!text) {
      if (field.required) throw new Error(`Enter ${field.label.toLowerCase()}.`);
      continue;
    }
    if (field.field_type === "number" || field.field_type === "int" || field.field_type === "float") {
      values[field.key] = mediaNumber(field, text);
    } else if (field.field_type === "bool") {
      if (text !== "on" && text !== "off") throw new Error(`${field.label} must be on or off.`);
      values[field.key] = text === "on";
    } else if (field.field_type === "map") {
      values[field.key] = text.split("\n").map(item => item.trim()).filter(Boolean);
    } else if (field.field_type === "list") {
      values[field.key] = text.split(",").map(item => item.trim()).filter(Boolean);
    } else if (field.key === "body") {
      // The body is one JSON text and the host takes it on one line. A raw line break cannot be inside a JSON string, so only whitespace between tokens is joined.
      values[field.key] = text.replace(/\s*[\r\n]+\s*/g, " ");
    } else {
      values[field.key] = text;
    }
  }
  return { action: "save", kind: section.kind, values, clear_api_key: clearKey };
}

/** The host's text when a save was fenced by a revision that is no longer current. */
const STALE = "Media settings changed.";

/**
 * What the page does with a refused save. A stale revision cannot be saved again until the page is read
 * again, so it asks for a reload and keeps the user's edits; any other refusal is only shown.
 */
export function afterRefusal(error: unknown): { message: string; reload: boolean } {
  const message = error instanceof Error ? error.message : "Cannot save media settings";
  return message.includes(STALE)
    ? { message: "Media settings changed elsewhere. They were read again and your edits are kept. Save again to apply them.", reload: true }
    : { message, reload: false };
}

/** The line after a save. A wrong section elsewhere in the file keeps media generation off, so say it beside "saved". */
export function savedNotice(done: string, problems: readonly string[]): string {
  return problems.some(problem => problem.startsWith("Media generation is off"))
    ? `${done} Media generation is still off because of another problem. See the notices.`
    : done;
}
