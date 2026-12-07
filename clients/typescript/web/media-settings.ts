import type { Dtos } from "../src/index.ts";

/** Pure helpers of the media settings page, kept apart so they can be tested without a browser. */
export function mediaTitle(kind: Dtos["MediaKind"]): string {
  return kind === "image" ? "Image" : kind === "audio" ? "Audio" : "Video";
}

/** A stored value as the text of its input. Lists are comma separated. */
export function mediaText(value: Dtos["MediaValue"] | undefined): string {
  if (value === undefined) return "";
  return typeof value === "string" ? value : typeof value === "number" ? String(value) : value.join(", ");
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
    if (field.field_type === "number") {
      const number = Number(text);
      if (!/^\d+$/.test(text) || !Number.isSafeInteger(number)) throw new Error(`${field.label} must be a whole number.`);
      values[field.key] = number;
    } else if (field.field_type === "list") {
      values[field.key] = text.split(",").map(item => item.trim()).filter(Boolean);
    } else {
      values[field.key] = text;
    }
  }
  return { action: "save", kind: section.kind, values, clear_api_key: clearKey };
}
