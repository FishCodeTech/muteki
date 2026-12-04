import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./globals.css";
import "@/styles/transitions/_root.css";
import "@/styles/transitions/index.css";
import "@/styles/transitions/surfaces.css";
import "@/styles/transitions/accessibility.css";
import { AppRouter } from "@/app/AppRouter";
import { Providers } from "@/app/providers";
import { DesktopConnection } from "@/components/DesktopConnection";
import { DesktopQuitDialog } from "@/components/DesktopQuitDialog";
import SchemeBoot from "@/components/SchemeBoot";
import { WorkspaceAppShell } from "@/components/WorkspaceAppShell";
import { NavigationProvider } from "@/lib/navigation";

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("Missing #root mount element");
}

createRoot(rootElement).render(
  <StrictMode>
    <NavigationProvider>
      <SchemeBoot />
      <Providers>
        <DesktopConnection>
          <WorkspaceAppShell>
            <AppRouter />
          </WorkspaceAppShell>
        </DesktopConnection>
        <DesktopQuitDialog />
      </Providers>
    </NavigationProvider>
  </StrictMode>,
);
