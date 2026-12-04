"use client";

import { useEffect, useRef, useState, type CSSProperties } from "react";
import { loadAvatarEngine } from "../engines/avatar";
import type { MountedAvatar } from "../engines/avatarRuntime";
import { cn } from "../utils/cn";
import { useReducedMotion } from "../utils/reducedMotion";
import { AGENT_BOT_EYE, AGENT_BOT_SHAPES, type AgentBotState, type AgentBotVariant } from "./botShapes";

export interface AgentBotProps {
  color: string;
  state?: AgentBotState;
  variant?: AgentBotVariant;
  size?: number;
  live?: boolean;
  label?: string;
  className?: string;
  style?: CSSProperties;
}

export function AgentBotMark({ color, variant = "worker", size = 16, label, className, style }: Omit<AgentBotProps, "state" | "live">) {
  const { body, eyes } = AGENT_BOT_SHAPES[variant];
  const w = AGENT_BOT_EYE.w * eyes.scale;
  const h = AGENT_BOT_EYE.h * eyes.scale;
  return (
    <svg
      viewBox="0 0 100 100"
      width={size}
      height={size}
      role={label ? "img" : undefined}
      aria-label={label || undefined}
      aria-hidden={label ? undefined : true}
      className={cn("shrink-0", className)}
      style={style}
    >
      <path d={body.path} fill={color} fillRule="nonzero" />
      {[eyes.x - eyes.spacing / 2, eyes.x + eyes.spacing / 2].map((cx) => (
        <rect key={cx} x={cx - w / 2} y={eyes.y - h / 2} width={w} height={h} rx={w / 2} fill="var(--avatar-ink, #0e1116)" />
      ))}
    </svg>
  );
}

export function AgentBot({ color, state = "idle", variant = "worker", size = 22, live = false, label, className, style }: AgentBotProps) {
  const hostRef = useRef<HTMLSpanElement>(null);
  const avatarRef = useRef<MountedAvatar | null>(null);
  const runtimeRef = useRef<Awaited<ReturnType<typeof loadAvatarEngine>> | null>(null);
  const [ready, setReady] = useState(false);
  const reducedMotion = useReducedMotion();
  const input = { state, variant, color, live, reducedMotion };
  const inputRef = useRef(input);
  inputRef.current = input;

  useEffect(() => {
    let cancelled = false;
    loadAvatarEngine().then(
      (runtime) => {
        if (cancelled || !hostRef.current) return;
        runtimeRef.current = runtime;
        avatarRef.current = runtime.mountAvatar(hostRef.current, runtime.agentBotOptions(inputRef.current));
        setReady(true);
      },
      (error: unknown) => {
        console.error("AgentBot: avatar engine failed to load; showing the flat silhouette", error);
      },
    );
    return () => {
      cancelled = true;
      avatarRef.current?.destroy();
      avatarRef.current = null;
    };
  }, []);

  useEffect(() => {
    const runtime = runtimeRef.current;
    if (!runtime || !avatarRef.current) return;
    avatarRef.current.update(runtime.agentBotOptions({ state, variant, color, live, reducedMotion }));
  }, [ready, state, variant, color, live, reducedMotion]);

  return (
    <span
      role={label ? "img" : undefined}
      aria-label={label || undefined}
      aria-hidden={label ? undefined : true}
      data-slot="agent-bot"
      data-state={state}
      data-ready={ready ? "" : undefined}
      className={cn("relative inline-block shrink-0", state === "offline" && "opacity-60", className)}
      style={{ width: size, height: size, ...style }}
    >
      {ready ? null : <AgentBotMark color={color} variant={variant} size={size} className="absolute inset-0" />}
      <span ref={hostRef} className="absolute inset-0 block" />
    </span>
  );
}
