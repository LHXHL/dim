import { defineConfig } from "vitest/config"
import { fileURLToPath } from "node:url"

export default defineConfig({
  resolve: {
    alias: [
      { find: "#workspace-store", replacement: fileURLToPath(new URL("./src/react/define-store.ts", import.meta.url)) },
      { find: "#workspace-i18n", replacement: fileURLToPath(new URL("./src/react/i18n.ts", import.meta.url)) },
    ],
  },
  esbuild: { jsx: "automatic" },
  test: {
    environment: "jsdom",
    include: ["src/**/*.test.ts"],
  },
})
