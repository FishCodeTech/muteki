"use client";

import { useEffect, useMemo, useState } from "react";
import { Badge, Button, Icon, TextField } from "@muteki/ui";
import { copyToClipboard } from "@/lib/clipboard";
import { useLang } from "@/lib/i18n";
import { encodeQrMatrix, qrMatrixToSvgPath } from "@/lib/qrCode";
import {
  buildPairingHostOptions,
  buildPairingTransportItems,
  defaultPairingHost,
  encodePairingDeepLink,
  isLoopbackHost,
  isWildcardHost,
  normalizeHostInput,
  type PairingTransportItem,
  type RemoteChannelStatus,
} from "@/lib/remotePairing";

const QUIET_ZONE = 4;

export function RemotePairingQr({
  status,
  publicHost,
  onRefresh,
  refreshing = false,
  compact = false,
}: {
  status: RemoteChannelStatus;
  publicHost?: string | null;
  onRefresh?: () => void;
  refreshing?: boolean;
  compact?: boolean;
}) {
  const { lang } = useLang();
  const en = lang === "en";
  const t = (zh: string, english: string) => (en ? english : zh);

  const hostOptions = useMemo(
    () => buildPairingHostOptions(status, publicHost),
    [status, publicHost],
  );
  const initialHost = useMemo(
    () => defaultPairingHost(hostOptions, status),
    [hostOptions, status],
  );

  const [hostMode, setHostMode] = useState<"preset" | "custom">(() => (initialHost ? "preset" : "custom"));
  const [selectedHost, setSelectedHost] = useState(initialHost);
  const [customHost, setCustomHost] = useState("");
  const [selectedTransport, setSelectedTransport] = useState<PairingTransportItem["key"]>("quic");
  const [copiedKey, setCopiedKey] = useState("");
  const [copyError, setCopyError] = useState("");

  useEffect(() => {
    if (hostMode !== "preset") return;
    if (!selectedHost || !hostOptions.some((item) => item.host === selectedHost)) {
      setSelectedHost(initialHost);
      if (!initialHost) setHostMode("custom");
    }
  }, [hostMode, hostOptions, initialHost, selectedHost]);

  const effectiveHost = hostMode === "custom"
    ? normalizeHostInput(customHost)
    : normalizeHostInput(selectedHost || initialHost);

  const transportItems = useMemo(
    () => buildPairingTransportItems(status, effectiveHost),
    [status, effectiveHost],
  );

  useEffect(() => {
    if (!transportItems.length) return;
    if (!transportItems.some((item) => item.key === selectedTransport)) {
      setSelectedTransport(transportItems[0].key);
    }
  }, [transportItems, selectedTransport]);

  const activeTransport = transportItems.find((item) => item.key === selectedTransport) || transportItems[0] || null;
  const matchedCandidate = useMemo(() => {
    if (!effectiveHost || !Array.isArray(status.pairing_uris)) return undefined;
    return status.pairing_uris.find((item) => item.host.toLowerCase() === effectiveHost.toLowerCase());
  }, [effectiveHost, status.pairing_uris]);

  const deepLink = useMemo(() => {
    if (!activeTransport) return "";
    if (matchedCandidate && matchedCandidate.preferred_uri === activeTransport.uri && matchedCandidate.deep_link) {
      return matchedCandidate.deep_link;
    }
    return encodePairingDeepLink(activeTransport.uri);
  }, [activeTransport, matchedCandidate]);

  const qrResult = useMemo(() => {
    if (!deepLink) return null;
    try {
      const matrix = encodeQrMatrix(deepLink, "M");
      return {
        viewSize: matrix.size + QUIET_ZONE * 2,
        path: qrMatrixToSvgPath(matrix.modules, QUIET_ZONE),
        error: "",
      };
    } catch (cause) {
      return {
        viewSize: 0,
        path: "",
        error: cause instanceof Error ? cause.message : String(cause),
      };
    }
  }, [deepLink]);

  const hostNeedsAttention = !effectiveHost || isWildcardHost(effectiveHost) || isLoopbackHost(effectiveHost);

  const copyValue = async (key: string, value: string) => {
    if (!value) return;
    setCopyError("");
    const ok = await copyToClipboard(value);
    if (!ok) {
      setCopyError(t("复制失败，请手动选中复制。", "Copy failed. Select and copy manually."));
      return;
    }
    setCopiedKey(key);
    window.setTimeout(() => {
      setCopiedKey((curr) => (curr === key ? "" : curr));
    }, 1800);
  };

  if (!transportItems.length) return null;

  const kindLabel = (kind: "public" | "lan" | "loopback" | "custom") => {
    if (kind === "public") return t("公网", "Public");
    if (kind === "lan") return t("局域网", "LAN");
    if (kind === "loopback") return t("本机", "Local");
    return t("自定义", "Custom");
  };

  return (
    <div
      className="flex flex-col gap-4 border-b border-cx-border-subtle px-4 py-4 sm:px-5"
      data-testid="remote-pairing-qr"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <Icon name="smartphone" size={16} className="shrink-0 text-cx-fg-2" />
          <div className="min-w-0">
            <div className="text-cx-sm font-medium text-cx-fg">
              {t("扫码配对移动客户端", "Pair mobile client via QR code")}
            </div>
            <div className="text-cx-xs text-cx-fg-3">
              {t("使用 Muteki Android 扫一扫即可自动填入通道地址与证书指纹。", "Scan in Muteki Android to fill the channel URI and certificate pin automatically.")}
            </div>
          </div>
        </div>
        {onRefresh ? (
          <Button type="button" size="sm" variant="ghost" disabled={refreshing} onClick={onRefresh}>
            <Icon name="refresh" size={14} />
            <span>{t("刷新地址", "Refresh IPs")}</span>
          </Button>
        ) : null}
      </div>

      <div className="flex flex-col items-center gap-4 sm:flex-row sm:items-start">
        <div className="flex shrink-0 flex-col items-center gap-1.5">
          {qrResult && qrResult.path ? (
            <div
              className="rounded-xl bg-[#ffffff] p-2.5 ring-1 ring-cx-ring"
              data-testid="remote-pairing-qr-frame"
            >
              <svg
                role="img"
                aria-label={t("Muteki 远程配对二维码", "Muteki remote pairing QR code")}
                viewBox={`0 0 ${qrResult.viewSize} ${qrResult.viewSize}`}
                width={compact ? 164 : 188}
                height={compact ? 164 : 188}
                shapeRendering="crispEdges"
                className="block h-auto max-w-full"
              >
                <rect width={qrResult.viewSize} height={qrResult.viewSize} fill="#ffffff" />
                <path d={qrResult.path} fill="#000000" />
              </svg>
            </div>
          ) : (
            <div className="flex size-[188px] items-center justify-center rounded-xl bg-cx-bg-subtle p-3 text-center text-cx-xs text-cx-danger ring-1 ring-cx-ring">
              {qrResult?.error || t("无法生成配对二维码", "Unable to generate pairing QR code")}
            </div>
          )}
          <span className="text-[11px] text-cx-fg-3">
            {activeTransport?.label} · {effectiveHost || t("未指定主机", "No host")}
          </span>
        </div>

        <div className="flex w-full min-w-0 flex-1 flex-col gap-3">
          <div className="flex flex-col gap-1.5">
            <span className="text-cx-xs font-medium text-cx-fg-2">
              {t("配对主机 / 局域网 IP", "Pairing host / LAN IP")}
            </span>
            <div className="flex flex-wrap gap-1.5" role="group" aria-label={t("配对主机", "Pairing host")}>
              {hostOptions.map((option) => {
                const active = hostMode === "preset" && selectedHost === option.host;
                return (
                  <button
                    key={option.host}
                    type="button"
                    aria-pressed={active}
                    onClick={() => {
                      setHostMode("preset");
                      setSelectedHost(option.host);
                    }}
                    className={
                      active
                        ? "cx-press inline-flex max-w-full items-center gap-1.5 rounded-lg bg-cx-selected px-2.5 py-1.5 text-cx-xs font-medium text-cx-fg ring-1 ring-cx-border-strong"
                        : "cx-press inline-flex max-w-full items-center gap-1.5 rounded-lg bg-cx-bg-subtle px-2.5 py-1.5 text-cx-xs text-cx-fg-2 ring-1 ring-cx-border-subtle hover:bg-cx-hover hover:text-cx-fg"
                    }
                  >
                    <span className="truncate font-cx-mono">{option.host}</span>
                    <Badge tone={option.kind === "loopback" ? "warning" : "neutral"}>{kindLabel(option.kind)}</Badge>
                  </button>
                );
              })}
              <button
                type="button"
                aria-pressed={hostMode === "custom"}
                onClick={() => {
                  setHostMode("custom");
                  if (!customHost && selectedHost) setCustomHost(selectedHost);
                }}
                className={
                  hostMode === "custom"
                    ? "cx-press inline-flex items-center gap-1 rounded-lg bg-cx-selected px-2.5 py-1.5 text-cx-xs font-medium text-cx-fg ring-1 ring-cx-border-strong"
                    : "cx-press inline-flex items-center gap-1 rounded-lg bg-cx-bg-subtle px-2.5 py-1.5 text-cx-xs text-cx-fg-2 ring-1 ring-cx-border-subtle hover:bg-cx-hover hover:text-cx-fg"
                }
              >
                <Icon name="edit" size={12} />
                <span>{t("自定义主机", "Custom host")}</span>
              </button>
            </div>
            {hostMode === "custom" ? (
              <div className="pt-1">
                <TextField
                  label={t("自定义主机名或 IP", "Custom hostname or IP")}
                  value={customHost}
                  onChange={(event) => setCustomHost(event.target.value)}
                  placeholder="192.168.1.10 或 muteki.example.com"
                  description={t("仅替换二维码与配对链接中的主机部分，不修改服务端配置。", "Overrides only the host in this QR code and pairing link.")}
                />
              </div>
            ) : null}
          </div>

          {transportItems.length > 1 ? (
            <div className="flex flex-col gap-1.5">
              <span className="text-cx-xs font-medium text-cx-fg-2">{t("通道协议", "Transport")}</span>
              <div className="flex flex-wrap gap-1.5" role="group" aria-label={t("通道协议", "Transport")}>
                {transportItems.map((item) => {
                  const active = activeTransport?.key === item.key;
                  return (
                    <Button
                      key={item.key}
                      type="button"
                      size="sm"
                      variant={active ? "secondary" : "ghost"}
                      aria-pressed={active}
                      onClick={() => setSelectedTransport(item.key)}
                    >
                      {item.label}
                    </Button>
                  );
                })}
              </div>
            </div>
          ) : null}

          {hostNeedsAttention ? (
            <p role="status" className="text-cx-xs leading-5 text-cx-warning">
              {!effectiveHost || isWildcardHost(effectiveHost)
                ? t("未检测到可用的局域网地址，请输入手机可访问的局域网 IP 或域名。", "No routable LAN IP detected. Enter a LAN IP or hostname reachable from your phone.")
                : t("当前选中了本机回环地址，手机扫码可能无法直连；请切换为局域网 IP 或输入外部地址。", "Loopback addresses cannot be reached directly from a phone. Pick a LAN IP or enter a custom host.")}
            </p>
          ) : null}

          {activeTransport ? (
            <div className="flex flex-col gap-2">
              <div className="rounded-lg bg-cx-bg-subtle px-3 py-2 ring-1 ring-cx-border-subtle">
                <div className="text-[11px] font-medium text-cx-fg-3">
                  {t("当前配对 URI", "Active pairing URI")}
                </div>
                <code className="mt-0.5 block break-all font-cx-mono text-cx-xs text-cx-fg">
                  {activeTransport.uri}
                </code>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  type="button"
                  size="sm"
                  variant="secondary"
                  disabled={!deepLink}
                  onClick={() => void copyValue("deeplink", deepLink)}
                >
                  <Icon name={copiedKey === "deeplink" ? "check" : "link"} size={14} />
                  <span>{copiedKey === "deeplink" ? t("已复制配对链接", "Pairing link copied") : t("复制配对链接", "Copy pairing link")}</span>
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  disabled={!activeTransport.uri}
                  onClick={() => void copyValue("raw", activeTransport.uri)}
                >
                  <Icon name={copiedKey === "raw" ? "check" : "copy"} size={14} />
                  <span>{copiedKey === "raw" ? t("已复制 URI", "URI copied") : t("复制原始 URI", "Copy raw URI")}</span>
                </Button>
              </div>
              {copyError ? <p role="alert" className="text-cx-xs text-cx-danger">{copyError}</p> : null}
            </div>
          ) : null}
        </div>
      </div>
    </div>
  );
}
