use super::*;

/// 1ms定时器和快照发布器
///
/// 负责定期（每1ms）从MarketDataEngine收集快照并发送到发布通道。
/// 运行在独立线程中，不阻塞主事件循环。
///
/// # 示例
///
/// ```ignore
/// let engine = Arc::new(Mutex::new(MarketDataEngine::new()));
/// let (snapshot_tx, snapshot_rx) = crossbeam::channel::unbounded();
/// let timer = SnapshotTimer::spawn(engine.clone(), snapshot_tx);
///
/// // 处理快照...
///
/// timer.stop();  // 停止定时器
/// ```
pub struct SnapshotTimer {
    pub(crate) should_stop: Arc<AtomicBool>,
}

impl SnapshotTimer {
    /// 启动1ms定时器和快照生成线程
    ///
    /// # 参数
    /// - `engine`: 市场数据引擎的Arc<Mutex<>>包装
    /// - `snapshot_tx`: 快照发送器通道
    ///
    /// # 返回
    /// SnapshotTimer控制句柄，用于停止定时器
    pub fn spawn(
        engine: Arc<parking_lot::Mutex<MarketDataEngine>>,
        mut snapshot_tx: Producer<PublishedSnapshot>,
    ) -> Self {
        let should_stop = Arc::new(AtomicBool::new(false));
        let stop_flag = should_stop.clone();

        thread::spawn(move || {
            let mut sequence = 1u64;
            let interval = Duration::from_millis(1);

            loop {
                // 检查是否应该停止
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }

                // 获取当前时间（模拟纳秒精度）
                let timestamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos() as u64;

                // 锁定引擎并生成快照
                {
                    let engine = engine.lock();
                    let snapshot = engine.generate_published_snapshot(timestamp, sequence);

                    // 发送快照到ring buffer
                    // 如果缓冲满，忽略错误（接收方可能处理不过来）
                    let _ = snapshot_tx.push(snapshot);
                }

                sequence = sequence.wrapping_add(1);

                // 等待1ms再生成下一个快照
                thread::sleep(interval);
            }
        });

        Self { should_stop }
    }

    /// 停止定时器和快照生成线程
    ///
    /// 此方法是非阻塞的，它设置停止标志但不等待线程退出。
    /// 线程将在下一次迭代时看到标志并退出。
    pub fn stop(&self) {
        self.should_stop.store(true, Ordering::Relaxed);
    }
}

/// 浅层深度快照事件 - 由撮合引擎每10ms生成
/// 包含BBO (1档) + Depth-20 (20档)
/// Plain/POD 结构体：align(64)、Copy、零堆分配
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct DepthSnapshotEvent {
    pub timestamp: u64, // 纳秒时间戳
    pub sequence: u64,  // 快照序列号
    pub num_bids: u8,   // 实际bid档位数 (≤20)
    pub num_asks: u8,   // 实际ask档位数 (≤20)
    pub symbol: [u8; 16],
    pub(crate) _pad1: [u8; 46], // 填充至64字节对齐
    pub bids: [(f64, f64); 20], // (price, quantity)，从高到低排序
    pub asks: [(f64, f64); 20], // (price, quantity)，从低到高排序
}

impl DepthSnapshotEvent {
    pub fn new(timestamp: u64, sequence: u64) -> Self {
        Self {
            timestamp,
            sequence,
            num_bids: 0,
            num_asks: 0,
            symbol: [0u8; 16],
            _pad1: [0u8; 46],
            bids: [(0.0, 0.0); 20],
            asks: [(0.0, 0.0); 20],
        }
    }
}

impl Default for DepthSnapshotEvent {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

/// Depth-50 快照事件 - 由撮合引擎每50ms生成（仅在enable_depth_increments时）
/// 行情引擎在此基础上计算与prev的diff，返回真正的增量
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct Depth50SnapshotEvent {
    pub timestamp: u64,
    pub sequence: u64,
    pub num_bids: u8,
    pub num_asks: u8,
    pub(crate) _pad1: [u8; 62],
    pub bids: [(f64, f64); 50],
    pub asks: [(f64, f64); 50],
}

impl Depth50SnapshotEvent {
    pub fn new(timestamp: u64, sequence: u64) -> Self {
        Self {
            timestamp,
            sequence,
            num_bids: 0,
            num_asks: 0,
            _pad1: [0; 62],
            bids: [(0.0, 0.0); 50],
            asks: [(0.0, 0.0); 50],
        }
    }
}

impl Default for Depth50SnapshotEvent {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

/// Level2-400 快照事件 - 由撮合引擎每100ms生成（仅在enable_depth_increments时）
/// 行情引擎在此基础上计算与prev的diff，返回真正的增量
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct Level2SnapshotEvent {
    pub timestamp: u64,
    pub sequence: u64,
    pub num_bids: u16,          // 实际bid档位数 (≤400)
    pub num_asks: u16,          // 实际ask档位数 (≤400)
    pub(crate) _pad1: [u8; 60], // 填充至64字节对齐
    pub bids: [(f64, f64); 400],
    pub asks: [(f64, f64); 400],
}

impl Level2SnapshotEvent {
    pub fn new(timestamp: u64, sequence: u64) -> Self {
        Self {
            timestamp,
            sequence,
            num_bids: 0,
            num_asks: 0,
            _pad1: [0; 60],
            bids: [(0.0, 0.0); 400],
            asks: [(0.0, 0.0); 400],
        }
    }
}

impl Default for Level2SnapshotEvent {
    fn default() -> Self {
        Self::new(0, 0)
    }
}
