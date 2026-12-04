"use client";

import { useState } from "react";
import { Icon, Switch } from "@muteki/ui";
import { AGENT_BOT_STATES, AgentBot, AgentBotMark, type AgentBotVariant } from "@muteki/ui/agent";
import { EngineLogo } from "@/components/EngineLogo";
import { RosterAvatar } from "@/components/worker-roster/RosterAvatar";
import { workerColor, workerEngine } from "@/lib/workers";

const ENGINES = ["claude", "codex", "kimi", "cursor", "opencode", "agy", "droid", "grok", "pi"];
const SIZES = [12, 14, 16, 18, 22, 24, 32, 48, 96];
const VARIANTS: AgentBotVariant[] = ["worker", "coordinator"];

function Section({ title, hint, children }: { title: string; hint?: string; children: React.ReactNode }) {
  return (
    <section className="rounded-xl border border-cx-border bg-cx-elevated p-4" data-testid={`bot-lab-${title}`}>
      <h2 className="text-cx-sm font-semibold text-cx-fg">{title}</h2>
      {hint ? <p className="mt-1 text-cx-xs text-cx-fg-3">{hint}</p> : null}
      <div className="mt-3">{children}</div>
    </section>
  );
}

export function AgentBotLab() {
  const [live, setLive] = useState(true);
  const [engine, setEngine] = useState("claude");
  const color = workerColor(engine, engine);

  return (
    <main className="mx-auto flex max-w-6xl flex-col gap-4 p-6 text-cx-fg">
      <header className="flex flex-wrap items-center gap-4">
        <h1 className="text-cx-lg font-semibold">AgentBot 实验室</h1>
        <label className="flex items-center gap-2 text-cx-xs text-cx-fg-2">
          <Switch size="sm" checked={live} onCheckedChange={() => setLive((v) => !v)} ariaLabel="动画" />
          动画（live）
        </label>
        <div className="flex flex-wrap items-center gap-1" role="group" aria-label="引擎配色">
          {ENGINES.map((key) => (
            <button
              key={key}
              type="button"
              aria-pressed={engine === key}
              onClick={() => setEngine(key)}
              className={`flex items-center gap-1 rounded-md border px-2 py-1 text-cx-2xs ${engine === key ? "border-cx-accent bg-cx-accent-soft" : "border-cx-border"}`}
            >
              <EngineLogo engine={key} size={12} />
              {workerEngine(key, key)}
            </button>
          ))}
        </div>
      </header>

      <Section title="状态" hint="每个 LaneStatusKind 映射后的 bot 状态，64px。offline 永远静帧。">
        {VARIANTS.map((variant) => (
          <div key={variant} className="mb-3 flex flex-wrap gap-4">
            {AGENT_BOT_STATES.map((state) => (
              <figure key={state} className="flex w-20 flex-col items-center gap-1">
                <AgentBot color={color} state={state} variant={variant} size={64} live={live} label={`${variant} ${state}`} />
                <figcaption className="font-cx-mono text-cx-2xs text-cx-fg-3">{state}</figcaption>
              </figure>
            ))}
          </div>
        ))}
      </Section>

      <Section title="尺寸" hint="同一状态在列表常用尺寸下的可读性；第二行是同步静态轮廓（引擎加载前的占位）。">
        <div className="flex flex-wrap items-end gap-4">
          {SIZES.map((size) => (
            <figure key={size} className="flex flex-col items-center gap-1">
              <AgentBot color={color} state="working" size={size} live={live} />
              <AgentBotMark color={color} size={size} />
              <figcaption className="font-cx-mono text-cx-2xs text-cx-fg-3">{size}</figcaption>
            </figure>
          ))}
        </div>
      </Section>

      <Section title="图标位对比" hint={'现有 Icon name="bot"（currentColor 描边）与 bot 静态轮廓在 12/14px 图标位上的对比。'}>
        <div className="flex flex-wrap items-center gap-6 text-cx-fg-3">
          {([12, 14] as const).map((size) => (
            <div key={size} className="flex items-center gap-3">
              <span className="font-cx-mono text-cx-2xs">{size}px</span>
              <Icon name="bot" size={size} />
              <AgentBotMark color="currentColor" size={size} />
              <AgentBotMark color={color} size={size} />
              <span className="text-cx-xs text-cx-fg-2">委派中</span>
            </div>
          ))}
        </div>
      </Section>

      <Section title="全引擎配色" hint="workerColor() 在当前主题下的取色，22px，与 WorkerLanes 行首一致。">
        <div className="flex flex-wrap gap-3">
          {ENGINES.map((key) => (
            <span key={key} className="flex items-center gap-1.5 rounded-md border border-cx-border px-2 py-1 text-cx-2xs">
              <AgentBot color={workerColor(key, key)} state="thinking" size={22} live={live} />
              {workerEngine(key, key)}
            </span>
          ))}
        </div>
      </Section>

      <Section title="RosterAvatar 现状" hint="调度模板的引擎组合马赛克（未改动），用于评估是否替换。">
        <div className="flex flex-wrap items-center gap-4">
          {[["pi"], ["claude", "codex"], ["claude", "codex", "kimi"], ["claude", "codex", "kimi", "cursor", "grok"]].map((engines) => (
            <span key={engines.join()} className="flex items-center gap-2">
              <RosterAvatar engines={engines} size={20} />
              <RosterAvatar engines={engines} size={32} />
              <RosterAvatar engines={engines} size={40} />
            </span>
          ))}
        </div>
      </Section>
    </main>
  );
}
