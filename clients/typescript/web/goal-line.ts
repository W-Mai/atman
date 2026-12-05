/** The goal as one line for the header: runs of white space become one space. */
export function goalLine(text: string | undefined): string {
  return (text ?? "").replace(/\s+/g, " ").trim();
}
