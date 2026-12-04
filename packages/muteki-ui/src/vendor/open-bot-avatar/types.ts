import type { AvatarStateDefinition } from './motion';

export interface AvatarEyes {
  x: number;
  y: number;
  spacing: number;
  scale: number;
}

export interface AvatarDefinition {
  version: 1;
  id: string;
  name: string;
  body: { path: string };
  eyes: AvatarEyes;
}

export type AvatarState = 'idle' | 'thinking' | 'working' | 'waiting' | 'blocked' | 'done';

export type AvatarMood = 'neutral' | 'happy';

export type AvatarMotion = 'idle' | 'thinking' | 'happy';

export interface AvatarMotionBlend {
  from:
    | AvatarMotion
    | {
        state?: AvatarState | AvatarStateDefinition;
        mood?: AvatarMood;
        motion?: AvatarMotion;
        age?: number;
        blend?: AvatarMotionBlend;
      };
  t: number;
}

export interface RenderOptions {
  color?: string;
  eyeColor?: string;
  size?: number;
  depth?: number;
  view?: { yaw: number; pitch: number };
  time?: number;
  gaze?: { x: number; y: number; weight?: number };
  state?: AvatarState | AvatarStateDefinition;
  mood?: AvatarMood;
  motion?: AvatarMotion;
  stateAge?: number;
  motionBlend?: AvatarMotionBlend;
  reducedMotion?: boolean;
}

export type ValidationResult =
  | { ok: true; value: AvatarDefinition }
  | { ok: false; errors: string[] };
