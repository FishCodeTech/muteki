function safeBase(base?: string): string {
  if (base && base !== "null") return base;
  if (typeof window !== "undefined") {
    const locHref = window.location.href;
    if (locHref && locHref !== "null") return locHref;
    const orig = window.location.origin;
    if (orig && orig !== "null") return orig;
    if (window.location.protocol && window.location.host) {
      return `${window.location.protocol}//${window.location.host}`;
    }
  }
  return "http://localhost";
}

function urlOrigin(url: URL): string {
  if (url.origin && url.origin !== "null") return url.origin;
  if (!url.protocol || !url.host) return "";
  return `${url.protocol}//${url.host}`;
}

export function appOrigin(href?: string | URL): string {
  if (href instanceof URL) return urlOrigin(href);
  const raw = href ?? (typeof window !== "undefined" ? window.location.href : "");
  if (!raw || raw === "null") return "";
  try {
    return urlOrigin(new URL(raw, safeBase()));
  } catch {
    return "";
  }
}

export function resolveAppUrl(href: string, base?: string): URL {
  return new URL(href, safeBase(base));
}

export function isSameAppOrigin(target: string | URL, base?: string): boolean {
  try {
    const baseUrl = resolveAppUrl(safeBase(base));
    const targetUrl = target instanceof URL ? target : resolveAppUrl(target, baseUrl.href);
    const left = urlOrigin(targetUrl);
    const right = urlOrigin(baseUrl);
    return Boolean(left && right && left === right);
  } catch {
    return false;
  }
}
