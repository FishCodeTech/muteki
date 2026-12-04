import NotFound from "@/app/not-found";
import { AgentBotLab } from "@/components/dev/AgentBotLab";

export default function AgentBotLabPage() {
  if (process.env.NODE_ENV === "production" && process.env.MUTEKI_ENABLE_UI_PREVIEW !== "1") {
    return <NotFound />;
  }
  return <AgentBotLab />;
}
