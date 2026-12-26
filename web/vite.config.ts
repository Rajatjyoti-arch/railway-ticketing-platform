import react from "@vitejs/plugin-react";
import { defineConfig, loadEnv } from "vite";

const api = "http://127.0.0.1:8080";
export default defineConfig(({ mode }) => ({
  plugins: [react()],
  // The public address goes into share previews. Without one, they use this site's own paths.
  define: { "import.meta.env.VITE_SITE_URL": JSON.stringify(loadEnv(mode, ".").VITE_SITE_URL ?? "") },
  // The content policy allows files from this origin only, never data: addresses.
  build: { assetsInlineLimit: 0 },
  server: { proxy: { "/v1": api, "/demo": api, "/health": api } },
}));
