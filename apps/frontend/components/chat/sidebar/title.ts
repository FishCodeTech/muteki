const INTERNAL_ID_PREFIX = /^thr[-_][0-9a-f]{3,}[…\.]*\s*/i;

export function displayThreadTitle(title: string): string {
  const stripped = title.replace(INTERNAL_ID_PREFIX, "").trim();
  return stripped || title;
}
