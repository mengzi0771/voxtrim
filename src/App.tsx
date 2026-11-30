/**
 * VoxTrim 最小可渲染占位界面。
 *
 * 按 M1-01 脚手架边界：此处仅验证 React + Tailwind + 冷白实底工作区基线可正常渲染，
 * 不包含任何业务模块、状态管理或 IPC 调用（4+1 导航壳子留待 M1-04）。
 */
function App() {
  return (
    <main className="flex h-full flex-col items-center justify-center gap-3 bg-background text-foreground">
      <h1 className="text-2xl font-semibold tracking-tight">VoxTrim</h1>
      <p className="text-sm text-muted-foreground">
        口播视频气口切除 · 字幕提取 · 视频瘦身
      </p>
      <p className="text-xs text-muted-foreground">
        工程脚手架已就位（M1-01）
      </p>
    </main>
  );
}

export default App;
