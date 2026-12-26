/// <reference types="vitest/config" />
import { defineConfig, type ConfigEnv, type PluginOption, type UserConfig } from "vite";
import react from "@vitejs/plugin-react";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import process from "node:process";

const host = process.env.TAURI_DEV_HOST;

// Each Tauri window loads its own page; there is no "main" window (tray app).
const pages = ["overlay", "strip", "pin", "notice", "settings", "onboarding"];
const root = fileURLToPath(new URL(".", import.meta.url));

// Only an explicit staging directory enables debug IDs. Vite never uploads anything, even on a developer's machine
// with an unrelated SENTRY_AUTH_TOKEN. Tauri embeds dist, so keep the maps outside the output bundle.
async function sentryArtifacts(command: ConfigEnv["command"]): Promise<PluginOption[]> {
  const dir = process.env.WELLSNAP_SENTRY_MAPS;
  if (command !== "build" || !dir) return [];
  const { sentryVitePlugin } = await import("@sentry/vite-plugin");
  return [
    ...sentryVitePlugin({
      authToken: "",
      telemetry: false,
      release: { name: "", inject: false, create: false, finalize: false, setCommits: false },
      sourcemaps: { disable: "disable-upload" },
    }),
    {
      name: "wellsnap-sentry-maps",
      enforce: "post",
      generateBundle: {
        order: "post",
        handler(output, bundle) {
          const path = relative(output.dir ?? join(root, "dist"), dir);
          if (!isAbsolute(path) && path !== ".." && !path.startsWith(".." + sep)) {
            throw new Error("WELLSNAP_SENTRY_MAPS must be outside the frontend output directory");
          }
          for (const chunk of Object.values(bundle)) {
            if (chunk.type !== "chunk") continue;
            const mapName = `${chunk.fileName}.map`;
            const map = bundle[mapName];
            if (!map || map.type !== "asset") throw new Error(`Missing ${mapName}`);
            const name = join(dir, chunk.fileName);
            mkdirSync(dirname(name), { recursive: true });
            writeFileSync(name, chunk.code);
            writeFileSync(`${name}.map`, map.source);
            delete bundle[mapName];
          }
        },
      },
    },
  ];
}

export default defineConfig(async ({ command }): Promise<UserConfig> => {
  const sentry = await sentryArtifacts(command);
  return {
    plugins: [react(), ...sentry],
    clearScreen: false,
    server: {
      port: 1420,
      strictPort: true,
      // IPv4 explicitly: Node resolves "localhost" to ::1 and the Tauri CLI then never sees the server.
      host: host || "127.0.0.1",
      hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
      watch: { ignored: ["**/src-tauri/**"] },
    },
    build: {
      // WebView2 (Chromium) on Windows, WKWebView of macOS 14+ (Safari 17).
      target: ["es2022", "chrome120", "safari17"],
      sourcemap: sentry.length > 0 ? "hidden" : false,
      rollupOptions: {
        input: Object.fromEntries(pages.map((p) => [p, `${root}${p}.html`])),
      },
    },
    test: {
      environment: "node",
      include: ["src/**/*.test.ts"],
    },
  };
});
