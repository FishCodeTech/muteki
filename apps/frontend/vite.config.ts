import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);
const { uiBuildId } = require("./build-info.cjs");
const BRAND_VERSION = "daylight-1";

export default defineConfig(({ mode }) => {
  const uiBuild = uiBuildId();
  const apiUpstream = process.env.MUTEKI_API_UPSTREAM || "http://127.0.0.1:8100";
  const outDir = process.env.MUTEKI_FRONTEND_OUT_DIR || "dist";
  const isDev = mode === "development";

  return {
    plugins: [
      react(),
      {
        name: "muteki-html-tokens",
        transformIndexHtml(html) {
          return html
            .replaceAll("%MUTEKI_UI_BUILD%", uiBuild)
            .replaceAll("%BRAND_VERSION%", BRAND_VERSION);
        },
      },
      {
        name: "muteki-dev-workbench-routes",
        configureServer(server) {
          server.middlewares.use((req, res, next) => {
            const rawUrl = req.url || "/";
            const [pathname, search = ""] = rawUrl.split("?", 2);
            const suffix = search ? `?${search}` : "";
            if (pathname === "/task") {
              res.writeHead(308, { Location: `/ctf${suffix}` });
              res.end();
              return;
            }
            if (pathname === "/task/workers") {
              res.writeHead(308, { Location: `/ctf/workers${suffix}` });
              res.end();
              return;
            }
            if (pathname === "/solve") {
              res.writeHead(308, { Location: `/ctf${suffix}` });
              res.end();
              return;
            }
            next();
          });
        },
      },
    ],
    resolve: {
      alias: {
        "@": __dirname,
      },
      preserveSymlinks: true,
      dedupe: ["react", "react-dom"],
    },
    optimizeDeps: {
      exclude: ["@muteki/ui"],
      include: [
        "react-markdown",
        "remark-gfm",
        "remark-math",
        "style-to-js",
        "debug",
        "ms",
        "extend",
        "use-sync-external-store",
        "katex",
        "motion/react",
      ],
    },
    define: {
      "process.env.NEXT_PUBLIC_MUTEKI_UI_BUILD": JSON.stringify(uiBuild),
      "process.env.NEXT_PUBLIC_MUTEKI_API": JSON.stringify(process.env.NEXT_PUBLIC_MUTEKI_API || ""),
      "process.env.MUTEKI_ENABLE_UI_PREVIEW": JSON.stringify(process.env.MUTEKI_ENABLE_UI_PREVIEW || ""),
      "process.env.NODE_ENV": JSON.stringify(isDev ? "development" : "production"),
    },
    server: {
      fs: {
        allow: [path.resolve(__dirname, "../..")],
      },
      proxy: {
        "/api": {
          target: apiUpstream,
          changeOrigin: false,
          ws: true,
          configure(proxy) {
            proxy.on("proxyRes", (proxyRes, req) => {
              if ((req.url || "").split("?", 1)[0] === "/api/health") {
                proxyRes.headers["x-muteki-workbench"] = "1";
              }
            });
          },
        },
        "/brand": {
          target: apiUpstream,
          changeOrigin: false,
        },
      },
    },
    build: {
      outDir,
      emptyOutDir: true,
      sourcemap: false,
      assetsDir: "assets",
    },
  };
});
