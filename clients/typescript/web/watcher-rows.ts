/**
 * Presentation helpers and mutation guards for WatcherDirectory rows, including
 * read-only cross-Host remote mesh watchers (`row.remote_mesh`).
 */
import type { Dtos } from "../src/index.ts";

export function watcherKindBadge(row: Dtos["WatcherRow"]): string {
  const mesh = row.remote_mesh;
  if (mesh) {
    return mesh.target_kind === "terminal" ? "Remote terminal" : "Remote flow";
  }
  const source = row.definition.source;
  if (source.kind === "flow") return "Flow";
  return source.source.kind === "terminal" ? "Terminal" : "Bash";
}

export function watcherSummaryTitle(
  row: Dtos["WatcherRow"],
  filterLabel: (filter: Dtos["WatchEventRule"]) => string,
): string {
  const mesh = row.remote_mesh;
  if (mesh) {
    const target = mesh.target.trim();
    if (target) return target.startsWith("@") ? target : `@${target}`;
    return `@${mesh.host.replace(/^@+/, "")}`;
  }
  const source = row.definition.source;
  return source.kind === "flow" ? filterLabel(source.filter) : source.source.handle;
}

export function watcherPattern(row: Dtos["WatcherRow"]): string | undefined {
  const source = row.definition.source;
  if (source.kind !== "process") return undefined;
  const pattern = source.pattern.trim();
  if (!pattern) return undefined;
  const mesh = row.remote_mesh;
  if (mesh?.target_kind === "flow" && mesh.event && pattern === mesh.event) {
    return undefined;
  }
  return pattern;
}

export function formatCooldownMs(ms: number): string {
  if (!(ms > 0)) return "0ms";
  if (ms < 1000) return `${Math.floor(ms)}ms`;
  if (ms < 60_000) {
    return ms % 1000 === 0 ? `${ms / 1000}s` : `${(ms / 1000).toFixed(1)}s`;
  }
  const mins = Math.floor(ms / 60_000);
  const secs = Math.floor((ms % 60_000) / 1000);
  return secs === 0 ? `${mins}m` : `${mins}m ${secs}s`;
}

export function formatFires(meta: Dtos["RemoteMeshWatcherMeta"]): string {
  return meta.max_fires != null ? `${meta.fires_count} / ${meta.max_fires}` : String(meta.fires_count);
}

/** Remote mesh watchers are persisted read-only in the directory; only local watchers may open the editor. */
export function canEditWatcher(row: Dtos["WatcherRow"], saveSupported: boolean): boolean {
  return row.status === "active" && saveSupported && !row.remote_mesh;
}

export function canCancelWatcher(row: Dtos["WatcherRow"], cancelSupported: boolean): boolean {
  return row.status === "active" && cancelSupported;
}
