# r-nacos 配置与参数说明

本文档说明当前环境接入 `r-nacos` 时使用的命名空间、分组、配置文件结构、各参数含义及校验规则。配置由 `account-server` 与 `psi-agent` 分别读取与订阅，所有配置均要求严格字段匹配（不允许未知字段）且必须通过递增 `revision` 发布变更。

## 1. 命名空间与配置总览

当前共有 2 个命名空间：`public`（空命名空间，暂无配置）和 `dev`（当前开发与联调环境，共 5 项配置）。

| 命名空间 | Group | Data ID | 格式 | 消费服务 | 作用 | 更新方式 |
| --- | --- | --- | --- | --- | --- | --- |
| `dev` | `PSI_ACCOUNT` | `api.runtime.toml` | TOML | `account-api` | 登录限流窗口、阈值与锁超时 | gRPC 订阅 + 本地缓存/基线兜底 |
| `dev` | `PSI_AGENT` | `worker.runtime.toml` | TOML | `agent-worker` | Worker 运行并发与本地模式默认路由 | gRPC 订阅 + ~30s HTTP 补读 |
| `dev` | `PSI_AGENT` | `worker.models.json` | JSON | `agent-worker` | 托管模型供应商、密钥、主备与健康检查 | 每 10s 带鉴权 HTTP 直读并落库快照 |
| `dev` | `PSI_AGENT` | `tenant-calendars.toml` | TOML | `agent-worker` | 按企业覆盖时区、周首与财务会计期间 | gRPC 订阅 + ~30s HTTP 补读并同步入库 |
| `dev` | `PSI_AGENT` | `tenant-quotas.toml` | TOML | `agent-worker` | 按企业覆盖活跃对话数及每主体日模型 token 上限 | gRPC 订阅 + ~30s HTTP 补读并同步入库 |

> [!NOTE]
> - 服务读取 Nacos 时默认使用 `dev` 命名空间，可通过 `ACCOUNT_NACOS_NAMESPACE` / `AGENT_NACOS_NAMESPACE` 覆盖。
> - 相同或更小的 `revision` 不会覆盖已生效配置；同一 `revision` 若内容不一致会被拒绝（唯一例外是 `worker.models.json` 支持在同一 `revision` 下仅轮换 `api_key`）。

---

## 2. `PSI_ACCOUNT / api.runtime.toml`

控制账号服务（`account-api`）的登录防爆破限流参数，最大文件大小 **4096 字节**。源码见 [runtime.rs](../account-server/apps/api/src/runtime.rs) 与默认基线 [default.toml](../account-server/config/default.toml)。

### 当前配置内容

```toml
schema_version = 1
revision = 1
login_window_secs = 300
login_source = 120
login_source_name = 10
login_name = 60
rate_lock_timeout_ms = 1000
```

### 参数说明

| 参数 | 类型 | 必填 | 取值范围 | 默认/当前值 | 说明 |
| --- | --- | --- | --- | --- | --- |
| `schema_version` | 整数 | 是 | 固定 `1` | `1` | 配置格式版本号 |
| `revision` | 整数 | 是 | `> 0` | `1` | 修订版本号，热更新时必须严格大于当前已加载版本 |
| `login_window_secs` | 整数 | 是 | `1..=86400` | `300` | 固定限流窗口时长（秒）。**注意：运行时不支持热更新修改此字段**，若与当前窗口不同会被拒绝，修改窗口需在进程启动基线中统一调整 |
| `login_source` | 整数 | 是 | `1..=10000` | `120` | 单来源 IP 在一个窗口内允许的最大登录尝试次数（须 `>= login_source_name`） |
| `login_source_name` | 整数 | 是 | `1..=1000` | `10` | 同一来源 IP + 同一登录名组合在一个窗口内的最大尝试次数 |
| `login_name` | 整数 | 是 | `1..=10000` | `60` | 同一登录名（跨来源）在一个窗口内的最大尝试次数（须 `>= login_source_name`） |
| `rate_lock_timeout_ms` | 整数 | 是 | `100..=2000` | `1000` | 限流计数检查获取数据库行锁的等待超时（毫秒） |

---

## 3. `PSI_AGENT / worker.runtime.toml`

控制 Agent Worker 的运行并发上限；在未启用 Nacos 托管模型目录（`AGENT_NACOS_MODELS_DATA_ID`）的本地模型模式下，还可用于下发路由策略。源码见 [model.rs](../psi-agent/agent-service/src/model.rs)。

### 当前配置内容

```toml
schema_version=1
revision=1
[worker]
max_concurrent_runs=8
```

### 参数说明

| 参数 | 类型 | 必填 | 取值范围 / 默认值 | 说明 |
| --- | --- | --- | --- | --- |
| `schema_version` | 整数 | 是 | 固定 `1` | 配置格式版本号 |
| `revision` | 整数 | 是 | `> 0`（当前 `1`） | 修订版本号，发布变更时递增 |
| `worker.max_concurrent_runs` | 整数 | 否 | `1..=32`，默认 `8` | 单个 Worker 进程同时推进的最大对话运行数（调低后已领取的运行会先跑完） |
| `model_routing` | 表 | 否 | 省略则使用默认路由 | 仅在**未配置 `AGENT_NACOS_MODELS_DATA_ID`**（本地模型模式）时生效；启用托管模型目录后，此处 `model_routing` 会被忽略，统一由 `worker.models.json` 控制 |

若在本地模型模式下使用 `[model_routing]`，需同时提供 `primary`、`fallbacks`、`max_attempts_per_step`、`step_timeout_ms`、`attempt_timeout_ms`、`max_inflight_per_model`，可选 `disabled` 和 `[model_routing.health]`（字段与下节 `worker.models.json` 的 `routing` 相同）。

---

## 4. `PSI_AGENT / worker.models.json`

Agent 托管模型目录（Data ID 由环境变量 `AGENT_NACOS_MODELS_DATA_ID` 指定，默认为 `worker.models.json`）。Worker 启动时加载并把不含 `api_key` 的结构与密钥摘要存入 `agent_model_catalog` 表，之后每 10 秒向 r-nacos 补读一次。源码见 [model.rs](../psi-agent/agent-service/src/model.rs)、[provider.rs](../psi-agent/agent-service/src/model/provider.rs) 与样例 [worker.models.example.json](../psi-agent/agent-service/config/worker.models.example.json)。

### 当前配置结构（密钥已脱敏）

```json
{
  "schema_version": 1,
  "revision": 6,
  "providers": {
    "opencode-go": {
      "kind": "opencode_go",
      "url": "https://opencode.ai/inference/go/openai/v1/chat/completions",
      "api_key": "<REDACTED>"
    }
  },
  "primary": {
    "alias": "opencode-go-deepseek-v4.1-flash",
    "provider": "opencode-go",
    "model": "deepseek-v4.1-flash",
    "organizations": [
      "3a3a8918-2fb2-4731-ab7f-7c9033c941ad",
      "019af901-1129-7000-8000-000000000065"
    ],
    "context_tokens": 500000
  },
  "fallbacks": [
    {
      "alias": "opencode-go-deepseek-v4-pro",
      "provider": "opencode-go",
      "model": "glm-5.3-flash",
      "organizations": [
        "3a3a8918-2fb2-4731-ab7f-7c9033c941ad",
        "019af901-1129-7000-8000-000000000065"
      ],
      "context_tokens": 500000
    }
  ],
  "routing": {
    "attempt_timeout_ms": 15000,
    "step_timeout_ms": 35000
  }
}
```

### 参数说明

#### 顶层字段

| 参数 | 类型 | 必填 | 约束 / 说明 |
| --- | --- | --- | --- |
| `schema_version` | 整数 | 是 | 固定 `1` |
| `revision` | 整数 | 是 | `> 0`（当前 `6`）。修改供应商、模型、授权企业或路由策略时必须递增；仅替换 `api_key` 时可沿用原 `revision` |
| `providers` | 对象 | 是 | `1..=16` 个供应商定义。键名长度 `1..=80`，仅允许 ASCII 字母、数字、`-`、`_`、`.` |
| `primary` | 对象 | 是 | 主模型目标配置 |
| `fallbacks` | 数组 | 是 | 备用模型目标列表，至少 **1** 个、最多 **15** 个 |
| `routing` | 对象 | 否 | 路由与健康检查策略。本机单次尝试为 15 秒，单步为 35 秒，其余使用代码默认值 |

#### `providers.<name>`（供应商定义）

| 参数 | 类型 | 必填 | 约束 / 说明 |
| --- | --- | --- | --- |
| `kind` | 字符串 | 是 | 仅支持 `"opencode_go"` 或 `"openai_compatible"`。使用 `"opencode_go"` 时会附带 `x-opencode-session` 请求头。意图分类请求对 `glm-5.3-flash` 和 `deepseek-v4.1-flash` 均禁用 `thinking`，后者预留 `256` 输出 token |
| `url` | 字符串 | 是 | 完整 HTTPS URL，且其 Origin 必须在环境变量 `AGENT_NACOS_MODEL_ORIGIN` 白名单内；`opencode_go` 类型还要求 Origin 为 `https://opencode.ai`、路径以 `/inference/go/` 开头且以 `/chat/completions` 结尾 |
| `api_key` | 字符串 | 是 | 最长 4096 个可见 ASCII 字符。**留空字符串 `""` 会停用该供应商下的所有模型**，填回有效密钥后自动恢复 |

#### `primary` 与 `fallbacks[]`（模型目标）

| 参数 | 类型 | 必填 | 约束 / 说明 |
| --- | --- | --- | --- |
| `alias` | 字符串 | 是 | 内部模型别名（`1..=80` 字符，且在同一目录内唯一），用于路由顺序、禁用列表和落库指纹 |
| `provider` | 字符串 | 是 | 引用的 `providers` 键名，必须存在 |
| `model` | 字符串 | 是 | 传给供应商接口的真实模型 ID（非空；同一生效目标 `url + model + key` 不能重复出现） |
| `organizations` | UUID 数组 | 是 | 获准调用该模型的企业 UUID 列表，非空且不能包含全零 UUID |
| `context_tokens` | 整数 | 否 | 模型上下文窗口大小，范围 `512..=1048576`，默认 `8192`（当前均设为 `500000`） |

> [!TIP]
> 当前线上 `fallbacks[0]` 的 `alias` 写为 `opencode-go-deepseek-v4-pro`，实际调用的 `model` 字段为 `glm-5.3-flash`，两者是“内部别名”与“远端真实模型 ID”的关系。

#### `routing`（可选，路由超时与健康探测）

| 参数 | 类型 | 默认值 | 合法范围 | 说明 |
| --- | --- | --- | --- | --- |
| `max_attempts_per_step` | 整数 | `min(候选数, 8)` | `1..=8` | 单步模型决策最多尝试发送次数 |
| `step_timeout_ms` | 整数 | `20000` | `attempt_timeout_ms..=60000` | 单步模型决策总超时（毫秒） |
| `attempt_timeout_ms` | 整数 | `8000` | `1..=20000` | 单次模型 HTTP 请求超时（毫秒） |
| `max_inflight_per_model` | 整数 | `4` | `1..=4` | 单个模型最大在途并发请求数 |
| `disabled` | 字符串数组 | `[]` | 须为已定义 `alias` | 临时禁用的模型别名集合（已开始的运行按旧快照结算，新运行跳过） |
| `health.failure_threshold` | 整数 | `2` | `1..=32` | 触发不健康/隔离的失败次数阈值 |
| `health.failure_window_ms` | 整数 | `30000` | `100..=3600000` | 统计失败次数的滑动窗口（毫秒） |
| `health.probe_interval_ms` | 整数 | `15000` | `100..=3600000` | 不健康模型的健康探测基础间隔（毫秒） |
| `health.probe_timeout_ms` | 整数 | `4000` | `1..<probe_interval_ms` | 单次健康探测请求超时（毫秒） |
| `health.recovery_successes` | 整数 | `2` | `1..=16` | 从隔离态恢复所需的连续探测成功次数 |
| `health.recovery_min_age_ms` | 整数 | `30000` | `1..=3600000` | 隔离后至少经过多长时间才允许恢复（毫秒） |
| `health.max_backoff_ms` | 整数 | `120000` | `probe_interval_ms..=7200000` | 探测退避的最大间隔上限（毫秒） |

---

## 5. `PSI_AGENT / tenant-calendars.toml`

按企业配置自然周起点、业务时区和自定义会计期间。Worker 收到更新后会校验并原子同步到 Agent 库 `agent_tenant` 表及 `agent_calendar_revision` 表。源码见 [calendars.rs](../psi-agent/agent-service/src/calendars.rs) 与 [worker.rs](../psi-agent/agent-service/src/worker.rs#L1552-L1563)。

### 当前配置内容

```toml
schema_version=1
revision=2
[overrides]
```

### 参数说明

| 参数 | 类型 | 必填 | 约束 / 默认值 | 说明 |
| --- | --- | --- | --- | --- |
| `schema_version` | 整数 | 是 | 固定 `1` | 配置格式版本号 |
| `revision` | 整数 | 是 | 必须 `> 1`（当前 `2`） | 修订版本号（库内初始默认基线为 `1`，因此发布覆盖配置须 `> 1`） |
| `overrides` | 表 | 是 | 可为空表 | 键为企业 UUID（非全零），值为该企业的日历覆盖项；从 `overrides` 中移除此前配置过的企业并递增 `revision`，该企业将自动还原为默认值 |
| `overrides.<org_id>.timezone` | 字符串 | 是 | 默认 `Asia/Shanghai` | 合法的 IANA 时区名称（如 `Asia/Shanghai`、`America/New_York`） |
| `overrides.<org_id>.week_start` | 整数 | 是 | `0..=6`，默认 `0` | 自然周第一天：`0`=周一、`1`=周二、`2`=周三、`3`=周四、`4`=周五、`5`=周六、`6`=周日 |
| `overrides.<org_id>.periods` | 数组 | 否 | 默认 `[]`，最多 `120` 项 | 自定义会计期间列表，按 `start` 排序且相邻期间不可重叠（前一期 `end <=` 后一期 `start`） |
| `overrides.<org_id>.periods[].start` | 日期 | 是 | `YYYY-MM-DD` | 会计期间起始日期（包含） |
| `overrides.<org_id>.periods[].end` | 日期 | 是 | `YYYY-MM-DD` | 会计期间结束日期（不含），与 `start` 间隔须在 `1..=366` 天内 |

### 带企业覆盖的配置示例

```toml
schema_version = 1
revision = 3

[overrides."019af901-1129-7000-8000-000000000065"]
timezone = "Asia/Shanghai"
week_start = 0
periods = [
  { start = "2026-11-01", end = "2026-12-01" },
  { start = "2026-12-01", end = "2027-01-01" }
]
```

---

## 6. `PSI_AGENT / tenant-quotas.toml`

按企业配置同一时间最多允许处于活跃状态（占用 `agent_tenant_slot`）的对话运行数 `active_limit`。Worker 收到更新后会校验并原子同步到 Agent 库 `agent_tenant.active_limit` 、`agent_tenant.subject_model_daily_tokens` 与 `agent_quota_revision`。源码见 [quotas.rs](../psi-agent/agent-service/src/quotas.rs)。

### 当前配置内容

```toml
schema_version=1
revision=1
[overrides]
```

### 参数说明

| 参数 | 类型 | 必填 | 约束 / 默认值 | 说明 |
| --- | --- | --- | --- | --- |
| `schema_version` | 整数 | 是 | 固定 `1` | 配置格式版本号 |
| `revision` | 整数 | 是 | 必须 `> 0`（当前 `1`） | 修订版本号，发布变更时递增 |
| `overrides` | 表 | 是 | 可为空表 | 键为企业 UUID（非全零），值为该企业的最大活跃并发对话数，每个值须 `>= 8`；未出现在 `overrides` 中或被移除的企业默认使用 **`8`** |
| `subject_model_daily_tokens` | 表 | 否 | 默认 1,048,576 | 键为企业 UUID，值为该企业每个主体按 UTC 日累计的模型 token 上限，范围 1 至 2,147,483,647。移除条目恢复默认值。 |

### 带企业覆盖的配置示例

```toml
schema_version = 1
revision = 2

[overrides]
"019af901-1129-7000-8000-000000000065" = 16
"3a3a8918-2fb2-4731-ab7f-7c9033c941ad" = 12
```
