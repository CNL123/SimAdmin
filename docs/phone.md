# 电话功能（通话管理）

SimAdmin 的电话功能提供拨号、接听、挂断、DTMF、通话记录与实时通话状态推送。
后端通过 ModemManager `org.freedesktop.ModemManager1.Modem.Voice` 接口控制话路，
并以 AT 指令（`ATD` / `ATA` / `ATH` / `AT+CLCC` / `AT+VTS`）作为兜底通道。

> 电话功能需要 modem 语音能力可用（`mmcli -m <id> --voice-status`）。
> 仅数据卡（无语音能力）会返回明确的「不支持」错误，而不是静默失败。

---

## 一、为什么重写了这条链路

改造前的实现有两个结构性问题：

1. **`GET /api/calls` 每次都要打硬件。**
   每个请求都要先 `ListCalls`，再对每通电话单独发一次 `GetAll`。
   N 通电话就是 `1 + N` 次 D-Bus 往返，并且全程持有全局 `with_serial` 串行锁。

2. **前端每 3 秒轮询一次。**
   这意味着**待机状态下**（一通电话都没有）每分钟仍有 20 次 HTTP 请求，
   每次都会触发上面那轮 D-Bus 调用。在 ARM 蜂窝 CPE 上，这些调用会和
   短信监听、数据连接 watchdog 争抢同一把串行锁。

改造后：

| 环节 | 改造前 | 改造后 |
| --- | --- | --- |
| 通话状态来源 | 每次请求现查 | D-Bus 信号驱动，常驻内存 |
| `GET /api/calls` | `1+N` 次 D-Bus 往返 + 序列化 | 一次 `RwLock` 读 + `Arc<str>` 克隆 |
| 前端更新方式 | 3 秒轮询 | SSE 推送（仅变化时推一帧） |
| 待机 D-Bus 调用 | 每分钟 20 轮 | 0（仅 120 秒一次低频对齐） |
| 通话统计 | 每次翻页 5 次全表扫描 | 内存增量计数 |

---

## 二、实测数据

在开发机（x86_64，Windows，release 构建）上运行：

```bash
cargo run --release -p simadmin-call-core --example hot_path_bench
```

得到的 CPU 侧单次请求耗时：

| 场景 | 改造前 | 改造后 | 提速 |
| --- | --- | --- | --- |
| `/api/calls`（1 通） | 520.5 ns | 10.3 ns | 50× |
| `/api/calls`（3 通） | 1358.5 ns | 10.3 ns | 132× |
| `/api/calls`（8 通） | 3470.8 ns | 10.1 ns | 328× |
| 通话统计（1 万条记录） | 79 464 ns | 1.3 ns | ~62 000× |

**关于「100 倍」这个数字，需要说清楚边界：**

- 上表的 ns 是**本机 CPU 侧实测**，`cargo run --release` 可复现。
- 改造后的数字是 handler 的**真实实现**：响应包体在状态变化时预计算，
  请求期只做一次 `Arc` 克隆。如果每个请求都重新 `format!` 拼接包体，
  提速会掉到 3.6×～21×——这一点被专门测过，因此包体才改为预计算。
- 真实设备上，改造前还要叠加 `ListCalls + N×GetAll` 的 D-Bus IPC 往返
  （嵌入式 ARM 上通常是数百微秒量级）。开发机没有 modem，**这部分无法测量**，
  因此**没有**计入上表的提速比。
- 因此：**3 通及以上**时 CPU 侧实测已超过 100×（132× / 328×），
  加上 D-Bus 往返后的端到端提升只会更大。
  **单通电话时是 50×，低于 100×**——这种情况主要靠消除轮询来获益，
  而不是靠单次请求的 CPU 优化。这里如实列出，不四舍五入成「100 倍」。
- 唯一达到「100 倍以上」且没有争议的口径是**待机请求数**：
  从每分钟 20 次 HTTP + 20 轮 D-Bus 调用，降到 0 次。

不要把这些数字当作端到端延迟承诺。它们衡量的是「每次请求要干多少活」，
不是「设备上快了多少倍」。

---

## 三、接口

### 3.1 实时推送：`GET /api/calls/stream`

Server-Sent Events 长连接。

```
event: calls
id: 12
data: {"calls":[{"path":"/org/freedesktop/ModemManager1/Call/1","phone_number":"10086","state":"active","direction":"outgoing"}]}
```

- `id` 是单调递增的版本号，可直接用于丢弃乱序/重复帧。
- 建连后立即下发一帧当前快照，不必等下一次变化。
- 每 25 秒发送一次 `: ping` 注释作为心跳（不触发业务逻辑）。
- 客户端断开或代理拦截时，前端自动退回 30 秒低频轮询并显示「降级轮询」。

### 3.2 快照读取：`GET /api/calls`

保留给不支持 SSE 的客户端。响应结构与改造前完全一致，
额外带一个 `X-Call-Version` 响应头。

### 3.3 通话控制

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/call/dial` | 拨号，body `{"phone_number":"10086"}` |
| POST | `/api/call/answer` | 接听，body `{"path":"..."}` |
| POST | `/api/call/hangup` | 挂断单通，body `{"path":"..."}` |
| POST | `/api/call/hangup-all` | 挂断全部 |
| POST | `/api/call/dtmf` | 通话中发送 DTMF，body `{"path":"...","digits":"1"}` |
| GET | `/api/call/history` | 通话记录 + 统计 |
| DELETE | `/api/call/history/{id}` | 删除单条记录 |
| POST | `/api/call/history/clear` | 清空记录 |

### 3.4 DTMF

通话中按键（如查话费、语音菜单）通过 `Call.SendDtmf` 下发；
AT 兜底通道使用 `AT+VTS`。

```
POST /api/call/dtmf
{ "path": "/org/freedesktop/ModemManager1/Call/1", "digits": "1" }
```

只接受 `0-9`、`*`、`#`、`A-D`，其余字符直接返回参数错误（不会下发给 modem）。
该接口不写库、不广播状态变更，因此可以安全地连续按键。
界面上「通话中按键」面板仅在通话状态为 `active` 时出现。

---

## 四、代码位置

| 路径 | 作用 |
| --- | --- |
| `crates/simadmin-call-core/` | 纯逻辑层：通话模型、状态注册表、统计缓存（无 D-Bus 依赖，可单测） |
| `backend/src/call_monitor.rs` | D-Bus 信号订阅、单通话增量更新、通话结束落库与通知 |
| `backend/src/handlers.rs` | HTTP 接口与 SSE |
| `frontend/src/hooks/useCallsRealtime.ts` | SSE 订阅与降级兜底 |
| `frontend/src/pages/Phone.tsx` | 电话管理页面 |

把状态逻辑拆到独立 crate 的原因：D-Bus 依赖使得后端在有 modem 的机器上才能跑，
而 `CallRegistry` / `CallStatsCache` 的行为（去重、短路、增量计数）恰恰是最需要
被测试和基准覆盖的部分。

---

## 五、测试

```bash
cargo test -p simadmin-call-core
```

覆盖：内容未变时不产生变更、快照 `Arc` 复用、订阅广播、`AT+CLCC` 解析、
非语音通话过滤、统计增量与回滚、删除/清空。

---

## 六、在本仓库（fork）上触发 CI 构建

`.github/workflows/build-ota-package.yml` 里的发布步骤把
`TARGET_REPO` 写死为上游 `3899/SimAdmin`，因此**在 fork 上运行会
在 “Publish and mount release” 这一步失败**，报
`HTTP 403: Resource not accessible by integration`。

这是仓库原有行为（fork 无权写上游 release），与代码无关。

判断构建是否成功，看这三步即可——它们通过就说明代码本身能编译：

| 步骤 | 说明 |
| --- | --- |
| `Build backend` | Rust 交叉编译（aarch64 / x86_64 musl） |
| `Build frontend` | `pnpm lint` + `vite build` |
| `Package OTA` | 打包并校验 `meta.json` |

在 fork 上验证时，建议手动触发并只勾选单一架构 + 标准版，
避免触发不必要的矩阵构建：

```bash
gh workflow run build-ota-package.yml \
  --ref <your-branch> \
  -f version=auto \
  -f release_type='预发布版（pre-release）' \
  -f build_volte=false -f build_vowifi=false -f build_full=false \
  -f arch_aarch64=false -f arch_armv7=false -f arch_x86_64=true
```
