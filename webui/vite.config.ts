import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The app is served from `${baseUrl}/ui/`, so assets use relative paths and
// the router uses /ui as its base.
export default defineConfig({
  plugins: [react()],
  base: "/ui/",
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
  },
});
