# 内置中文字体来源与合规说明

本目录随应用分发的字体用于硬字幕烧录（`libass` + `fontsdir`），
确保 Windows / macOS 中文渲染零乱码、零系统字体回退。

## 字体文件

| 项目 | 值 |
| :--- | :--- |
| 文件名 | `NotoSansSC-Bold.otf` |
| 字体名 | Noto Sans SC Bold（Simplified Chinese 子集版） |
| 版本 | Noto Sans CJK `Sans2.004` 主线（仓库分支 `main` 的 `Sans/SubsetOTF/SC/`） |
| 许可证 | SIL Open Font License 1.1（见同目录 `OFL.txt`） |
| 大小 | 8,543,168 字节 |
| SHA256 | `C6CB5A93ABAA9EDC8EE7463B7EBB7F42D618D40E6ED2F7A5371C97B0B64767C0` |

## 获取方式

- 字体文件：`https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/SubsetOTF/SC/NotoSansSC-Bold.otf`
- 许可证：`https://raw.githubusercontent.com/notofonts/noto-cjk/main/Sans/LICENSE`
- 上游项目主页：`https://github.com/notofonts/noto-cjk`（Release 标签 `Sans2.004` 提供等价的打包下载）

> 说明：官方 Release 资产名为 `18_NotoSansSC.zip`（47.8 MB，含全部字重）；
> 本项目仅需 Bold 单字重，故直接从同一上游仓库的 `Sans/SubsetOTF/SC/` 路径取单文件，
> 以避免引入 47.8 MB 的冗余字重。字体内容与 Release 包内同名文件一致。

## 分发合规

OFL 1.1 允许随软件捆绑分发，前提是：

1. 保留版权声明与许可证全文 —— 已随目录保留 `OFL.txt`；
2. 不得单独销售字体文件本身；
3. 若修改字体，须以不同名称发布 —— 本项目未做任何字形修改。

## 使用方式（仅供 M2-04 参考，本阶段未实现）

烧录命令须显式指定 `fontsdir`，避免回退到系统字体：

```text
-vf "ass=filename=<subtitle>.ass:fontsdir=<resource>/fonts"
```

ASS 模板中的 `Style` 行字体名须写 `Noto Sans SC`（即 OTF 内部 Family Name）。
