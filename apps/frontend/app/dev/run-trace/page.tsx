import NotFound from "@/app/not-found";
import { RunTraceLab } from "@/components/runtime-lab/RunTraceLab";

export default function RunTracePage() {
  if (process.env.NODE_ENV === "production") return <NotFound />;
  return <RunTraceLab />;
}
