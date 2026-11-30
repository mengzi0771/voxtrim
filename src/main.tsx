import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import App from "@/App";
import "@/index.css";

const container = document.getElementById("root");

if (container === null) {
  throw new Error("VoxTrim 启动失败：未找到 #root 挂载节点");
}

createRoot(container).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
