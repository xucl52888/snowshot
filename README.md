# RustShot

一个参考 [SnowAir](https://github.com/CM-idea/SnowAir) 的交互与取舍、用 **原生 Rust（无 WebView）** 实现的轻量截图工具。
Windows 10 1809+ / 11 x64，单个 exe 约 **0.9 MB**，常驻托盘、F1 截图，也可作为命令行工具被宿主程序（如 Electron 的 Lightbox）直接调起。

> 当前版本 0.2.0 = M1「截图闭环」+ M2「标注增强 / 贴图 / 历史 / CLI」。纯自研代码，未包含 SnowAir 的任何源码或二进制。

## 功能

**截图与标注（M1）**
- 全局热键（默认 `F1`）、托盘图标（左键截图 / 右键菜单）、二次启动 exe 等同按热键
- 单实例（命名互斥体）；全屏冻结抓屏 + 框选（支持多显示器虚拟桌面、Per-Monitor-V2 高 DPI）
- 选区：8 向手柄缩放、拖动移动、选区外重新框选；`SetCapture` 保证拖出窗口不丢事件
- 标注工具（11 个）：选择/移动、矩形、椭圆、**直线**、箭头、画笔、**高亮荧光笔**、马赛克、文字（原生 EDIT 控件，支持中文 IME）、**序号**（1、2、3…自动递增）、**橡皮**（擦除整条标注）
- **线宽面板**：工具条上的圆点按钮弹出 2 / 4 / 7 / 11 px 四档线宽（高亮、马赛克粗细也随之联动）
- 6 色调色板、撤销 / 重做（`Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` 或工具条按钮；橡皮擦除、选区变换都可撤销）
- **标注跟随选区**：画完标注后再拖动 / 缩放选区，所有标注整体平移 / 等比缩放并作为一次撤销步骤提交
- 完成：`Enter` / 双击选区 / `Ctrl+C` / 绿色 ✓ → 剪贴板（CF_DIB）+ PNG
- 取消：`Esc` / 红色 ✕ / 右键 / 关闭窗口

**贴图、历史（M2）**
- **贴图**：工具条图钉按钮（或 `--pin`）把结果钉在屏幕上：拖动移动、滚轮缩放（0.1x–8x，围绕中心）、双击 / `Esc` / 右上角 × 关闭；右键菜单「复制图片 / 另存为... / 关闭」
- **历史记录**：每次托盘截图都记入 `%APPDATA%\RustShot\history.json`（默认保留 30 条，`history_limit` 可调）；托盘右键「最近截图」子菜单点击即把该图复制回剪贴板，另有「打开历史文件夹」。仅复制不落盘的截图会存档到 `%APPDATA%\RustShot\history\`
- **命令行模式**：`--output / --copy / --save / --fullscreen / --primary / --mode / --pin`，标准退出码，CLI 不进入托盘、不占用单实例互斥体、不写历史

## 构建与测试

```bash
cargo test                   # 34 个单测：几何 / 模型变换 / 撤销栈 / 配置 / CLI 解析 / 渲染导出 / 贴图缩放
cargo build --release        # 产物：target/release/rustshot.exe
```

依赖：`windows-sys`（Win32）、`tiny-skia`（2D 光栅化 + PNG 编解码）、`serde`/`serde_json`（配置与历史）。

## 命令行用法（供 Lightbox 等宿主调起）

```
rustshot.exe [选项]

  -o, --output <PATH>     把结果 PNG 写到指定路径（覆盖已有文件；不写入默认目录和历史）
      --copy[=BOOL]       完成后写入剪贴板（省略 BOOL 等于 true；默认取 config.json）
      --no-copy           完成后不写剪贴板
      --save / --no-save  是否保存到默认截图目录（默认取 config.json）；指定 --output 时忽略
      --fullscreen        不弹覆盖层，直接截取整个虚拟桌面（所有显示器）
      --primary           不弹覆盖层，直接截取主显示器
      --region            交互框选（默认）
      --mode <MODE>       region | fullscreen | primary
      --pin               完成后把图片贴到屏幕上；关闭贴图后进程才退出
  -h, --help / -V, --version
```

**退出码**：`0` 成功 · `1` 参数错误 · `2` 用户取消（Esc / 右键 / ✕ / 关闭窗口） · `3` 抓屏、导出或写入失败。

Electron（Lightbox）集成示例：

```js
const exe = app.isPackaged
  ? path.join(process.resourcesPath, 'rustshot', 'rustshot.exe')
  : path.join(__dirname, '../vendor/rustshot/rustshot.exe');

// 交互框选，结果直接落到宿主指定的临时文件；不碰剪贴板、不写历史
const child = spawn(exe, ['--region', '--output', outPath, '--no-copy'], { windowsHide: true });
child.on('exit', (code) => {
  if (code === 0) addToLightbox(outPath);       // 成功
  else if (code === 2) { /* 用户取消 */ }        // 取消
  else { /* 3 = 失败 */ }
});
```

- 非交互截全屏：`rustshot.exe --fullscreen --output C:\tmp\shot.png --no-copy`（同步完成即退出）
- 不需要交互界面、只要“钉在屏幕上给用户看”：`rustshot.exe --fullscreen --pin`（贴图关闭后退出 0）
- 打包时把 exe 放到 `extraResources`（不要进 asar），宿主若改了 `config.json` 的 `save_to_file/copy_to_clipboard`，建议总是显式传 `--output` 与 `--copy=false` 以屏蔽全局配置影响

## 托盘模式使用

1. 双击 `rustshot.exe`（无参数）→ 托盘出现图标并注册热键（无主窗口）。
2. 按 `F1`、单击托盘图标，或再次运行 exe → 进入截图覆盖层。
3. 拖出选区 → 工具条弹出 → 选工具绘制 → `Enter` 完成（剪贴板 + `图片\RustShot\Shot_时间戳.png` + 历史记录）。
4. 退出：托盘右键 → 退出（会一并关闭贴图窗口）。

| 操作 | 说明 |
|---|---|
| 框选 | 未选中区域时按住左键拖动；选区外拖动可重新框选 |
| 调整选区 | 选「选择」工具（默认）：拖边/角缩放，拖选区内部移动（标注跟随），双击选区内部=完成 |
| 切换工具 | 点击工具条按钮（选中态高亮蓝色）：选择、矩形、椭圆、直线、箭头、画笔、高亮、马赛克、文字、序号、橡皮 |
| 线宽 | 工具条上的圆点按钮 → 弹出面板选 2/4/7/11 px；点空白处或 `Esc` 收起 |
| 序号 | 选「①」工具后在选区内单击，数字自动取当前最大值 +1（撤销后重放会复用编号） |
| 橡皮 | 选橡皮工具后在标注上拖动，按从上到下命中顺序整条删除；每次删除可单独撤销 |
| 输入文字 | 选 `T` 工具 → 在选区内点击 → 输入 → `Enter` 提交 / `Esc` 取消本次输入 |
| 撤销 / 重做 | `Ctrl+Z` / `Ctrl+Shift+Z` 或 `Ctrl+Y`，或工具条 ↶ ↷ |
| 完成 | `Enter`、双击选区、`Ctrl+C`、✓ 按钮 |
| 贴图 | 工具条图钉按钮：完成并钉在屏幕上 |
| 取消 | `Esc`、右键、✕ 按钮 |

> `F1` 若被其他软件（如 SnowAir）占用，日志会记录 `RegisterHotKey failed`；改 `config.json` 里的 `hotkey` 后重启即可（支持 `F1`–`F24`、单个字母、`PrintScreen`）。

## 配置 `%APPDATA%\RustShot\config.json`

```json
{
  "hotkey": "F1",
  "save_dir": "",
  "copy_to_clipboard": true,
  "save_to_file": true,
  "text_size_px": 22.0,
  "history_limit": 30
}
```

- `save_dir` 留空 = `%USERPROFILE%\Pictures\RustShot`；首次运行自动生成配置文件。
- 仅想复制不落盘：`"save_to_file": false`（截图仍会存入 `history\` 供托盘「最近截图」复制）。
- `history_limit`：历史条数上限，`0` 关闭历史；掉出列表且位于 `history\` 内的存档会被清理，用户目录里的原图不会被删。
- 日志：`%APPDATA%\RustShot\rustshot.log`。

## 代码结构

| 文件 | 职责 |
|---|---|
| `src/main.rs` | 入口：DPI 感知、CLI/托盘分流、单实例互斥体、隐藏控制窗口、托盘与历史子菜单、全局热键、CLI 退出码 |
| `src/cli.rs` | 命令行解析、帮助文本、退出码常量、进程级 `RunOptions`（覆盖复制/保存/输出路径/贴图） |
| `src/overlay.rs` | 覆盖窗口会话：框选/调整状态机、新工具交互、线宽面板、标注跟随选区、文字子窗口、导出与收尾 |
| `src/pin.rs` | 贴图窗口：置顶无边框弹窗、拖动、滚轮缩放、× / 双击 / Esc 关闭、右键菜单（复制、另存为对话框） |
| `src/history.rs` | `history.json` 读写、去重、上限裁剪、仅清理历史目录内存档 |
| `src/render.rs` | tiny-skia 绘制：全部形状、马赛克、文字蒙版、序号圆牌、橡皮命中测试、遮罩/选区框/手柄、工具条与线宽面板及矢量图标、导出裁剪、贴图重采样 |
| `src/capture.rs` | GDI `BitBlt` 抓屏、剪贴板 `CF_DIB` 写入、PNG 保存（默认目录 / 指定路径）、时间戳 |
| `src/text.rs` | GDI `DrawTextW` 光栅化为 alpha 蒙版（中文字体回退、线程内缓存） |
| `src/model.rs` | 形状数据模型（含 Line/Highlight/Number）、仿射变换、快照式 `ShapeStore` 撤销/重做 |
| `src/geom.rs` | 纯几何：矩形规范化、包含、手柄命中、移动/缩放限幅 |
| `src/config.rs` | 配置解析、默认值、容错与热键解析 |
| `examples/drive_overlay.rs` | 冒烟驱动：向运行中的覆盖层投递消息，按命令脚本完成框选/画形状/擦除/宽高/移动选区/贴图/完成等 |
| `examples/png_crop.rs` | 调试小工具：裁剪 PNG（验证截图用） |

### 冒烟测试（无物理鼠标）

```bash
# 用独立 APPDATA 避免污染真实配置
export APPDATA=%CD%\.smoke\appdata

# 交互命令行模式：启动覆盖层，由驱动脚本框选 → 画图 → 文字 → Enter，进程以退出码结束
.\target\release\rustshot.exe --region --output .smoke\out\a.png --no-copy &
.\target\release\examples\drive_overlay.exe width:2 rect highlight number:700,600 text:你好 enter
echo $LASTEXITCODE   # 0

# 取消：驱动发 esc → 退出码 2
# 驱动命令列表见 examples/drive_overlay.rs 顶部注释
```

## 渲染管线说明

```
base(Pixmap 冻结桌面) ──copy──▶ frame
frame: 画所有标注(含当前拖拽 / 选区变换预览) → 选区外压暗遮罩 → 选区框/手柄 → 工具条 → 线宽面板 → 顶部提示
frame → to_bgra → StretchDIBits(hwnd DC) 呈现
完成时: base.clone_rect(选区) + 标注平移重绘 → CF_DIB / save_png / history / 贴图
```

绘制标注先于遮罩，溢出选区的部分会被压暗，视觉上等同于被选区裁掉；导出时 `clone_rect` 做真正裁剪，坐标一对一像素对齐。
拖拽移动/缩放选区期间，标注按 `(anchor, sx, sy, dx, dy)` 实时变换绘制在 `live_shapes` 中，松手时一次性提交到 `ShapeStore`。

## 已知限制

- 仅 Windows x64；抓屏用 GDI BitBlt，HDR 屏色彩可能偏差（后续换 DXGI Desktop Duplication / WGC）
- 每帧全屏 CPU 重绘（高分辨率下拖拽约 20–40 ms 一帧，释放模式可用；后续做脏矩形 / GPU）
- 文字仅单行；贴图仅整体缩放，无角点手柄 / 透明度 / 旋转；输出仅 PNG（`--output` 扩展名不会被转换）
- 无长截图、录屏、OCR、取色/放大镜、二维码（计划 M3）

## 下一步（M3）

- 长截图滚动拼接、OCR（WinRT 或 `lw_ppocr_c.dll` FFI）、放大镜取色、二维码、录屏（WGC + Media Foundation）

## 许可

MIT。交互设计参考 SnowAir（Apache-2.0），代码全部为本项目原创。
