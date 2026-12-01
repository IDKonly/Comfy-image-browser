/// <reference types="vitest" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// https://vitejs.dev/config/
export default defineConfig(async ({ mode }) => {
  const isTest =
    mode === "test" ||
    Boolean(
      (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env?.VITEST
    );

  return {
    plugins: [react()],

    test: {
      globals: true,
      environment: "jsdom",
      setupFiles: "./src/test/setup.ts",
      include: ["src/**/*.{test,spec}.{ts,tsx}"],
      exclude: [
        "**/node_modules/**",
        "**/dist/**",
        "**/archive/**",
        "**/src-tauri/**",
        "**/target/**",
        "**/target_test/**",
        "**/chartags_cache/**",
        "**/tools/**",
        "**/experiments/**",
        "**/nas-feed/**",
        "**/crates/**",
        "**/apps/**",
        "**/tests/**",
      ],
    },

    // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
    //
    // 1. prevent vite from obscuring rust errors
    clearScreen: false,
    // 2. tauri expects a fixed port in dev, fail if that port is not available (omitted in Vitest)
    server: {
      ...(isTest
        ? {}
        : {
            port: 1420,
            strictPort: true,
            host: true,
            hmr: {
              protocol: "ws",
              host: "localhost",
              port: 1421,
            },
          }),
      watch: {
        // 3. tell vite to ignore watching Rust/build dirs
        ignored: ["**/archive/**", "**/src-tauri/**", "**/target/**", "**/target_test/**"],
      },
    },
  };
});
