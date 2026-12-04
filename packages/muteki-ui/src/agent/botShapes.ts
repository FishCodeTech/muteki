import type { AvatarDefinition } from "../vendor/open-bot-avatar";

export type AgentBotState = "idle" | "thinking" | "working" | "waiting" | "blocked" | "done" | "failed" | "offline";

export type AgentBotVariant = "worker" | "coordinator";

export const AGENT_BOT_STATES: readonly AgentBotState[] = ["idle", "thinking", "working", "waiting", "blocked", "done", "failed", "offline"];

export const AGENT_BOT_SHAPES: Record<AgentBotVariant, AvatarDefinition> = {
  worker: {
    version: 1,
    id: "muteki-worker",
    name: "Muteki Bot",
    body: {
      path: "M36 9H64A5 5 0 0 1 69 14V18A5 5 0 0 1 64 23H59V27H70A8 8 0 0 1 78 35V60A8 8 0 0 1 70 68H30A8 8 0 0 1 22 60V35A8 8 0 0 1 30 27H41V23H36A5 5 0 0 1 31 18V14A5 5 0 0 1 36 9ZM42 13.5A2.5 2.5 0 0 0 42 18.5H58A2.5 2.5 0 0 0 58 13.5Z M11 39C14.5 39 17 41.5 17.5 45L18.5 53C19 56.5 16.5 59 13.5 59C10.5 59 8.5 56.5 8 53L7.5 45C7.2 41.5 8.5 39 11 39ZM89 39C91.5 39 92.8 41.5 92.5 45L92 53C91.5 56.5 89.5 59 86.5 59C83.5 59 81 56.5 81.5 53L82.5 45C83 41.5 85.5 39 89 39ZM30 74H70A5 5 0 0 1 75 79V88A3 3 0 0 1 72 91H69A3 3 0 0 1 66 88V84H61V88A3 3 0 0 1 58 91H55A3 3 0 0 1 52 88V84H48V88A3 3 0 0 1 45 91H42A3 3 0 0 1 39 88V84H34V88A3 3 0 0 1 31 91H28A3 3 0 0 1 25 88V79A5 5 0 0 1 30 74Z",
    },
    eyes: { x: 50, y: 48, spacing: 17, scale: 1.05 },
  },
  coordinator: {
    version: 1,
    id: "muteki-coordinator",
    name: "Muteki Coordinator",
    body: {
      path: "M50 8C51.3 8 52.3 9.4 53.3 12.1L57.6 12.6C60.1 12.9 60.8 15.2 58.9 16.8L55.9 19.4L56.9 23.1C57.4 25 55.6 26.2 53.7 25.1L50 23.1L46.3 25.1C44.4 26.2 42.6 25 43.1 23.1L44.1 19.4L41.1 16.8C39.2 15.2 39.9 12.9 42.4 12.6L46.7 12.1C47.7 9.4 48.7 8 50 8ZM37 28H63A4 4 0 0 1 67 32V33A4 4 0 0 1 63 37H59V40H70A8 8 0 0 1 78 48V64A8 8 0 0 1 70 72H30A8 8 0 0 1 22 64V48A8 8 0 0 1 30 40H41V37H37A4 4 0 0 1 33 33V32A4 4 0 0 1 37 28ZM43 30.8A1.8 1.8 0 0 0 43 34.4H57A1.8 1.8 0 0 0 57 30.8ZM11 46C14.5 46 17 48.5 17.5 52L18.5 59C19 62.5 16.5 65 13.5 65C10.5 65 8.5 62.5 8 59L7.5 52C7.2 48.5 8.5 46 11 46ZM89 46C91.5 46 92.8 48.5 92.5 52L92 59C91.5 62.5 89.5 65 86.5 65C83.5 65 81 62.5 81.5 59L82.5 52C83 48.5 85.5 46 89 46ZM30 77H70A5 5 0 0 1 75 82V88A3 3 0 0 1 72 91H69A3 3 0 0 1 66 88V85H61V88A3 3 0 0 1 58 91H55A3 3 0 0 1 52 88V85H48V88A3 3 0 0 1 45 91H42A3 3 0 0 1 39 88V85H34V88A3 3 0 0 1 31 91H28A3 3 0 0 1 25 88V82A5 5 0 0 1 30 77Z",
    },
    eyes: { x: 50, y: 56, spacing: 17, scale: 1.02 },
  },
};

export const AGENT_BOT_EYE = { w: 4, h: 11 } as const;
