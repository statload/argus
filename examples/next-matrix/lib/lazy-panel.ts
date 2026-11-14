// Loaded on demand by /chunk (its own chunk). It names the build it belongs to, so every build of
// the matrix has a different chunk: a page of the previous build asking for it after a new
// deployment gets a 404, as after a real deploy (the version-skew cell).
export function panelText(): string {
  return `lazy panel of build ${process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID ?? 'unknown'}`;
}
