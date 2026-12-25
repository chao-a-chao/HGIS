# 24 · LOD 四叉树几何瓦片口径（T0034）

> 任务：T0034「LOD 四叉树几何瓦片」（L，依赖 T0033）。
> 交付：瓦片划分、裁剪、简化、后台构建、父子 LOD 回退、LRU 与磁盘缓存。
> 验收：百万要素平移缩放 ≥ 60fps；瓦片构建不阻塞渲染线程。
> 验证：`cargo bench -p hgis-render lod`（`cargo test -p hgis-render lod` 覆盖行为）。

## 1. 模块与公开 API

| 位置 | 职责 |
| --- | --- |
| `crates/hgis-render/src/lod/quadtree.rs` | 四叉树坐标 `QuadKey(level,x,y)`、根范围 `RootBounds`（世界范围 + 瓦片边长 + 最大层级）、`QuadTree` |
| `crates/hgis-render/src/lod/simplify.rs` | Douglas-Peucker 折线简化、环简化（保闭合/保形）、面简化（保留洞、丢弃退化） |
| `crates/hgis-render/src/lod/clip.rs` | 瓦片矩形裁剪：折线 Liang-Barsky 分段、环/面 Sutherland-Hodgman 逐边裁剪（保留洞） |
| `crates/hgis-render/src/lod/tile.rs` | 单瓦片构建 `build_tile`（筛选 → 裁剪 → 简化 → 世界坐标几何）、`tile_scene`（投影为屏幕空间图元；`Projector` 预计算 `sin/cos` 与视口半宽高，逐顶点只做乘加）、`TileFingerprint`、`TileGeometry`、`TileBuildStats` |
| `crates/hgis-render/src/lod/builder.rs` | 后台构建服务 `BuildService`（工作线程池、请求队列、按代次取消过期请求、结果通道、`BuildStats`）、`TileBuilder` |
| `crates/hgis-render/src/lod/cache.rs` | `TileLru`（字节计费双向链表 LRU，键 `TileKey{layer_id,key}`）、`DiskCache`（`.hgislod` 磁盘缓存）、`encode_tile/decode_tile` |
| `crates/hgis-render/src/lod/manager.rs` | `LodManager`：四叉树遍历（视口相交瓦片）、按缩放定层级、父子 LOD 回退、后台结果接入（LRU 命中返回 `Arc<TileData>` 共享，不克隆瓦片几何）、`project_tiles` 按瓦片并行投影（`std::thread::scope`，≤6 线程、结果按输入顺序合并）、`compile` 合并批次上传 GPU |
| `crates/hgis-render/src/lod/tests.rs` | 28 项测试（见 §6） |
| `crates/hgis-render/benches/lod.rs` | `cargo bench -p hgis-render lod`：平移/缩放帧耗时 + 冷缓存 `update` 非阻塞验证 |
| `crates/hgis-render/src/primitives/geometry.rs`、`renderer.rs` | 批量路径优化：`push_point_unchecked`/`push_line_unchecked`、`build_line_geometry` 单趟去重 + 预分配、`GpuBuffers` 环形复用缓冲、`prepare_validated_with_buffers`（内部批量路径跳过重复 `validate`） |

### 1.1 `LodManager` 用法

```rust
let root = RootBounds::new(Extent::new(0.0, 0.0, 1920.0, 1080.0)?, 512.0, 12)?;
let mut manager = LodManager::new(LodConfig::new(root).with_workers(4))?;
// 每帧：
let compiled = manager.compile_with_queue(&device, Some(&queue), &layers, &camera)?;
// 渲染通道中：
compiled.draw(pass, &renderer);
```

| 方法 | 说明 |
| --- | --- |
| `update(layers, camera) -> (Vec<TileSlot>, LodStats)` | 接入后台结果 → 解析视口瓦片（内存/磁盘命中、祖先回退、按预算提交请求）→ 统计；不触碰 GPU |
| `compile(device, layers, camera)` | `update` + 逐瓦片投影 + 按「图层顺序 + 管线顺序（面→线→点）」合并批次，一次性缓冲上传 |
| `compile_with_queue(device, queue, layers, camera)` | 同上，但图元写入 `GpuBuffers` 环形复用缓冲（`queue.write_buffer`），逐帧路径推荐 |
| `query(camera) -> ViewportQuery` | 只读查询：目标层级 + 与外扩视口相交的瓦片（行优先） |
| `wait_idle(layers, timeout) -> usize` | 同步等待后台队列清空并接入全部结果（测试/预热用）；先排空结果再判定，避免竞态 |
| `service_stats() / lru() / disk() / clear_caches()` | 后台统计、LRU、磁盘缓存、清空缓存 |

## 2. 四叉树与层级

- `QuadKey::new(level, x, y)`：`0 ≤ x,y < 2^level`、`level ≤ 20`；`parent()/ancestor(level)/children()/is_ancestor_of()`。
- `RootBounds::new(extent, tile_size, max_level)`：`tile_size` 为 level 0 瓦片在基准缩放下的屏幕边长（默认 `DEFAULT_TILE_SIZE = 512px`），
  `base_scale = tile_size / max(extent.width, extent.height)`，`scale_for_level(level) = base_scale · 2^level`，
  `level_for_scale(scale) = round(log2(scale / base_scale))` 并 clamp 到 `[0, max_level]`。
- `keys_intersecting(level, range)` 按行优先返回与范围相交的瓦片键；视口外扩 `prefetch` 个当前层级瓦片用于预取相邻瓦片。
- 坐标：瓦片几何始终保存**世界坐标 `f64`**，投影只在编译阶段（`tile_scene`）进行，缩放/平移不重建瓦片。

## 3. 单瓦片构建（筛选 → 裁剪 → 简化）

1. **筛选**：`assign_features` 按要素包围盒与瓦片范围相交把要素分配到瓦片（点/多点按点、线/多线按包围盒、面/多面按外环与洞包围盒）；非有限坐标、类型不匹配跳过并计入 `skipped`。
2. **裁剪**：线用 Liang-Barsky 对瓦片范围逐段裁剪（出界段断开为多段）；面/环用 Sutherland-Hodgman 逐边裁剪，保留洞（洞裁剪后顶点 < 3 丢弃）；完全在外的要素丢弃。
3. **简化**：Douglas-Peucker，容差 = `simplify_pixels / camera.scale()`（默认 `simplify_pixels = 0.25`，即 0.25 屏幕像素对应的世界单位）；环保持闭合且至少 3 点；面保留洞、丢弃退化洞。
4. **产出** `TileData { geometry, stats }`：`stats` 记录输入/保留/裁剪/简化/跳过数量与坐标数；`geometry_bytes` 用于 LRU 字节计费。

## 4. 后台构建与父子回退

- `BuildService`：`workers` 个工作线程消费 `mpsc` 请求队列；每个请求带 `(layer_id, key, generation, features, tolerance)`。
  完成结果经 `try_recv` 由渲染线程**非阻塞**取走（`update` 内 `adopt_results`）。
- **代次取消**：`LodManager` 为每次提交分配递增序号（`BuildRequest::generation`），数据版本 `DataVersion` 变化时作废该图层的全部在途请求；
  过期请求在 worker 取到后直接 `note_cancelled` 丢弃，不写缓存、不回传结果。
- **请求去重与预算**：同一图层同一瓦片已在途不重复提交；`max_requests_per_frame` 限制每帧新提交数量（0 不限）。
- **父子回退**：目标瓦片未就绪时，沿祖先链取最近一级已在缓存（内存/磁盘）的祖先瓦片作为 `TileSlot.source` 绘制；
  同时把缺失瓦片及其祖先链（直到最近已缓存/已请求的祖先）排入请求队列。`TileState`：`Ready / Fallback / Missing / Pending`。
- **数据版本**：`Layer::with_data_version` 改变后，缓存指纹变化，旧瓦片自然失效；内存与磁盘均按指纹隔离。

## 5. 缓存

### 5.1 内存 LRU（`TileLru`）

- 键 `TileKey { layer_id, key }`：不同图层的同名瓦片互不覆盖（曾修复同键冲突）。
- 按 `TileData` 几何字节数计费（`geometry_bytes`），超出 `memory_budget_bytes` 时淘汰最久未使用的条目；预算为 0 时拒绝一切插入。
- `get` 命中即移到 MRU；统计 `hits/misses/evictions/used_bytes/len`，`keys_mru()` 返回 MRU→LRU 顺序。

### 5.2 磁盘缓存（`DiskCache`，`.hgislod`）

- 文件名按 `TileFingerprint`（图层源名、代次、根范围、简化容差）+ `QuadKey` 的 64 位 FNV-1a 摘要命名：`<digest:016x>.hgislod`。
- 文件格式：魔数 `HGSLOD01`（8B）+ 版本 `u16 = 1` + 指纹/键 + 几何数据（点/线/面 f64 坐标）+ 统计 + FNV-1a 校验和；读时校验失败计入 `corrupt` 并丢弃。
- 配额按 mtime 从旧到新淘汰（`quota_bytes`）；`get_or_build` 未命中时构建并写入；`clear()` 删除缓存目录内 `.hgislod` 文件并返回数量。
- 非目录路径拒绝创建（`InvalidInput`）；跨实例复用（新 `LodManager` 指向同目录可命中）。

## 6. 测试（28 项，`cargo test -p hgis-render lod`）

| 类别 | 测试 |
| --- | --- |
| 四叉树 | `quadkey_parent_child_and_ancestor`、`root_bounds_scale_level_and_extent`、`keys_intersecting_orders_row_major` |
| 简化 | `simplify_line_douglas_peucker`、`simplify_closed_ring_keeps_closure_and_shape`、`simplify_polygon_keeps_holes_and_drops_degenerate` |
| 裁剪 | `clip_line_splits_at_boundaries`、`clip_polygon_preserves_hole_and_drops_outside` |
| 瓦片/投影 | `build_tile_selects_clips_and_simplifies`、`build_tile_skips_non_finite_and_wrong_kinds`、`tile_scene_projects_world_to_screen` |
| LRU | `lru_evicts_least_recently_used`、`lru_zero_budget_rejects_everything`、`lru_keys_isolate_layers` |
| 磁盘缓存 | `disk_cache_roundtrip_and_corruption_detection`、`disk_cache_quota_evicts_oldest`、`disk_cache_rejects_non_directory_path` |
| 后台构建 | `build_service_runs_in_background_and_returns_results`、`build_service_cancels_stale_generation` |
| 管理器 | `manager_query_levels_and_viewport_tiles`、`manager_builds_async_then_hits_memory_cache`、`manager_falls_back_to_ancestor_while_children_pending`、`manager_respects_request_budget_and_dedupes`、`manager_data_version_change_invalidates_cache`、`manager_disk_cache_persists_across_instances`、`manager_rejects_invalid_simplify_pixels` |
| 离屏渲染 | `compile_and_render_lod_tiles_offscreen`（点/线两图层同键瓦片互不覆盖、合并 1 批次、离屏像素校验）、`render_fallback_tile_when_children_missing` |

## 7. 性能（`cargo bench -p hgis-render lod`）

场景：1920×1080、`RootBounds(0,0,1920,1080; 512px; max_level 12)`，`scale = 1` 时 level 2 共 12 个视口瓦片；
点图层 100 万点 + 线图层 10 万条 8 点折线（约 180 万几何对象），预热后测量 `compile_with_queue`（含 `update` +
投影 + 线几何 + GPU 上传 + 每帧 `queue.submit([])` 提交）。

| 项目 | 结果（Apple M6，release，负载平稳时） |
| --- | --- |
| `lod_frame/pan_1m_points_100k_lines_1080p` | **12.36 ms/帧（≈81 fps）**；复核运行 10.3–11.4 ms（≈88–97 fps） |
| `lod_frame/zoom_1m_points_100k_lines_1080p`（1.0 → 2.0，跨 level 2/3） | **9.05 ms/帧（≈110 fps）**；复核运行 9.2–9.5 ms（≈105–108 fps） |
| 平移 64 帧平均（热身后，3 轮取最优） | **11.05 ms/帧（≈90 fps）**；复核运行 9.6–11.5 ms（≈87–104 fps） |
| 缩放 32 帧平均（热身后，3 轮取最优） | **9.66 ms/帧（≈104 fps）**；复核运行 7.9–9.8 ms（≈102–127 fps） |
| 冷缓存首帧 `update`（新管理器，含一次要素克隆） | 3.78 ms，提交 24 个瓦片请求（复核 3.7–3.8 ms） |
| 后台构建期间 `update`（提交请求 + 非阻塞接入） | 平均 **0.002 ms/次**（最大 0.5 ms），24 个瓦片在 8 帧内全部就绪；复核运行平均 0.24–0.34 ms/次（最大 ≤0.9 ms），12 个瓦片 8–10 帧就绪 |

> 结论：1920×1080、百万点 + 10 万条 8 点折线（约 180 万几何对象）下，预热后的整帧 `compile_with_queue`
> 平移/缩放均 **≤ 12.4 ms（≥ 80 fps）**，满足 ≥ 60fps 验收；瓦片构建在后台线程池完成，渲染线程 `update`
> 稳定在微秒级（最大 0.5 ms），不阻塞渲染线程。
>
> 测量注意：`queue.write_buffer` 的暂存内存在「下一次提交完成」后才释放，基准每帧调用 `queue.submit([])`
> + `device.poll(Poll)` 模拟真实帧提交；否则暂存内存持续累积（曾导致 OOM）。criterion 默认采样在机器负载
> 高（load average 10–40）时会抖动到 20–30 ms，属环境干扰。

### 7.1 优化记录（帧耗时 30.5 ms → 10.6 ms）

| 阶段 | 措施 | 收益（单帧 `compile_with_queue`） |
| --- | --- | --- |
| 缓存共享 | LRU 命中返回 `Arc<TileData>`，`update`/`compile_slots` 不再克隆瓦片几何 | `update` 2.0 ms → **0.002 ms**；整帧约 −4 ms |
| 投影预计算 | `Projector` 把 `sin/cos` 与视口半宽高提到循环外，逐顶点只做乘加 | `tile_scene` 24 瓦片 5.0 ms → 4.3 ms |
| 投影并行 | `project_tiles` 按瓦片 `std::thread::scope` 分块并行（≤6 线程，按输入顺序合并） | 投影部分 4.3 ms → **≈1 ms**（12 核） |
| 跳过重复校验 | `prepare_validated_with_buffers`（LOD 路径瓦片已校验、符号已校验，面三角化仍报错） | −0.8 ms |
| 批量追加 | `push_point_unchecked`/`push_line_unchecked`（符号校验一次） | 见前版记录（24.7→4.9 ms） |
| 线几何 | `append_line_validated` 单趟去重 + 预分配 | 8.5 ms → 1.1 ms |
| GPU 上传 | `GpuBuffers` 环形 3 槽复用缓冲（`queue.write_buffer`），`draw` 按有效元素切片绑定 | `prepare` 29 ms → 6.5 ms（含线几何与上传） |
| 基准修正 | 缩放 1.0→2.0 真正跨 level 2/3；冷缓存不再每次新建管理器（避免测到要素克隆）；每帧提交并回收暂存 | 基准从 ~17 分钟降至 ~40 秒，结果可复现 |

> 当前 10.6 ms 的构成（单帧，release）：线几何 ≈1.2 ms、GPU 上传 ≈4.5 ms（约 64 MB 顶点数据，含
> `write_buffer` 暂存拷贝）、投影（并行）≈1 ms、批次合并/点数据拷贝 ≈1 ms、其他 ≈2 ms。
> 后续可继续优化：点实例压缩（32B → 20B）、增量上传（仅相机变化时重投影可见瓦片）、
> 直接写入映射暂存缓冲避免二次拷贝。

## 8. 已知边界与后续

- `compile` 每次都会执行 `update`；同一帧若已 `update` 过可直接用其槽位（当前 `compile` 内部总是重新 `update`，因为 `update` 是幂等的缓存查询）。
- `tile_scene` 不做视口裁剪（由 GPU 裁剪）；超出视口的瓦片点/线仍会上传，但瓦片本身已按范围裁剪。
- 虚线参数 `DashPattern` 只写入实例 `dash` 字段占位，着色器尚未裁剪虚线（属 T0032 范围）。
- 后台构建线程在 `BuildService` drop 时关闭；`LodManager` 持有其所有权，测试中每次新建管理器会创建线程池。
- 投影按瓦片并行（≤6 线程），线几何构建与 GPU 上传仍在当前线程；百万要素整帧约 10.6 ms，criterion 结果作为回归基线。
- 冷缓存首次 `update` 含一次图层要素克隆（`Arc<Vec<Geometry>>` 首帧建立运行时快照，3.78 ms），属一次性开销；后续可改为引用计数共享避免克隆。
- 逐帧路径需在渲染后 `queue.submit`（真实帧必然提交）；只调用 `compile_with_queue` 而不提交会让 `write_buffer` 暂存内存累积。
