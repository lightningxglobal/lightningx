/// 市场数据采样配置
/// 控制撮合引擎的深度采样行为
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct MarketDataConfig {
    /// BBO + Depth20 采样间隔（纳秒），默认10ms
    pub shallow_sample_interval_ns: u64,
    /// 是否启用Depth50/Level2增量采样
    pub enable_depth_increments: bool,
    /// Depth50采样间隔（纳秒），默认50ms
    pub depth50_interval_ns: u64,
    /// Level2-400采样间隔（纳秒），默认100ms
    pub level2_interval_ns: u64,
    pub(crate) _pad1: [u8; 39],
}

impl MarketDataConfig {
    pub fn new(
        shallow_sample_interval_ns: u64,
        enable_depth_increments: bool,
        depth50_interval_ns: u64,
        level2_interval_ns: u64,
    ) -> Self {
        Self {
            shallow_sample_interval_ns,
            enable_depth_increments,
            depth50_interval_ns,
            level2_interval_ns,
            _pad1: [0; 39],
        }
    }
}

impl Default for MarketDataConfig {
    fn default() -> Self {
        Self {
            shallow_sample_interval_ns: 10_000_000, // 10ms
            enable_depth_increments: false,
            depth50_interval_ns: 50_000_000, // 50ms
            level2_interval_ns: 100_000_000, // 100ms
            _pad1: [0; 39],
        }
    }
}
