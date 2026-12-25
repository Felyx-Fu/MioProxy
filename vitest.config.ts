import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  test: {
    environment: "jsdom",
    environmentOptions: {
      jsdom: { url: "http://localhost/" },
    },
    restoreMocks: true,
    setupFiles: ["./src/test-setup.ts"],
    // Full-App renders can exceed the 5s default on loaded CI runners.
    testTimeout: 15000,
  },
});
