import { Suspense } from "react";
import { WebWorkerOrchestration } from "@/components/WebWorkerOrchestration";

export default function CtfWorkerSettingsPage() {
  return (
    <section className="single-task-workers" aria-label="CTF Worker 设置">
      <div className="single-task-workers-body">
        <Suspense fallback={null}>
          <WebWorkerOrchestration defaultReturnTo="/ctf" />
        </Suspense>
      </div>
    </section>
  );
}
