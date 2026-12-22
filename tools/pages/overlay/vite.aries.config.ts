import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import { frameConfig } from "./vite.frame.ts";

// Aries internal pages: one build, one shared module graph. Based on
// the upstream UI's vite.config.ts (MPL-2.0), modified.
const pages = ["settings", "notes", "tasks", "assist", "onboarding", "history", "bookmarks", "library", "time", "extensions"] as const;

const shim = (name: string) => fileURLToPath(new URL(`./src/aries/shim/${name}.ts`, import.meta.url));

// The page list is not the upstream UI's; its "browser" check only decides whether a
// build adds to an earlier one, which this one never does.
const base = frameConfig(pages as never);

// the upstream UI's bundle report checks sizes recorded for its own windows
// (bundle-budgets.json). The Aries pages are different entries with no
// recorded size, so that check is left out of this build.
const plugins = (base.plugins ?? []).filter(
  (plugin) =>
    !(plugin && typeof plugin === "object" && "name" in plugin && String(plugin.name).endsWith("-bootstrap-boundaries")),
);

export default defineConfig({
  ...base,
  plugins,
  // Pages are served from a loopback path prefix (see internal_pages.rs), so
  // every asset URL is relative.
  base: "./",
  resolve: {
    ...base.resolve,
    alias: {
      ...(base.resolve?.alias as Record<string, string>),
      // Tauri's JS API is replaced by calls into Aries (aries-bridge.js).
      "@tauri-apps/api/core": shim("core"),
      "@tauri-apps/api/event": shim("event"),
      "@tauri-apps/api/window": shim("window"),
      "@tauri-apps/api/webview": shim("types"),
      "@tauri-apps/api/dpi": shim("types"),
      "@tauri-apps/api/image": shim("types"),
    },
  },
  publicDir: "public",
  build: {
    ...base.build,
    outDir: "dist",
    emptyOutDir: true,
  },
});
