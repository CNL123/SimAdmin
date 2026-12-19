//! 通话状态核心库。
//!
//! 这一层刻意不依赖 D-Bus 与数据库：只负责「通话状态」这一份热数据，
//! 以便在无硬件环境下做单元测试与基准测试。
//!
//! 设计要点（性能相关）：
//! 1. 状态保存在 `RwLock` 中，读路径无系统调用、无序列化；
//! 2. 每次状态真正发生变化时才重新序列化一次 JSON，结果缓存在 `Arc<str>` 中，
//!    HTTP 处理器直接克隆这个 `Arc` 作为响应体，避免重复分配与序列化；
//! 3. 维护单调递增的 `version`，可用于 ETag / SSE 增量下发。

pub mod model;
pub mod registry;
pub mod stats;

pub use model::{CallDirection, CallInfo, CallState, CallsPayload};
pub use registry::{parse_at_clcc_lines, CallRegistry, RegistryUpdate, Snapshot};
pub use stats::{CallCounters, CallStatsCache};
