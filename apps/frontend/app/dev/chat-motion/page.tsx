import NotFound from "@/app/not-found";
import { ChatMotionLab } from "@/components/conversation/dev/ChatMotionLab";

export default function ChatMotionPage() {
  if (process.env.NODE_ENV === "production") return <NotFound />;
  return <ChatMotionLab />;
}
