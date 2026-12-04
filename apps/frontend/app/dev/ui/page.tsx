import NotFound from "@/app/not-found";
import { P0GateLab } from "@/components/dev/P0GateLab";

export default function MutekiUiPreviewPage() {
  if (process.env.NODE_ENV === "production" && process.env.MUTEKI_ENABLE_UI_PREVIEW !== "1") {
    return <NotFound />;
  }
  return <P0GateLab />;
}
