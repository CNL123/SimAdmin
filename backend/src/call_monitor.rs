//! 通话事件监听器（ModemManager 事件驱动）。
//!
//! 旧实现里 `GET /api/calls` 每次都要 `ListCalls` + 每通电话一次 `GetAll`，
//! 前端 3 秒轮询一次，等于每 3 秒打一轮硬件，而且全程占用全局 `with_serial` 锁。
//!
//! 现在改成订阅式：
//! * 常驻监听 `Modem.Voice.CallAdded` / `CallDeleted` 与 `Call.StateChanged`；
//! * 收到信号只向 D-Bus 要「那一通电话」的最新属性，写进 `CallRegistry`；
//! * HTTP 读接口退化为一次内存拷贝，前端改用 SSE 推送。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use simadmin_call_core::{CallDirection, CallInfo, CallRegistry, CallState, RegistryUpdate};
use tokio::sync::mpsc;
use tokio::time::Instant;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, MessageStream, Proxy};

use crate::state::ActiveCallRecord;

const MM_SERVICE: &str = "org.freedesktop.ModemManager1";
const MM_VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const MM_CALL: &str = "org.freedesktop.ModemManager1.Call";
const DBUS_PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// 重连退避上限，避免 modem 抖动时打爆 D-Bus。
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// 连续信号（振铃时状态会连跳几次）的合并窗口。
const COALESCE_WINDOW: Duration = Duration::from_millis(20);
/// 有通话时的低频对齐周期（信号正常时不依赖它）。
const ACTIVE_RECONCILE: Duration = Duration::from_secs(30);
/// 没有通话时的静默巡检周期。
const IDLE_RECONCILE: Duration = Duration::from_secs(120);
/// AT 通道通话的轮询周期。AT 没有事件推送，必须主动查 `AT+CLCC`。
const AT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// 监听器句柄。
#[derive(Clone)]
pub struct CallMonitorHandle {
    reload: mpsc::Sender<()>,
    registry: CallRegistry,
}

impl CallMonitorHandle {
    /// 请求立刻对齐一次真实状态（非阻塞，适合用户点了拨号/挂断之后调用）。
    pub fn request_reload(&self) -> bool {
        self.reload.try_send(()).is_ok()
    }

    pub fn registry(&self) -> &CallRegistry {
        &self.registry
    }
}

/// 监听器依赖。
pub struct CallMonitorDeps {
    pub connection: Arc<Connection>,
    pub registry: CallRegistry,
    pub database: Arc<crate::db::Database>,
    pub notification_sender: Arc<crate::notification::NotificationSender>,
    pub active_calls: Arc<tokio::sync::Mutex<std::collections::HashMap<String, ActiveCallRecord>>>,
    pub stats: simadmin_call_core::CallStatsCache,
}

/// 启动监听器。
pub fn spawn_call_monitor(deps: CallMonitorDeps) -> CallMonitorHandle {
    let (reload_tx, reload_rx) = mpsc::channel(8);
    let handle = CallMonitorHandle {
        reload: reload_tx,
        registry: deps.registry.clone(),
    };
    tokio::spawn(async move {
        run_forever(deps, reload_rx).await;
    });
    handle
}

async fn run_forever(deps: CallMonitorDeps, mut reload_rx: mpsc::Receiver<()>) {
    let mut backoff = Duration::from_millis(500);
    loop {
        match watch(deps.clone_deps(), &mut reload_rx).await {
            Ok(()) => backoff = Duration::from_millis(500),
            Err(error) => tracing::warn!(%error, "call monitor disconnected"),
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

impl CallMonitorDeps {
    fn clone_deps(&self) -> Self {
        Self {
            connection: Arc::clone(&self.connection),
            registry: self.registry.clone(),
            database: Arc::clone(&self.database),
            notification_sender: Arc::clone(&self.notification_sender),
            active_calls: Arc::clone(&self.active_calls),
            stats: self.stats.clone(),
        }
    }
}

async fn watch(
    deps: CallMonitorDeps,
    reload_rx: &mut mpsc::Receiver<()>,
) -> zbus::Result<()> {
    add_match(
        deps.connection.as_ref(),
        &format!("type='signal',sender='{MM_SERVICE}',interface='{MM_VOICE}'"),
    )
    .await?;
    add_match(
        deps.connection.as_ref(),
        &format!("type='signal',sender='{MM_SERVICE}',interface='{MM_CALL}'"),
    )
    .await?;

    let mut stream = MessageStream::from(deps.connection.as_ref());

    // 启动即对齐一次，避免服务重启后列表为空。
    reconcile(&deps).await;

    let mut watched: HashSet<String> = deps
        .registry
        .calls()
        .into_iter()
        .map(|call| call.path)
        .collect();

    let mut active_timer = tokio::time::interval(ACTIVE_RECONCILE);
    active_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    active_timer.tick().await;

    let mut idle_timer = tokio::time::interval(IDLE_RECONCILE);
    idle_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    idle_timer.tick().await;

    // AT 通道没有 D-Bus 信号，只能低频轮询；仅在存在 AT 通话时启用。
    let mut at_timer = tokio::time::interval(AT_POLL_INTERVAL);
    at_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    at_timer.tick().await;

    let mut pending: Option<String> = None;
    let mut deadline = Instant::now() + Duration::from_secs(3600);

    loop {
        tokio::select! {
            maybe_message = stream.next() => {
                let Some(message) = maybe_message else { return Ok(()) };
                let message = message?;
                let member = match message.header().member() {
                    Some(member) => member.to_string(),
                    None => continue,
                };

                match member.as_str() {
                    "CallAdded" => {
                        if let Ok((path,)) = message.body().deserialize::<(OwnedObjectPath,)>() {
                            let path = path.to_string();
                            watched.insert(path.clone());
                            pending = Some(path);
                            deadline = Instant::now() + COALESCE_WINDOW;
                        }
                    }
                    "CallDeleted" => {
                        if let Ok((path,)) = message.body().deserialize::<(OwnedObjectPath,)>() {
                            let path = path.to_string();
                            watched.remove(&path);
                            finish_call(&deps, &path).await;
                            deps.registry.remove(&path);
                        }
                    }
                    "StateChanged" | "PropertiesChanged" => {
                        if let Some(path) = message.header().path() {
                            let path = path.to_string();
                            if path.starts_with("/org/freedesktop/ModemManager1/Call/") {
                                watched.insert(path.clone());
                                pending = Some(path);
                                deadline = Instant::now() + COALESCE_WINDOW;
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(deadline), if pending.is_some() => {
                if let Some(path) = pending.take() {
                    apply_call_change(&deps, &path).await;
                }
            }
            _ = active_timer.tick() => {
                // 只有存在通话时才做低频校正；待机期间完全不碰硬件。
                if deps.registry.has_live_call() {
                    reconcile(&deps).await;
                }
            }
            _ = idle_timer.tick() => {
                if !deps.registry.has_live_call() {
                    reconcile(&deps).await;
                }
            }
            _ = at_timer.tick() => {
                // 只有确实存在 AT 通话时才查询，避免待机时的无谓 AT 指令。
                if has_at_call(&deps) {
                    reconcile_at_only(&deps).await;
                }
            }
            Some(()) = reload_rx.recv() => {
                reconcile(&deps).await;
            }
        }
    }
}

async fn add_match(connection: &Connection, rule: &str) -> zbus::Result<()> {
    let proxy = Proxy::new(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await?;
    proxy.call::<_, _, ()>("AddMatch", &(rule,)).await
}

/// 只拉取某一通电话的最新属性，而不是整表刷新。
async fn apply_call_change(deps: &CallMonitorDeps, path: &str) {
    // AT 通道的通话对象不存在于 D-Bus 上，只能整体重新读 AT+CLCC。
    if crate::modem_manager::is_at_call_path(path) {
        reconcile_at_only(deps).await;
        return;
    }

    let info = match read_call_info(&deps.connection, path).await {
        Ok(info) => info,
        Err(error) => {
            tracing::debug!(%error, %path, "failed to read call properties");
            return;
        }
    };

    if info.state_enum() == CallState::Terminated {
        finish_call(deps, path).await;
        deps.registry.remove(path);
        return;
    }

    let existing = deps.registry.get(path);
    mark_answered_if_needed(deps, &info).await;

    let merged = merge_derived(&info, existing.as_ref());
    if info.state_enum().is_live() {
        deps.registry.upsert(merged);
    } else {
        deps.registry.remove(path);
    }
}

/// 读取真实通话列表。
///
/// 必须同时覆盖两条通道：`make_call` 优先走 AT 拨号，此时 ModemManager 的
/// `ListCalls` 是空的，只有 `AT+CLCC` 能看到通话；反过来某些 modem 的 AT
/// 通道不可用，则只能靠 ModemManager。任一通道返回非空结果都采用，
/// 这与旧 `list_current_calls` 的兜底语义保持一致。
async fn read_live_calls(connection: &Connection) -> Vec<CallInfo> {
    let calls = read_modem_manager_calls(connection).await;
    if !calls.is_empty() {
        return calls;
    }

    match crate::modem_manager::list_current_at_calls(connection).await {
        Ok(at_calls) => {
            let mut at_calls: Vec<CallInfo> = at_calls.into_iter().map(convert_at_call).collect();
            at_calls.retain(|call| call.state_enum() != CallState::Terminated);
            at_calls
        }
        Err(_) => Vec::new(),
    }
}

/// 把 `modem_manager::models::CallInfo` 转成热状态使用的 `simadmin_call_core::CallInfo`。
///
/// 两者字段一一对应；分开定义是因为前者要参与 HTTP DTO，后者要能脱离 D-Bus 单测。
fn convert_at_call(call: crate::models::CallInfo) -> CallInfo {
    let mut info = CallInfo::new(
        call.path,
        call.phone_number,
        CallState::from_clcc_state_str(&call.state),
        match call.direction.as_str() {
            "incoming" => CallDirection::Incoming,
            "outgoing" => CallDirection::Outgoing,
            _ => CallDirection::Unknown,
        },
    );
    info.start_time = call.start_time;
    info
}

async fn read_modem_manager_calls(connection: &Connection) -> Vec<CallInfo> {
    let modem_path = match crate::modem_manager::find_modem_path(connection).await {
        Ok(path) => path,
        Err(_) => return Vec::new(),
    };

    let voice = match Proxy::new(connection, MM_SERVICE, modem_path.as_str(), MM_VOICE).await {
        Ok(voice) => voice,
        Err(_) => return Vec::new(),
    };

    let paths: Vec<OwnedObjectPath> = match voice.call("ListCalls", &()).await {
        Ok(paths) => paths,
        Err(_) => return Vec::new(),
    };

    let mut calls = Vec::with_capacity(paths.len());
    for path in paths {
        if let Ok(info) = read_call_info(connection, path.as_str()).await {
            if info.state_enum() != CallState::Terminated {
                calls.push(info);
            }
        }
    }
    calls
}

async fn read_call_info(connection: &Connection, path: &str) -> zbus::Result<CallInfo> {
    let proxy = Proxy::new(connection, MM_SERVICE, path, DBUS_PROPERTIES).await?;
    let props: std::collections::HashMap<String, zbus::zvariant::OwnedValue> =
        proxy.call("GetAll", &(MM_CALL,)).await?;

    let state = props
        .get("State")
        .and_then(|value| i32::try_from(value.clone()).ok())
        .map(CallState::from_mm)
        .unwrap_or(CallState::Unknown);
    let direction = props
        .get("Direction")
        .and_then(|value| i32::try_from(value.clone()).ok())
        .map(CallDirection::from_mm)
        .unwrap_or(CallDirection::Unknown);
    let number = props
        .get("Number")
        .and_then(|value| String::try_from(value.clone()).ok())
        .unwrap_or_default();
    let multiparty = props
        .get("Multiparty")
        .and_then(|value| bool::try_from(value.clone()).ok())
        .unwrap_or(false);
    let audio_port = props
        .get("AudioPort")
        .and_then(|value| String::try_from(value.clone()).ok())
        .filter(|value| !value.is_empty());

    let mut info = CallInfo::new(path, number, state, direction);
    info.multiparty = multiparty;
    info.audio_port = audio_port;
    Ok(info)
}

/// 把上一版快照里的派生字段（开始时间、已接通时长）带到新快照上。
fn merge_derived(current: &CallInfo, previous: Option<&CallInfo>) -> CallInfo {
    let mut merged = current.clone();
    if let Some(previous) = previous {
        merged.start_time = previous.start_time.clone();
        merged.duration = previous.duration;
    }
    merged
}

/// 状态首次进入已接通时，记录接听时间点。
async fn mark_answered_if_needed(deps: &CallMonitorDeps, info: &CallInfo) {
    if !info.state_enum().is_connected() {
        return;
    }
    let mut active = deps.active_calls.lock().await;
    if let Some(record) = active.get_mut(&info.path) {
        if record.answered_at.is_none() {
            record.answered_at = Some(std::time::Instant::now());
            record.answered = true;
        }
    }
}

async fn reconcile(deps: &CallMonitorDeps) {
    let calls = read_live_calls(&deps.connection).await;
    for call in &calls {
        mark_answered_if_needed(deps, call).await;
    }
    let enriched: Vec<CallInfo> = calls
        .into_iter()
        .map(|call| {
            let previous = deps.registry.get(&call.path);
            merge_derived(&call, previous.as_ref())
        })
        .collect();

    if deps.registry.replace(enriched) == RegistryUpdate::Changed {
        tracing::debug!(version = deps.registry.version(), "call registry reconciled");
    }
}

/// 只刷新 AT 通道的通话状态（不碰 D-Bus）。
///
/// AT 拨出去的通话既没有 `CallAdded` 信号，也不在 `ListCalls` 里，
/// 因此只能靠 `AT+CLCC` 周期查询。这是唯一需要主动轮询的路径，
/// 但它是单条 AT 指令，且只在「AT 通话进行中」才触发。
async fn reconcile_at_only(deps: &CallMonitorDeps) {
    match crate::modem_manager::list_current_at_calls(&deps.connection).await {
        Ok(at_calls) => {
            // 保留 ModemManager 侧的通话，整体替换 AT 侧部分。
            let mut merged: Vec<CallInfo> = deps
                .registry
                .calls()
                .into_iter()
                .filter(|call| !crate::modem_manager::is_at_call_path(&call.path))
                .collect();
            for call in at_calls.into_iter().map(convert_at_call) {
                if call.state_enum() == CallState::Terminated {
                    continue;
                }
                mark_answered_if_needed(deps, &call).await;
                let previous = deps.registry.get(&call.path);
                merged.push(merge_derived(&call, previous.as_ref()));
            }
            if deps.registry.replace(merged) == RegistryUpdate::Changed {
                tracing::debug!("AT call state refreshed");
            }
        }
        Err(error) => {
            tracing::debug!(%error, "failed to refresh AT call state");
        }
    }
}

/// 当前是否存在走 AT 通道的通话。
fn has_at_call(deps: &CallMonitorDeps) -> bool {
    deps.registry
        .calls()
        .iter()
        .any(|call| crate::modem_manager::is_at_call_path(&call.path))
}

/// 通话结束时写库并派发通知。
async fn finish_call(deps: &CallMonitorDeps, path: &str) {
    let Some(record) = ({
        let mut active = deps.active_calls.lock().await;
        active.remove(path)
    }) else {
        return;
    };

    let duration = record
        .answered_at
        .map(|at| at.elapsed().as_secs() as i64)
        .unwrap_or(0);
    let answered = record.answered || duration > 0;

    if let Err(error) = deps
        .database
        .update_call_end(record.id, duration, answered)
    {
        tracing::warn!(%error, %path, "failed to persist call end");
        return;
    }

    deps.stats
        .on_end(&record.direction, &record.direction, duration, answered);

    if let Ok(Some(call)) = deps.database.get_call_by_id(record.id) {
        let sender = Arc::clone(&deps.notification_sender);
        tokio::spawn(async move {
            if let Err(error) = sender.forward_call(&call).await {
                tracing::warn!(%error, "failed to forward call event");
            }
        });
    }
}
