"use client";

export async function loadAvatarEngine() {
  return import("./avatarRuntime");
}

export type AvatarEngine = Awaited<ReturnType<typeof loadAvatarEngine>>;
