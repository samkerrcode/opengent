// The release tag rule, shared by the version gate (check-release-version.mjs) and pinned with
// agent-core's build-time copy (crates/agent-core/src/config/release.rs) by release-tags.json.

/** Null when `tag` names a release of `version` (`v1.2.3`, `v1.2.3-rc.1`), else the reason. */
export function releaseTagError(version, tag) {
  const match = /^v(\d+\.\d+\.\d+)(?:-(?:alpha|beta|rc)\.\d+)?$/.exec(tag);
  if (!match) return `tag "${tag}" is not vX.Y.Z or vX.Y.Z-(alpha|beta|rc).N`;
  if (match[1] !== version) return `tag "${tag}" does not match product.json version "${version}"`;
  return null;
}
