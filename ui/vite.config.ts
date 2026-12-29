import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  server: {
    port: 5173,
    proxy: {
      "/api": {
        target: "http://127.0.0.1:7420",
        // The server answers only a page whose origin is the host it was asked for, so the browser's host is kept.
        changeOrigin: false,
      },
    },
  },
});
