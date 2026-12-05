"use client";

import { useCallback, useEffect, useState, type FormEvent } from "react";
import { ActionSwapLabel, Badge, Button, Icon, Select, Switch, TextField } from "@muteki/ui";
import { SettingsNote, SettingsRow, SettingsSection } from "./primitives";
import { RemotePairingQr } from "./RemotePairingQr";
import { useLang } from "@/lib/i18n";
import { copyToClipboard } from "@/lib/clipboard";
import type { RemoteChannelState, RemoteChannelTransport } from "@/lib/remotePairing";
import { accessSettingsChanged, apiFetch, currentServiceOrigin, isNativeAuth, logout } from "@/lib/serviceAuth";

type AccessConfig = {
  local_only?: boolean; authentication_supported?: boolean; mutation_supported?: boolean;
  auth_required: boolean; source: "settings" | "environment" | "none";
  environment_configured: boolean; has_override: boolean;
  session_ttl_seconds: number; can_disable: boolean; service_id: string;
};

export function AccessSettings() {
  const { lang } = useLang(); const en = lang === "en";
  const t = (zh: string, english: string) => en ? english : zh;
  const [config, setConfig] = useState<AccessConfig | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [action, setAction] = useState<"set" | "inherit">("set");
  const [current, setCurrent] = useState("");
  const [password, setPassword] = useState("");
  const [confirmation, setConfirmation] = useState("");

  const [remoteChannel, setRemoteChannel] = useState<RemoteChannelState | null>(null);
  const [rcEnabled, setRcEnabled] = useState(false);
  const [rcListen, setRcListen] = useState("0.0.0.0:9443");
  const [rcTransport, setRcTransport] = useState<RemoteChannelTransport>("auto");
  const [rcPublicHost, setRcPublicHost] = useState("");
  const [rcBusy, setRcBusy] = useState(false);
  const [rcError, setRcError] = useState("");
  const [rcNotice, setRcNotice] = useState("");
  const [copiedField, setCopiedField] = useState("");

  const applyRemoteChannel = (data: RemoteChannelState) => {
    setRemoteChannel(data);
    setRcEnabled(Boolean(data.config?.enabled));
    setRcListen(data.config?.listen || "0.0.0.0:9443");
    setRcTransport(data.config?.transport || "auto");
    setRcPublicHost(data.config?.public_host || "");
  };

  const loadRemoteChannel = useCallback(async (signal?: AbortSignal) => {
    try {
      setRcError("");
      const response = await apiFetch("/api/settings/remote-channel", {
        signal: signal ? AbortSignal.any([signal, AbortSignal.timeout(15_000)]) : AbortSignal.timeout(15_000),
        cache: "no-store",
      });
      const data = await response.json().catch(() => ({})) as RemoteChannelState & { error?: { message?: string }; detail?: string };
      if (!response.ok) {
        if (response.status === 404) return;
        throw new Error(data.error?.message || data.detail || `无法读取远程通道设置（HTTP ${response.status}）`);
      }
      if (data?.config && data?.status) applyRemoteChannel(data);
    } catch (cause) {
      if (!signal?.aborted) setRcError(cause instanceof Error ? cause.message : "无法读取远程通道设置。");
    }
  }, []);

  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      setError("");
      const response = await apiFetch("/api/settings/access", { signal: signal ? AbortSignal.any([signal, AbortSignal.timeout(15_000)]) : AbortSignal.timeout(15_000), cache: "no-store" });
      if (!response.ok) throw new Error(`无法读取访问设置（HTTP ${response.status}）`);
      const data = await response.json() as AccessConfig;
      if (typeof data.auth_required !== "boolean" || typeof data.environment_configured !== "boolean"
          || !["settings", "environment", "none"].includes(data.source)) throw new Error("访问设置返回了无效响应。");
      setConfig(data);
    } catch (cause) { if (!signal?.aborted) setError(cause instanceof Error ? cause.message : "无法读取访问设置。"); }
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    void load(controller.signal);
    void loadRemoteChannel(controller.signal);
    return () => controller.abort();
  }, [load, loadRemoteChannel]);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!config || busy) return;
    if (config.auth_required && !current) { setError(t("请输入当前密码。", "Enter your current password.")); return; }
    if (action === "set" && (password.length < 8 || password !== confirmation)) {
      setError(t(password.length < 8 ? "新密码至少需要 8 个字符。" : "两次输入的新密码不一致。",
        password.length < 8 ? "Use at least 8 characters." : "The new passwords do not match.")); return;
    }
    setBusy(true); setError("");
    try {
      const response = await apiFetch("/api/settings/access", { method: "PUT", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action, current_password: current, ...(action === "set" ? { new_password: password } : {}) }),
        signal: AbortSignal.timeout(20_000) });
      const data = await response.json();
      if (!response.ok) throw new Error(data.error?.message || data.detail || `保存失败（HTTP ${response.status}）`);
      setCurrent(""); setPassword(""); setConfirmation(""); setConfig(data);
      accessSettingsChanged(data.auth_required === true);
    } catch (cause) { setError(cause instanceof Error ? cause.message : t("保存失败。", "Could not save.")); }
    finally { setBusy(false); }
  };

  const saveRemoteChannel = async (event: FormEvent) => {
    event.preventDefault();
    if (rcBusy) return;
    setRcBusy(true);
    setRcError("");
    setRcNotice("");
    try {
      const response = await apiFetch("/api/settings/remote-channel", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          enabled: rcEnabled,
          listen: rcListen.trim() || "0.0.0.0:9443",
          transport: rcTransport,
          public_host: rcPublicHost.trim() || null,
        }),
        signal: AbortSignal.timeout(20_000),
      });
      const data = await response.json().catch(() => ({})) as RemoteChannelState & { error?: { message?: string }; detail?: string };
      if (!response.ok) {
        throw new Error(data.error?.message || data.detail || `保存失败（HTTP ${response.status}）`);
      }
      if (data?.config && data?.status) applyRemoteChannel(data);
      setRcNotice(t("远程客户端接入配置已保存。", "Remote client channel settings saved."));
    } catch (cause) {
      setRcError(cause instanceof Error ? cause.message : t("保存远程通道设置失败。", "Failed to save remote channel settings."));
    } finally {
      setRcBusy(false);
    }
  };

  const copyValue = async (key: string, value: string) => {
    const ok = await copyToClipboard(value);
    if (!ok) {
      setRcError(t("复制失败，请手动选中复制。", "Copy failed. Select and copy manually."));
      return;
    }
    setCopiedField(key);
    window.setTimeout(() => {
      setCopiedField((curr) => (curr === key ? "" : curr));
    }, 1800);
  };

  const exit = async () => {
    setBusy(true); setError("");
    try { await logout(); }
    catch (cause) { setError(cause instanceof Error ? cause.message : t("退出失败。", "Could not sign out.")); }
    finally { setBusy(false); }
  };
  if (!config) return <SettingsNote tone={error ? "danger" : "neutral"}>{error || t("正在读取访问设置…", "Loading access settings…")}
    {error ? <Button className="ml-3" size="sm" variant="secondary" onClick={() => void load()}>{t("重试", "Retry")}</Button> : null}</SettingsNote>;
  const source = config.source === "settings" ? t("设置页面", "Settings")
    : config.source === "environment" ? t("环境变量", "Environment") : t("未设置", "Not configured");

  const authenticationSupported = config.authentication_supported !== false;
  const mutationSupported = config.mutation_supported !== false;
  const rcStatus = remoteChannel?.status;
  const rcUris = [
    rcStatus?.uris?.quic ? { key: "quic", label: "QUIC", uri: rcStatus.uris.quic } : null,
    rcStatus?.uris?.tls ? { key: "tls", label: "TLS", uri: rcStatus.uris.tls } : null,
    rcStatus?.uris?.wss ? { key: "wss", label: "WSS", uri: rcStatus.uris.wss } : null,
    rcStatus?.uris?.ws ? { key: "ws", label: "WS", uri: rcStatus.uris.ws } : null,
    rcStatus?.uris?.tcp ? { key: "tcp", label: "TCP", uri: rcStatus.uris.tcp } : null,
  ].filter((item): item is { key: string; label: string; uri: string } => Boolean(item));

  return <>
    {!authenticationSupported ? <SettingsNote>{t("当前服务仅在本机使用，不提供密码认证或登录会话。", "This service runs locally and has no password authentication or login sessions.")}</SettingsNote> : null}
    <SettingsSection anchor="access-status" title={t("当前服务", "Connected service")}>
      <SettingsRow title={t("密码访问", "Password access")} description={authenticationSupported ? t("网页端和桌面端共用当前服务的访问密码，各设备分别登录。", "Web and desktop share this service password. Each device signs in separately.") : t("当前本机服务不支持密码认证。", "Password authentication is unavailable in this local service.")}
        control={<Badge tone={config.auth_required ? "success" : "warning"}>{config.auth_required ? t("已启用", "Enabled") : t("未启用", "Disabled")}</Badge>} />
      {authenticationSupported ? <>
      <SettingsRow title={t("配置来源", "Configuration source")} description={t("设置页面配置优先；恢复环境变量后，将使用服务启动时读取的环境变量。", "Settings take precedence. Restoring the environment uses the variables read when this service started.")} control={<span className="text-cx-sm text-cx-fg-2">{source}</span>} />
      <SettingsRow title={t("环境变量密码", "Environment password")} description="MUTEKI_WEB_PASSWORD" control={<span className="text-cx-sm text-cx-fg-2">{config.environment_configured ? t("已配置", "Configured") : t("未配置", "Not configured")}</span>} />
      </> : null}
      <SettingsRow title={t("连接地址", "Service address")} description={<span className="break-all">{currentServiceOrigin()}</span>} />
    </SettingsSection>

    {authenticationSupported && mutationSupported ? <SettingsSection anchor="access-password" title={t("访问密码", "Access password")} description={t("保存立即生效，并退出所有旧登录会话。密码不会保存在客户端。", "Saving takes effect immediately and signs out old sessions. The password is not stored on clients.")}>
      <form onSubmit={submit} noValidate className="flex flex-col gap-4 p-5" aria-busy={busy}>
        {config.has_override ? <div className="flex flex-wrap gap-2" role="group" aria-label={t("密码配置方式", "Password configuration")}>
          <Button size="sm" variant={action === "set" ? "secondary" : "ghost"} aria-pressed={action === "set"} disabled={busy} onClick={() => { setAction("set"); setError(""); }}>{t("设置密码", "Set password")}</Button>
          <Button size="sm" variant={action === "inherit" ? "secondary" : "ghost"} aria-pressed={action === "inherit"} disabled={busy} onClick={() => { setAction("inherit"); setError(""); }}>{t("恢复环境变量", "Restore environment")}</Button>
        </div> : null}
        {config.auth_required ? <TextField label={t("当前密码", "Current password")} type="password" autoComplete="current-password" value={current} onChange={event => setCurrent(event.target.value)} disabled={busy} required /> : null}
        {action === "set" ? <>
          <TextField label={t("新密码", "New password")} type="password" autoComplete="new-password" description={t("至少 8 个字符。", "At least 8 characters.")} minLength={8} value={password} onChange={event => setPassword(event.target.value)} disabled={busy} required />
          <TextField label={t("确认新密码", "Confirm new password")} type="password" autoComplete="new-password" value={confirmation} onChange={event => setConfirmation(event.target.value)} disabled={busy} required />
        </> : <SettingsNote tone={!config.environment_configured ? "danger" : "neutral"}>{config.environment_configured
          ? t("保存后将使用环境变量密码登录。", "After saving, sign in using the environment password.")
          : config.can_disable ? t("环境变量没有密码。保存后将关闭密码访问，仅适用于本机使用。", "No environment password is configured. Saving disables password access for local use.")
            : t("服务对外开放，必须先配置环境变量密码才能恢复。", "Configure an environment password before restoring access on an exposed service.")}</SettingsNote>}
        {error ? <SettingsNote tone="danger">{error}</SettingsNote> : null}
        <div className="flex justify-end"><Button variant="primary" type="submit" loading={busy} disabled={busy || (action === "inherit" && !config.environment_configured && !config.can_disable)}>{t(action === "set" ? "保存密码" : "确认恢复", action === "set" ? "Save password" : "Restore")}</Button></div>
      </form>
    </SettingsSection> : null}

    <SettingsSection
      anchor="access-remote-channel"
      title={t("远程客户端接入 (单一字节流通道)", "Remote Client Access (Single Byte-Stream Channel)")}
      description={t("允许远程 Muteki Desktop 客户端通过 QUIC / TLS / TCP 加密字节流通道接入此执行服务（需先启用访问密码）。", "Allow remote Muteki Desktop clients to connect over encrypted QUIC / TLS / TCP byte-stream channels (requires access password).")}
      actions={remoteChannel ? (
        <Badge tone={rcStatus?.running ? "success" : rcStatus?.error ? "danger" : "neutral"}>
          {rcStatus?.running
            ? t("运行中", "Running")
            : rcStatus?.error
              ? t("异常", "Error")
              : t("未运行", "Stopped")}
        </Badge>
      ) : null}
    >
      <form onSubmit={saveRemoteChannel} className="flex flex-col">
        <SettingsRow
          title={t("启用远程字节流监听", "Enable remote byte-stream listener")}
          description={t("开启后将暴露单一多路复用通道端口，供桌面客户端直连。", "Exposes a multiplexed byte-stream listener for desktop clients.")}
          control={
            <Switch
              ariaLabel={t("启用远程字节流监听", "Enable remote byte-stream listener")}
              checked={rcEnabled}
              onCheckedChange={(checked) => { setRcEnabled(checked); setRcNotice(""); }}
              disabled={rcBusy}
            />
          }
        />
        <div className="grid grid-cols-1 gap-4 border-b border-cx-border-subtle px-5 py-4 sm:grid-cols-2">
          <TextField
            label={t("监听地址", "Listen address")}
            value={rcListen}
            onChange={(event) => setRcListen(event.target.value)}
            placeholder="0.0.0.0:9443"
            description={t("默认 0.0.0.0:9443。", "Defaults to 0.0.0.0:9443.")}
            disabled={rcBusy}
          />
          <div className="flex flex-col gap-1.5">
            <label className="text-cx-xs font-medium text-cx-fg-2">{t("传输协议", "Transport")}</label>
            <Select<RemoteChannelTransport>
              value={rcTransport}
              onChange={(value) => setRcTransport(value)}
              ariaLabel={t("传输协议", "Transport")}
              disabled={rcBusy}
              options={[
                { value: "auto", label: t("自动 (QUIC + TLS)", "Auto (QUIC + TLS)") },
                { value: "quic", label: "QUIC (UDP)" },
                { value: "tls", label: "TLS (TCP)" },
                { value: "tcp", label: t("明文 TCP (仅内网)", "Plain TCP (LAN only)") },
              ]}
            />
            <span className="text-cx-xs text-cx-fg-3">{t("推荐 auto 或 quic。", "Recommended: auto or quic.")}</span>
          </div>
          <div className="sm:col-span-2">
            <TextField
              label={t("公网 / 外部主机名（可选）", "Public host (optional)")}
              value={rcPublicHost}
              onChange={(event) => setRcPublicHost(event.target.value)}
              placeholder="muteki.example.com"
              description={t("用于生成可直接复制的连接 URI。", "Used to format shareable client connection URIs.")}
              disabled={rcBusy}
            />
          </div>
        </div>

        {rcStatus ? (
          <SettingsRow
            title={t("通道运行状态", "Channel status")}
            description={
              <div className="flex flex-wrap items-center gap-3">
                <span>{t("活跃远程客户端", "Active clients")}: <strong className="font-medium text-cx-fg tabular-nums">{rcStatus.active_clients}</strong></span>
                {rcStatus.transports.length > 0 ? <span>{t("协议", "Transports")}: {rcStatus.transports.join(" / ").toUpperCase()}</span> : null}
                {rcStatus.listen ? <span className="font-cx-mono">{rcStatus.listen}</span> : null}
              </div>
            }
            control={
              <Button type="button" size="sm" variant="ghost" disabled={rcBusy} onClick={() => void loadRemoteChannel()}>
                {t("刷新状态", "Refresh")}
              </Button>
            }
          />
        ) : null}

        {rcStatus?.cert_sha256 ? (
          <SettingsRow
            title={t("证书指纹 (SHA-256 Pin)", "Certificate SHA-256 Pin")}
            description={<span className="break-all font-cx-mono text-cx-xs">{rcStatus.cert_sha256}</span>}
            control={
              <Button type="button" size="sm" variant="secondary" onClick={() => void copyValue("pin", rcStatus.cert_sha256 || "")}>
                <Icon name={copiedField === "pin" ? "check" : "copy"} size={14} />
                <span>{copiedField === "pin" ? t("已复制", "Copied") : t("复制指纹", "Copy pin")}</span>
              </Button>
            }
          />
        ) : null}

        {rcStatus?.running && rcUris.length > 0 ? (
          <RemotePairingQr
            status={rcStatus}
            publicHost={remoteChannel?.config?.public_host}
            onRefresh={() => void loadRemoteChannel()}
            refreshing={rcBusy}
          />
        ) : null}

        {rcUris.length > 0 ? (
          <div className="flex flex-col gap-2 border-b border-cx-border-subtle px-4 py-4 sm:px-5">
            <div className="text-cx-xs font-medium text-cx-fg-2">{t("客户端连接 URI", "Client connection URIs")}</div>
            <div className="flex flex-col gap-2">
              {rcUris.map((item) => (
                <div key={item.key} className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-cx-border-subtle px-3 py-2 sm:flex-nowrap">
                  <div className="flex min-w-0 flex-1 items-center gap-2">
                    <Badge tone="neutral">{item.label}</Badge>
                    <code className="min-w-0 flex-1 truncate font-cx-mono text-cx-xs text-cx-fg">{item.uri}</code>
                  </div>
                  <Button type="button" size="sm" variant="ghost" className="shrink-0" onClick={() => void copyValue(`uri-${item.key}`, item.uri)}>
                    <Icon name={copiedField === `uri-${item.key}` ? "check" : "copy"} size={14} />
                    <ActionSwapLabel
                      active={copiedField === `uri-${item.key}`}
                      idle={t("复制", "Copy")}
                      activeLabel={t("已复制", "Copied")}
                    />
                  </Button>
                </div>
              ))}
            </div>
          </div>
        ) : null}

        <div className="flex flex-col gap-3 px-5 py-4">
          {rcStatus?.error ? <SettingsNote tone="danger">{rcStatus.error}</SettingsNote> : null}
          {rcError ? <SettingsNote tone="danger">{rcError}</SettingsNote> : null}
          {rcNotice ? <SettingsNote>{rcNotice}</SettingsNote> : null}
          <div className="flex justify-end">
            <Button variant="primary" type="submit" loading={rcBusy} disabled={rcBusy}>
              {t("保存远程通道设置", "Save remote channel")}
            </Button>
          </div>
        </div>
      </form>
    </SettingsSection>

    {authenticationSupported ? (() => {
      const ttlHours = Math.round(config.session_ttl_seconds / 3600 * 10) / 10;
      const enHourUnit = new Intl.PluralRules("en-US").select(ttlHours) === "one" ? "hour" : "hours";
      return <SettingsSection anchor="access-session" title={t("当前登录", "Current session")}>
        <SettingsRow title={t("登录有效期", "Session duration")} description={t(`每次登录最多保持 ${ttlHours} 小时。修改密码会提前退出。`, `Each sign-in lasts up to ${ttlHours} ${enHourUnit}. Password changes sign you out sooner.`)} />
        <SettingsRow title={t("记住登录", "Remember sign-in")} description={isNativeAuth() ? t("桌面端使用系统安全存储保存会话；下次登录可选择仅本次使用。", "Desktop sessions use system secure storage. You can choose a temporary session when signing in.") : t("网页端会话由浏览器管理；下次登录可选择仅本次浏览器会话使用。", "Web sessions are managed by the browser. You can choose a temporary browser session when signing in.")} />
        {config.auth_required ? <SettingsRow title={t("退出当前登录", "Sign out")} description={t("退出这台设备的登录。服务中的对话和设置会保留。", "Sign out on this device. Chats and settings remain on the service.")} control={<Button variant="secondary" size="sm" disabled={busy} onClick={() => void exit()}>{t("退出登录", "Sign out")}</Button>} /> : null}
      </SettingsSection>;
    })() : null}
  </>;
}
