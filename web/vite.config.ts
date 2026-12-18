import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The Rust binary embeds the static web assets (see src/web.rs), so the build
// must emit one script and one stylesheet with stable names.
export default defineConfig({
  plugins: [react()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    cssCodeSplit: false,
    modulePreload: false,
    assetsInlineLimit: 0,
    rollupOptions: {
      output: {
        entryFileNames: "cal.js",
        assetFileNames: (asset) => (asset.names?.[0]?.endsWith(".css") ? "cal.css" : "[name][extname]"),
        codeSplitting: false,
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      "/v1": { target: "http://127.0.0.1:18082", changeOrigin: false },
      "/auth": { target: "http://127.0.0.1:18082", changeOrigin: false },
      "/healthz": "http://127.0.0.1:18082",
    },
  },
});
