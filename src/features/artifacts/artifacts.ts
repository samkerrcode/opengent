// Artifacts built-in tools create (charts, canvases). Rust validates and stores them; a tool result
// references one with an `{ type: "artifact", id, kind, version, title }` part, which the
// chat view renders from storage. Only built-in results carry such parts (Rust stubs any
// an MCP server sends).

/** Reserved server id of the artifact tools in chat overrides and agent access. */
export const ARTIFACTS_SERVER_ID = "builtin:artifacts";

/** Chart spec versions this build can draw. */
export const CHART_VERSIONS = [1];

/** Canvas versions this build stores. Running one in the chat comes with the canvas card. */
export const CANVAS_VERSIONS = [1];

export type ArtifactRef = { id: string; kind: string; version: number; title: string };

/** The artifact references in a tool result's parts (anything malformed is skipped). */
export function artifactRefs(content: unknown): ArtifactRef[] {
  if (!Array.isArray(content)) return [];
  const refs: ArtifactRef[] = [];
  for (const p of content) {
    if (p === null || typeof p !== "object" || (p as { type?: unknown }).type !== "artifact") continue;
    const { id, kind, version, title } = p as Record<string, unknown>;
    if (typeof id !== "string" || !id || typeof kind !== "string") continue;
    refs.push({
      id,
      kind,
      version: typeof version === "number" ? version : 0,
      title: typeof title === "string" ? title : "",
    });
  }
  return refs;
}

/** Whether this build can draw a reference (an older build reading newer history can't). */
export function canRender(ref: Pick<ArtifactRef, "kind" | "version">): boolean {
  return ref.kind === "chart" && CHART_VERSIONS.includes(ref.version);
}

/** A canvas this build knows but has no card to run yet. */
export function isKnownCanvas(ref: Pick<ArtifactRef, "kind" | "version">): boolean {
  return ref.kind === "canvas" && CANVAS_VERSIONS.includes(ref.version);
}
