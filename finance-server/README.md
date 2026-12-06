# 财务平台

财务平台提供应收应付与资金收付子账。它消费进销存过账，登记并复核银行或现金凭证，处理核销、反核销、冲正、期初建账、费用与银行到账匹配。资金指令在隔离账套中通过本地支付模拟器执行。正式账套使用已核实的线下凭证办理资金收付。

业务约定见[财务接口](docs/接口设计.md)、[一期边界](docs/设计决定与一期边界.md)和[支付接口](../payment-server/docs/接口设计.md#本期支付占位)。

## 本地随机联调

准备一个空的 PostgreSQL 16 测试数据库，并安装 Rust 和 Python 3。从仓库根目录执行。

```bash
export FINANCE_DATABASE_URL=postgresql://127.0.0.1:5432/psi_finance_sim
cargo build --locked --manifest-path finance-server/Cargo.toml
python3 finance-server/tests/simulation_smoke.py
```

脚本会迁移数据库，创建独立企业、模拟成员和临时凭据，启动财务 API 和 Worker。收款、付款、退款及费用金额随机生成，最后校验凭证、核销、可退余额、并发冲突、过账回执与账款余额。传入 `--seed 9144` 可复现金额，`--psql /path/to/psql` 可指定 PostgreSQL 客户端。脚本在隔离库内推进测试收款账户的冷静期，真实的账户核验接口始终保留 24 小时冷静期。

需要持续运行本地账套时，沿用同一个模拟数据库。

```bash
export FINANCE_MODE=simulation
finance-server/target/debug/finance-server migrate
finance-server/target/debug/finance-server seed-simulation
finance-server/target/debug/finance-server serve
```

`seed-simulation` 每次创建新的测试企业，并输出三个测试成员的令牌和一个未入成员的候选主体凭据。HTTP 地址默认为 `127.0.0.1:8182`，接口前缀为 `/api/v1`。业务请求使用 `Authorization: Bearer <token>` 和 `X-Org-Id`，写命令还需要 `Idempotency-Key`。模拟 HTTP 入口只监听本机，数据库初次迁移会固定账套模式。支付凭证携带 `simulated=true`。

## 进程与依赖

| 配置 | 用途 |
| --- | --- |
| `FINANCE_MODE` | `standard` 为默认模式，`simulation` 启用测试账套 |
| `FINANCE_DATABASE_URL` | 财务 PostgreSQL 连接串。首次部署用 `migrate` 应用迁移并初始化账套模式 |
| `FINANCE_HTTP_ADDR` | 默认仅监听回环。标准环境在隔离网络的 TLS 网关后监听其他地址时，需设 `FINANCE_HTTP_PRIVATE_NETWORK=true` 并限制网关以外的访问。仿真环境始终仅监听回环 |
| `FINANCE_CURSOR_KEY` | 生产分页签名密钥，至少 32 字节，同一组 API 实例共享 |
| `FINANCE_ORGANIZATION_NAMES_JSON` | 可选企业名称登记。填写以企业 UUID 为键、名称为值的 JSON 对象。财务企业目录仅附带账号已有启用成员关系的企业名称 |
| `FINANCE_ACCOUNT_URL` | 账号服务的内网 HTTPS gRPC 地址。标准 API 用它在线检查令牌和成员主体 |
| `FINANCE_GRPC_ADDR` | 接收进销存过账、冻结请求和账号目录复核的内网 mTLS 地址 |
| `FINANCE_PSI_ORGS` | 允许进销存工作负载投递或冻结的企业 UUID，使用空格分隔 |
| `FINANCE_PSI_URL` | 进销存内网 HTTPS gRPC 地址。Worker 通过该地址投递财务回执和核实冲销取消决定 |
| `FINANCE_MCP_ADDR` | 面向 `agent-gateway` 的 mTLS Streamable HTTP 地址，路径为 `/mcp` |
| `FINANCE_WORKLOAD_CA`、`FINANCE_WORKLOAD_CERT`、`FINANCE_WORKLOAD_KEY` | 工作负载 CA、服务证书和私钥的 PEM 路径，证书身份采用 `spiffe://psi.local/finance-server` |

`serve` 同时启动 HTTP 和 Worker，`api` 与 `worker` 可在同一财务库上独立部署。标准账套的首位财务管理员通过受控数据库连接执行 `bootstrap-admin ORG_ID ISSUER SUBJECT` 初始化。读写 API 每次重新检查企业成员岗位，MCP 另验 `finance-mcp` 受众、委托范围及网关工作负载身份。

## 历史余额与维护

历史模式使用已签发快照。运行 `issue-snapshot ORG_ID` 时，以数据库实际采集时刻为截止点。日终或月末可预先运行 `issue-snapshot ORG_ID 2026-12-01T00:00:00+08:00`，在未来的指定时刻采集。指定时刻支持微秒精度。采集会短时间阻止账表写入，截止前未取得所需锁时命令失败。使用返回的 `cutoff` 查询 `as_of`，往来余额、核销和已入账资金凭证共享同一快照。

启用历史投影后，可以查询基线之后任意已覆盖的截止时刻。投影追赶中返回 `HISTORY_PROJECTION_PENDING`，超出源历史范围时返回 `HISTORY_NOT_COVERED`。升级前生成的快照继续提供余额和核销，资金凭证覆盖不足时返回同一缺口。[初始化与切换](docs/部署与运行.md#初始化历史投影)

财务阅读岗位可通过 `GET /api/v1/reports/aging` 查看未结往来账龄。客户与供应商、借与贷、不同到期日分别汇总。未核销额等于原额减累计已核销额，资金指令的在途占用仍计入未核销额。上海当地日期超过到期日才开始累计逾期天数；缺到期日的往来项单列为 `undated`。历史查询沿用已签发的 `as_of`，排他截止点恰逢当地午夜时，账龄截至前一日。每个汇总行含全部匹配往来项，分页按汇总行切分。

- `check-balances ORG_ID` 重算核销及在途占用，使用对账差异记录不一致。
- `prepare-audit-partitions` 准备当前月和未来三个 UTC 月份的审计分区。
- `archive-events` 把超过 90 天的已处理收件和已送达发件正文归入财务库的 `finance_archive`，保留原事件键、摘要和消费序号。
- `prune-command-receipts` 清理超过 180 天的命令回执，每次最多 10,000 条。
- `replay-inbox ORG_ID EVENT_ID REASON` 将技术死信按原事件 ID 重新入队，记录重放原因。
- 发往 PSI 的事件在尝试至少 16 次且仍未收到匹配回执时转为死信，日志记录企业 ID、事件 ID 和失败类型。同一业务对象的后续版本等待该事件投递成功，其他对象继续投递。排除失败原因后，运行 `replay-outbox ORG_ID EVENT_ID REASON` 按原事件 ID 恢复投递，重放原因写入审计。

## 进销存交易对账

在财务运行环境执行下列命令。前两个日期按进销存单据的业务日筛选，后两个时刻按财务受理、出具回执或实际入账时间筛选。两个窗口都包含起点、排除终点。企业须在 `FINANCE_PSI_ORGS` 内，`FINANCE_PSI_URL` 和工作负载证书用于连接进销存。

```sh
finance-server reconcile-trades "$ORG_ID" 2026-11-27 2026-11-28 \
  2026-11-27T00:00:00+08:00 2026-11-29T00:00:00+08:00
```

命令分别返回 `psi` 和 `finance` 两个方向的扫描窗口、水位和计数。一笔交易可以出现在两个方向的计数中。每个方向都用企业、过账 ID 和版本向另一侧核对，所以跨日入账也能找到原单。`matched` 表示该版本的明细与终态回执相符，含双方均已登记的业务拒绝。`pending` 表示还要等投递、回执或死信处理。连接中断或水位过期时命令以失败结束，可用原窗口重新执行。

差异进入财务对账差异列表。对账员打开 `GET /api/v1/reconciliation/differences/{id}` 可查看 `trade_evidence` 中两侧的原始事实、读取时刻和水位。相同过账版本、原因和事实重复出现时复用已有记录。人工核实后沿用现有差异处理接口登记处理结果和凭据。扫描期间只写临时快照和差异记录。

## 验证

```bash
cargo fmt --manifest-path finance-server/Cargo.toml -- --check
cargo fmt --manifest-path payment-server/Cargo.toml -- --check
cargo clippy --locked --manifest-path finance-server/Cargo.toml --all-targets -- -D warnings
FINANCE_TEST_DATABASE_URL="$FINANCE_DATABASE_URL" \
  cargo test --locked --manifest-path finance-server/Cargo.toml --test service_boundaries -- --ignored
FINANCE_TEST_DATABASE_URL="$FINANCE_DATABASE_URL" \
  cargo test --locked --manifest-path finance-server/Cargo.toml \
  --test payment_simulator --test ledger_regressions -- --ignored
```

服务边界测试使用临时 mTLS 证书和模拟账号判活服务，验证进销存 gRPC 的企业授权、事件重放、财务 HTTP 受众、MCP 工具权限及委托撤销。`payment_simulator` 直调测试覆盖同载荷复用、异载荷冲突、退款上限、非法命令和模式禁用；`ledger_regressions` 覆盖关户后新登记拒绝与期初余额符号规则。
