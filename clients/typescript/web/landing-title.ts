/** Derive a concise Session title from the first line of an initial prompt. */
export function deriveLandingSessionTitle(prompt: string): string {
  const firstLine = prompt
    .split(/\r?\n/u)
    .map((line) => line.trim())
    .find((line) => line.length > 0);
  if (!firstLine) return "New Session";
  const cleaned = firstLine
    .replace(/^([>#*\-\d.)]+|\s)+/u, "")
    .replace(/\s+/gu, " ")
    .trim();
  const base = cleaned || firstLine.replace(/\s+/gu, " ").trim();
  if (base.length <= 48) return base;
  return base.slice(0, 47).trimEnd() + "…";
}
