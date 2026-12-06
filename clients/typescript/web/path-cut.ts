/**
 * A project path split into the part that gives way with an ellipsis and the last characters, which name the
 * project and always stay (the terminal cuts paths in the middle: project_sidebar.rs:1710 `middle_truncate`).
 */
export function cutPath(root: string, tail = 14): readonly [head: string, tail: string] {
  const letters = Array.from(root);
  const keep = Math.min(letters.length, tail);
  return [letters.slice(0, letters.length - keep).join(""), letters.slice(letters.length - keep).join("")];
}
