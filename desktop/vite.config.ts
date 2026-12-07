import { defineConfig } from "vite";
import { resolve } from "path";

export default defineConfig({
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // Browser preview of the UI (dev only): forwards the /dev bridge to the app's local server.
    proxy: { "/pl": { target: `http://127.0.0.1:${process.env.PHONELOOP_PORT ?? 47800}`, rewrite: (p) => p.replace(/^\/pl/, "") } },
  },
  build: {
    target: "safari16",
    rollupOptions: {
      input: {
        panel: resolve(__dirname, "index.html"),
        mirror: resolve(__dirname, "mirror.html"),
        bug: resolve(__dirname, "bug.html"),
        app: resolve(__dirname, "app.html"),
      },
    },
  },
});
