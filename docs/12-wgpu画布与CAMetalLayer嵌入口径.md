# 12 · wgpu 画布与 NSView/CAMetalLayer 嵌入口径（T0030）

实现：`crates/hgis-render/src/canvas.rs`（wgpu 初始化、表面配置、清屏呈现、尺寸/DPI、帧统计）、`crates/hgis-render/src/stats.rs`（纯逻辑帧率计时器与统计）、`crates/hgis-ffi/src/canvas.rs`（UniFFI 桥接 `RenderCanvas`/`CanvasInfo`/`CanvasFrameStats`/`CanvasSize`）、`apps/HGIS/Sources/HGISKit/MapCanvasView.swift`（`MapCanvasView`、`MapCanvasRepresentable`、`CanvasTelemetry`）、`apps/HGIS/Sources/HGISKit/AppShellView.swift`（地图页接入画布与状态栏遥测）。

> 依赖：`hgis-render` 新增 `wgpu 26`（`default-features = false, features = ["metal", "std", "wgsl", "parking_lot"]`，仅启用 Metal 后端）。分层不变（外部依赖不计入内部层级，`cargo xtask layering` 通过）。

## 1. 架构与边界

- **Swift 只负责创建并持有 `CAMetalLayer`**（`NSView` 后备层），把层指针（`Unmanaged.passUnretained(layer).toOpaque()`）经 UniFFI 传给 Rust；
- **Rust/wgpu 负责全部 GPU 状态**：`wgpu::Instance`（Metal 后端）→ `SurfaceTargetUnsafe::CoreAnimationLayer(layer)` 创建 `Surface` → 请求适配器（`HighPerformance`，兼容表面）→ 请求设备/队列 → 选择表面格式/呈现模式/Alpha 模式 → `surface.configure`；
- 渲染循环在 Rust：`get_current_texture` → 创建视图 → `CommandEncoder` → `RenderPass`（`LoadOp::Clear` 清屏）→ `queue.submit` → `frame.present()`；
- Swift 侧 `CADisplayLink` 逐帧调用 `RenderCanvas.renderFrame()`，仅每 6 帧（约 10Hz）读取一次 `info()` 刷新 SwiftUI 遥测，避免高频状态刷新。

## 2. Rust 画布（`hgis_render::canvas::CanvasRenderer`）

### 2.1 初始化

`CanvasRenderer::new(layer: *mut c_void, width_points, height_points, scale_factor) -> Result<Self>`（`unsafe`，调用方保证层指针有效）：

1. 校验层指针非空、尺寸/缩放因子有限（见 `physical_size`）；
2. 物理尺寸 = `round(points × scale)`，最小 1 像素、饱和到 `u32::MAX`，并钳制到 `adapter.limits().max_texture_dimension_2d`；
3. `InstanceDescriptor { backends: Backends::METAL, ..Default::default() }`；
4. `create_surface_unsafe(SurfaceTargetUnsafe::CoreAnimationLayer(layer))`；
5. `request_adapter` / `request_device` 通过内置 `block_on`（std `Wake` + 线程 park，无异步运行时依赖）驱动；设备请求 `Features::empty()`、`Limits::default()`、`MemoryHints::Performance`、`Trace::Off`；
6. 表面能力选择：
   - 格式：优先 `Format::is_srgb()` 的格式（如 `Bgra8UnormSrgb`），否则 caps 首个格式；
   - 呈现模式：优先 `PresentMode::Fifo`（垂直同步），否则 caps 首个；
   - Alpha：优先 `CompositeAlphaMode::Opaque`，否则 caps 首个；
   - `desired_maximum_frame_latency = 2`，`usage = RENDER_ATTACHMENT`，`view_formats = []`；
7. `surface.configure(&device, &config)`；默认清屏色 `DEFAULT_CLEAR_COLOR = [0.075, 0.11, 0.16, 1.0]`。

### 2.2 尺寸与 DPI 变化

- `resize(width_points, height_points, scale_factor) -> Result<SurfaceInfo>`：重新计算物理尺寸并钳制到设备上限；更新 `scale_factor`；仅当物理宽高变化时更新 `config` 并 `surface.configure`（计入 `size_reconfigures`），否则只更新缩放因子；
- `physical_size(width_points, height_points, scale_factor) -> Result<(u32, u32)>`：
  - 宽高须有限且 `>= 0`，缩放因子须有限且 `> 0`，否则 `HgisError::InvalidInput`；
  - `round(points × scale).max(1)`，0 尺寸钳制 1 像素（窗口最小化/初始零尺寸不触发表面配置 panic）；
  - 极大值饱和到 `u32::MAX`，配置时再按设备上限钳制；
- 明确 0 尺寸不报错、不崩溃：Swift 侧在无有效尺寸时跳过创建/同步，Rust 侧最终兜底 1×1。

### 2.3 清屏呈现与错误恢复

`render_frame() -> Result<FrameStats>`：

1. `surface.get_current_texture()`；遇到 `SurfaceError::Outdated | Lost`：
   - `note_outdated()` → `surface.configure` 重建交换链（`note_reconfigure()`）→ 重试；
   - 连续第二次仍 `Outdated/Lost` 时再重建一次并重试；仍失败则映射为 `HgisError::Internal`；
   - `Timeout`/`OutOfMemory` 等直接映射为 `Internal`；
2. `TextureViewDescriptor::default()` 创建视图；`CommandEncoderDescriptor { label: "hgis.canvas.clear" }`；
3. `RenderPassDescriptor`：单颜色附件 `RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: Operations { load: LoadOp::Clear(clear_color), store: StoreOp::Store } }`；`depth_stencil_attachment: None`、`timestamp_writes: None`、`occlusion_query_set: None`；
4. `queue.submit(Some(encoder.finish()))` → `frame.present()`；
5. 计时：`start = Instant::now()` 至提交/呈现返回的 CPU 耗时；`meter.note_presented()` 后 `meter.record_frame(start, cpu_time)` 生成帧统计并写入 `last_stats`。

其它方法：`set_clear_color(r,g,b,a)`（校验 0..=1 有限数）、`clear_color()`、`stats()`（未渲染时为零值统计，尺寸/缩放取当前值）、`surface_info()`、`size()`、`scale_factor()`、`adapter()`、`device()`、`queue()`（供后续绘制管线使用）。

`SurfaceInfo`：`adapter_name`、`backend`（`Metal`）、`format`、`present_mode`、`alpha_mode`、`width`、`height`、`scale_factor`、`max_texture_dimension_2d`。

### 2.4 帧率统计（`hgis_render::stats`）

- `FPS_WINDOW = 60`：`FpsMeter` 维护最近 60 个**正**帧间隔（同一时刻重复调用产生的零间隔忽略）；首帧无上一帧间隔 → 瞬时/平均/最小/最大 FPS 均为 0；
- `record_frame(start, cpu_time) -> FrameTiming`：
  - `frame_interval_ms = (start - prev_start) * 1000`；
  - `instant_fps = 1 / interval`；
  - `average_fps = 窗口间隔数 / 窗口总时长`；
  - `max_fps = 1 / 最小间隔`、`min_fps = 1 / 最大间隔`；
  - `frame_time_ms = cpu_time * 1000`；
- `FrameStats`：`frame_index`、`frame_time_ms`、`frame_interval_ms`、`instant_fps`、`average_fps`、`min_fps`、`max_fps`、`frames_presented`、`surface_outdated`、`size_reconfigures`、`width`、`height`、`scale_factor`；
- 计数器方法：`note_presented` / `note_outdated` / `note_reconfigure`；`reset()` 清空窗口与计数。

## 3. UniFFI 桥接（`hgis-ffi`）

- 记录类型：
  - `CanvasInfo { adapter, backend, format, present_mode, alpha_mode, width, height, scale_factor, max_texture_dimension_2d }`；
  - `CanvasFrameStats`（对应 `FrameStats` 全字段）；
  - `CanvasSize { width, height }`；
- 函数 `canvas_physical_size(width_points, height_points, scale_factor) -> Result<CanvasSize, FfiError>`；
- 对象 `RenderCanvas`（`Mutex<CanvasRenderer>`，UniFFI 对象 `Send + Sync`）：
  - 构造器 `RenderCanvas::new(layer_handle: u64, width_points, height_points, scale_factor) -> Result<Arc<Self>, FfiError>`：`layer_handle == 0` 报 `InvalidInput`；否则转 `*mut c_void` 调 `CanvasRenderer::new`；
  - `resize(...) -> Result<CanvasInfo, FfiError>`、`set_clear_color(r,g,b,a) -> Result<(), FfiError>`、`render_frame() -> Result<CanvasFrameStats, FfiError>`、`info() -> Result<CanvasInfo, FfiError>`、`stats() -> Result<CanvasFrameStats, FfiError>`；
  - `HgisError` 通过既有 `From<HgisError> for FfiError` 映射（`InvalidInput`/`Unsupported`/`Internal`）。

## 4. Swift 侧（`HGISKit`）

### 4.1 `MapCanvasView`（`@MainActor NSView`）

- 后备层：`wantsLayer = true` + `layer = makeBackingLayer()`，`makeBackingLayer()` 返回 `CAMetalLayer`（`isOpaque = true`、`framebufferOnly = true`、`presentsWithTransaction = false`、`displaySyncEnabled = true`）；
- Retina：`backingScaleFactor` 取 `window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 1.0`，写入 `metalLayer.contentsScale`，并以 `round(points × scale)` 传给 Rust；`drawableSize` 由 wgpu 按物理像素配置；
- 创建与释放：`viewDidMoveToWindow()` 中窗口非空且尺寸有效时创建 `RenderCanvas`（层指针 + 点尺寸 + 缩放），窗口为空时停止显示链接并置空 `renderer`（Rust 对象释放表面/设备）；
- 尺寸/DPI 监听：重写 `setFrameSize`、`layout`、`viewDidChangeBackingProperties`，调用 `syncSurfaceSize()`：更新 `contentsScale`、必要时创建渲染器、调用 `renderer.resize(...)`，并更新 `canvasInfo` 与遥测；
- 生命周期：`viewWillMove(toWindow: nil)` / `viewDidHide()` 停止 `CADisplayLink`；`viewDidUnhide()` 恢复尺寸同步与显示链接；
- 帧循环：`displayLink(target:selector:)` 加到主 RunLoop `.common` 模式；每帧调用 `renderFrame()`（即 Rust `render_frame`），每 6 帧（首帧立即）读取 `info()` 并更新 `telemetry`；
- 公开接口：`renderer`、`canvasInfo`、`lastError`、`telemetry`、`clearColor`、`setClearColor(r,g,b,a)`、`renderFrame() -> CanvasFrameStats?`、`hasValidSize`、`metalLayer`；
- 错误处理：初始化/尺寸/渲染/清屏失败均记录 `lastError` 与 `telemetry.errorMessage`，状态栏红字提示，不崩溃。

### 4.2 `MapCanvasRepresentable` 与 `CanvasTelemetry`

- `MapCanvasRepresentable(telemetry:)`：`NSViewRepresentable`，`makeNSView` 创建 `MapCanvasView` 并注入共享遥测对象；
- `CanvasTelemetry: ObservableObject`（仅主线程更新）：`@Published` 暴露 `averageFPS/instantFPS/frameTimeMS/width/height/scaleFactor/framesPresented/surfaceOutdated/sizeReconfigures/adapter/format/backend/errorMessage` 与 `isRendering`；
- `AppShellView`：`@StateObject private var telemetry`，地图页替换为 `MapCanvasRepresentable(telemetry:)`；`StatusBar` 显示 `画布: W×H @Sx`、`平均 FPS`、`帧耗时 ms`、`后端 · 适配器`，渲染错误时红字显示；其余页面保持占位。

### 4.3 链接与构建

- `Package.swift` 的 `HGISFFI` 目标增加 `.linkedFramework("Metal")`、`QuartzCore`、`CoreGraphics`、`Foundation`（wgpu Metal 静态库链接需要）；
- `cargo xtask gen-bindings` 重新生成 `apps/HGIS/Sources/HGISFFI/hgis_ffi.swift` 与 `apps/HGIS/Sources/hgis_ffiFFI/include/hgis_ffiFFI.h`；
- `./apps/HGIS/scripts/build.sh`、`./apps/HGIS/scripts/test.sh`、`packaging/build_app.sh` 均可重复执行。

## 5. 验证结果

- `cargo xtask ci` 全绿：187 项 nextest（新增 `hgis-render` 5 项：帧率计时器 3 项 + 物理尺寸/清屏颜色校验 2 项；`hgis-ffi` 2 项：物理尺寸记录与空句柄拒绝）；
- `./apps/HGIS/scripts/test.sh`：16 项 Swift 测试全部通过（新增「画布与 DPI」9 项：Retina 物理尺寸换算、非法输入错误映射、`CAMetalLayer` 后备层、清屏颜色缓存、遥测初始状态、空句柄拒绝、由 `CAMetalLayer` 初始化 wgpu 画布（`Metal` 后端、sRGB、Fifo、物理尺寸/缩放/尺寸变化）、离屏表面清屏呈现首帧并累积帧统计、真实 `NSWindow` 中挂载画布多次缩放并连续呈现无崩溃）；
- 手工运行打包后的 `build/HGIS.app`（debug）：窗口显示侧边栏 + 深蓝灰清屏画布，状态栏显示 `画布: 1,039×724 @1.0x  75.0 fps  帧 0.33 ms  Metal · Apple M6`（截图确认，无错误提示）。

> `xcodebuild` 说明：本机 xcodebuild 调用 SwiftPM 时触发 `sandbox-exec: sandbox_apply: Operation not permitted`（嵌套沙箱限制，T0003 同因），故构建与测试沿用 SwiftPM 脚本 `apps/HGIS/scripts/build.sh` / `test.sh` 与 `packaging/build_app.sh`；在正常 Xcode 环境可直接用 `xcodebuild -scheme HGIS -destination 'platform=macOS' build` 构建 SwiftPM 包。

## 6. 说明与限制

- 当前画布仅清屏呈现（后续 T0032/T0033/T0035 在同一 `CanvasRenderer` 的 `Device/Queue` 上接入点线面、栅格与场景绘制管线）；
- `RenderCanvas` 内部以 `Mutex` 串行化调用；建议在 UI 主线程调用 `render_frame`（Metal 层操作与显示链接同线程）；
- 遥测平均 FPS 为最近 60 个帧间隔的滚动平均；窗口静止时 SwiftUI 仍以显示链接频率调用，未做「脏标记按需渲染」（T0033 场景编译后接入）；
- 离屏/未挂载窗口的 `CAMetalLayer` 在本机也可完成清屏呈现（Swift 测试覆盖），但真实显示仍依赖窗口与显示器；
- 应用 `deployment target` 为 macOS 14（`NSView.displayLink(target:selector:)` 需要 macOS 14+），本地测试环境显示为非 Retina（`@1.0x`），Retina 路径通过物理尺寸换算与 Swift 测试验证。
