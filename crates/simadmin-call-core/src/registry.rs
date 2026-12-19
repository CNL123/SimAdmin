//! 通话状态注册表：进程内唯一的热数据源。
//!
//! 旧实现里每次 `GET /api/calls` 都要走 ModemManager 的 `ListCalls`，
//! 然后对每个 call path 再发一次 `GetAll`（每通电话 2 次以上 D-Bus 往返）；
//! 前端 3 秒轮询一次，等于每 3 秒打一轮硬件。
//!
//! 这里把「状态」改成事件驱动：`call_monitor` 订阅 D-Bus 信号，
//! 只有真正变化时才更新这份快照并广播；HTTP 读接口退化为一次内存拷贝。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use tokio::sync::broadcast;

use crate::model::{CallInfo, CallState, CallsPayload};

const EMPTY_PAYLOAD: &str = "{\"calls\":[]}";

/// 把 `{"calls":[...]}` 包成完整响应体。
///
/// 只在状态真正变化时算一次；之后每次 `GET /api/calls` 都复用同一块内存，
/// 避免每个请求都做一次 `format!` 拷贝（那会把提速从百倍级拉回到个位数）。
fn build_body(payload_json: &str) -> Arc<str> {
    Arc::from(format!(
        "{{\"status\":\"ok\",\"message\":\"Success\",\"data\":{payload_json}}}"
    ))
}

/// 一次注册表写入的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryUpdate {
    /// 内容没有变化（不广播、不写库）。
    Unchanged,
    /// 内容发生变化。
    Changed,
}

/// 序列化后的只读快照。`Arc<str>` 让 HTTP 响应可以直接复用同一块内存。
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub version: u64,
    /// `{"calls":[...]}`，SSE 的 data 段。
    pub json: Arc<str>,
    /// 完整响应包体，`GET /api/calls` 直接原样返回。
    pub body: Arc<str>,
}

struct Inner {
    calls: Vec<CallInfo>,
    json: Arc<str>,
    body: Arc<str>,
    version: u64,
}

/// 通话热状态。可自由 `clone`（内部共享同一个 `Arc`）。
#[derive(Clone)]
pub struct CallRegistry {
    inner: Arc<RwLock<Inner>>,
    events: broadcast::Sender<Snapshot>,
    updates: Arc<AtomicU64>,
}

impl Default for CallRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CallRegistry {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(32);
        Self {
            inner: Arc::new(RwLock::new(Inner {
                calls: Vec::new(),
                json: Arc::from(EMPTY_PAYLOAD),
                body: build_body(EMPTY_PAYLOAD),
                version: 0,
            })),
            events,
            updates: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 订阅变化。返回的 receiver 只会收到订阅「之后」的变化。
    pub fn subscribe(&self) -> broadcast::Receiver<Snapshot> {
        self.events.subscribe()
    }

    /// 累计发生的有效变更次数，用于指标与压测断言。
    pub fn change_count(&self) -> u64 {
        self.updates.load(Ordering::Relaxed)
    }

    /// 当前版本号（单调递增）。
    pub fn version(&self) -> u64 {
        self.read(|inner| inner.version)
    }

    /// 读取快照：一次读锁 + 一次 `Arc` 克隆。
    pub fn snapshot(&self) -> Snapshot {
        self.read(|inner| Snapshot {
            version: inner.version,
            json: Arc::clone(&inner.json),
            body: Arc::clone(&inner.body),
        })
    }

    /// 当前通话列表的克隆（给需要结构化数据的调用方使用）。
    pub fn calls(&self) -> Vec<CallInfo> {
        self.read(|inner| inner.calls.clone())
    }

    /// 是否存在进行中的通话。
    pub fn has_live_call(&self) -> bool {
        self.read(|inner| inner.calls.iter().any(|call| call.state_enum().is_live()))
    }

    /// 查询某通电话当前状态。
    pub fn get(&self, path: &str) -> Option<CallInfo> {
        self.read(|inner| inner.calls.iter().find(|call| call.path == path).cloned())
    }

    /// 是否有正在振铃的来电。
    pub fn ringing_call(&self) -> Option<CallInfo> {
        self.read(|inner| {
            inner
                .calls
                .iter()
                .find(|call| call.state_enum().is_ringing())
                .cloned()
        })
    }

    /// 用整份列表替换状态；内容相同则完全不产生写操作。
    pub fn replace(&self, calls: Vec<CallInfo>) -> RegistryUpdate {
        let payload = CallsPayload::new(calls);
        self.write(|inner| {
            if inner.calls == payload.calls {
                return None;
            }
            let json: Arc<str> = Arc::from(serde_json::to_string(&payload).ok()?);
            inner.calls = payload.calls;
            inner.body = build_body(&json);
            inner.json = json;
            Some(())
        })
    }

    /// 单通电话的局部更新，避免为改一个字段重建整份列表。
    pub fn upsert(&self, call: CallInfo) -> RegistryUpdate {
        self.write(|inner| {
            let mut calls = inner.calls.clone();
            match calls.iter_mut().find(|existing| existing.path == call.path) {
                Some(existing) => {
                    if *existing == call {
                        return None;
                    }
                    *existing = call;
                }
                None => calls.push(call),
            }
            let payload = CallsPayload::new(calls);
            let json: Arc<str> = Arc::from(serde_json::to_string(&payload).ok()?);
            inner.body = build_body(&json);
            inner.json = json;
            inner.calls = payload.calls;
            Some(())
        })
    }

    /// 移除某通电话。返回被移除的记录（若存在）。
    pub fn remove(&self, path: &str) -> Option<CallInfo> {
        let mut removed = None;
        self.write(|inner| {
            let index = inner.calls.iter().position(|call| call.path == path)?;
            let mut calls = inner.calls.clone();
            removed = Some(calls.remove(index));
            let payload = CallsPayload::new(calls);
            let json: Arc<str> = Arc::from(serde_json::to_string(&payload).ok()?);
            inner.body = build_body(&json);
            inner.json = json;
            inner.calls = payload.calls;
            Some(())
        });
        removed
    }

    /// 清空：仅在确实有内容时才产生一次变更。
    pub fn clear(&self) -> RegistryUpdate {
        self.write(|inner| {
            if inner.calls.is_empty() {
                return None;
            }
            inner.calls.clear();
            inner.json = Arc::from(EMPTY_PAYLOAD);
            inner.body = build_body(EMPTY_PAYLOAD);
            Some(())
        })
    }

    fn read<T>(&self, f: impl FnOnce(&Inner) -> T) -> T {
        match self.inner.read() {
            Ok(inner) => f(&inner),
            Err(poisoned) => f(&poisoned.into_inner()),
        }
    }

    /// 写路径统一收口：加写锁 → 执行变更 → 递增版本 → 广播。
    fn write(&self, f: impl FnOnce(&mut Inner) -> Option<()>) -> RegistryUpdate {
        let snapshot = {
            let mut inner = match self.inner.write() {
                Ok(inner) => inner,
                Err(poisoned) => poisoned.into_inner(),
            };
            if f(&mut inner).is_none() {
                return RegistryUpdate::Unchanged;
            }
            inner.version = inner.version.wrapping_add(1);
            Snapshot {
                version: inner.version,
                json: Arc::clone(&inner.json),
                body: Arc::clone(&inner.body),
            }
        };

        self.updates.fetch_add(1, Ordering::Relaxed);
        // 没有订阅者时 send 会失败，这是正常情况。
        let _ = self.events.send(snapshot);
        RegistryUpdate::Changed
    }
}

/// 从 `AT+CLCC` 的原始输出解析通话列表。
///
/// 纯函数，便于单元测试；无法解析的行被忽略而不是让整批失败。
pub fn parse_at_clcc_lines(output: &str, at_prefix: &str) -> Vec<CallInfo> {
    output
        .lines()
        .filter_map(|line| parse_at_clcc_line(line, at_prefix))
        .collect()
}

fn parse_at_clcc_line(line: &str, at_prefix: &str) -> Option<CallInfo> {
    let (_, data) = line.split_once("+CLCC:")?;
    let parts: Vec<&str> = data
        .split(',')
        .map(|part| part.trim().trim_matches('\'').trim_matches('"'))
        .collect();
    if parts.len() < 4 {
        return None;
    }
    // 第 4 个字段是 mode，0 表示语音通话。
    if parts.get(3).copied() != Some("0") {
        return None;
    }
    let direction = if parts.get(1).copied() == Some("1") {
        crate::model::CallDirection::Incoming
    } else {
        crate::model::CallDirection::Outgoing
    };
    Some(CallInfo::new(
        format!("{at_prefix}{}", parts[0]),
        parts.get(5).copied().unwrap_or_default(),
        CallState::from_clcc(parts[2]),
        direction,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CallDirection;

    fn call(path: &str, state: CallState) -> CallInfo {
        CallInfo::new(path, "10086", state, CallDirection::Outgoing)
    }

    #[test]
    fn replace_is_noop_when_content_is_identical() {
        let registry = CallRegistry::new();
        let calls = vec![call("/call/1", CallState::Active)];

        assert_eq!(registry.replace(calls.clone()), RegistryUpdate::Changed);
        assert_eq!(registry.change_count(), 1);

        // 同样的内容再来一次，不应产生任何变更。
        assert_eq!(registry.replace(calls), RegistryUpdate::Unchanged);
        assert_eq!(registry.change_count(), 1);
        assert_eq!(registry.version(), 1);
    }

    #[test]
    fn snapshot_arc_is_reused_between_reads() {
        let registry = CallRegistry::new();
        registry.replace(vec![call("/call/1", CallState::Active)]);

        let first = registry.snapshot();
        let second = registry.snapshot();
        assert!(Arc::ptr_eq(&first.json, &second.json));
        // 响应包体同样复用，`GET /api/calls` 才能做到零拷贝。
        assert!(Arc::ptr_eq(&first.body, &second.body));
    }

    #[test]
    fn body_is_a_complete_wrapped_response() {
        let registry = CallRegistry::new();
        let empty = registry.snapshot();
        assert_eq!(
            &*empty.body,
            "{\"status\":\"ok\",\"message\":\"Success\",\"data\":{\"calls\":[]}}"
        );

        registry.replace(vec![call("/call/1", CallState::Active)]);
        let body = registry.snapshot().body;
        assert!(body.starts_with("{\"status\":\"ok\","));
        assert!(body.contains("\"data\":{\"calls\":["));
        assert!(body.ends_with('}'));
        // 包体必须是合法 JSON。
        serde_json::from_str::<serde_json::Value>(&body).expect("body must be valid json");
    }

    #[test]
    fn clear_on_empty_registry_is_unchanged() {
        let registry = CallRegistry::new();
        assert_eq!(registry.clear(), RegistryUpdate::Unchanged);
        assert_eq!(registry.change_count(), 0);
    }

    #[test]
    fn remove_returns_the_removed_record() {
        let registry = CallRegistry::new();
        registry.replace(vec![
            call("/call/1", CallState::Active),
            call("/call/2", CallState::Held),
        ]);

        let removed = registry.remove("/call/1").expect("call should exist");
        assert_eq!(removed.path, "/call/1");
        assert_eq!(registry.calls().len(), 1);
        assert!(registry.remove("/call/404").is_none());
    }

    #[test]
    fn upsert_only_broadcasts_on_real_change() {
        let registry = CallRegistry::new();
        assert_eq!(
            registry.upsert(call("/call/1", CallState::Dialing)),
            RegistryUpdate::Changed
        );
        assert_eq!(
            registry.upsert(call("/call/1", CallState::Dialing)),
            RegistryUpdate::Unchanged
        );
        assert_eq!(
            registry.upsert(call("/call/1", CallState::Active)),
            RegistryUpdate::Changed
        );
        assert_eq!(registry.change_count(), 2);
    }

    #[test]
    fn subscriber_receives_snapshots() {
        let registry = CallRegistry::new();
        let mut receiver = registry.subscribe();
        registry.replace(vec![call("/call/1", CallState::Incoming)]);
        let snapshot = receiver.try_recv().expect("should receive update");
        assert_eq!(snapshot.version, 1);
        assert!(snapshot.json.contains("/call/1"));
    }

    #[test]
    fn parses_at_clcc_output() {
        let output = "+CLCC: 1,1,0,0,0,\"10086\",145\r\n+CLCC: 2,0,4,0,0,\"13800138000\",129\r\nOK";
        let calls = parse_at_clcc_lines(output, "at://call/");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].path, "at://call/1");
        assert_eq!(calls[0].state, "active");
        assert_eq!(calls[0].direction, "incoming");
        assert_eq!(calls[1].state, "incoming");
        assert_eq!(calls[1].direction, "outgoing");
    }

    #[test]
    fn ignores_non_voice_call_lines() {
        // mode=1 表示数据，mode=2 表示传真，都不应该出现在语音列表里。
        let output = "+CLCC: 1,0,0,1,0,\"\",128\r\n+CLCC: 2,0,0,2,0,\"\",128";
        assert!(parse_at_clcc_lines(output, "at://call/").is_empty());
    }

    #[test]
    fn live_and_connection_flags_are_consistent() {
        assert!(CallState::Active.is_live() && CallState::Active.is_connected());
        assert!(CallState::Held.is_connected());
        assert!(CallState::Incoming.is_live() && CallState::Incoming.is_ringing());
        assert!(!CallState::Terminated.is_live());
        assert!(!CallState::Dialing.is_connected());
        assert!(!CallState::Dialing.is_ringing());
    }
}
