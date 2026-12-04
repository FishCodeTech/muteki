export type RemoteChannelTransport = "auto" | "tls" | "quic" | "tcp";

export interface RemoteChannelUris {
  quic?: string;
  tls?: string;
  wss?: string;
  ws?: string;
  tcp?: string;
  unix?: string;
}

export interface RemotePairingCandidate {
  host: string;
  kind: "public" | "lan" | "loopback";
  uris: RemoteChannelUris;
  preferred_uri: string;
  deep_link: string;
}

export interface RemoteChannelStatus {
  running: boolean;
  listen?: string;
  port?: number;
  transports: string[];
  cert_sha256?: string;
  active_clients: number;
  lan_ips?: string[];
  recommended_host?: string;
  uris?: RemoteChannelUris;
  pairing_uris?: RemotePairingCandidate[];
  error?: string;
}

export interface RemoteChannelState {
  config: {
    enabled: boolean;
    listen: string;
    transport: RemoteChannelTransport;
    public_host?: string | null;
  };
  status: RemoteChannelStatus;
}

export interface PairingHostOption {
  host: string;
  kind: "public" | "lan" | "loopback" | "custom";
}

export interface PairingTransportItem {
  key: "quic" | "tls" | "wss" | "ws" | "tcp";
  label: string;
  uri: string;
}

const TRANSPORT_ORDER: Array<{ key: PairingTransportItem["key"]; label: string }> = [
  { key: "quic", label: "QUIC" },
  { key: "tls", label: "TLS" },
  { key: "wss", label: "WSS" },
  { key: "ws", label: "WS" },
  { key: "tcp", label: "TCP" },
];

export function normalizeHostInput(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  const stripped = trimmed.replace(/^[a-z][a-z0-9+.-]*:\/\//i, "").split(/[/?#]/, 1)[0] || "";
  if (stripped.startsWith("[")) {
    const end = stripped.indexOf("]");
    if (end > 1) return stripped.slice(1, end).trim();
  }
  const colonCount = (stripped.match(/:/g) || []).length;
  if (colonCount === 1) {
    return stripped.slice(0, stripped.indexOf(":")).trim();
  }
  return stripped.trim();
}

export function isWildcardHost(host: string): boolean {
  const h = host.trim().toLowerCase().replace(/^\[|\]$/g, "");
  return !h || h === "0.0.0.0" || h === "::";
}

export function isLoopbackHost(host: string): boolean {
  const h = host.trim().toLowerCase().replace(/^\[|\]$/g, "");
  return h === "127.0.0.1" || h === "localhost" || h === "::1" || h.startsWith("127.");
}

export function extractHostFromChannelUri(uri: string): string {
  const match = /^[a-z][a-z0-9+.-]*:\/\/(\[[^\]]+\]|[^/:?#]+)/i.exec(uri.trim());
  if (!match) return "";
  return match[1].replace(/^\[|\]$/g, "");
}

export function rewriteChannelUriHost(uri: string, nextHost: string): string {
  const host = normalizeHostInput(nextHost);
  if (!host) return uri;
  const formattedHost = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  const match = /^([a-z][a-z0-9+.-]*:\/\/)(\[[^\]]+\]|[^/:?#]+)(.*)$/i.exec(uri.trim());
  if (!match) return uri;
  return `${match[1]}${formattedHost}${match[3]}`;
}

export function encodePairingDeepLink(endpointUri: string, name?: string): string {
  const trimmed = endpointUri.trim();
  if (!trimmed) return "";
  const encodedEndpoint = encodeURIComponent(trimmed);
  const cleanName = (name || "").trim();
  return cleanName
    ? `muteki://connect?endpoint=${encodedEndpoint}&name=${encodeURIComponent(cleanName)}`
    : `muteki://connect?endpoint=${encodedEndpoint}`;
}

export function buildPairingHostOptions(
  status?: RemoteChannelStatus | null,
  publicHost?: string | null,
): PairingHostOption[] {
  const seen = new Set<string>();
  const options: PairingHostOption[] = [];
  const push = (rawHost: string | null | undefined, kind: PairingHostOption["kind"]) => {
    const host = normalizeHostInput(rawHost || "");
    if (!host || isWildcardHost(host)) return;
    const key = host.toLowerCase();
    if (seen.has(key)) return;
    seen.add(key);
    options.push({ host, kind });
  };

  push(publicHost, "public");
  if (Array.isArray(status?.pairing_uris)) {
    for (const candidate of status.pairing_uris) {
      push(candidate.host, candidate.kind);
    }
  }
  if (status?.recommended_host) {
    const kind = isLoopbackHost(status.recommended_host) ? "loopback" : "lan";
    push(status.recommended_host, kind);
  }
  if (Array.isArray(status?.lan_ips)) {
    for (const ip of status.lan_ips) {
      push(ip, isLoopbackHost(ip) ? "loopback" : "lan");
    }
  }
  const firstUri = status?.uris?.quic || status?.uris?.tls || status?.uris?.wss || status?.uris?.ws || status?.uris?.tcp;
  if (firstUri) {
    const fallbackHost = extractHostFromChannelUri(firstUri);
    if (fallbackHost) {
      push(fallbackHost, isLoopbackHost(fallbackHost) ? "loopback" : "lan");
    }
  }
  return options;
}

export function defaultPairingHost(options: PairingHostOption[], status?: RemoteChannelStatus | null): string {
  const rec = normalizeHostInput(status?.recommended_host || "");
  if (rec && !isWildcardHost(rec) && options.some((opt) => opt.host.toLowerCase() === rec.toLowerCase())) {
    return options.find((opt) => opt.host.toLowerCase() === rec.toLowerCase())!.host;
  }
  const routable = options.find((opt) => !isLoopbackHost(opt.host));
  if (routable) return routable.host;
  return options[0]?.host || "";
}

export function buildPairingTransportItems(
  status: RemoteChannelStatus | null | undefined,
  host: string,
): PairingTransportItem[] {
  const normalizedHost = normalizeHostInput(host);
  const matchedCandidate = normalizedHost && Array.isArray(status?.pairing_uris)
    ? status.pairing_uris.find((item) => item.host.toLowerCase() === normalizedHost.toLowerCase())
    : undefined;
  const sourceUris = matchedCandidate?.uris || status?.uris;
  if (!sourceUris) return [];
  const items: PairingTransportItem[] = [];
  for (const { key, label } of TRANSPORT_ORDER) {
    const raw = sourceUris[key];
    if (!raw) continue;
    const uri = matchedCandidate ? raw : normalizedHost ? rewriteChannelUriHost(raw, normalizedHost) : raw;
    items.push({ key, label, uri });
  }
  return items;
}
