"use client";

import { MessageTime } from "./MessageActions";

export function MessageCompletionTime({ completedAt }: { completedAt: string }) {
  return <MessageTime value={completedAt} />;
}
