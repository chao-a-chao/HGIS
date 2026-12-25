# 27 · 渲染调度与性能 HUD 口径（T0037）

> 任务：T0037「渲染调度与性能 HUD」（M，依赖 T0034、T0035）。
> 交付：脏标记、按需渲染、帧预算、后台预取、帧率/批次/显存 HUD。
> 验收：空闲不耗电；手势期间稳定 60fps；HUD 数据与 Instruments 一致。
> 验证：`手工运行 HGIS + Instruments`（本任务进入 `review`，由人工按 §8 步骤验收）；自动化回归见 §7。

## 1. 模块与公开 API

| 位置 | 职责 |
| --- | --- |
| `crates/hgis-render/src/schedule/dirty.rs` | `DirtyReason`（Camera/Layers/Data/Style/Resize/Resource/Explicit）、`DirtyFlags`（位集、合并/移除/展开/中文标签） |
| `crates/hgis-render/src/schedule/budget.rs` | `FrameBudget`（目标帧间隔、CPU 预算、上传/请求/draw call 上限与校验）、`FrameBudgetState`（单帧消耗、限额尝试与超预算判定）、`DegradeAction`（正常→减少预取→降低 LOD→跳过标注） |
| `crates/hgis-render/src/schedule/prefetch.rs` | `ViewportPredictor`/`PrefetchPlan`（相机运动预测）、`PrefetchQueue<T>`（有界队列 + 工作线程 + 代次取消 + 结果回传）、`PrefetchResult`/`PrefetchStats` |
| `crates/hgis-render/src/schedule/hud.rs` | `HudSnapshot`（HUD 快照与多行文本）、`HudInputs`（外部注入栅格/LOD/文字/预取/显存）、`VramUsage`/`VramTracker`/`VramCategory`、`format_bytes` |
| `crates/hgis-render/src/schedule/mod.rs` | `RenderMode`（按需/连续）、`SchedulerConfig`、`FrameDecision`、`FrameOutcome`、`SchedulerStats`、`RenderScheduler` |
| `crates/hgis-render/src/schedule/tests.rs` | 8 项 CPU 单元测试（见 §7） |
| `crates/hgis-render/src/canvas.rs` | `CanvasRenderer` 集成：`render_if_needed`/`render_scene_if_needed`/`render_frame`/`render_scene_frame`、`set_render_mode`、`request_redraw`、`needs_frame`、`hud`/`set_hud_inputs`、`scheduler`/`scheduler_stats`；`resize`/`set_clear_color` 自动标脏；创建时首帧标显式脏 |
| `crates/hgis-render/src/primitives/renderer.rs`、`scene.rs` | `PreparedPrimitives::gpu_bytes()`（各 GPU 缓冲 `size()` 之和）、`SceneBatch::gpu_bytes()`、`CompiledScene::gpu_bytes()` |
| `crates/hgis-ffi/src/canvas.rs` | `RenderModeDto`、`CanvasHud`、`RenderCanvas::render_if_needed/request_redraw/set_render_mode/needs_frame/hud` |
| `apps/HGIS/Sources/HGISKit/MapCanvasView.swift` | 按需显示循环（`renderIfNeededFrame`、连续空闲暂停显示链接、空闲定时器、`requestRedraw`、`setRenderMode`）、`CanvasTelemetry.hud/hudText/showHUD` |
| `apps/HGIS/Sources/HGISKit/HudOverlay.swift` | SwiftUI HUD 叠加层（右上角等宽文本、不拦截鼠标） |
| `apps/HGIS/Sources/HGISKit/AppShellView.swift` | 地图页叠加 `HudOverlay`；工具栏「HUD」按钮切换显示 |

### 1.1 用法

```rust
use hgis_render::schedule::{FrameDecision, FrameOutcome, RenderMode, RenderScheduler};

let mut scheduler = RenderScheduler::new(SchedulerConfig::default())?;
scheduler.mark_reason(DirtyReason::Camera);
match scheduler.begin_frame(Instant::now()) {
    FrameDecision::Skip { next_poll_in } => { /* 空闲：不提交 GPU */ }
    FrameDecision::Render { reasons, degrade } => {
        // 按 degrade 调整预取/LOD/标注；按 scheduler.budget_state() 限额上传/请求
        let cpu_ms = render_frame();
        scheduler.end_frame(FrameOutcome { cpu_ms, draw_calls, ..Default::default() });
    }
}
```

画布层已封装为按需帧循环：

| 方法 | 说明 |
| --- | --- |
| `CanvasRenderer::render_if_needed()` | 按调度器决策渲染或跳过；空闲返回 `Ok(None)`（不获取表面、不提交 GPU、不呈现）；有缓存场景时重绘场景，否则清屏 |
| `CanvasRenderer::render_scene_if_needed(layers, camera)` | 轻量比较缓存场景（相机、图层数、ID/可见性/顺序/数据版本/符号/要素数），变化时标 `Camera|Layers` 脏并更新缓存，再走 `render_if_needed` |
| `render_frame()` / `render_scene_frame(layers, camera)` | 强制渲染（兼容旧路径，每帧都执行）；仍计入调度统计（`frames_rendered`，`last_reasons = Explicit`），不清除已有脏标记 |
| `set_render_mode(RenderMode)` / `render_mode()` | 切换按需/连续；切换时标 `Explicit` 脏，保证切换后重绘一次 |
| `request_redraw()` / `needs_frame()` | 显式标脏 / 是否还有待渲染工作 |
| `hud()` / `set_hud_inputs(HudInputs)` | 组装 HUD 快照 / 注入栅格、LOD、文字、预取与额外显存统计 |
| `scheduler()` / `scheduler_stats()` | 只读调度器与统计（模式、空闲、降级、渲染/跳过帧数、最近脏原因、预算消耗） |
| `resize(...)` / `set_clear_color(...)` | 尺寸/DPI 或清屏色实际变化时自动标 `Resize`/`Explicit` 脏 |

FFI `RenderCanvas` 同名方法：`render_if_needed() -> CanvasFrameStats?`、`request_redraw()`、`set_render_mode(mode: RenderModeDto)`、`needs_frame() -> bool`、`hud() -> CanvasHud`；旧 `render_frame()` 保留为强制渲染。

## 2. 脏标记与按需渲染

- **脏原因**（位集，`DirtyReason::bit()` 每原因一位）：

  | 原因 | 触发时机 |
  | --- | --- |
  | `Camera` | 相机平移/缩放/旋转/视口变化（`observe_camera` 预测到移动也会标记） |
  | `Layers` | 图层增删、顺序、可见性变化 |
  | `Data` | 图层数据版本变化 |
  | `Style` | 符号/样式/拉伸变化 |
  | `Resize` | 表面物理尺寸或 DPI 缩放因子实际变化（`CanvasRenderer::resize`） |
  | `Resource` | 后台预取结果待接入（`set_prefetch_pending(n>0)`）或资源上传完成 |
  | `Explicit` | 显式 `request_redraw`、模式切换、清屏色变化、首帧 |

- **帧决策**（`RenderScheduler::begin_frame(now)`）：
  - 连续模式 → 总是 `Render`（无脏时 `reasons` 为空集）；
  - 按需模式：`dirty` 非空或 `prefetch_pending > 0` → `Render`（仅因待接入资源触发时 `reasons = RESOURCE`）；否则 `Skip { next_poll_in: idle_poll_ms }`（默认 250ms），`frames_skipped += 1`、记录 `idle_since`，**不重置预算、不消耗任何 GPU 工作**；
  - `Render` 时清空脏、重置 `FrameBudgetState`、`frames_rendered += 1`、记录 `last_reasons`，返回本帧 `degrade`。
- **空闲不耗电**（Swift 侧）：
  - `MapCanvasView` 显示链接回调改调 `renderIfNeededFrame()`（Rust `render_if_needed`）；返回 `nil`（跳过）时累计 `idleSkipCount`；
  - 按需模式连续 **3 帧**空闲后 `suspendDisplayLinkForIdle()`：`CADisplayLink` 失效，改为 250ms `Timer`（RunLoop common）轮询 `needs_frame()`；轮询时若 `needs_frame()` 为真（后台结果/外部标脏）或切到连续模式，立即恢复显示链接并停定时器；
  - 恢复条件：`requestRedraw()`、`resize` 成功（标 `Resize` 脏）、`setClearColor` 成功（标 `Explicit` 脏）、`setRenderMode`、视图重新显示（`viewDidUnhide`）、`renderIfNeededFrame()` 返回统计；
  - 视图移出窗口/隐藏时停止显示链接与空闲定时器；
  - 空闲期间无 GPU 提交、无表面获取；主线程仅 4Hz 定时器唤醒检查 `needs_frame()`。
- **首帧**：`CanvasRenderer::new` 创建调度器后立即 `request_redraw()`，保证创建后第一帧按需渲染必定执行一次。

## 3. 帧预算与降级

- **`FrameBudget` 默认值**（`FrameBudget::default()`）：

  | 字段 | 默认 | 说明 |
  | --- | --- | --- |
  | `target_frame_ms` | `1000/60 ≈ 16.67` | 目标帧间隔（60fps） |
  | `cpu_budget_ms` | `8.0` | CPU 提交预算（场景编译/上传编码/绘制编码），须 ≤ 目标帧间隔 |
  | `max_uploads_per_frame` | `4` | 单帧最多上传/解码资源数 |
  | `max_requests_per_frame` | `16` | 单帧最多提交的后台预取/构建请求数 |
  | `max_draw_calls` | `2048` | 单帧 draw call 上限 |

  校验：所有数值有限且 > 0；`cpu_budget_ms ≤ target_frame_ms`；三个上限 ≥ 1。
- **单帧限额**（`FrameBudgetState`）：`try_upload(&budget)` 每次消耗 1 次上传额度（用尽返回 `false`）；`try_requests(&budget, n)` 额度不足时整体拒绝（不部分消耗）；`remaining_uploads/requests` 查询余额；`record_draw_calls/record_cpu_ms` 记录实际值；`uploads_exhausted/requests_exhausted` 判断是否用尽。上传/请求达上限属限额控制，**不视为超预算**。
- **超预算判定**（`end_frame(outcome)`）：`cpu_ms > cpu_budget_ms` 或 `draw_calls > max_draw_calls` 或 `uploads > max_uploads_per_frame` 或 `requests > max_requests_per_frame`（等于限额不算超）。`end_frame` 以报告值覆盖记录本帧实际消耗（即使超限也保留真实值供 HUD 显示）。
- **降级状态机**（`DegradeAction`，逐级加重）：

  | 级别 | 语义（`skip_prefetch` / `lower_lod` / `skip_labels`） |
  | --- | --- |
  | `None`（正常） | 不降级 |
  | `ReducePrefetch`（减少预取） | 停止新预取，只保留视口内请求 |
  | `LowerLod`（降低 LOD） | 用更粗层级/更少瓦片，优先保证帧率 |
  | `SkipLabels`（跳过标注） | 最高级降级，暂不绘制文字/标注 |

  - 连续 `degrade_after_frames`（默认 2）帧超预算 → 降一级并清零该连击（继续超预算则再 2 帧再降一级），到 `SkipLabels` 后饱和；
  - 连续 `recover_after_frames`（默认 30）帧未超预算 → 恢复一级并清零；回到 `None` 后不再累计；
  - 单次超预算后恢复不触发降级；
  - 统计：`over_budget_frames`、`degrade_events`、`recover_events`；`begin_frame` 返回本帧 `degrade`，调用方按 `skip_prefetch()/lower_lod()/skip_labels()` 调整预取、LOD 与标注。
- **强制帧**（`note_forced_frame`）：`render_frame`/`render_scene_frame` 走此路径，计入 `frames_rendered`、按报告值更新预算/降级，不清除脏标记（保留给后续按需帧）。

## 4. 后台预取

- **视口运动预测**（`ViewportPredictor::observe(camera, now) -> Option<PrefetchPlan>`）：
  - 采样相机中心与缩放（`scale`）；相邻采样间隔 `dt`：
    - 首次采样返回 `None`；`dt < 1ms` 忽略（防除零）；`dt > 1000ms` 视为停顿，重置基准与速度并返回 `None`；
  - 速度 `v = (center - last.center) / dt`（世界单位/秒）、缩放速率 `zr = ln(scale / last.scale) / dt`；指数平滑系数 `0.5`（首个有效样本直接取原始值）；
  - 屏幕速度 `|v| × scale`；静止阈值 `min_speed_px`（默认 4 px/s）；**平移或缩放任一变化**都会返回计划（`horizon_ms > 0` 且 `|zr| > 1e-6` 视为缩放中）；都静止返回 `None`；
  - 预测：`predicted_center = center + v × horizon`、`predicted_scale = (scale × exp(zr × horizon)).clamp(MIN_SCALE, MAX_SCALE)`、`direction = v / |v|`、`lead_world = |v| × horizon`、`speed_px_per_s = |v| × scale`；`horizon_ms = 0` 时预测中心即当前位置、提前量为 0；
  - 校验：`horizon_ms ∈ 0..=5000`、`min_speed_px` 有限且 ≥ 0；`reset()` 清空采样与速度。
  - `RenderScheduler::observe_camera(camera, now)`：调用预测器，返回计划且 `Some` 时标记 `Camera` 脏；`last_prefetch_plan()` 可读最近计划；`reset_motion()` 重置。
- **预取队列**（`PrefetchQueue<T>`）：
  - `new(workers, capacity)`：`workers ∈ 1..=8`、`capacity ∈ 1..=4096`（排队上限；结果队列上限 `max(16, capacity × 4)`）；
  - `submit(key, generation, task)`：队列满、已关闭或 `generation < min_generation` 时拒绝（`rejected += 1`）；成功 `submitted += 1` 并唤醒一个工作线程；
  - 工作线程：出队时跳过代次过期任务（`cancelled += 1`）；执行完成后若结果代次过期丢弃（`dropped += 1`），否则入结果队列（满则丢弃最旧结果，`dropped += 1`）；
  - `cancel_before(generation)`：提升最小代次，立即从排队队列与结果队列移除过期项（分别计入 `cancelled`/`dropped`）；
  - `try_recv()` / `drain()`：取回有效结果（`completed` 累计）；`stats()` 返回 `submitted/completed/dropped/rejected/cancelled/pending/inflight`；`Drop` 时置关闭标志、唤醒并 join 全部线程。
  - 该队列为通用基础设施：调用方为每次相机/数据变化递增代次，用于 LOD 瓦片后台构建或栅格窗口后台读取；渲染线程只做非阻塞提交与取回。

## 5. 性能 HUD

- **数据来源**（`CanvasRenderer::hud()` 组装 `HudSnapshot`）：

  | 指标组 | 来源 |
  | --- | --- |
  | 模式/空闲 | `RenderScheduler::stats()`（`mode`、`is_idle()`） |
  | FPS/帧时间/间隔/呈现帧数 | `CanvasRenderer::stats()`（`FpsMeter`，与状态栏、旧 `FrameStats` 同源） |
  | 渲染/跳过帧数、重绘原因、降级/超预算 | `RenderScheduler::stats()` |
  | 批次/draw call/图元计数 | `SceneCache::scene().stats()`（`SceneStats`，与场景编译同源） |
  | 栅格/LOD/文字/预取/额外显存 | `HudInputs`（上层注入 `RasterStats`/`LodStats`/字形图集/`PrefetchStats`/`VramUsage`） |
  | 显存估算 | `CompiledScene::gpu_bytes()`（各顶点/实例缓冲 `wgpu::Buffer::size()` 之和）+ `HudInputs::extra_vram`；预算默认 256 MiB 或 `HudInputs::vram_budget_bytes` |
  | 预算值 | `FrameBudget` 的 `target_frame_ms`、`cpu_budget_ms` |

- **多行文本**（`HudSnapshot::format_text()`，固定 11 行，等宽显示）：

  ```text
  模式: 按需 · 空闲 | 按需 · 渲染中 | 连续
  FPS: 瞬时 | 平均 | 最小 | 最大
  帧时间: x.xx ms | 间隔: x.xx ms | 预算: 16.67 ms (CPU 8.00 ms)
  帧数: 渲染 n / 跳过 n / 呈现 n | 重绘原因: 相机+图层
  批次: n | draw calls: n | 图元: 点 n 线 n 连接 n/n 面顶点 n
  栅格: 瓦片 n | draw calls n | GPU x MiB | CPU 缓存 x MiB
  LOD: 瓦片 n | 待构建 n | 回退 n | 内存 x MiB
  文字: 字形 n | 图集 x MiB (x.x%)
  显存: x MiB / 256.0 MiB (x.x%) | 缓冲 x 纹理 x 图集 x 其他 x
  预取: 待处理 n (执行 n) | 提交 n 完成 n 丢弃 n 拒绝 n 取消 n
  调度: 正常 | 超预算帧 n | 降级 n 次 / 恢复 n 次
  ```

  字节格式：`< 1024 B` 显示 `n B`，其余 `KiB`/`MiB` 一位小数、`GiB` 两位小数（`format_bytes`）。
- **与 Instruments 对照口径**：
  - HUD `帧时间` = `CanvasRenderer::finish_frame` 中 `queue.submit` + `present` 前后的 CPU 耗时（`frame_time_ms`），对应 Time Profiler 中主线程 `finish_frame`/`render_*` 区间；`间隔` 为相邻帧起始间隔，`FPS = 1000 / 间隔`；
  - HUD `draw calls` = 场景各批次非空管线组数量（`PrimitiveCounts::draw_calls()`），对应 Metal System Trace 中每帧 `drawPrimitives`/`drawIndexedPrimitives` 调用次数（清屏无 draw call）；
  - HUD `显存` 为**估算值**：场景缓冲取 wgpu 缓冲容量之和，栅格/图集取上层注入的估算（mip 链按 4/3 近似、图集为 `width×height`）；不含驱动对齐、交换链与 Metal 内部开销，因此与 Instruments Allocations 的绝对值存在系统偏差，对照时以同帧趋势与数量级为准（详见 §9）。
- **FFI `CanvasHud`**：结构化字段（`mode`、`idle`、`fps_*`、`frame_time_ms`、`frame_interval_ms`、`frames_rendered/skipped/presented`、`batches`、`draw_calls`、`vram_buffers/textures/glyph/total/budget_bytes`、`prefetch_pending`、`degrade`、`over_budget_frames`）与 `text`（上述多行文本）。
- **Swift 叠加层**：`HudOverlay` 在右上角以 10pt 等宽字体显示 `telemetry.hudText`，半透明黑底、不拦截鼠标；默认显示（`CanvasTelemetry.showHUD = true`），工具栏「HUD」按钮切换；遥测每 6 帧（约 10Hz）刷新一次 `info`/`stats`/`hud`，进入空闲挂起时额外刷新一次 HUD（保证最后状态为「按需 · 空闲」）。

## 6. 调度配置与默认值

| 配置（`SchedulerConfig`） | 默认 | 校验 |
| --- | --- | --- |
| `mode` | `RenderMode::OnDemand` | — |
| `budget` | `FrameBudget::default()` | 见 §3 |
| `idle_poll_ms` | 250 | 1..=5000 |
| `degrade_after_frames` | 2 | 1..=600 |
| `recover_after_frames` | 30 | 1..=3600 |
| `motion_horizon_ms` | 200 | 0..=5000 |
| `min_motion_px_per_s` | 4 | 有限且 ≥ 0 |

`RenderScheduler::default()` 等价于 `RenderScheduler::new(SchedulerConfig::default())`（不返回错误）；`RenderScheduler::new` 对非法配置返回 `HgisError::InvalidInput`；`reset()` 清空脏标记、统计、降级状态并重置预测器（保留配置）。

## 7. 测试

Rust：`cargo test -p hgis-render schedule`（8 项，全部通过；纯 CPU 无 GPU 依赖）：

| 测试 | 覆盖 |
| --- | --- |
| `dirty_flags_bitops_and_labels` | 每位唯一、`ALL` 合并、`contains`/`insert`/`remove`/`set_reason`、原因顺序与中文标签、位运算 |
| `frame_budget_limits_and_validation` | 默认值、11 种非法预算、上传限额与余额、请求整体拒绝、每帧重置、超预算边界（等于不超）、非有限/负数耗时忽略、真实消耗覆盖记录 |
| `scheduler_on_demand_skips_when_idle_and_renders_on_dirty` | 初始空闲 Skip 与 `next_poll_in`、脏原因渲染与清脏、`end_frame` 统计、显式重绘、多原因合并、连续模式每帧渲染、切回按需、`clear_dirty`、12 种非法配置、`Default` |
| `scheduler_frame_budget_degrade_and_recover` | 连续超预算 2 帧逐级降级（None→ReducePrefetch→LowerLod→SkipLabels 饱和）、连续正常 3 帧逐级恢复、单次超预算不降级、draw call/上传/请求超限触发、等于限额不触发、降级动作语义、新帧预算清零 |
| `viewport_predictor_velocity_direction_and_zoom` | 首次/同刻/长间隔采样、匀速预测中心与速度、斜向方向归一化、静止阈值与平滑衰减、放大/缩小 `predicted_scale`、`horizon=0`、`reset`、参数校验 |
| `prefetch_queue_runs_jobs_and_drops_stale_results` | 8 任务并行收齐与统计、队列满拒绝、阻塞任务占位、`cancel_before` 丢弃结果/拒绝旧代次提交/跳过排队旧任务、结果队列溢出丢弃（≥8）、非法参数、`Debug` |
| `hud_snapshot_format_and_vram_tracker` | 默认快照 11 行文本与关键字、完整填充文本逐行断言、字节格式化边界、`VramTracker` 预算/超限/比例、`VramUsage` 饱和加法与分类读写、`HudInputs` 默认值 |
| `scheduler_prefetch_pending_and_camera_prediction` | `set_prefetch_pending` 触发 `RESOURCE` 渲染与清零恢复、`observe_camera` 移动标 `Camera` 脏与静止不标、`reset_motion`、`stats`/`reset` |

Swift：`./apps/HGIS/scripts/test.sh`（31 项通过，其中新增 3 项）：

| 测试 | 覆盖 |
| --- | --- |
| `renderCanvasOnDemandSkipsIdleFrames` | 离屏 `CAMetalLayer` + `RenderCanvas`：首帧标脏、`renderIfNeeded` 首帧非 nil、连续空闲返回 nil、`hud` 模式/空闲/帧计数/文本字段、`requestRedraw` 再渲染、`setRenderMode(.continuous)` 每帧渲染、切回按需恢复空闲 |
| `telemetryStoresHudSnapshot` | `CanvasTelemetry.showHUD` 默认 true、`update(hud:)` 保存快照与文本、可关闭显示 |
| `canvasViewSuspendsWhenIdleAndResumesOnRedraw` | 窗口内 `MapCanvasView`：按需首帧渲染、连续 3 帧空闲后 `isIdleSuspended` 置真并刷新 HUD、`requestRedraw` 恢复渲染、连续模式不挂起、切回按需再次挂起 |

回归：`cargo test -p hgis-render`（93 项通过）、`cargo test -p hgis-ffi`（14 项通过）、`cargo clippy -p hgis-render -p hgis-ffi --all-targets -- -D warnings`、`cargo xtask ci` 全绿。

## 8. 手工验收步骤（Instruments）

1. 构建应用：`./packaging/build_app.sh`（或 `./apps/HGIS/scripts/build.sh` 后 `swift run --disable-sandbox --package-path apps/HGIS HGIS`）。
2. 启动 `HGIS.app`：地图页右上角显示 HUD 叠加层（默认显示，可用工具栏「HUD」按钮切换），底部状态栏同时显示平均 FPS 与帧耗时；HUD 首行应为「模式: 按需 · 空闲」（无数据时）。
3. **空闲不耗电**：不进行任何交互，等待 ≥ 2 秒（连续 3 帧空闲后显示链接挂起，状态切换为 250ms 轮询）。用 Instruments **Time Profiler** 采样 10 秒：确认无 Metal 提交（或 `render_if_needed` 几乎无样本）、主线程 CPU 占用接近 0（仅 4Hz 定时器唤醒）；HUD「帧数」中「跳过」持续增加而「渲染」不再增长。点击 HUD 切换或触发窗口缩放后应立即恢复渲染。
4. **手势期间稳定 60fps**：在接入真实图层/交互后平移/缩放地图（当前 T0037 阶段画布为清屏路径，可先通过连续模式验证显示链接节奏：切换 `Continuous` 后 HUD 显示「模式: 连续」、`FPS ≈ 60`）。用 Instruments **Metal System Trace** 观察帧节奏：手势期间帧间隔稳定在 16.7ms 左右（ProMotion 允许 120Hz）；HUD「FPS」「帧时间」与 Trace 中帧耗时趋势一致。
5. **HUD 数据与 Instruments 一致**：对照同一次交互窗口：
   - HUD `FPS`/`帧时间` ↔ Time Profiler 中 `finish_frame`/`present` 区间与帧间隔；
   - HUD `批次`/`draw calls` ↔ Metal System Trace 每帧 draw call 计数（清屏路径应为 0；有场景时与场景批次一致）；
   - HUD `显存` ↔ Metal System Trace/Allocations 中 GPU 资源占用趋势（估算值，见 §9 口径差异）；
   - 降级/超预算：在帧时间被外部负载拉高（如后台 CPU 满载）时观察 HUD「调度」行是否出现降级动作，恢复后是否逐级回到「正常」。
6. 记录：将 Instruments 截图/数值与 HUD 文本填入验收记录，确认后将 `plan/backlog.yaml` 中 T0037 的 `status` 由 `review` 改为 `done` 并补 `done_at`。

## 9. 已知边界与后续

- **降级动作需渲染子系统消费**：调度器输出 `DegradeAction`（`skip_prefetch/lower_lod/skip_labels`），当前 LOD/栅格管理器各有独立的每帧上传/请求预算，尚未读取调度器降级动作；接入完整图层渲染后由上层按 `degrade` 调整 `LodConfig::prefetch`、层级选择与文字/标注开关。
- **显存为估算值**：场景缓冲取 wgpu 缓冲容量之和（含环形池容量，可能大于当帧有效数据）；栅格 mip 链按 4/3 近似、字形图集按 `width×height`；不含驱动对齐、交换链、管线缓存与 Metal 内部开销。与 Instruments Allocations 对照以趋势/数量级为准，后续可接入 `wgpu` 资源追踪或 Metal `MTLHeap` 统计精确化。
- **HUD 外部统计需上层注入**：`CanvasRenderer` 当前只绘制场景/清屏；栅格（`RasterStats`）、LOD（`LodStats`）、文字（字形图集）与预取队列统计通过 `HudInputs` 注入，待 E03 之后的场景/栅格/文字合成任务接入真实渲染路径时填充；`HudOverlay` 已按完整字段显示。
- **后台预取为通用基础设施**：`PrefetchQueue<T>` 与 `ViewportPredictor` 已就绪并测试；LOD 管理器现有 `BuildService` 与栅格同步 `read_window` 尚未迁移到该队列（后续在图层渲染接入/性能打磨任务中迁移，并按 `ViewportPredictor` 预测区域优先提交）。
- **手势 60fps 的端到端验证依赖真实图层**：当前应用画布仅清屏呈现；T0037 验收中的手势帧率需在 T0052（地图交互）或 E18（性能打磨）接入真实数据后复核；本任务保证调度/空闲暂停/帧预算/降级/HUD 基础设施与自动化测试。
- **HUD 刷新频率**：遥测与 HUD 每 6 帧（约 10Hz）刷新一次 SwiftUI 状态，空闲挂起时额外刷新一次；不逐帧刷新以避免 SwiftUI 状态更新开销影响帧率。
- **按需场景比较为轻量比较**：`render_scene_if_needed` 仅比较相机与图层元数据（ID/可见性/顺序/数据版本/符号/要素数），不逐要素比较几何；几何内容变化须递增 `data_version`（与 `SceneCache` 键约定一致）。
- **`render_frame`/`render_scene_frame` 为强制路径**：保留给旧测试/离屏用例，不更新按需缓存场景；混用强制场景渲染与 `render_if_needed` 时后者重绘的是最近一次 `render_scene_if_needed` 缓存的场景。
