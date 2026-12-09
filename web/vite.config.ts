import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";
import { resolve } from "node:path";

const target = "https://127.0.0.1:8843";

export default defineConfig({
  plugins: [
    react(),
    {
      // dev only: "/" is the phone page, "/desk" the desk page (the server does the same for dist)
      name: "wedgeless-pages",
      configureServer(server) {
        server.middlewares.use((req, _res, next) => {
          const path = (req.url ?? "").split("?")[0];
          const rest = (req.url ?? "").slice(path.length);
          if (path === "/") req.url = "/phone.html" + rest;
          else if (path === "/desk" || path === "/desk/") req.url = "/desk.html" + rest;
          next();
        });
      },
    },
  ],
  build: {
    outDir: "dist",
    rollupOptions: {
      input: { phone: resolve(import.meta.dirname, "phone.html"), desk: resolve(import.meta.dirname, "desk.html") },
    },
  },
  server: {
    proxy: {
      "/ws": { target, ws: true, secure: false },
      "/audio": { target, ws: true, secure: false },
    },
  },
  test: { environment: "node", include: ["src/**/*.test.ts", "src/**/*.test.tsx"] },
});
