# RustShot

一个参考 [SnowAir](https://github.com/CM-idea/SnowAir) 的交互与取舍、用 **原生 Rust（无 WebView）** 实现的轻量截图工具。
Windows 10 1809+ / 11 x64，单个 exe 约 **0.75 MB**，常驻托盘、F1 截图。

> 当前版本 0.1.0 = M1「截图闭环」，纯自研代码，未包含 SnowAir 的任何源码或二进制。

## 功能（M1）

- 全局热键（默认 `F1`）、托盘图标（左键截图 / 右键菜单）、二次启动 exe 等同按热键
- 单实例（命名互斥体）；全屏冻结抓屏 + 框选（支持多显示器虚拟桌面、Per-Monitor-V2 高 DPI）
- 选区：8 向手柄缩放、拖动移动、选区外重新框选；`SetCapture` 保证拖出窗口不丢事件
- 标注工具：选择/移动、矩形、椭圆、箭头、画笔、马赛克（对底图采样块平均）、文字（原生 EDIT 控件输入，支持中文 IME）
- 6 色调色板、撤销 / 重做（`Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` 或工具条按钮）
- 完成：`Enter` / 双击选区 / `Ctrl+C` / 绿色 ✓ 按钮 → 写入剪贴板（CF_DIB）+ 保存 PNG
- 取消：`Esc` / 红色 ✕ / 右键
- 配置：`%APPDATA%\RustShot\config.json`；日志：同目录 `rustshot.log`

## 构建

```bash
cargo build --release        # 产物：target/release/rustshot.exe
cargo test                   # 17 个单测（几何 / 撤销栈 / 配置 / 渲染导出）
```

依赖：`windows-sys`（Win32）、`tiny-skia`（2D 光栅化 + PNG）、`serde`/`serde_json`（配置）。

## 使用

1. 双击 `rustshot.exe` → 托盘出现图标并注册热键（无主窗口）。
2. 按 `F1`、单击托盘图标，或再次运行 exe → 进入截图覆盖层。
3. 拖出选区 → 底部弹出工具条 → 选择工具绘制 → `Enter` 完成（剪贴板 + `图片\RustShot\Shot_时间戳.png`）。
4. 退出：托盘右键 → 退出。

| 操作 | 说明 |
|---|---|
| 框选 | 未选中区域时按住左键拖动；选区外拖动可重新框选 |
| 调整选区 | 选「选择」工具（默认）：拖边/角缩放，拖选区内部移动，双击选区内部=完成 |
| 切换工具 | 点击工具条按钮（选中态高亮蓝色） |
| 画标注 | 选好工具后在选区内拖动；画笔/马赛克为连续轨迹 |
| 输入文字 | 选 `T` 工具 → 在选区内点击 → 输入 → `Enter` 提交 / `Esc` 取消本次输入 |
| 撤销 / 重做 | `Ctrl+Z` / `Ctrl+Shift+Z` 或 `Ctrl+Y`，或工具条 ↶ ↷ |
| 完成 | `Enter`、双击选区、`Ctrl+C`、✓ 按钮 |
| 取消 | `Esc`、右键、✕ 按钮 |

> `F1` 若被其他软件（如 SnowAir）占用，日志会记录 `RegisterHotKey failed`；改 `config.json` 里的 `hotkey` 后重启即可（支持 `F1`–`F24`、单个字母、`PrintScreen`）。

## 配置 `%APPDATA%\RustShot\config.json`

```json
{
  "hotkey": "F1",
  "save_dir": "",
  "copy_to_clipboard": true,
  "save_to_file": true,
  "text_size_px": 22.0
}
```

- `save_dir` 留空 = `%USERPROFILE%\Pictures\RustShot`；首次运行自动生成配置文件。
- 仅想复制不落盘：`"save_to_file": false`。

## 代码结构

| 文件 | 职责 |
|---|---|
| `src/main.rs` | 入口：DPI 感知、单实例互斥体、隐藏控制窗口、托盘、全局热键、日志 |
| `src/overlay.rs` | 覆盖窗口会话：状态机（框选/调整）、鼠标/键盘、工具条命中、文字子窗口、导出与收尾 |
| `src/render.rs` | tiny-skia 绘制：形状、马赛克、文字蒙版合成、遮罩/选区框/手柄、工具条及矢量图标、导出裁剪 |
| `src/capture.rs` | GDI `BitBlt` 抓屏、剪贴板 `CF_DIB` 写入（含重试）、PNG 保存与时间戳命名 |
| `src/text.rs` | GDI `DrawTextW` 光栅化为 alpha 蒙版（中文字体回退、线程内缓存） |
| `src/model.rs` | 形状数据模型、调色板、`ShapeStore` 撤销/重做 |
| `src/geom.rs` | 纯几何：矩形规范化、包含、手柄命中、移动/缩放限幅 |
| `src/config.rs` | 配置解析、默认值、容错与热键解析 |
| `examples/drive_overlay.rs` | 冒烟测试驱动：向运行中的覆盖层投递消息，自动完成框选/画矩形/输入文字/Enter |

### 冒烟测试

```bash
# 终端 A：启动（用独立 APPDATA 避免污染真实配置）
APPDATA=%CD%\.smoke\appdata .\target\release\rustshot.exe
# 终端 B：触发截图 → 自动框选并画矩形 / 输入文字 → Enter
APPDATA=%CD%\.smoke\appdata .\target\release\rustshot.exe
cargo run --example drive_overlay -- rect        # 或 -- text
```

## 渲染管线说明

```
base(Pixmap 冻结桌面) ──copy──▶ frame
frame: 画所有标注(含当前拖拽) → 选区外压暗遮罩 → 选区框/手柄 → 工具条 → 顶部提示
frame → to_bgra → StretchDIBits(hwnd DC) 呈现
完成时: base.clone_rect(选区) + 标注平移重绘 → CF_DIB / save_png
```

绘制标注先于遮罩，溢出选区的部分会被压暗，视觉上等同于被选区裁掉；导出时 `clone_rect` 做真正裁剪，坐标一对一像素对齐。

## 已知限制（M1）

- 仅 Windows x64；抓屏用 GDI BitBlt，HDR 屏色彩可能偏差（后续换 DXGI Desktop Duplication / WGC）
- 每帧全屏重绘（4K 下鼠标拖动约 20–40 ms 一帧，释放模式构建下可用；后续做脏矩形 / GPU）
- 标注不随选区移动/缩放而重排；文字仅单行；字重不可调；无放大镜/取色器
- 无贴图、历史记录、长截图、录屏、OCR、命令行参数（计划 M2/M3）

## 下一步（按优先级）

- **M2**：贴图窗口、历史记录、`--output/--copy/--fullscreen` 命令行与退出码（供 Electron 的 Lightbox 这类宿主直接拉起）、序号/高亮/直线/橡皮、线宽面板、选区调整时标注跟随
- **M3**：长截图滚动拼接、OCR（WinRT 或 `lw_ppocr_c.dll` FFI）、放大镜取色、二维码、录屏（WGC + Media Foundation）

## 许可

MIT。交互设计参考 SnowAir（Apache-2.0），代码全部为本项目原创。
