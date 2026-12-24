import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const api = "http://127.0.0.1:8080";
export default defineConfig({
  plugins: [react()],
  // The content policy allows files from this origin only, never data: addresses.
  build: { assetsInlineLimit: 0 },
  server: { proxy: { "/v1": api, "/demo": api, "/health": api } },
});
