"use client";

import type { ReactNode } from "react";
import { copyToClipboard } from "@/lib/clipboard";
import { useDesktopChrome } from "@/components/DesktopConnection";
import { IconButton, Menu, MenuItem, MenuSeparator, toast } from "@muteki/ui";

export function ThreadHeaderMenu({ rootPath, paneLayout }: { rootPath: string; paneLayout?: ReactNode }) {
  const chrome = useDesktopChrome();
  const native = Boolean(chrome?.native);
  if (!paneLayout && !rootPath && !native) return null;
  const connected = Boolean(chrome?.connected);
  return (
    <Menu
      placement="bottom-end"
      ariaLabel="更多操作"
      className="min-w-[240px]"
      trigger={<IconButton size="md" icon="more" label="更多" data-testid="thread-header-more" />}
    >
      {paneLayout}
      {rootPath ? (
        <MenuItem
          icon="copy"
          onSelect={() => {
            void copyToClipboard(rootPath).then((ok) => {
              toast({ title: ok ? "已复制工作目录路径" : "复制失败，请手动复制", tone: ok ? "success" : "danger", duration: 1800 });
            });
          }}
        >
          复制工作目录路径
        </MenuItem>
      ) : null}
      {native && chrome ? (
        <>
          {paneLayout || rootPath ? <MenuSeparator /> : null}
          <MenuItem
            icon="terminal"
            onSelect={chrome.configure}
            hint={(
              <span className={connected ? "inline-flex items-center gap-1 text-cx-success" : "inline-flex items-center gap-1 text-cx-danger"}>
                <span className="size-1.5 rounded-full bg-current" aria-hidden="true" />
                {connected ? "正常" : "已断开"}
              </span>
            )}
          >
            {chrome.connectionMode === "external" ? "连接：远程" : "连接：本机"}
          </MenuItem>
        </>
      ) : null}
    </Menu>
  );
}
