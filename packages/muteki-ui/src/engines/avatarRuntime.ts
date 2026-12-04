import { mountAvatar, type AvatarOptions, type MountedAvatar } from "../vendor/open-bot-avatar/dom";
import { validateAvatar, type AvatarMark, type AvatarState, type AvatarStateDefinition } from "../vendor/open-bot-avatar";
import { capsule } from "../vendor/open-bot-avatar/marks";
import { AGENT_BOT_SHAPES, type AgentBotState, type AgentBotVariant } from "../agent/botShapes";

export { mountAvatar, type MountedAvatar };

for (const [variant, definition] of Object.entries(AGENT_BOT_SHAPES)) {
  const result = validateAvatar(definition);
  if (!result.ok) throw new Error(`AgentBot shape "${variant}" violates the avatar contract: ${result.errors.join("; ")}`);
}

const TAU = Math.PI * 2;

const CROSS_MARK: AvatarMark = {
  id: "muteki-cross",
  parts({ unit: u, time: t, still }) {
    const barW = 0.2 * u;
    const barH = 0.84 * u;
    const d = capsule(barW, barH);
    const box = { x: -barW / 2, y: -barH / 2, w: barW, h: barH };
    const p = still ? 0 : (((t % 2.4) + 2.4) % 2.4) / 2.4;
    const shake = still ? 0 : p < 0.28 ? Math.sin(TAU * 4 * (p / 0.28)) * (1 - p / 0.28) * 0.14 : 0;
    const drop = still ? 0 : p < 0.28 ? Math.sin(Math.PI * (p / 0.28)) * 0.04 * u : 0;
    return [
      { shape: "cross-a", d, box, x: 0, y: drop, turn: Math.PI / 4 + shake, scale: 1, round: true },
      { shape: "cross-b", d, box, x: 0, y: drop, turn: -Math.PI / 4 + shake, scale: 1, round: true },
    ];
  },
};

const FAILED_STATE: AvatarStateDefinition = {
  id: "muteki-failed",
  pose: () => ({ sy: 0.96, sx: 1.03, marks: [{ mark: CROSS_MARK, weight: 1 }] }),
};

const ENGINE_STATE: Record<AgentBotState, AvatarState | AvatarStateDefinition> = {
  idle: "idle",
  thinking: "thinking",
  working: "working",
  waiting: "waiting",
  blocked: "blocked",
  done: "done",
  failed: FAILED_STATE,
  offline: "idle",
};

export interface AgentBotRenderInput {
  state: AgentBotState;
  variant: AgentBotVariant;
  color: string;
  live: boolean;
  reducedMotion: boolean;
}

export function agentBotOptions({ state, variant, color, live, reducedMotion }: AgentBotRenderInput): AvatarOptions {
  return {
    definition: AGENT_BOT_SHAPES[variant],
    color,
    state: ENGINE_STATE[state],
    mood: state === "done" ? "happy" : "neutral",
    still: !live || state === "offline",
    reducedMotion,
    followPointer: false,
    label: "",
  };
}
