# Attention Control Room — 注意力仿真与回放引擎

可审计的确定性注意力仿真引擎，基于 Rust / Axum / Tokio / SQLite 构建。

> ⚠️ **免责声明**：本系统输出仅作健康教育用途，不作为医学诊断依据。

## 核心特性

- **确定性仿真**：相同 seed + 相同指令流 → 逐字节一致的事件序列、状态哈希与最终得分
- **四类刺激事件**：目标信号（需分类）、诱饵（需关闭）、中性刺激（需等待）、无限下滑入口（需长按 2 秒关闭）
- **严格的指令校验**：重复、乱序、越权、时间穿越指令一律拒绝且不污染状态
- **快照与重放**：任意时刻创建快照，从任意快照重放，逐字节哈希一致
- **完整审计链**：持久化每条指令的结果与状态哈希，重启后从 SQLite 重建校验
- **篡改定位**：审计 API 逐条比对持久化记录与确定性重算结果，返回首个及全部篡改位置
- **多维评分**：同时考量准确率、漏处理、诱饵追逐和剩余能量
- **暂停冻结**：暂停期间模拟时间完全冻结，事件不产生、不过期、能量不变

## 技术栈

| 组件 | 选型 |
|------|------|
| 语言 | Rust (stable) |
| Web 框架 | Axum 0.7 |
| 异步运行时 | Tokio 1 |
| 数据库 | SQLite (via rusqlite, bundled) |
| 哈希 | SHA-256 (sha2) |
| 属性测试 | proptest |

无外部消息队列，无 Redis，所有状态通过 SQLite 持久化。

## 快速开始

```bash
# 构建
cargo build --release

# 运行测试（73 个测试）
cargo test

# 启动服务
cargo run --release
# 默认监听 0.0.0.0:3000
# 可通过环境变量自定义：
#   ACR_ADDR=0.0.0.0:8080
#   ACR_DB_PATH=./attention_control.db
```

## API 概览

| 方法 | 路径 | 说明 |
|------|------|------|
| POST | `/api/games` | 创建仿真局（提交 seed） |
| GET  | `/api/games/:id/state` | 获取当前状态与分数 |
| GET  | `/api/games/:id/events` | 获取全部刺激事件 |
| POST | `/api/games/:id/commands` | 提交指令 |
| GET  | `/api/games/:id/commands` | 获取指令日志 |
| POST | `/api/games/:id/snapshots` | 创建快照 |
| GET  | `/api/games/:id/snapshots/:seq` | 获取指定序列号快照 |
| POST | `/api/games/:id/replay` | 从指定快照重放指令 |
| GET  | `/api/games/:id/audit` | 完整审计报告（含篡改定位） |
| GET  | `/api/games/:id/checksum` | 对局校验和（支持进程重启重建） |
| GET  | `/api/health` | 健康检查 |

### 创建仿真局

```bash
curl -X POST http://localhost:3000/api/games \
  -H 'Content-Type: application/json' \
  -d '{"seed": 42}'
```

响应：
```json
{
  "game_id": "game_000000000000002a",
  "seed": 42,
  "state_hash": "a1b2c3...",
  "total_events": 47
}
```

### 提交指令

指令类型通过 `type` 字段区分：

```json
// 暂停
{"type": "Pause", "tick": 5000}

// 恢复
{"type": "Resume", "tick": 8000}

// 分类目标信号（label 为 A/B/C/D）
{"type": "Classify", "event_id": 3, "label": "A", "tick": 3500}

// 等待中性刺激
{"type": "Wait", "event_id": 5, "tick": 4000}

// 关闭诱饵/长按无限下滑入口
{"type": "CloseDecoy", "event_id": 7, "tick": 6000, "press_duration_ms": 500}
```

```bash
curl -X POST http://localhost:3000/api/games/game_000000000000002a/commands \
  -H 'Content-Type: application/json' \
  -d '{"command": {"type": "Pause", "tick": 5000}}'
```

### 从指定快照重放

`snapshot_id` 为创建快照时返回的整数 ID，必须精确匹配：

```bash
curl -X POST http://localhost:3000/api/games/game_000000000000002a/replay \
  -H 'Content-Type: application/json' \
  -d '{
    "snapshot_id": 1,
    "commands": [
      {"type": "Resume", "tick": 10000},
      {"type": "Pause", "tick": 20000}
    ]
  }'
```

### 审计报告

审计 API 从 SQLite 读取持久化的指令记录，逐条重放并比对：
- **命令结果**（Accepted / Rejected）
- **状态哈希**（state_hash_after）

返回首个篡改位置 (`first_tamper_at`) 和全部篡改位置列表，每个篡改点标注类型：`result`、`hash` 或 `result_and_hash`。

```bash
curl http://localhost:3000/api/games/game_000000000000002a/audit
```

响应示例（含篡改时）：
```json
{
  "valid": false,
  "first_tamper_at": 1,
  "tamper_locations": [
    {
      "command_sequence": 1,
      "command_type": "Pause",
      "command_tick": 5000,
      "tamper_kind": "result",
      "recorded_result": "Rejected(GameOver)",
      "expected_result": "Accepted",
      "issue": "Persisted command result differs from deterministic recomputation"
    }
  ],
  "disclaimer": "本系统输出仅作健康教育用途，不作为医学诊断依据。"
}
```

### 校验和

校验和从 SQLite 持久化记录确定性重建，进程重启后结果完全一致：

```bash
curl http://localhost:3000/api/games/game_000000000000002a/checksum
```

## 仿真机制

### 时间模型

- 仿真时长固定 **7 分钟**（420,000 ms）
- 客户端提交带 `tick`（逻辑时钟）的指令
- `tick < last_command_tick` 视为时间穿越，拒绝
- 同一 tick 不允许提交多条事件指令（防乱序）
- **暂停**：`sim_tick` 冻结，事件不出现/过期，能量不变；恢复时推进到 resume tick

### 四类刺激事件

| 类型 | 正确操作 | 能量变化 |
|------|----------|----------|
| Target（目标） | Classify 正确标签 | +10 |
| Target（目标） | Classify 错误标签 | -15 |
| Target（目标） | 未处理/错误操作 | -20 |
| Decoy（诱饵） | CloseDecoy | +15 |
| Decoy（诱饵） | Classify/Wait（追逐） | -15~-20 |
| Neutral（中性） | Wait | +5 |
| Neutral（中性） | Classify/CloseDecoy（追逐） | -10 |
| InfiniteScroll（无限下滑） | 累计连续按压 ≥ 2000ms | +40 |
| InfiniteScroll（无限下滑） | Classify/Wait（追逐） | -15~-25 |
| 任何事件 | 过期未处理 | -5 |

初始能量 1000，最低 0。

### 无限下滑入口关闭逻辑

- 每次 `CloseDecoy` 按压累加 `press_duration_ms`
- 两次按压的 tick 间隔 > 1ms 则视为不连续，累加器清零
- 累加 ≥ 2000ms 时入口关闭
- 每次按压消耗 1 能量（鼓励精准操作）

### 评分公式

```
final_score = correct_classifications × 100
            + decoys_closed × 30
            + neutrals_waited × 20
            + infinite_scrolls_closed × 80
            + energy_remaining
            - missed_events × 50
            - misclassifications × 75
            - decoy_chases × 60
accuracy = correct_classifications / total_targets
```

## 确定性保证

### 核心机制

1. **确定性 PRNG**：xoshiro256** 算法，seed 通过 splitmix64 初始化
2. **事件预生成**：创建游戏时，基于 seed 一次性生成全部刺激事件序列
3. **状态哈希**：每次状态变更后计算 SHA-256，涵盖所有状态字段
4. **拒绝不污染**：被拒绝的指令不修改任何状态、不写入命令日志

### 验证层次

```
seed + commands[]
    │
    ├─► 事件序列确定性（同 seed → 同事件列表）
    ├─► 状态转换确定性（同命令 → 同状态哈希链）
    ├─► 得分确定性（同最终状态 → 同得分）
    ├─► 快照一致性（序列化往返 → 哈希不变）
    └─► 重放一致性（从快照重放 → 与全量执行哈希一致）
```

## 目录结构

```
src/
├── main.rs              # 服务入口
├── lib.rs               # 库导出
├── engine/              # 仿真引擎核心
│   ├── prng.rs          # 确定性伪随机数生成器
│   ├── types.rs         # 核心类型定义
│   ├── state.rs         # 游戏状态机
│   ├── simulation.rs    # 指令处理引擎
│   ├── scoring.rs       # 评分系统
│   ├── hasher.rs        # 状态哈希计算
│   ├── snapshot.rs      # 快照与重放
│   └── audit.rs         # 审计与校验和
├── api/                 # HTTP API 层
│   ├── models.rs        # 请求/响应模型
│   ├── routes.rs        # Axum 路由
│   └── error.rs         # 错误处理
└── storage/
    └── sqlite.rs        # SQLite 持久化
tests/
├── property_tests.rs         # 基于属性的随机测试（proptest）
├── concurrency_tests.rs      # 16 线程并发重放测试
├── crash_recovery_tests.rs   # 崩溃恢复与篡改检测测试
└── api_integration_tests.rs  # API 端到端集成测试
```

## 测试

共 **73** 个测试覆盖以下维度：

- **单元测试**（23）：PRNG 确定性、哈希一致性、指令拒绝、暂停冻结等
- **属性测试**（10，proptest）：
  - 同 seed 同命令 → 哈希与得分逐字节一致
  - 拒绝指令不修改状态哈希
  - 时间穿越、重复指令被正确拒绝
  - 快照分割重放与全量执行一致
  - 暂停期间时间冻结
  - 无限下滑 2 秒阈值
  - 按压间隔 > 1ms 重置累加器
  - 状态机不变量（processed 计数一致、能量非负等）
  - 得分分量非负约束
- **并发测试**（5）：16 线程同时重放，哈希与得分完全一致；多线程快照重放；跨多次运行字节一致
- **崩溃恢复测试**（5）：快照序列化往返、SQLite 持久化恢复、逐指令恢复点验证、篡改校验和检测
- **API 集成测试**（7）：创建游戏/状态查询、指定快照 ID 精确重放、结果篡改检测、哈希篡改检测、进程崩溃后重启恢复（校验和一致 + 审计通过 + 快照重放）、错误 snapshot_id 拒绝、免责声明存在

```bash
# 运行全部测试
cargo test

# 仅运行属性测试
cargo test --test property_tests

# 仅运行并发测试
cargo test --test concurrency_tests

# 仅运行崩溃恢复测试
cargo test --test crash_recovery_tests

# 仅运行 API 集成测试
cargo test --test api_integration_tests
```
