import { fileURLToPath, URL } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// Tauri v2 桌面端固定使用 1420 端口，端口被占用时直接失败，
// 避免 devUrl 与实际监听端口漂移导致桌面壳白屏。
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
    },
  },
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      // Rust 侧由 cargo 自行管理热重建，前端不再监听
      ignored: ["**/src-tauri/**"],
    },
  },
  build: {
    // 与 Windows WebView2 / macOS WKWebView 基线保持一致
    target: "chrome105",
    sourcemap: true,
  },
});
