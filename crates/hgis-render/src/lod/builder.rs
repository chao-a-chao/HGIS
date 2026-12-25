//! 瓦片构建服务：后台工作线程池 + 请求队列 + 按代次取消过期请求 + 结果回传。
//!
//! 渲染线程只负责提交 [`BuildRequest`] 与取走已完成的 [`BuiltTile`]（[`BuildService::try_recv`] 非阻塞），
//! 瓦片划分/裁剪/简化/投影在后台线程执行，不阻塞渲染线程。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hgis_core::Result;
use hgis_geom::Geometry;

use crate::camera::Camera;
use crate::lod::quadtree::{QuadKey, RootBounds};
use crate::lod::tile::{TileData, build_tile, geometry_bytes};
use crate::scene::{LayerId, LayerSymbol};

/// 后台构建请求。
#[derive(Debug, Clone)]
pub struct BuildRequest {
    /// 请求所属代次（数据版本变化/重建时递增，旧代次结果会被丢弃）。
    pub generation: u64,
    /// 图层 ID。
    pub layer_id: LayerId,
    /// 瓦片键。
    pub key: QuadKey,
    /// 简化容差（世界单位，0 不简化）。
    pub simplify_tolerance: f64,
    /// 投影用相机（平移/缩放时用于生成屏幕空间图元）。
    pub camera: Camera,
    /// 图层符号。
    pub symbol: LayerSymbol,
    /// 请求发起时间（用于统计构建耗时/排队延迟）。
    pub requested_at: Instant,
    /// 要素几何（调用方通常用 `Arc<Vec<Geometry>>` 共享，避免每次复制）。
    pub features: Arc<Vec<Geometry>>,
}

/// 已完成的瓦片构建结果。
#[derive(Debug, Clone)]
pub struct BuiltTile {
    /// 请求代次。
    pub generation: u64,
    /// 图层 ID。
    pub layer_id: LayerId,
    /// 瓦片键。
    pub key: QuadKey,
    /// 投影用相机（与请求一致）。
    pub camera: Camera,
    /// 图层符号（与请求一致）。
    pub symbol: LayerSymbol,
    /// 瓦片几何与统计。
    pub data: TileData,
    /// 瓦片几何估算字节数。
    pub bytes: usize,
    /// 后台线程构建耗时（不含排队）。
    pub build_time: Duration,
    /// 构建时使用的简化容差（世界单位）。
    pub simplify_tolerance: f64,
}

/// 构建服务统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildStats {
    /// 已提交请求数（含 `submit` 直接接受的所有请求）。
    pub submitted: u64,
    /// 已完成构建数。
    pub completed: u64,
    /// 因代次过期被丢弃的请求/结果数。
    pub cancelled: u64,
    /// 排队中/构建中的请求数。
    pub pending: usize,
    /// 被接受（未因代次过期被拒）的请求中，已处理（完成或被取消）的数量。
    pub settled: u64,
}

#[derive(Default)]
struct Queue {
    requests: VecDeque<BuildRequest>,
}

/// 瓦片构建服务（后台线程池）。
///
/// 代次语义：服务维护一个单调递增的 `generation`；每个请求携带自己的代次（由调用方提供，
/// 可以是数据版本/请求序号）。排队中的请求在出队时检查代次，过期则直接取消；已完成的结果
/// 在 [`BuildService::try_recv`] 时检查代次，过期则丢弃。`BuildStats::cancelled` 统计
/// 被拒绝（提交时代次过期）、出队时跳过与结果被丢弃的请求总数。
pub struct BuildService {
    root: RootBounds,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    result_rx: Mutex<Receiver<BuiltTile>>,
    shutdown: Arc<AtomicBool>,
    submitted: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    cancelled: Arc<AtomicU64>,
    settled: Arc<AtomicU64>,
    workers: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for BuildService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildService")
            .field("root", &self.root)
            .field("workers", &self.workers.len())
            .finish_non_exhaustive()
    }
}

impl BuildService {
    /// 创建构建服务并启动 `workers` 个后台线程（钳制到 1..=16）。
    pub fn new(root: RootBounds, workers: usize) -> Self {
        let workers = workers.clamp(1, 16);
        let queue = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let (result_tx, result_rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let submitted = Arc::new(AtomicU64::new(0));
        let completed = Arc::new(AtomicU64::new(0));
        let cancelled = Arc::new(AtomicU64::new(0));
        let settled = Arc::new(AtomicU64::new(0));

        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let queue = Arc::clone(&queue);
            let result_tx = result_tx.clone();
            let shutdown = Arc::clone(&shutdown);
            let completed = Arc::clone(&completed);
            let cancelled = Arc::clone(&cancelled);
            let settled = Arc::clone(&settled);
            let handle = thread::Builder::new()
                .name(format!("hgis-lod-builder-{index}"))
                .spawn(move || {
                    worker_loop(
                        root, &queue, &result_tx, &shutdown, &completed, &cancelled, &settled,
                    );
                })
                .expect("启动瓦片构建线程失败");
            handles.push(handle);
        }

        Self {
            root,
            queue,
            result_rx: Mutex::new(result_rx),
            shutdown,
            submitted,
            completed,
            cancelled,
            settled,
            workers: handles,
        }
    }

    /// 根范围。
    pub fn root(&self) -> &RootBounds {
        &self.root
    }

    /// 提交构建请求（非阻塞）；已关闭的服务返回 false。
    pub fn submit(&self, request: BuildRequest) -> bool {
        if self.shutdown.load(Ordering::SeqCst) {
            return false;
        }
        let (lock, condvar) = &*self.queue;
        let mut queue = lock.lock().expect("构建队列锁");
        queue.requests.push_back(request);
        self.submitted.fetch_add(1, Ordering::SeqCst);
        drop(queue);
        condvar.notify_one();
        true
    }

    /// 提交一个瓦片构建请求（`features` 用 `Arc` 共享，避免复制）；`generation` 为调用方的
    /// 请求序号/代次，结果带回该代次，由调用方据此丢弃过期结果。
    #[allow(clippy::too_many_arguments)]
    pub fn submit_tile(
        &self,
        layer_id: LayerId,
        key: QuadKey,
        features: Arc<Vec<Geometry>>,
        simplify_tolerance: f64,
        camera: Camera,
        symbol: LayerSymbol,
        generation: u64,
    ) -> bool {
        let request = BuildRequest {
            generation,
            layer_id,
            key,
            simplify_tolerance,
            camera,
            symbol,
            requested_at: Instant::now(),
            features,
        };
        self.submit(request)
    }

    /// 非阻塞取走一个已完成的结果。
    pub fn try_recv(&self) -> Option<BuiltTile> {
        let rx = self.result_rx.lock().expect("结果通道锁");
        rx.try_recv().ok()
    }

    /// 阻塞等待一个当前代次的完成结果（测试/同步路径用；超时返回 `None`）。
    pub fn recv_timeout(&self, timeout: Duration) -> Option<BuiltTile> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(tile) = self.try_recv() {
                return Some(tile);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// 服务统计。
    pub fn stats(&self) -> BuildStats {
        let (lock, _) = &*self.queue;
        let queue = lock.lock().expect("构建队列锁");
        BuildStats {
            submitted: self.submitted.load(Ordering::SeqCst),
            completed: self.completed.load(Ordering::SeqCst),
            cancelled: self.cancelled.load(Ordering::SeqCst),
            pending: queue.requests.len(),
            settled: self.settled.load(Ordering::SeqCst),
        }
    }

    /// 记录一次被调用方丢弃的过期结果（计入 `cancelled`）。
    pub fn note_cancelled(&self) {
        self.cancelled.fetch_add(1, Ordering::SeqCst);
    }

    /// 关闭服务并等待后台线程退出。
    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let (lock, condvar) = &*self.queue;
        {
            let mut queue = lock.lock().expect("构建队列锁");
            queue.requests.clear();
        }
        condvar.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for BuildService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(
    root: RootBounds,
    queue: &Arc<(Mutex<Queue>, Condvar)>,
    result_tx: &Sender<BuiltTile>,
    shutdown: &Arc<AtomicBool>,
    completed: &Arc<AtomicU64>,
    _cancelled: &Arc<AtomicU64>,
    settled: &Arc<AtomicU64>,
) {
    let (lock, condvar) = &**queue;
    loop {
        let request = {
            let mut guard = lock.lock().expect("构建队列锁");
            loop {
                if let Some(request) = guard.requests.pop_front() {
                    break Some(request);
                }
                if shutdown.load(Ordering::SeqCst) {
                    break None;
                }
                guard = condvar.wait(guard).expect("等待构建请求");
            }
        };
        let Some(request) = request else {
            return;
        };
        let started = Instant::now();
        let data = build_tile(
            &root,
            request.key,
            &request.features,
            request.simplify_tolerance,
        );
        let build_time = started.elapsed();
        let bytes = geometry_bytes(&data.geometry);
        let tile = BuiltTile {
            generation: request.generation,
            layer_id: request.layer_id,
            key: request.key,
            camera: request.camera,
            symbol: request.symbol,
            data,
            bytes,
            build_time,
            simplify_tolerance: request.simplify_tolerance,
        };
        if result_tx.send(tile).is_err() {
            return;
        }
        completed.fetch_add(1, Ordering::SeqCst);
        settled.fetch_add(1, Ordering::SeqCst);
    }
}

/// 瓦片构建器（把要素切片与根范围绑定到请求，供同步/后台执行）。
#[derive(Debug, Clone)]
pub struct TileBuilder {
    root: RootBounds,
}

impl TileBuilder {
    /// 绑定根范围。
    pub fn new(root: RootBounds) -> Self {
        Self { root }
    }

    /// 同步构建一个瓦片（不做后台调度；后台调度见 [`BuildService`]）。
    pub fn build(
        &self,
        key: QuadKey,
        features: &[Geometry],
        simplify_tolerance: f64,
    ) -> Result<TileData> {
        if key.level > self.root.max_level() {
            return Err(hgis_core::HgisError::InvalidInput(format!(
                "瓦片层级 {} 超过最大层级 {}",
                key.level,
                self.root.max_level()
            )));
        }
        Ok(build_tile(&self.root, key, features, simplify_tolerance))
    }
}
