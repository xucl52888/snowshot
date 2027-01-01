# SnowShot

[![CI](https://github.com/xucl52888/snowshot/actions/workflows/ci.yml/badge.svg)](https://github.com/xucl52888/snowshot/actions/workflows/ci.yml)
[![Release](https://github.com/xucl52888/snowshot/actions/workflows/release.yml/badge.svg)](https://github.com/xucl52888/snowshot/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2B%20x64-0078D6.svg)](#)

> 单文件 1.3 MB 的原生 Rust 截图 / 长截图 / OCR / 录屏工具，纯自研 Win32 自绘界面——无 WebView、无 GUI 框架、无运行时依赖。

从 [Releases](https://github.com/xucl52888/snowshot/releases/latest) 下载 `SnowShot.exe`，双击即用。

一个参考 [SnowAir](https://github.com/CM-idea/SnowAir) 的交互与取舍、用 **原生 Rust（无 WebView）** 实现的轻量截图工具。
Windows 10 1809+ / 11 x64，单个 exe 约 **1.31 MB**，常驻托盘、F1 截图，也可作为命令行工具被宿主程序（如 Electron 的 Lightbox）直接调起。

> 当前版本 0.10.0 = M1「截图闭环」+ M2「标注增强 / 贴图 / 历史 / CLI」+ M3「长截图（滚动拼接）/ OCR」+ M4「录屏（H.264 MP4，仅画面无声音；0.4.1 码率/档位优化，0.4.2 恒定 QP，0.4.3 长截图拼接增强，0.4.4 长截图自动滚动）」+ 0.5.0「自绘 UI 视觉与动效升级」+ 0.5.1「工具栏改为 SnowAir 风格平面样式（无投影）」+ 0.6.0「工具属性栏（二级选项菜单）与形状样式」+ 0.6.1「录屏完成后选择保存位置」+ 0.6.2「录屏抓帧性能优化」+ 0.6.3「截图覆盖层 P0 性能优化（快速压暗 / 向量化 BGRA / 舞台缓存 + 脏矩形刷新）」+ 0.6.4「长截图抓帧与拼接移到后台工作线程（P1）」+ 0.7.0「录屏新增 GIF 输出（自研无依赖 GIF89a 编码器）」+ 0.7.1「工具条新增 GIF 录制按钮」+ 0.7.2「调色板合并为单个颜色按钮 + 弹出面板（工具条缩短 144px）」+ 0.8.0「工具条/样式条按参考图重做（三组细线图标 + 线宽/调色板样式条，宽度 764px）」+ 0.8.1「样式条按工具需要显示：仅颜色工具只留调色板，选择/马赛克/橡皮不显示」+ 0.8.2「橡皮擦工具自绘橡皮擦光标」+ 0.8.3「贴图按钮改为经典图钉图标，一眼可辨」+ 0.8.4「截图工具条改为与选区右对齐」+ 0.8.5「高分屏 / 4K 界面按显示器 DPI 等比缩放」+ 0.9.0「窗口预选高亮：悬停高亮窗口、单击选中整窗」+ 0.10.0「PixPin 风格截图交互 P0：Alt 放大镜取色与辅助线、键盘快捷键、方向键/滚轮/单击扩展选区」。纯自研代码，未包含 SnowAir 的任何源码或二进制。项目代号原为 RustShot，公开仓库定名 SnowShot 后已统一更名（程序名 / 配置目录 `%APPDATA%\SnowShot` / 日志名同步调整）。

## 功能

**界面与动效（0.5.x，仍为原生自绘，无 GUI 框架）**
- 统一设计令牌 `src/theme.rs`：平面深色面板（0.5.1 参考 SnowAir：纯色底 `#1E1E20` + 1px `#E0E0E5@15%` 内描边，**无投影**，圆角 10 / 悬停块 8）、按钮组分隔线、语义色（蓝=选中、绿=完成、红=取消、黄=警告）、统一圆角与间距
- 字体：中文优先 `Microsoft YaHei UI`，新增 600 半粗字重用于标题、计时、尺寸数字与键帽；提示条改为键帽样式（`拖动框选区域，或点击窗口直接选中 · [Enter] 完成 · [Esc] 取消`，0.9.0 起加入窗口点击提示）；提示条本身为平面半透明深底 + 细描边，无投影
- 选区装饰：实时 `宽 × 高` 尺寸徽标（内部左上角，选区过小时自动移到上方）、圆角手柄 + 投影、外深内亮双层描边
- 动效（覆盖层 16ms 定时器，仅在有动画时重绘）：工具条 190ms 上滑淡入（样式条同步上滑淡入）；选中工具的高亮胶囊 170ms 滑动跟随；按钮与样式条圆点/色块悬停 46ms 指数缓动、按下即时加深；属性栏 140ms 弹出；首次提示 320ms 淡入；悬停在按钮/样式条上光标变为手型
- **橡皮擦光标（0.8.2）**：选中橡皮工具后鼠标从十字变为自绘的橡皮擦光标——-40° 倾斜的两段式小橡皮（珊瑚色橡皮头朝左下、白色笔套、深色描边 + 轻投影），热点落在橡皮头中心，浅色/深色桌面都清晰；按系统光标尺寸（`SM_CXCURSOR`，高 DPI 自动放大）用 tiny-skia 栅格化后以 32bpp alpha 光标 `CreateIconIndirect` 创建并缓存；悬停在工具条/样式条/属性栏上仍是手型，切到其他绘图工具恢复十字、选择工具恢复箭头，创建失败自动回退十字。预览图见 `target/demo_eraser_cursor.png`（单测生成）
- 控制条（长截图 / 录屏）：同款平面深色底与 1px 淡描边（无投影）；悬停缓动；完成/取消改为圆形语义按钮；录屏红点呼吸脉冲 + 底部红线；长截图自动滚动时状态点蓝色脉冲；录屏计时改用「次要文字标签 + 半粗数字」
- OCR 结果窗：深色头部渐变 + 深色编辑区（`WM_CTLCOLOREDIT` 与内边距）、渐变主按钮（悬停提亮、复制后变绿）、幽灵次按钮与悬停缓动
- 贴图窗：1px 接触阴影 + 细蓝描边、圆形磨砂关闭徽标（悬停变红，矢量 ✕ 替代原来的点阵笔画）

**界面性能优化（0.6.3，P0，实测 2560×1440 / 3840×2160 release）**
- **快速选区压暗**：覆盖层画布是不透明 RGBA，黑色遮罩等价于把 RGB 乘以系数；用 SSE2 直接按行缩放替代 tiny-skia 的通用 alpha 混合。选区装饰（压暗 + 描边）从 **11.25ms → 2.94ms（2K）**、**24.5ms → 6.56ms（4K）**；整套全帧绘制（拷贝 + 标注 + 选区 + 工具条）从 **13.56ms → 5.73ms（2K）**、**31.43ms → 11.18ms（4K）**
- **BGRA 转换向量化**：`to_bgra` 改用 AVX2 `pshufb` / SSE2 位运算交换 R/B 并强制 alpha=255，从 **4.41ms → 2.29ms（2K）**、**10.19ms → 5.52ms（4K）**
- **舞台缓存 + 脏矩形局部刷新**：把「底图 + 标注 + 选区」作为舞台层缓存（`cached_stage`），只有选区、工具状态或标注变化时才重算；工具条 / 样式条 / 属性栏 / 提示的悬停与动效只从缓存恢复旧 UI 矩形、重画 UI，并且只转换、只 `StretchDIBits` 脏矩形（`to_bgra_rect_packed` + 紧凑矩形缓冲）。真实覆盖层端到端耗时：**UI 悬停/动效帧 1.33ms**（原每帧约 24ms，约 18×）、**选区/标注拖动帧 7.87ms**、**整屏重绘 12.75ms**（原约 24ms）；选区出现/消失、脏区超过 60% 或窗口 `WM_PAINT` 时自动回退整屏重绘保证正确性。代价是额外一份舞台缓存（2K 约 15MB）
- **空闲停表**：覆盖层 16ms 动效定时器在动画全部收敛后自动 `KillTimer`，下一次交互由 `redraw` 重新启动，静置时不再每秒 62 次空转
- **文字缓存零分配查找**：`text::rasterize_cached*` 缓存改为「(字号, 字重) → 文本」两级 map，命中时直接以 `&str` 查询，不再每帧为关键词分配 `String`
- 复现基准：`cargo test --release bench_overlay_redraw -- --ignored --nocapture`（输出 copy / 全帧绘制 / to_bgra / 压暗耗时）
- **长截图工作线程（0.6.4，P1）**：见「长截图」条目；复现基准 `cargo test --release bench_scroll_capture -- --ignored --nocapture`（对比旧 `capture_screen` 与 `CaptureSurface + swap_rb` 每帧耗时；本机实测 BGRA→RGBA 交换仅 0.02–0.87ms，抓帧本身约 50–70ms 由桌面合成开销决定，但现在完全在后台线程，UI 定时回调平均 0.59ms）

**工具属性栏：二级选项菜单（0.6.0，参考 SnowAir 属性气泡）****工具属性栏：二级选项菜单（0.6.0，参考 SnowAir 属性气泡）**
- 选中带选项的绘图工具后，工具条上方自动弹出对应属性栏（小三角指向当前工具按钮；上方空间不足时翻到工具条下方并避开样式条）
- 再次点击已选中的工具按钮可收起 / 展开属性栏；`Esc` / 右键先收起属性栏，再按一次才退出；样式条显示在工具条下方（只对需要的工具显示，见下），属性栏翻下时自动避让
- 各工具二级选项（按工具记忆，切换工具不丢；每次会话内保留）：
  - 矩形：描边 / 半透明填充 / 实心填充；直角 / 圆角；实线 / 虚线
  - 椭圆：描边 / 半透明 / 实心；实线 / 虚线
  - 直线：实线 / 虚线
  - 箭头：常规 / 大箭头 / 双头；实线 / 虚线
  - 画笔：圆头 / 方头；实线 / 虚线
  - 荧光笔：淡 / 中 / 浓 三档透明度
  - 马赛克：细 / 中 / 粗 三档块大小（8 / 12 / 18 px）
  - 序号：小 / 中 / 大三档尺寸
  - 文字：小号 / 中号 / 大号（16 / 22 / 30 px）与 常规 / 加粗
- 所有选项写入 `ShapeStyle` 随形状保存：撤销 / 重做、选区移动与缩放、导出 PNG 都保持各自样式；属性栏选项块支持悬停缓动与按压反馈

**截图与标注（M1 / M2）****截图与标注（M1 / M2）**
- 全局热键（默认 `F1`）、托盘图标（左键截图 / 右键菜单）、二次启动 exe 等同按热键
- 单实例（命名互斥体）；全屏冻结抓屏 + 框选（支持多显示器虚拟桌面、Per-Monitor-V2 高 DPI）
- 选区：8 向手柄缩放、拖动移动、选区外重新框选；`SetCapture` 保证拖出窗口不丢事件
- **窗口预选高亮（0.9.0）**：进入截图状态后，鼠标悬停到任意顶层窗口上即出现预选高亮——窗口外压暗、蓝色描边 + `宽 × 高` 徽标（不显示手柄，与选区用同一套装饰）；**单击直接选中整个窗口**并进入工具条状态（可继续标注 / 贴图 / 长截图 / OCR / 录屏），**拖动仍自由框选**（按下后移动超过 4 逻辑像素即转为普通框选），空白桌面不预选，覆盖层打开瞬间就会按当前光标位置高亮
  - 检测：`src/window_pick.rs` 用 `EnumWindows` 按 z-order（最上层优先）取光标下第一个窗口，跳过本进程窗口、不可见 / 最小化 / `DWMWA_CLOAKED` 隐藏窗口、`WS_EX_TRANSPARENT` 点击穿透层，以及 Progman / WorkerW / 任务栏等 shell 窗口；边界优先 `DWMWA_EXTENDED_FRAME_BOUNDS`（去掉 Win10/11 不可见阴影边距），失败回退 `GetWindowRect`，再裁剪到虚拟屏幕
  - 预选框参与舞台缓存 key：切换高亮窗口时整屏重绘（压暗区域整体变化），鼠标停在同一个窗口内不重绘；命中判定用半开区间，右/下边缘不会误选
- **PixPin 风格截图交互（0.10.0，P0 第一批）**
  - **放大镜 + 取色器**：默认按住 `Alt`（`config.json` 的 `guides` 可设为 `"always"` 常显或 `"off"` 关闭）时，鼠标旁出现放大镜：以光标为中心采样的 13×13 像素按 `magnifier_zoom`（4–20 倍，默认 11×）放大，带像素网格与中心像素高亮框；面板显示放大后的像素、鼠标所在物理坐标（虚拟屏坐标系）、颜色色块与颜色值（`rgb(r, g, b)` / `#RRGGBB` / `hsl(...)` / `hsv(...)` 四档）。`Shift` 循环切换颜色格式；`C` 复制色值并退出截图；`Alt+C` 复制当前坐标不退出；`W / A / S / D` 按 1px 微移采样点（同步移动真实光标）；面板自动避开屏幕边缘（右侧/下方放不下时翻到左侧/上方）
  - **对齐辅助线**：与放大镜同一开关——鼠标十字线、选区四条边延伸到屏幕边缘的对齐线、选区中心线（琥珀色）；`guides_thirds: true` 时在选区内叠加三分法九宫格；辅助线画在压暗舞台之上、工具条之下，放大镜浮在最上层；放大镜/辅助线显示期间整帧重绘 + 整屏呈现（保证线条与放大镜不残留）
  - **键盘快捷键**：`Enter` / `Ctrl+C` / `Ctrl+S` 完成（复制 + 保存），`Ctrl+T` 贴图，`Ctrl+A` 选中光标所在显示器（再按一次选中全部屏幕），`Shift+1…0` 切换标注工具（1 矩形 / 2 椭圆 / 3 直线 / 4 箭头 / 5 画笔 / 6 荧光笔 / 7 马赛克 / 8 文字 / 9 序号 / 0 橡皮），`Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` 撤销重做。中文输入法把 `Shift+数字` 吞成 `VK_PROCESSKEY` 时，通过 `ImmGetVirtualKey` / 扫描码还原真实按键
  - **选区微调**：方向键把选区（及标注）移动 1px、`Shift+方向键` 移动 10px；鼠标在选区内滚动滚轮以中心为基准缩放选区（每格 ±10 逻辑像素，最小 16px，自动夹在屏幕内）；在选区外**单击**把选区扩展到点击位置（保留标注），在选区外**拖动**则新开选区并清空旧标注（与原自由框选行为一致）
- 标注工具（11 个）：选择/移动、矩形、椭圆、**直线**、箭头、画笔、**高亮荧光笔**、马赛克、文字（原生 EDIT 控件，支持中文 IME）、**序号**（自动递增）、**橡皮**（擦除整条标注）
- **工具条（0.8.0 按参考图重做）**：扁平深色圆角条，按功能分三组、组间为全高 1px 分隔线——① 绘图工具 11 个（选择 / 矩形 / 椭圆 / 直线 / 箭头 / 画笔 / 荧光笔 / 马赛克 / 文字 / 序号 / 橡皮），全部为细线描边图标（未选中为灰白描边，悬停提亮，当前工具用蓝色滑动胶囊 + 亮蓝图标）；② 捕获工具 4 个（长截图：虚线框 + 上下箭头、OCR：取景框 + 文、录屏：描边摄像机、GIF：圆角框内 GIF）；③ 操作 5 个（撤销、重做、贴图、取消红色 ✕、完成绿色 ✓，✕ 在 ✓ 左侧；✓/✕ 为纯色线条图标，悬停时发光提亮）；工具条宽度从 997 → **764px**
- **工具条定位（0.8.4）**：框选后工具条与选区**右对齐**——右边缘贴齐选区右边缘（不再居中）；选区贴近屏幕右侧或比工具条还窄时自动夹回屏幕内（距屏幕边缘 6px）；纵向仍优先在选区下方，放不下时翻到选区上方；样式条仍与工具条左对齐，属性栏小三角仍指向当前工具按钮
- **高分屏 / 4K 缩放（0.8.5）**：整个截图界面按显示器 DPI 等比缩放（Per-Monitor-V2，缩放系数 = 显示器 DPI / 96：100% → 1.0、150% → 1.5、200% → 2.0），4K 屏上工具栏不再显得很小
  - 覆盖范围：工具条（按钮 36 → 54 / 72px，图标、圆角、描边同步放大且重新栅格化，不是位图拉伸）、样式条、属性栏（标签文字按缩放后字号渲染）、首次提示条、选区边框 / 圆角手柄 / `W × H` 尺寸徽标、手柄命中容差、橡皮擦光标（随系统光标尺寸）；长截图 / 录屏控制条与四周彩色边框条同样放大，按钮命中按逻辑坐标换算
  - 实现：`layout_toolbar` / `layout_style_bar` / `layout_prop_bar` / `hit_*` 保持 96-DPI 逻辑像素；绘制经 `render::with_draw_scale` 把坐标、圆角、线宽、虚线、图标与文字统一映射到物理像素（选区装饰与 `draw_hint` 按 `ui_scale()` 手动换算）；覆盖层用 `GetDpiForWindow` 取窗口所在显示器 DPI，控制条用 `GetDpiForSystem`；鼠标物理坐标先换算成逻辑坐标再命中 UI，舞台缓存与脏矩形仍全部是物理像素
  - 强制覆盖：环境变量 `SNOWSHOT_UI_SCALE=1.5`（0.75–4.0）可指定界面缩放，用于测试或想在超密屏上要更大的界面
- **样式条（0.8.0，0.8.1 起按需显示）**：工具条正下方一条同款平面样式栏（与工具条左对齐，底部空间不足时翻到工具条上方，属性栏翻下时自动避让，不遮挡属性栏）；**只显示当前工具真正用到的部分**：
  - 矩形 / 椭圆 / 直线 / 箭头 / 画笔 / 荧光笔：左侧 2 / 4 / 8 px 三档线宽圆点（默认 4px，当前档蓝色高亮 + 柔光），竖线分隔后是 6 色调色板圆角方块（蓝 / 绿 / 琥珀 / 灰 / 白 / 红，默认红色，当前色带浅色底框）——整条宽 301px
  - 文字 / 序号：不需要线宽，只显示 6 色调色板（色块左移，条宽 200px）
  - 选择 / 马赛克 / 橡皮：完全不需要样式条，整条隐藏（马赛克的细 / 中 / 粗块大小在属性栏里选；选择与橡皮无样式）
  - 从不需要样式条的工具切到需要的工具时样式条 150ms 淡入上滑；在两个都需要样式条的工具之间切换即时替换；点击即切换，悬停缓动放大
- **贴图按钮图标（0.8.3）**：原来那个对称轮廓（上宽下尖）在 20px 下容易被看成漏斗 / 高脚杯；现重画为经典立式图钉——圆顶钉帽、细颈、宽法兰盘、下方细针尖，和系统「固定 / 置顶」语义一致，仍然是 1.6px 细线描边风格，与撤销/重做/取消/完成同组协调。单测 `pin_icon_is_a_thumbtack` 校验轮廓比例（法兰宽 > 钉帽 > 细颈，针尖细且在法兰下方）
- 6 色调色板、撤销 / 重做（`Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y`；橡皮、选区变换都可撤销）
- **标注跟随选区**：画完标注后再拖动 / 缩放选区，所有标注整体平移 / 等比缩放并作为一次撤销步骤提交
- 完成：`Enter` / 双击选区 / `Ctrl+C` / 绿色 ✓ → 剪贴板（CF_DIB）+ PNG
- 取消：`Esc` / 红色 ✕ / 右键 / 关闭窗口
- **贴图**：工具条图钉按钮（或 `--pin`）把结果钉在屏幕上：拖动移动、滚轮缩放（0.1x–8x）、双击 / `Esc` / 右上角 × 关闭；右键菜单「复制图片 / 另存为... / 关闭」
- **历史记录**：每次托盘截图记入 `%APPDATA%\SnowShot\history.json`（默认 30 条）；托盘右键「最近截图」子菜单点击即复制回剪贴板，另有「打开历史文件夹」

**长截图（M3，滚动拼接）**
- 入口：托盘右键「长截图」、CLI `--scroll`，或框选后点工具条上的「长截图」按钮（虚线框 + 上下箭头图标）
- 框选目标区域后覆盖层收起，区域四周出现蓝色 4px 框线，下方悬浮控制条（不占用捕获区域）
- **每 50ms 抓取一次区域**（0.4.3 从 200ms 提速 4 倍，配合高频滚动不易漏帧）
- **抓帧与拼接在独立工作线程（0.6.4，P1）**：后台线程独占可复用 `CaptureSurface`（单次 `BitBlt` 进预建 DIB）、把 BGRA 向量交换成 RGBA 后送入 `Stitcher`，只把结果（新高度 / 位移 / 失败）交给 UI；控制条 50ms 定时器只排空结果并刷新文字，实测 UI 定时回调平均 **0.59ms**、最大 1.55ms（含每帧调试日志；优化前在 UI 线程同步抓屏+拼接，按 500×320～1920×1080 实测每帧阻塞 **54–89ms**，现在大区域下控制条悬停/脉冲/按键不再被卡住）。结束/取消时先置停止标志再 `join`（每 4ms 检查一次，一帧内返回）取回 Stitcher 画布；线程 panic 或初始化失败会回退空画布并记录日志
- **拼接算法（0.4.3，参考 SnowAir LongMatch 的思路）**：帧先抽样成紧凑的亮度/颜色画像，只让「两帧之间确实变了」的像素参与打分（固定背景、吸顶栏、空白区不参与）；顶部/底部连续相同的静态带自动跳过，连续多帧稳定且有纹理的静态带识别为吸顶/吸底栏，不参与拼接、也不会把栏本身重复拼进长图；相邻帧位移用「稀疏采样粗搜 → 候选精搜 → 去掉最差 10% 行」估计，容忍光标闪烁等小动画；最终落点由**已拼好的画布**裁定并做唯一性校验（重复图案、等距列表不会错位），预测偏了也能靠画布找回来；追加/前置新行时用最新帧覆盖接缝重叠区，消除拼缝；连续 10 帧画面在动却无法落位（如按 PageDown 跳转）按几何接续继续拼
- 向下滚动在底部追加新行，向上滚动在顶部补行，**来回滚动经过已截区域不会重复拼接**；滚动过快（单帧位移超过约 80% 区域高度）或画面缺少细节时提示并跳过，不会拼错
- **自动滚动（0.4.4，参考 SnowAir CapLong）**：控制条新增 ▶/⏸ 按钮（左起第一个）。点击 ▶ 后按约 0.8 屏/秒的速度自动向下滚动目标窗口，滚到底自动完成保存；再点一次暂停，可手动滚动或点 ✓ 提前完成。实现：按 z-order 找选区中心下方的真实窗口（跳过本进程窗口、不可见/禁用/透明穿透窗口，并下钻到最深层子窗口），先向其 `PostMessage(WM_MOUSEWHEEL)`（不动光标、不抢焦点）；若 450ms 内画面毫无位移则自动改用 `SendInput` 真实滚轮输入（必要时把光标临时挪进选区、发完还原）；按画布实测位移闭环调整滚轮间隔（10–200ms）；900ms 内既无位移也无内容变化判定滚到底并自动完成，画面在变但 3 秒没有滚动则停止自动滚动并提示
- 控制条按钮：▶/⏸ 自动滚动、✓ 完成（或 `Enter`）、✕ 取消（或 `Esc`/右键）
- 结束：`Enter`、点击控制条 ✓、或达到高度上限（36000px / 192MB 预算）自动结束；`Esc`、✕、右键取消
- 结果走统一投递：剪贴板 / PNG / 历史，并自动贴图预览（CLI 模式默认不贴图，加 `--pin` 才贴图并等待关闭）

**OCR 文字识别（M3）**
- 入口：框选后点工具条 OCR 按钮（取景框 + 文 图标）、CLI `--ocr`（配合 `--region` / `--fullscreen` / `--primary`）
- 引擎：系统内置 **Windows.Media.Ocr**（WinRT），无需外置模型或 DLL；优先使用用户语言列表，缺失时在已安装 OCR 语言中按简体中文 → 中文 → 英文选择
- 识别区域取原始截图（不含标注），超过 10000px 自动缩放；中文词间多余空格自动去除
- 托盘模式：弹出「OCR 识别结果」窗口（可编辑多行文本框、复制文本、拖动、`Esc` 关闭）；CLI 模式：识别文本写入 `--output`（UTF-8 文本文件）或打印到标准输出，`--copy` 时同时写入剪贴板

**录屏（M4，仅画面无声音）**
- 入口：框选后点工具条录屏按钮（摄像机图标）、托盘右键「录屏（选区后开始，无声音）」或 CLI `--record`（配 `--output` / `--fps` / `--duration`）
- 录制流程：独立工作线程 GDI 抓屏（默认 20fps，可设 5–60）→ BT.709 有限范围 NV12 → Media Foundation `IMFSinkWriter` 编码 H.264 写入 MP4
- 编码设置：**H.264 High profile**（编码器不支持时回退 Main）+ 0.30 bit/像素/帧目标码率（2–50 Mbps 限幅）+ 2 秒 GOP；默认允许硬件编码器（`record_encoder: "auto"`），不可用时回退软件编码；`--encoder software` 可强制软件编码
- **恒定 QP（0.4.2）**：`SetInputMediaType` 之后通过 `IMFSinkWriter::GetServiceForStream` 取 `ICodecAPI`，设 `CODECAPI_AVEncVideoMinQP = MaxQP = record_qp`（默认 **10**，范围 1–51，越小越清晰/体积越大；`0` 关闭回到纯码率模式），同时设 `QualityVsSpeed = 100`、`MaxBitRate = 8×目标码率`（异常画面保险丝）。编码器拒绝 QP 上下限时回退 `UnconstrainedVBR`（3× 平均码率 + 1s VBV）
- 恒定 QP 实测（784×894@20fps，文本靶图 2s）：默认 QP 10 首帧亮度 PSNR **43.34 → 45.86 dB**、稳态 45.88 dB（关闭 QP 时 46.10 dB）、文件 790 → 742 KB；QP 18 → 44.5 dB；QP 0 = 关闭。**AMD AMF 编码器在 Quality 码控模式下会静默忽略 MinQP/MaxQP（实测各 QP 输出逐字节相同）**，所以必须先设 QP 边界、不要先切 Quality 模式；Microsoft 软件编码器则不认 QP（`SetValue` 返回成功但被忽略，画质约 40–44 dB），默认仍应走硬件编码
- 画质（0.4.1 优化）：旧版按 0.12 bpp 给码率，编码器起步阶段分配到的码率太少，**开头半秒的画面会严重发糊/马赛克**（实测文本靶图首帧 luma PSNR 仅 26.6 dB）；现提高到 0.30 bpp + High profile + 2s GOP 后首帧 45.2 dB、稳态 46.3 dB，开头即清晰。硬件编码器在 0.30 bpp 左右画质已达饱和，再抬码率只增体积不增画质
- 控制条：红点闪烁 + 计时（有 `--duration` 时显示 `当前 / 上限`）+ ⏸/▶ 暂停继续 + ✓ 完成 + ✕ 取消；区域四周红色 4px 框线；`Enter` 完成、`Esc` 取消、右键取消；到时长上限自动保存
- 恒帧率策略：抓屏落后时用上一帧补齐缺失的帧槽，视频时长与真实录制时间一致；暂停期间不计时也不编码
- **抓帧性能优化（0.6.2）**：录屏改用可复用的 `CaptureSurface`（一个内存 DC + 预建 32bpp top-down DIB section，每帧只做一次 `BitBlt`，省掉每帧创建位图 / `GetDIBits` 回读 / 两份 15MB 级 RGBA 缓冲分配与 BGRA→RGBA 整帧拷贝），并新增 `bgra_to_nv12` 从 DIB 直接转 NV12。日志新增 `record pacing: frames=… captures=… dupes=… avg_ms cap/conv/write` 节拍诊断。2560×1440 实测：优化前每帧抓帧约 51ms（20fps 下 8 秒只真实抓到 132/160 帧、补 28 重复帧），优化后约 31ms + 转换 8.6ms，20fps 下 6 秒 120/120 帧抓满、零重复；1920×1080@20fps 连续 30 秒 600/600 帧零重复（文件约 31MB，折算 10 分钟约 0.6GB）；1920×1080@30fps 也零重复；2560×1440@30/60fps 全屏仍会以重复帧补槽（约 42ms/帧 > 33ms/16.7ms 帧预算），建议 2K 全屏用 20fps 或缩小录制区域
- 输出：`--output` 指定路径（无扩展名也会按 MP4 写入），否则 `图片\SnowShot\Record_时间戳.mp4`
- **录屏完成后选择保存位置（0.6.1，仅托盘 / 界面模式）**：录制期间先写入临时目录 `%TEMP%\SnowShot\Record_时间戳.mp4`；停止后弹出「保存录屏」系统另存为对话框，默认定位到配置的截图目录（默认 `图片\SnowShot`）并填好文件名，可改目录 / 文件名（`MP4 视频` 过滤器，省略扩展名自动补 `.mp4`）。确认后把临时文件移动（跨卷自动回退复制+删除）到所选位置，并在托盘气泡通知最终路径；在对话框里按取消 / `Esc` 时不会丢文件，自动回退保存到默认目录（重名自动加 `_2`、`_3` 后缀）；取消录制（✕ / `Esc`）仍直接删除临时文件、不弹框；CLI `--record` 与显式 `--output` 保持原行为（直接写入目标路径、不弹对话框）
- 托盘模式完成后弹气泡通知（路径/时长/大小）；托盘退出时若正在录制会先取消并清理
- 不写图片历史、不进贴图；`--scroll` / `--record` 均无交互界面叠加到捕获区域（控制条默认放在区域外侧）

**GIF 录制（0.7.0，自研无依赖 GIF89a 编码器）**
- 入口：框选后点工具条里的 **GIF 按钮**（录屏摄像机图标右侧的「GIF」圆角框图标，0.7.1）；托盘右键「录制 GIF（选区后开始）」；CLI `--gif` 或 `--format gif`（`--record --format gif` 亦可，单独 `--gif` 自动进入录屏模式）；或在 `config.json` 设 `"record_format": "gif"` 作为默认录屏格式。使用方式与录屏一致：选区 → 控制条（显示「GIF 录制中」）→ Enter/✓ 完成、Esc/✕ 取消、暂停、`--duration` 上限
- 编码器 `src/gif.rs`（零第三方依赖）：GIF89a + NETSCAPE2.0 无限循环；每帧局部调色板（5-bit 直方图 + 中位切分 + 加权平均取色，首帧最多 256 色，差分帧最多 255 色 + 1 个透明索引）；与上一帧逐像素比较（行级 memcmp 快速跳过未变行），只编码变化像素的包围盒，盒内未变像素写透明索引并以 disposal=1 保留，静止画面只推进时间不产生新图；LZW 压缩（固定 8192 槽开放寻址哈希表、码宽 9→12 位、字典满自动 clear、255 字节子块）；1/100 秒时间轴：当前帧先缓冲，直到下一次变化（或结束时）才写入显示延迟，所有 delay 之和严格等于录制时长
- 帧率：GIF 默认 **10fps**（`record_gif_fps`，5–30 可配；`--fps` 可覆盖，GIF 上限 30），MP4 默认仍为 20fps；暂停、时长上限、恒帧率补帧（落下的槽只推进时间并 `hold`）与 MP4 完全一致
- 保存与取消：复用 0.6.1 流程——托盘模式写 `%TEMP%\SnowShot\Record_时间戳.gif`，停止后弹「保存录屏」对话框（过滤器 `GIF 图片 (*.gif)`，默认文件名 `Record_时间戳.gif`），取消对话框回退默认目录，取消录制丢弃临时文件；CLI 默认 `图片\SnowShot\Record_时间戳.gif` 或 `--output` 指定路径；托盘气泡标题「SnowShot GIF 录制完成」
- 实测（2560×1440，`record_target` 640×360 每 80ms 全画面变化）：10fps 录 3 秒 = 30 帧槽 / 29 张图 / 890KB，编码 5.1ms/帧（抓帧 44.5ms 由桌面合成决定）；含静态背景的 1400×600 区域录 2 秒 = 20 张差分帧，Pillow 13 独立解码确认静态区域逐帧不变、总时长 2000ms；静止画面录 2 秒 = 1 张图 + 2000ms 延迟，52KB；Pillow 解码校验帧数、delay 总和与合成像素全部正确；隔离环境 GUI 验证「GIF 录制中」控制条、另存为对话框预填 `.gif` 文件名、Esc 取消回退默认目录、录制中 Esc 取消退出码 2 且无残留文件

## 持续集成与发版

- **CI**（`.github/workflows/ci.yml`）：推送到 `main` 或提交 PR 时，在 `windows-latest` 上依次执行 `cargo clippy --release --all-targets`、`cargo build --release --all-targets`、`cargo test --release`，并把便携版 `snowshot.exe` 上传为构建产物（Actions → Artifacts）
- **Release**（`.github/workflows/release.yml`）：推送 `v*` 标签（或在 Actions 里手动触发并填标签）时，先校验标签与 `Cargo.toml` 的 `version` 一致，再跑单测、构建 release、打包 `SnowShot-<版本>-windows-x64.zip`（含 `SnowShot.exe`、`README.md`、`LICENSE`）以及独立的 `SnowShot.exe` 与 `SHA256SUMS.txt`，最后自动创建 GitHub Release（发布说明由 GitHub 自动生成）
- 发新版步骤：

  ```bash
  # 1. 把 Cargo.toml 的 version 改成新版本号（如 0.8.1）并提交
  git add -A && git commit -m "release: v0.8.1"
  # 2. 打标签并推送，Release 工作流自动发版
  git tag v0.8.1
  git push origin main --tags
  ```

## 构建与测试

```bash
cargo test                   # 83 个单测（另有 2 个 ignored 性能基准 bench_overlay_redraw / bench_scroll_capture）：几何 / 模型变换 / 撤销栈 / 配置 / CLI / 渲染导出 / 贴图缩放 / BGRA 向量化与局部转换 / 滚动拼接（含吸顶栏、小动画、快速跳转恢复、跨线程移交）/ OCR 文本整理 / 录屏 NV12（RGBA/BGRA 一致性）、码率、QP 与时长格式化 / 录屏移动与唯一保存路径 / 录屏格式与 GIF 帧率解析 / GIF 编码器（LZW 往返与字典重置、中位切分量化、帧差包围盒、带透明合成的完整 GIF 解码与时间轴校验）/ 主题色与缓动函数 / 属性栏布局与样式变体渲染 / 样式条按工具显示与宽度自适应 / 橡皮擦光标位图与光标创建 / 图钉图标轮廓 / 工具条与选区右对齐 / 逻辑→物理缩放绘制 / 窗口预选裁剪与 z-order 选取 / 辅助线放大镜与颜色格式 / 配置规范化
cargo build --release        # 产物：target/release/snowshot.exe
cargo build --release --examples   # 冒烟驱动、测试靶程序与 MP4 解码校验工具
```

依赖：`windows-sys`（Win32）、`windows`（WinRT OCR + Media Foundation H.264/MP4 编码与解码校验）、`tiny-skia`（2D 光栅化 + PNG）、`serde`/`serde_json`。

## 命令行用法（供 Lightbox 等宿主调起）

```
snowshot.exe [选项]

  -o, --output <PATH>     结果写到指定路径：图片模式为 PNG；--ocr 模式为 UTF-8 文本文件
      --copy[=BOOL]       完成后写入剪贴板（省略 BOOL 等于 true；默认取 config.json）
      --no-copy           完成后不写剪贴板
      --save / --no-save  是否保存到默认截图目录（默认取 config.json）；指定 --output 时忽略
      --fullscreen        不弹覆盖层，直接截取整个虚拟桌面（所有显示器）
      --primary           不弹覆盖层，直接截取主显示器
      --region            交互框选（默认）
      --scroll            交互框选后自动开始长截图（滚动拼接）
      --mode <MODE>       region | fullscreen | primary | scroll
      --ocr               文字识别：输出识别文本而非图片（配合 --output 写文件，否则打印到 stdout）
      --record            录屏（仅画面无声音，默认 H.264 MP4）：交互框选后自动开始；Enter/✓ 结束，Esc/✕ 取消
      --gif               录屏输出 GIF（等价于 --record --format gif；默认 10fps，无声音）
      --format <FMT>      录屏格式：mp4（默认）| gif
      --fps <N>           录屏帧率（MP4 默认 20，GIF 默认 10 且上限 30；范围 5–60）
      --duration <SEC>    录屏时长上限（秒，0 = 不限）；到点自动保存
      --encoder <MODE>    录屏编码器：auto（默认，优先硬件编码器，画质更好）| software（强制软件编码）
      --qp <N>            录屏恒定 QP（1–51，默认 10，越小越清晰/体积越大；0 = 关闭恒定 QP）
      --mode <MODE>       region | fullscreen | primary | scroll | record
      --pin               完成后把图片贴到屏幕上；关闭贴图后进程才退出（--scroll 亦可配合）
  -h, --help / -V, --version
```

**退出码**：`0` 成功 · `1` 参数错误 · `2` 用户取消（Esc / 右键 / ✕ / 关闭窗口） · `3` 抓屏、识别、导出或写入失败。

Electron（Lightbox）集成示例：

```js
const exe = app.isPackaged
  ? path.join(process.resourcesPath, 'snowshot', 'snowshot.exe')
  : path.join(__dirname, '../vendor/snowshot/snowshot.exe');

// 普通截图：交互框选 → 结果直接落到宿主指定的临时文件
spawn(exe, ['--region', '--output', outPath, '--no-copy'], { windowsHide: true })
  .on('exit', (code) => {
    if (code === 0) addToLightbox(outPath);   // 成功
    else if (code === 2) { /* 用户取消 */ }    // 取消
    else { /* 3 = 失败 */ }
  });

// 长截图：用户框选区域后滚动目标窗口，点 ✓ / Enter 完成，进程立即退出
spawn(exe, ['--scroll', '--output', longPng, '--no-copy'], { windowsHide: true });

// 录屏（无声音）：框选区域后开始录制，点 ✓ / Enter 结束，MP4 直接落到 out.mp4
spawn(exe, ['--record', '--output', outMp4, '--fps', '20', '--duration', '30'], { windowsHide: true });

// 文字识别：框选文字区域后 Enter，识别文本写到 txt（或去掉 --output 读 stdout）
spawn(exe, ['--region', '--ocr', '--output', textFile, '--no-copy'], { windowsHide: true });

// 整屏 OCR：不弹界面，直接输出文本
spawn(exe, ['--primary', '--ocr', '--no-copy'], { windowsHide: true }); // stdout = 识别文本
```

- 非交互截全屏：`snowshot.exe --fullscreen --output C:\tmp\shot.png --no-copy`
- 钉在屏幕上给用户看：`snowshot.exe --fullscreen --pin` 或 `snowshot.exe --scroll --pin`（贴图关闭后退出 0）
- 打包时把 exe 放到 `extraResources`（不要进 asar）；宿主调用时建议总是显式传 `--output` 与 `--copy=false` 以屏蔽全局配置影响
- OCR 依赖系统已安装 OCR 语言包（Windows 设置 → 时间和语言 → 语言和区域 → 语言选项 → 光学字符识别）；缺失时返回退出码 3 并在 stderr 说明

## 托盘模式使用

1. 双击 `snowshot.exe`（无参数）→ 托盘出现图标并注册热键（无主窗口）。
2. 按 `F1`、单击托盘图标，或再次运行 exe → 进入截图覆盖层。
3. 拖出选区 → 工具条弹出 → 选工具绘制 → `Enter` 完成（剪贴板 + `图片\SnowShot\Shot_时间戳.png` + 历史记录）。
4. 托盘右键 → 「长截图（选区后滚动自动拼接）」→ 框选滚动区域 → 滚动目标窗口 → ✓ / `Enter` 完成（结果保存、记入历史并自动贴图预览）。
5. 托盘右键 → 「录屏（选区后开始，无声音）」→ 框选区域 → 录制中可暂停/继续 → ✓ / `Enter` 完成（保存 MP4 并弹托盘通知）；✕ / `Esc` 取消并删除文件。
6. 框选后点工具条 GIF 按钮 → 直接开始 GIF 录制（10fps，控制条显示「GIF 录制中」）→ ✓ / `Enter` 完成并保存 `.gif`；✕ / `Esc` 取消并删除临时文件。
7. 退出：托盘右键 → 退出（会一并关闭贴图窗口；若正在录制会先取消并清理临时文件）。

| 操作 | 说明 |
|---|---|
| 窗口预选 | 未开始拖动时鼠标移到窗口上出现高亮框与尺寸徽标，单击选中整个窗口；直接按住拖动则转为自由框选 |
| 放大镜 / 取色 | 按住 `Alt`（或 `guides: "always"` 常显）在光标旁显示放大镜与色值：`Shift` 切换 RGB / HEX / HSL / HSV，`C` 复制色值并退出，`Alt+C` 复制坐标，`W A S D` 1px 微移采样点 |
| 辅助线 | 与放大镜同开关：鼠标十字线、选区边界延伸线、选区中心线；`guides_thirds: true` 叠加三分线 |
| 键盘快捷键 | `Enter` / `Ctrl+C` / `Ctrl+S` 完成，`Ctrl+T` 贴图，`Ctrl+A` 选中当前屏幕（再按全选），`Shift+1…0` 切换工具，`Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` 撤销重做 |
| 微调选区 | 方向键移动 1px、`Shift+方向键` 10px（标注跟随）；在选区上滚轮以中心缩放；在选区外单击扩展到点击位置、拖动则新开选区 |
| 框选 | 未选中区域时按住左键拖动；选区外拖动可重新框选 |
| 调整选区 | 选「选择」工具（默认）：拖边/角缩放，拖选区内部移动（标注跟随），双击选区内部=完成 |
| 切换工具 | 点击工具条按钮（选中态高亮蓝色）：选择、矩形、椭圆、直线、箭头、画笔、高亮、马赛克、文字、序号、橡皮 |
| 线宽 | 工具条下方样式条左侧的圆点：2 / 4 / 8 px，点击即切换（当前档蓝色高亮）；仅矩形 / 椭圆 / 直线 / 箭头 / 画笔 / 荧光笔显示 |
| 颜色 | 样式条里的 6 个色块：蓝 / 绿 / 琥珀 / 灰 / 白 / 红，点击即切换（当前色带浅色底框）；文字 / 序号只显示色块，选择 / 马赛克 / 橡皮不显示样式条 |
| 序号 / 橡皮 | 序号单击放置（自动取最大编号 +1）；橡皮在标注上拖动整条删除，每次删除可单独撤销（选中橡皮时鼠标变为橡皮擦光标） |
| 输入文字 | 选 `T` 工具 → 在选区内点击 → 输入 → `Enter` 提交 / `Esc` 取消本次输入 |
| 撤销 / 重做 | `Ctrl+Z` / `Ctrl+Shift+Z` 或 `Ctrl+Y`，或工具条 ↶ ↷ |
| 长截图 | 工具条「长截图」按钮：收起覆盖层进入滚动拼接；`Enter`/✓ 完成，`Esc`/✕/右键取消 |
| 录屏 / GIF | 工具条摄像机按钮录 MP4（默认 20fps）；其右侧「GIF」按钮录 GIF（默认 10fps）；都会收起覆盖层进入录制，`Enter`/✓ 完成，`Esc`/✕ 取消 |
| 文字识别 | 工具条「OCR」按钮：识别选区文字并弹出结果窗口（复制文本 / 关闭） |
| 录屏 | 工具条「录屏」按钮：收起覆盖层开始录制；`Enter`/✓ 保存，`Esc`/✕/右键取消；控制条可暂停/继续 |
| 完成 / 取消 | `Enter`、双击选区、`Ctrl+C`、✓ 按钮 / `Esc`、右键、✕ 按钮 |
| 贴图 | 工具条图钉按钮：完成并钉在屏幕上 |

> `F1` 若被其他软件（如 SnowAir）占用，日志会记录 `RegisterHotKey failed`；改 `config.json` 里的 `hotkey` 后重启即可（支持 `F1`–`F24`、单个字母、`PrintScreen`）。

## 配置 `%APPDATA%\SnowShot\config.json`

```json
{
  "hotkey": "F1",
  "save_dir": "",
  "copy_to_clipboard": true,
  "save_to_file": true,
  "text_size_px": 22.0,
  "history_limit": 30,
  "record_encoder": "auto",
  "record_qp": 10,
  "record_format": "mp4",
  "record_gif_fps": 10,
  "guides": "alt",
  "magnifier_zoom": 11,
  "guides_thirds": false
}
```

- `save_dir` 留空 = `%USERPROFILE%\Pictures\SnowShot`；首次运行自动生成配置文件。
- `record_encoder`：录屏编码器，`"auto"`（默认，允许使用硬件编码器，画质更好）或 `"software"`（强制 Microsoft 软件编码器，画质较低但兼容性最好）。
- `record_qp`：录屏恒定 QP，默认 `10`（1–51，越小越清晰、动态画面体积越大；`0` 关闭恒定 QP 回到纯码率 VBR）。
- `record_format`：录屏默认格式，`"mp4"`（默认）或 `"gif"`；托盘「录屏」与工具条录屏按钮使用该默认值，托盘「录制 GIF」与 CLI `--gif` / `--format` 可单次覆盖。
- `record_gif_fps`：GIF 录制帧率，默认 `10`（有效范围 5–30，越界回退 10）。
- 界面缩放：默认跟随显示器 DPI（100% / 150% / 200% → 1.0 / 1.5 / 2.0）；可用环境变量 `SNOWSHOT_UI_SCALE`（0.75–4.0，如 `1.5`）强制指定，对工具条、样式条、属性栏、提示条、选区装饰、长截图 / 录屏控制条生效。
- `guides`：辅助线 + 放大镜显示方式，`"alt"`（默认，按住 Alt 显示）、`"always"`（始终显示）或 `"off"`（关闭）。
- `magnifier_zoom`：放大镜放大倍数（4–20，默认 `11`，越界回退 11）。
- `guides_thirds`：辅助线显示时是否在选区内画三分法九宫格（默认 `false`）。
- 仅想复制不落盘：`"save_to_file": false`（截图仍会存入 `history\` 供托盘「最近截图」复制）。
- `history_limit`：历史条数上限，`0` 关闭历史；掉出列表且位于 `history\` 内的存档会被清理，用户目录里的原图不会被删。
- 日志：`%APPDATA%\SnowShot\snowshot.log`。

## 代码结构

| 文件 | 职责 |
|---|---|
| `src/main.rs` | 入口：DPI 感知、CLI/托盘分流、单实例互斥体、控制窗口、托盘与历史子菜单、全局热键、CLI 退出码 |
| `src/cli.rs` | 命令行解析、帮助文本、退出码常量、进程级 `RunOptions`（复制/保存/输出/贴图/滚动/OCR） |
| `src/overlay.rs` | 覆盖窗口会话：框选/调整、工具交互、按工具切换光标（橡皮擦用自绘光标）、PixPin 风格交互（Alt 放大镜取色与辅助线、WASD/Shift/C/Alt+C 取色按键、方向键微移选区、滚轮缩放选区、选区外单击扩展、Shift+数字工具快捷键、Ctrl+A/S/T、IME VK_PROCESSKEY 还原）、工具属性栏与按工具记忆的样式、按需显示的样式条（仅显示当前工具用到的线宽/色块，切换时 150ms 淡入上滑）、标注跟随选区、舞台缓存与脏矩形局部刷新、空闲停表、文字子窗口、`CloseAction` 分发（完成/取消/滚动/OCR/录屏/GIF） |
| `src/scroll.rs` | 长截图：纯逻辑 `Stitcher`/`Matcher`（变化掩码、静态带/吸顶栏跳过、画布落点唯一性校验、接缝覆盖、双向滚动、回滚去重、上限）+ 控制条/边框条窗口（含 ▶/⏸ 自动滚动按钮）、后台抓帧/拼接工作线程（`ScrollWorker`，复用 `CaptureSurface` + 向量 BGRA→RGBA，结果队列交回 UI）、UI 定时排空结果、自动滚动驱动（窗口定位 + 滚轮投递/SendInput 回退 + 闭环调速 + 到底判定）、按键轮询、收尾投递 |
| `src/record.rs` | 录屏：BGRA/RGBA→NV12 转换、位率、时长格式化、格式/帧率解析纯函数 + Media Foundation `IMFSinkWriter` H.264/MP4 工作线程（High profile、0.30 bpp、2s GOP、恒帧率、补帧、帧节拍诊断、暂停、取消）与 GIF 工作线程（复用 `CaptureSurface` + `swap_rb` → `GifWriter`）+ 保存对话框（按格式切换过滤器/扩展名）与文件移动/重名回退 + 控制条窗口与收尾（托盘通知 / 退出清理） |
| `src/gif.rs` | 自研无依赖 GIF89a 动画编码器：流式写出、与上一帧差分（包围盒 + 透明索引 + disposal 1）、5-bit 直方图中位切分调色板与 15-bit 查表量化、LZW（开放寻址哈希 + 子块）、1/100 秒精确时间轴；含测试用 GIF/LZW 解码器做全链路校验 |
| `src/ocr.rs` | OCR：WinRT `Windows.Media.Ocr` 识别（工作线程 MTA、语言选择、超限缩放、CJK 空格整理）、结果窗口、文本投递 |
| `src/deliver.rs` | 共享投递：剪贴板 / 指定路径或默认目录 PNG / 历史 / 贴图 |
| `src/pin.rs` | 贴图窗口：置顶无边框、拖动、滚轮缩放、× / 双击 / Esc 关闭、右键菜单（复制、另存为） |
| `src/history.rs` | `history.json` 读写、去重、上限裁剪、仅清理历史目录内存档 |
| `src/render.rs` | tiny-skia 绘制：全部形状（按 `ShapeStyle` 渲染填充/圆角/虚线/双头箭头/方头/透明度/块大小/字号与加粗）、马赛克、文字蒙版、序号圆牌、橡皮命中测试、SSE2 快速压暗、选区框/手柄/尺寸徽标、平面面板（纯色底 + 1px 描边）、三组式工具条（细线矢量图标 + 全高分隔线）/ 按需显示的样式条（`style_spec` 决定各工具显示线宽圆点与/或圆角色块，`layout_style_bar` 按需计算宽度并返回 `Option`，`hit_style_bar` / `draw_style_bar`）/ 工具属性栏（规格、布局、命中、带三角的平面气泡）、辅助线与放大镜取色面板（`draw_guides` / `draw_magnifier` / `ColorFormat` 四格式颜色换算）、AVX2/SSE2 `to_bgra` 与紧凑矩形转换、矩形拷贝 / 形状边界 / 哈希、导出裁剪、重采样 |
| `src/capture.rs` | GDI `BitBlt` 抓屏（单次截图 `capture_screen` + 录屏/长截图共用的可复用 `CaptureSurface` DIB 表面）、剪贴板 `CF_DIB` / `CF_UNICODETEXT`、PNG 保存、时间戳 |
| `src/window_pick.rs` | 窗口预选检测：`EnumWindows` 按 z-order 取光标下最上层窗口（排除本进程 / 不可见 / 最小化 / cloaked / 点击穿透 / shell 窗口），`DWMWA_EXTENDED_FRAME_BOUNDS` 去阴影边距并裁剪到虚拟屏幕；`monitor_rect_at` 取光标所在显示器矩形（Ctrl+A）；纯函数 `client_rect` / `pick_hover` 带单测 |
| `src/cursor.rs` | 自绘鼠标光标：tiny-skia 栅格化橡皮擦图标（直通 alpha BGRA + 1bpp 掩码）→ `CreateIconIndirect` 32bpp alpha 光标，按系统光标尺寸渲染并带单测与预览图
| `src/text.rs` | GDI `DrawTextW` 光栅化为 alpha 蒙版（中文字体回退、400/600 字重、两级零分配查找的线程内缓存） |
| `src/theme.rs` | 视觉令牌与动效辅助：表面/描边/文字/强调色、语义色、圆角、`with_alpha`/`mix`、`ease_out_cubic`/`approach`/`pulse` |
| `src/model.rs` | 形状数据模型（含 Line/Highlight/Number 与 `ShapeStyle`：填充/圆角/虚线/箭头/笔触/透明度/块大小/序号与文字尺寸）、仿射变换、快照式 `ShapeStore` 撤销/重做 |
| `src/geom.rs` | 纯几何：矩形规范化、包含、手柄命中、移动/缩放限幅 |
| `src/config.rs` | 配置解析、默认值、容错与热键解析 |
| `examples/drive_overlay.rs` | 冒烟驱动：向覆盖层/滚动控制条投递消息，按脚本完成框选、绘制、悬停（`move:x,y`）、滚动、点击 ✓ 等 |
| `examples/scroll_target.rs` / `ocr_target.rs` / `record_target.rs` | 测试靶窗口：确定性的可滚动长内容（支持 `WM_VSCROLL` 与 `WM_MOUSEWHEEL`，`SCROLL_TARGET_IGNORE_POSTED=1` 模拟忽略投递滚轮的应用）/ 大号中英文文字 / 动态彩色画面 |
| `examples/png_crop.rs` / `png_probe.rs` | 调试小工具：裁剪 PNG、读取指定像素颜色（校验拼接结果） |
| `examples/image_target.rs` / `png_psnr.rs` | 画质探针：把 PNG 1:1 显示为置顶窗口（`TARGET_SCROLL=1` 时每 100ms 滚动 12px，用于动态画质测试）/ 计算两张 PNG 的 RGB 与亮度 PSNR、梯度锐度（校验录屏编码质量） |
| `examples/mp4_frame.rs` | 调试小工具：用 Media Foundation SourceReader 解码 MP4 指定帧存为 PNG（校验录屏） |

### 冒烟测试（无物理鼠标）

```bash
export APPDATA=%CD%\.smoke\appdata       # 隔离真实配置

# 长截图：启动靶窗口 → CLI 滚动模式 → 驱动脚本框选、滚动 10 次、点 ✓
.\target\release\examples\scroll_target.exe &
.\target\release\snowshot.exe --scroll --output .smoke\out\long.png --no-copy &
.\target\release\examples\drive_overlay.exe --sel 450,130,950,450 wait:600 vscroll:10 wait:600 scroll_done

# OCR：文字靶窗口 → 框选 → Enter → 文本写入文件
.\target\release\examples\ocr_target.exe &
.\target\release\snowshot.exe --region --ocr --output .smoke\out\ocr.txt --no-copy &
.\target\release\examples\drive_overlay.exe --sel 110,110,960,420 enter

# 录屏：动态靶窗口 → 框选 → 录 2 秒自动停 → 解码校验一帧
.\target\release\examples\record_target.exe &
.\target\release\snowshot.exe --record --output .smoke\out\rec.mp4 --fps 15 --duration 2 &
.\target\release\examples\drive_overlay.exe --sel 450,130,950,430 record wait:3400
.\target\release\examples\mp4_frame.exe .smoke\out\rec.mp4 .smoke\out\frame0.png 0
```

驱动命令列表见 `examples/drive_overlay.rs` 顶部注释。

## 渲染与拼接管线说明

```
覆盖层: base(Pixmap 冻结桌面) ─copy─▶ frame
        frame: 标注(含拖拽/选区变换预览) → 选区外压暗 → 选框/手柄 → 工具条 → 样式条 → 属性栏 → 提示
        frame → to_bgra → StretchDIBits(hwnd DC)
完成:   base.clone_rect(选区) + 标注平移重绘 → deliver(剪贴板/PNG/历史/贴图)

长截图: 工作线程每 50ms CaptureSurface.grab(区域) → swap_rb(BGRA→RGBA) → Stitcher.push_frame → 结果队列 → UI 排空刷新状态
        抽样画像(cols≤320) + 与上一帧对比的变化掩码；顶部/底部静态带跳过并对接吸顶/吸底栏
        位移估计：变化点稀疏采样粗搜(-80%h..+80%h) → 前 2 候选 ±2 精搜（容差 6，去最差 10% 行）→ 唯一性检查
        落点：以画布抽样亮度为准，预测 ±win 扫描 → 逐行细化 → 与远处候选取舍（重复图案拒绝，平手取近预测）
        画布增长：裁掉重叠条后用新帧覆盖追加/前置（接缝由最新帧赢）；吸顶/吸底栏不计入内容范围
        无位移 → Unchanged；在动但放不下 → TooFast（保留基线，连续 10 帧后几何接续）；纹理不足 → Blank；超限 → Full
        结束: canvas(RGBA) → Pixmap → deliver(自动贴图预览)

录屏(MP4): worker CaptureSurface.grab → bgra_to_nv12 → IMFSinkWriter(H.264/MP4) → Finalize
录屏(GIF): worker CaptureSurface.grab → swap_rb(BGRA→RGBA) → GifWriter.add_frame(差分包围盒 + 中位切分调色板 + LZW) → finish
```

## 已知限制

- 仅 Windows x64；抓屏用 GDI BitBlt，HDR 屏色彩可能偏差（后续换 DXGI Desktop Duplication / WGC）
- 每帧全屏 CPU 重绘（高分辨率下拖拽约 20–40 ms 一帧，释放模式可用；后续做脏矩形 / GPU）
- 长截图：只做垂直拼接（不支持水平长截图）；捕获区域被其他置顶窗口遮挡时会拼入遮挡内容；区域占满整屏高度时控制条会覆盖区域顶部一段（要彻底解决需要 WGC 排除自身窗口）；吸顶/吸底栏需连续多帧稳定后才会被识别，滚动刚开始的一两帧仍按普通内容处理
- 长截图自动滚动：按滚轮方式驱动（不是 UIA 按滚动位置），依赖目标应用响应滚轮；自动滚动过程中用户手动滚轮不会自动接管（需要先点 ⏸ 暂停）；目标窗口完全没有滚轮交互（如自绘滚动条且不响应滚轮）时无法自动滚动，可手动滚动
- OCR：依赖系统 OCR 语言包（缺失会提示并返回失败）；引擎对 `ll`/`II` 等易混字形可能误识别；结果窗口不支持缩放/另存（用「复制文本」或 CLI `--output`）
- 文字仅单行；贴图仅整体缩放，无角点手柄 / 透明度 / 旋转；输出仅 PNG（`--output` 扩展名不会被转换）
- 录屏：仅画面无声音；只能先框选区域录制（录全屏请把选区拖满整屏）；抓屏仍为 GDI（CPU 占用较高、HDR 屏偏色、不含硬件光标）；Windows N/KN 版默认没有 Media Foundation H.264 编码器，需安装 Media Feature Pack；录屏不进图片历史/贴图
- GIF 录制：仅 256 色（渐变有色带、无抖动），不支持半透明；全画面持续变化或视频类内容体积明显大于 H.264（适合小区域操作演示）；帧率上限 30fps（GIF delay 以 10ms 为单位）；无音频
- 录屏画质：默认走硬件 H.264 编码器并启用恒定 QP（`record_qp` 默认 10）；`--encoder software` / 无硬件编码器时画质明显偏低且不认恒定 QP；恒定 QP 下动态画面码率随内容浮动，由 8× 目标码率的 Peak 保险丝封顶，但仍可能比固定码率模式文件大；`--qp 0` 可回到纯码率模式；H.264 4:2:0 色度采样会让彩色小字边缘略有损失；若屏幕上应用本身处于缩放/放大状态（文字被系统拉伸），录下来同样会糊，属于显示端问题
- 高分屏：覆盖层工具条 / 样式条 / 属性栏 / 提示条 / 选区装饰与长截图、录屏控制条已随 DPI 缩放；OCR 结果窗、贴图窗关闭徽标等独立小窗仍为固定像素尺寸；标注文字 / 线宽 / 序号等按截图原始像素绘制，不随 DPI 放大（与图片分辨率一致）；混合 DPI 多屏时覆盖层取所在窗口的 DPI、控制条取系统 DPI
- 窗口预选（0.9.0）：只识别顶层窗口，不做窗口内控件 / 子区域识别；多个置顶窗口重叠时取 z-order 最上层（与画面一致）；个别全屏自绘 shell / 启动器窗口可能按普通窗口整体高亮；覆盖层打开瞬间的高亮取系统光标位置
- 无二维码识别（后续继续）；放大镜取色与辅助线已由 0.10.0 提供

## 后续可选方向

- 长截图增强（参考 SnowAir 的后续项）：UIA ScrollPattern 按位置匀速滚动与「手动滚轮自动接管」、侧栏长图预览与悬停/拖动查看、完成后二次裁剪与长图标注、WGC 排除自身遮罩/悬停放大镜（同时解决控制条覆盖区域的问题）、抓帧/拼接线双线程与停稳后补清晰帧
- 录屏增强：WGC/D3D11 抓帧（光标、窗口/显示器级）、系统声/麦克风、全屏一键录制；GIF 抖动/全局调色板与可选颜色数；放大镜与取色器、二维码识别、滚动自动驱动、窗口级截图（`--window`）

## 许可

MIT。交互设计参考 SnowAir（Apache-2.0），代码全部为本项目原创。
