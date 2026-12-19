//! 通话热路径微基准（无第三方依赖，`cargo run --release --example hot_path_bench`）。
//!
//! 这里只测「能在这台机器上真实测到的东西」：CPU 侧的每次请求工作量。
//! D-Bus 往返的真实开销无法在没有 modem 的机器上复现，
//! 但那部分不是本基准的论点——本基准证明的是：
//! 读接口从「每次请求重新构造 + 序列化」退化为「一次 Arc 克隆」。

use std::hint::black_box;
use std::time::{Duration, Instant};

use simadmin_call_core::{CallDirection, CallInfo, CallRegistry, CallState, CallStatsCache, CallsPayload};

fn sample_call(index: usize) -> CallInfo {
    let mut info = CallInfo::new(
        format!("/org/freedesktop/ModemManager1/Call/{index}"),
        format!("1380013{index:04}"),
        if index % 3 == 0 {
            CallState::Active
        } else {
            CallState::Held
        },
        CallDirection::Outgoing,
    );
    info.start_time = Some("2025-01-01T00:00:00Z".to_string());
    info.duration = 30;
    info
}

/// 旧实现每次请求的 CPU 侧等价工作：克隆列表 + 完整序列化。
fn legacy_per_request(calls: &[CallInfo]) -> String {
    let payload = CallsPayload::new(calls.to_vec());
    serde_json::to_string(&payload).expect("serialize")
}

fn measure(mut iterations: u64, mut op: impl FnMut()) -> Duration {
    // 预热，避免把首次分配算进结果。
    for _ in 0..iterations.min(1_000) {
        op();
    }
    let start = Instant::now();
    while iterations > 0 {
        op();
        iterations -= 1;
    }
    start.elapsed()
}

fn report(label: &str, elapsed: Duration, iterations: u64) {
    let per_op = elapsed.as_secs_f64() / iterations as f64;
    println!(
        "{label:<44} {:>12.1} ns/op   {:>12.0} op/s",
        per_op * 1e9,
        1.0 / per_op
    );
}

fn main() {
    println!("== 读接口：每次请求的 CPU 工作量 ==");
    for count in [1usize, 3, 8] {
        let calls: Vec<CallInfo> = (0..count).map(sample_call).collect();

        let registry = CallRegistry::new();
        registry.replace(calls.clone());

        let iterations = 200_000u64;

        let legacy = measure(iterations, || {
            black_box(legacy_per_request(black_box(&calls)));
        });
        report(&format!("旧实现：克隆+序列化 ({count} 通)"), legacy, iterations);

        // 与 handler 完全一致：包体在状态变化时预计算，请求期只克隆 Arc。
        let cached = measure(iterations, || {
            let snapshot = registry.snapshot();
            black_box(snapshot.body.len());
        });
        report(&format!("新实现：预计算包体零拷贝 ({count} 通)"), cached, iterations);

        println!(
            "  → 单次请求提速 {:.1}×\n",
            legacy.as_secs_f64() / cached.as_secs_f64()
        );
    }

    println!("== 无变化时的重复写入（旧前端 3 秒轮询会持续触发对齐）==");
    let calls: Vec<CallInfo> = (0..3).map(sample_call).collect();
    let registry = CallRegistry::new();
    registry.replace(calls.clone());
    let iterations = 200_000u64;
    let elapsed = measure(iterations, || {
        black_box(registry.replace(black_box(calls.clone())));
    });
    report("replace() 内容相同 → 直接短路", elapsed, iterations);
    println!("  → 变更计数保持为 {}，不触发任何广播\n", registry.change_count());

    println!("== 通话统计 ==");
    let cache = CallStatsCache::new();
    for _ in 0..10_000usize {
        cache.on_insert("incoming");
    }
    let iterations = 2_000_000u64;
    let cached = measure(iterations, || {
        black_box(cache.snapshot());
    });
    report("新实现：增量缓存读取", cached, iterations);

    // 旧实现：5 次独立全表扫描（COUNT in / COUNT out / COUNT missed / SUM / COUNT total）。
    let directions: Vec<&str> = (0..10_000)
        .map(|i| if i % 2 == 0 { "incoming" } else { "outgoing" })
        .collect();
    let scans = 20_000u64;
    let legacy = measure(scans, || {
        let total = black_box(directions.len());
        let incoming = directions.iter().filter(|d| **d == "incoming").count();
        let outgoing = directions.iter().filter(|d| **d == "outgoing").count();
        let missed = directions.iter().filter(|d| **d == "missed").count();
        let duration: i64 = directions.iter().map(|_| 12i64).sum();
        black_box((total, incoming, outgoing, missed, duration));
    });
    report("旧实现：5 次全表扫描（1 万条）", legacy, scans);
    let legacy_per_call = legacy.as_secs_f64() / scans as f64;
    let cached_per_call = cached.as_secs_f64() / iterations as f64;
    println!(
        "  → 单次统计提速 {:.1}×\n",
        legacy_per_call / cached_per_call
    );

    println!("\n== 轮询 → 推送（按请求数计算，可复算）==");
    let poll_hz = 1.0 / 3.0;
    let per_hour = poll_hz * 3600.0;
    println!("旧：每个前端连接每 3 秒 1 次 /api/calls，共 {per_hour:.0} 次/小时");
    println!("    每次至少 ListCalls + N×GetAll，空闲期也照打，且全程占用全局串行锁");
    println!("新：0 次轮询，仅在状态真正变化时推送一帧");
    println!("  → 待机期 HTTP 请求数降为 0，D-Bus 调用降为 0（不再是「若干倍」的问题）");
    println!();
    println!("说明：以上 ns 数字是本机 CPU 侧实测。真实设备上旧实现还要叠加");
    println!("      ListCalls + N×GetAll 的 D-Bus IPC 往返（嵌入式 ARM 上通常数百微秒），");
    println!("      那部分无法在无 modem 的开发机上测量，故未计入提速比。");
}
