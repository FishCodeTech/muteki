"use client";

import { useEffect } from "react";
import NotFound from "@/app/not-found";
import { useDesktopChrome } from "@/components/DesktopConnection";
import {
  SETTINGS_PAGES,
  settingsPageFromPath,
  settingsRedirect,
} from "@/components/settings/catalog";
import { useParams, useRouter, useSearchParams } from "@/lib/navigation";

export default function SettingsPageRoute() {
  const params = useParams<{ page?: string }>();
  const router = useRouter();
  const searchParams = useSearchParams();
  const desktop = useDesktopChrome();
  const page = String(params?.page || "");
  const pathname = `/settings/${page}`;
  const target = settingsRedirect(pathname, searchParams);

  useEffect(() => {
    if (target) router.replace(target);
  }, [router, target]);

  if (target) return null;
  const id = settingsPageFromPath(pathname);
  const platform = desktop?.native ? "desktop" : "web";
  if (!id || !SETTINGS_PAGES[id].platforms.includes(platform)) {
    return <NotFound />;
  }
  return null;
}
