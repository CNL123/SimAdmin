//! 通话统计的增量缓存。
//!
//! `GET /api/call/history` 每次都会顺带返回统计。旧实现是 5 条独立
//! `SELECT COUNT(*)` / `SUM()` 全表扫描；通话记录累积到几万条之后，
//! 每次翻页都变成一次全表聚合。
//!
//! 这里把统计改为「内存增量 + 定期校正」：
//! * 每次插入/结束通话时增量更新；
//! * 读到缓存缺失时用一次 SQL 聚合兜底（冷启动）。

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

/// 与前端 `CallStats` 字段一一对应。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CallCounters {
    pub total: i64,
    pub incoming: i64,
    pub outgoing: i64,
    pub missed: i64,
    pub total_duration: i64,
}

/// 线程安全的增量统计缓存。
#[derive(Debug, Clone, Default)]
pub struct CallStatsCache {
    inner: Arc<Counters>,
}

#[derive(Debug, Default)]
struct Counters {
    total: AtomicI64,
    incoming: AtomicI64,
    outgoing: AtomicI64,
    missed: AtomicI64,
    total_duration: AtomicI64,
}

impl CallStatsCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// 用一次 SQL 聚合结果覆盖缓存（冷启动 / 校正）。
    pub fn reset(&self, counters: CallCounters) {
        self.inner.total.store(counters.total, Ordering::Relaxed);
        self.inner
            .incoming
            .store(counters.incoming, Ordering::Relaxed);
        self.inner
            .outgoing
            .store(counters.outgoing, Ordering::Relaxed);
        self.inner.missed.store(counters.missed, Ordering::Relaxed);
        self.inner
            .total_duration
            .store(counters.total_duration, Ordering::Relaxed);
    }

    /// 读取当前统计。纯内存操作，无分组、无锁竞争。
    pub fn snapshot(&self) -> CallCounters {
        CallCounters {
            total: self.inner.total.load(Ordering::Relaxed),
            incoming: self.inner.incoming.load(Ordering::Relaxed),
            outgoing: self.inner.outgoing.load(Ordering::Relaxed),
            missed: self.inner.missed.load(Ordering::Relaxed),
            total_duration: self.inner.total_duration.load(Ordering::Relaxed),
        }
    }

    /// 新增一条通话记录。
    pub fn on_insert(&self, direction: &str) {
        self.inner.total.fetch_add(1, Ordering::Relaxed);
        match direction {
            "incoming" => {
                self.inner.incoming.fetch_add(1, Ordering::Relaxed);
            }
            "outgoing" => {
                self.inner.outgoing.fetch_add(1, Ordering::Relaxed);
            }
            "missed" => {
                self.inner.missed.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    /// 通话结束：累加时长，必要时把方向改为未接。
    pub fn on_end(&self, previous_direction: &str, final_direction: &str, duration: i64, answered: bool) {
        if duration > 0 && answered {
            self.inner
                .total_duration
                .fetch_add(duration, Ordering::Relaxed);
        }
        if previous_direction != final_direction {
            // 只支持「接听后变成未接」这种单向迁移。
            if previous_direction == "incoming" && final_direction == "missed" {
                self.inner.incoming.fetch_sub(1, Ordering::Relaxed);
                self.inner.missed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// 删除单条记录。
    pub fn on_delete(&self, direction: &str, duration: i64, answered: bool) {
        self.inner.total.fetch_sub(1, Ordering::Relaxed);
        match direction {
            "incoming" => {
                self.inner.incoming.fetch_sub(1, Ordering::Relaxed);
            }
            "outgoing" => {
                self.inner.outgoing.fetch_sub(1, Ordering::Relaxed);
            }
            "missed" => {
                self.inner.missed.fetch_sub(1, Ordering::Relaxed);
            }
            _ => {}
        }
        if duration > 0 && answered {
            self.inner
                .total_duration
                .fetch_sub(duration, Ordering::Relaxed);
        }
    }

    /// 清空所有记录。
    pub fn on_clear(&self) {
        self.reset(CallCounters::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_insert_and_end_incrementally() {
        let cache = CallStatsCache::new();
        cache.on_insert("incoming");
        cache.on_insert("outgoing");
        cache.on_end("outgoing", "outgoing", 0, false);
        cache.on_end("incoming", "incoming", 42, true);

        let stats = cache.snapshot();
        assert_eq!(stats.total, 2);
        assert_eq!(stats.incoming, 1);
        assert_eq!(stats.outgoing, 1);
        assert_eq!(stats.total_duration, 42);
    }

    #[test]
    fn miss_transition_moves_counter() {
        let cache = CallStatsCache::new();
        cache.on_insert("incoming");
        cache.on_end("incoming", "missed", 0, false);

        let stats = cache.snapshot();
        assert_eq!(stats.incoming, 0);
        assert_eq!(stats.missed, 1);
        assert_eq!(stats.total, 1);
    }

    #[test]
    fn delete_and_clear_are_inverse_operations() {
        let cache = CallStatsCache::new();
        cache.on_insert("outgoing");
        cache.on_end("outgoing", "outgoing", 10, true);
        cache.on_delete("outgoing", 10, true);

        let stats = cache.snapshot();
        assert_eq!(stats, CallCounters::default());

        cache.on_insert("missed");
        cache.on_clear();
        assert_eq!(cache.snapshot(), CallCounters::default());
    }
}
