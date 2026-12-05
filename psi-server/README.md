# 进销存服务

Rust 工作区包含进销存 API、业务 Worker 和数据库迁移程序。采购员可以创建、确认采购订单，仓管员按授权仓分批收货。质检员可核验效期，把待检数量分批转为合格或隔离。采购收货过账后，Worker 向财务投递应付事件，并将入账回执写回收货单。

## 本地启动

从本目录运行以下命令。迁移使用业务库的迁移凭据，API 使用本服务的运行凭据。业务表位于独立的 PostgreSQL 16 数据库。本地部署使用 `psi_business`。

```sh
cargo build --locked --workspace
DATABASE_URL="$PSI_MIGRATION_DATABASE_URL" cargo run --locked -p psi-migrate
DATABASE_URL="$PSI_API_DATABASE_URL" cargo run --locked -p psi-api
```

| API 环境变量 | 用途 |
| --- | --- |
| `ACCOUNT_ISSUER` | 账号服务配置的公开 HTTPS issuer，按原值核验 |
| `ACCOUNT_GRPC_URL` | 账号内网 HTTPS 地址，主机名须与服务端证书匹配 |
| `ACCOUNT_CA_FILE` | 签发工作负载证书的 CA 文件 |
| `PSI_CERT_FILE`、`PSI_KEY_FILE` | 进销存工作负载的 PEM 证书和私钥，账号服务识别 `spiffe://psi.local/psi-server` |
| `PSI_CURSOR_KEY_FILE` | 至少 32 字节的随机游标签名密钥文件，同一环境各 API 副本共用 |
| `PSI_HTTP_ADDR` | HTTP 监听地址，默认 `127.0.0.1:8080` |
| `PSI_MCP_ADDR` | 网关调用的内网 HTTPS 监听地址，设置后开放 `/mcp` |
| `PSI_MCP_CA_FILE`、`PSI_MCP_CERT_FILE`、`PSI_MCP_KEY_FILE` | 网关客户端证书的信任根及 MCP 服务端证书和私钥 |
| `PSI_MCP_ALLOWED_HOSTS` | MCP 允许的额外主机名，以空格分隔 |
| `RUST_LOG` | 日志过滤级别，例如 `info` |

`GET /health/live` 检查进程存活，`GET /health/ready` 检查业务库连接和企业表。业务请求携带受众为 `psi-api` 的访问令牌。企业选择器返回当前主体已启用的成员记录，其他接口使用 `X-Org-Id` 选择企业。写请求附带 `Idempotency-Key`，并通过账号服务在线判活。工作负载证书的签发步骤见[账号服务说明](../account-server/README.md#grpc-和-mcp)。

联调财务时，在 API 和 Worker 进程分别设置下表中的变量。迁移完成后，用独立进程启动 Worker。

```sh
DATABASE_URL="$PSI_WORKER_DATABASE_URL" cargo run --locked -p psi-worker
```

| 进程 | 环境变量 | 用途 |
| --- | --- | --- |
| API | `PSI_GRPC_ADDR` | 财务回执、冲销状态和成员引用验证共用的内网监听地址 |
| API | `PSI_GRPC_CERT_FILE`、`PSI_GRPC_KEY_FILE` | 内网 gRPC 服务端证书和私钥 |
| API | `PSI_GRPC_CA_FILE` | 验证账号服务和财务服务客户端证书的 CA 信任包，省略时使用 `FINANCE_CA_FILE` |
| API | `PSI_FINANCE_ORGS` | 允许财务投递回执、查询冲销状态的企业 UUID，以空格分隔 |
| API、Worker | `FINANCE_CA_FILE` | 验证财务工作负载证书的 CA |
| Worker | `FINANCE_GRPC_URL`、`PSI_CERT_FILE`、`PSI_KEY_FILE` | 财务内网 HTTPS 地址及进销存客户端证书和私钥 |

财务侧设置 `FINANCE_PSI_URL` 指向进销存内网 gRPC 地址，`FINANCE_PSI_ORGS` 登记对应企业。进销存通过客户端证书中的 `spiffe://psi.local/finance-server` 识别财务发送方。

MCP 网关使用身份为 `spiffe://psi.local/agent-gateway` 的客户端证书，以及账号服务为受众 `psi-mcp` 签发的委托票据。工具列表取票据范围与当前成员岗位的交集。授权企业来自票据，报表证据绑定生成快照的成员。成员目录联调时，在账号服务将 `ACCOUNT_PSI_DIRECTORY_URL` 指向 `PSI_GRPC_ADDR` 对应的 HTTPS 地址，并配置身份为 `spiffe://psi.local/account-server` 的目录客户端证书。成员引用有效期为五分钟。[工具与参数](docs/进销存服务MCP设计.md)

启用 MCP 后，业务 HTTP 和 MCP 分别使用最多 8 和 2 条数据库连接。未启用 MCP 时，业务 HTTP 保留 10 条。库存期间与销售贡献报表单次查询最多 366 天，每个显式仓库或 SKU 列表最多 200 个 ID，生成事务中的 SQL 单条语句最多执行 10 秒。

完成订单数值验收用例后，可以用同一仓库、SKU、批次和销售单验证 MCP。运行者需要该企业的业务读权限、成本查看权和成员目录权限，网关委托票放在环境变量 `PSI_TEST_MCP_TOKEN` 中。

```sh
python3 tests/mcp_acceptance.py --endpoint "$PSI_MCP_URL" --ca "$PSI_MCP_CA_FILE" \
  --cert "$GATEWAY_CERT_FILE" --key "$GATEWAY_KEY_FILE" --warehouse "$WAREHOUSE_ID" \
  --sku "$SKU_ID" --lot "$LOT_ID" --sales-order "$SALES_ORDER_ID" --member "$MEMBER_ID"
```

## 数据库运行角色

由 DBA 为进销存业务库准备相互独立的登录账号。迁移账号拥有业务库及其对象。API、Worker、运维接口和指标采集账号使用独立的普通角色，凭据由部署环境注入。角色配置文件只包含账号名，部署角色按实际命名替换。启用跨角色锁等待采集时，由 DBA 给监控账号授予 `pg_read_all_stats`。

```json
{
  "api": "psi_api_runtime",
  "worker": "psi_worker_runtime",
  "operations": "psi_ops_runtime",
  "monitor": "psi_metrics_runtime"
}
```

用迁移账号先执行数据库迁移，再运行授权命令。命令在一个事务内重新应用当前版本的授权。启用新表或新的运行入口后，在滚动发布前按同样顺序重新执行。部署未启用运维接口或独立监控时，可以省略对应配置项。轮换为新账号时由 DBA 撤销旧账号的访问。

```sh
DATABASE_URL="$PSI_MIGRATION_DATABASE_URL" psi-migrate
DATABASE_URL="$PSI_MIGRATION_DATABASE_URL" psi-migrate configure-roles roles.json
```

| 角色 | 连接配置 | 授权范围 |
| --- | --- | --- |
| 迁移 | 迁移 Job 的 `DATABASE_URL` | 迁移、分区维护、企业初始化与专项业务授权 |
| API | API 的 `DATABASE_URL` | 处理业务单据、追加库存分录与审计、接收财务回执。可读取盘点职责分离需要的审计定位字段 |
| Worker | Worker 的 `DATABASE_URL` | 领取任务、写财务回执映射、释放预留、生成投影并归档。库存余额只允许更新预留数量 |
| 运维接口 | API 进程的 `PSI_OPS_DATABASE_URL` | 查询死信、修改重放状态并追加运维审计 |
| 指标采集 | Worker 的 `PSI_METRICS_DATABASE_URL` | 读取队列时间、状态和运行指标涉及的列 |

运行账号无法修改或卸载业务表和既有审计、库存流水。PostgreSQL 行锁所需的少数更新权限落在数据库保护的标识列上。以下演练会创建私有测试库，验证普通迁移角色可授权，并逐项检查运行账号对历史和敏感字段的操作权限。[PostgreSQL 行锁权限](https://www.postgresql.org/docs/16/sql-select.html#SQL-FOR-UPDATE-SHARE)

```sh
python3 ops/check_runtime_roles.py --pg-bin "$PG16_BIN" --migrate-bin target/debug/psi-migrate
```

## 时钟保护

生产部署在每个 API 和 Worker 上配置 `PSI_CLOCK_CHRONYC`（`chronyc` 的绝对路径）和 `PSI_CLOCK_CHRONY_HOST`（该进程所在节点的 chronyd 监控地址）。给容器开放只读监控命令所需的访问。提供 `PSI_CLOCK_CONFIG` 可覆盖随包的 `[clock]` 配置。省略这组选项的本地联调可沿用宿主机时钟，指标的 `psi_clock_guard_enabled` 此时为 0。[阈值与故障处置](docs/分布式部署与运行.md#时钟监控与故障恢复)

启用后，进程先确认 chrony 已同步，再用独立数据库连接测量写库的时钟与往返时间。每个启用保护的进程额外占用最多一个数据库连接。默认误差估计达到 100 ms 时告警，达到 1 s、出现时钟跳变、参考时间过期或无法采样时暂停服务。样本新鲜度按单调时钟判断。

受影响副本保留存活探针。就绪探针和业务 HTTP 返回 `503 CLOCK_UNTRUSTED`，内网 gRPC 返回 `UNAVAILABLE`。Worker 暂停领取及发送新的任务。已发出的调用可能完成，恢复后继续沿用原业务键，由对端去重。新启动或故障恢复需连续三个正常样本。运维可配置 `PSI_CLOCK_HOLD_FILE`，在预设路径放置文件，保持该实例暂停直到完成在途任务和租约核对。

## 指标采集与压测

API 和 Worker 可分别设置 `PSI_METRICS_ADDR`，在独立的内网端口提供 `GET /metrics`。每个副本都作为单独的采集目标。Prometheus 使用 `psi-api` 和 `psi-worker` 两个任务名，以 `cluster` 标签区分环境和集群。采集端口仅通过内部监控网络访问。监听非回环地址时显式设 `PSI_METRICS_PRIVATE_NETWORK=true`，并在部署网络限制只允许监控端访问。

API 输出按过账、报表和其他操作划分的请求耗时直方图，按状态类别区分处理结果。API 和 Worker 都输出本进程连接池的已打开、空闲和最大连接数。API 和 Worker 使用 JSON 日志，可用 `correlation_id` 关联请求、过账号和财务事件。Worker 额外输出 PostgreSQL 事务提交、回滚、死锁和当前锁等待，以及出入站事件、死信、通知、临期扫描、日结重算和追溯导出的积压数量与最老年龄。成功过账的 P95 规则使用 500 ms 门槛。各 Worker 读取的是同一主库，规则用最大值汇总数据库队列，避免对副本上的相同记录重复计数。[Prometheus 告警规则](ops/monitoring/psi.rules.yml)

启用独立的 API 和 Worker 数据库角色时，可将 `PSI_METRICS_DATABASE_URL` 指向同一业务库的只读监控角色，授予它监控查询涉及表的读取权限和 PostgreSQL 的 `pg_read_all_stats` 角色成员资格，以统计其他业务角色的锁等待。该连接池每个 Worker 最多一个连接。省略时使用 Worker 原有连接池，指标会反映有多少进销存会话的状态可见。

在隔离账套准备一个使用固定基本单位、无需批次和效期的商品，以及测试供应商。设置 `PSI_TEST_PURCHASER_TOKEN` 和 `PSI_TEST_WAREHOUSE_TOKEN`。下面的命令跨两个 API 副本，在同一仓和商品上同时运行两倍所填峰值的收货过账和期间报表。它统计实际完成数、客户端 P95、压测端并发额度耗尽的请求数和财务入账耗时，并核对累计收货量与过账号。

```sh
python3 tests/peak_posting_and_reports.py \
  --api "$PSI_API_REPLICA_1" --api "$PSI_API_REPLICA_2" \
  --org "$TEST_ORG_ID" --warehouse "$TEST_WAREHOUSE_ID" \
  --sku "$TEST_SKU_ID" --supplier "$TEST_SUPPLIER_ID" --unit "$TEST_BASE_UNIT" \
  --seconds 60 --peak-posting-rps "$PEAK_POSTING_RPS" --peak-report-rps "$PEAK_REPORT_RPS"
```

两个 API 地址均包含 `/api/v1`。脚本会写入采购、收货及财务往来，适合在隔离测试环境运行。验收时可同时采集锁等待、积压和连接池水位。[上线前演练](docs/分布式部署与运行.md#上线前演练)

## 备份恢复核对

进销存和财务共用库存与往来核对脚本。逻辑备份使用 `ops/restore_drill.py`，独立 PostgreSQL 16 实例的基础备份和 WAL 使用 `ops/pitr_drill.py` 恢复到同一个切点。两条流程都可以通过 `--required-posting` 确认故障前已入账的过账在两库可追溯。[恢复演练命令](docs/分布式部署与运行.md#进销存与财务-wal-时间点恢复演练)

## 主备切换演练

`ops/failover_drill.py` 自行准备 PostgreSQL 16 主库、流复制备库、账号及财务测试库和两组进销存进程。使用装有 Python 3.9+ 和 OpenSSL 的普通本地账号。构建本仓库的 `account-api`、`psi-api`、`psi-worker`、`psi-migrate` 和 `finance-server` 后，从 `psi-server` 目录运行。二进制位于其他目录时可传入 `--psi-bin`、`--account-bin` 和 `--finance-bin`。

```sh
python3 ops/failover_drill.py --pg-bin "$PG16_BIN"
python3 ops/failover_drill.py --pg-bin "$PG16_BIN" --disconnect-standby-before-last-post
```

第一条验证旧主停止后，两组原进程经同一数据库入口自动重连，已提交的收货用原幂等键重试仍取得原回执。第二条模拟最后一笔过账未复制即断主，报告缺失过账号、原收货单和 WAL 位置差，并将 `safe_to_resume_writes` 标记为 `false`。[主备演练与验收口径](docs/分布式部署与运行.md#进销存数据库主备切换演练)

## 审计分区与恢复

迁移会预建本月及未来三个 UTC 月份的审计和库存日结分区。部署侧用迁移账号每日运行 `psi-migrate prepare-partitions`，滚动补齐月份，重复执行会沿用现有分区。业务角色继续通过父表写入。缺少审计分区时，Worker 指标 `psi_db_audit_months_missing` 会触发告警。补建单月仍可运行 `psi-migrate prepare-month YYYY-MM`。

运维按已批准的保留期限选择历史月份。导出会封存旧月，继续提供在线读取，禁止补写该月份。归档目录包含 PostgreSQL CSV 正文和清单，记录来源表、UTC 起止日、实有时间范围、行数、封存编号和 SHA-256。

```sh
DATABASE_URL="$PSI_MIGRATION_DATABASE_URL" psi-migrate export-audit-month "$MONTH" "$ARCHIVE_BUNDLE"
DATABASE_URL="$PSI_RESTORE_DATABASE_URL" psi-migrate restore-audit-month "$ARCHIVE_BUNDLE"
DATABASE_URL="$PSI_MIGRATION_DATABASE_URL" psi-migrate detach-audit-month "$ARCHIVE_BUNDLE"
```

`PSI_RESTORE_DATABASE_URL` 指向已迁移的隔离库。恢复将数据写入 `psi_archive.audit_restore_YYYY_MM`，逐项复核原时间范围、行数和摘要。归档副本应先保存到部署指定的独立存储，再卸载线上分区。卸载前会重新比较归档包和已封存的在线数据。校验通过后，原分区移入 `psi_archive`，后续分区预建不会重开这个月的审计写入口。

## 企业初始化与成员授权

运维可在迁移完成后初始化企业、业务仓和第一名管理员。先运行 `cargo run --locked -p psi-migrate -- org-id` 生成企业 UUID，填入配置文件。以下示例中的账号主体应替换为账号服务中已启用的真实账号，`issuer` 与 `ACCOUNT_ISSUER` 一致。

```json
{
  "org_id": "019a0000-0000-7000-8000-000000000001",
  "name": "示例企业",
  "timezone": "Asia/Shanghai",
  "issuer": "https://account.example.com",
  "subject": "019a0000-0000-7000-8000-000000000002",
  "operator": "实施负责人",
  "reason": "首次上线",
  "cost_access": false,
  "warehouses": [
    {"code": "WH01", "name": "一号仓", "timezone": "Asia/Shanghai", "kind": "saleable"}
  ]
}
```

```sh
DATABASE_URL="$PSI_MIGRATION_DATABASE_URL" cargo run --locked -p psi-migrate -- bootstrap-admin ./bootstrap.json
```

命令使用与 API 相同的账号 gRPC 地址及客户端证书核验主体。企业、授权仓、管理员和审计记录一起提交。相同配置再次运行返回首次的成员和仓库 ID。变更日常成员权限通过以下接口办理。

| 方法 | 路径（相对于 `/api/v1`） | 用途 |
| --- | --- | --- |
| GET | `/me/access` | 查询本人的企业岗位、业务能力、仓范围及成本权限 |
| GET | `/members`、`/members/{id}` | 管理员查询成员、版本和可执行操作；支持按岗位或启用状态筛选 |
| GET | `/members/grant-options` | 按目标成员和管理员范围查询可授岗位、仓库与成本操作 |
| POST | `/members` | 通过账号服务核验 `issuer` 和 `subject`，以指定的 `roles` 建立成员 |
| PUT | `/members/{id}/roles`、`/warehouse-grants`、`/cost-access`、`/status`（均在该成员路径下） | 替换岗位或仓集合，更新成本权限或启停状态 |

写入使用 `Idempotency-Key` 和 `reason`。修改已有成员还需传详情里的 `expected_version`，版本冲突时 `details.current_version` 返回当前值。仓库集合不完整时，详情返回 `warehouse_ids_complete=false`。管理员仅能替换自己可完整管理的仓库集合。停用成员后保留原授权记录。[成员写入契约](docs/接口设计.md#成员写入)

已有企业新增仓库后，运维可通过 `psi-migrate bootstrap-warehouse-grant ./warehouse-grant.json`，把当前没有授权记录的启用实物仓或隔离仓授给该企业的一名启用管理员。配置包含 `org_id`、`warehouse_id`、`member_id`、`expected_version`、`operator`、`reason` 和 `request_id`。命令同步更新成员版本并记录审计，同一请求可安全重试。首授成功后，管理员在成员管理页面按仓库范围转授。系统在途仓及已有授权记录的仓库不接受首授。

### 档案维护权限

档案维护使用独立的 `catalog.manage` 权限。运维可通过 `psi-migrate set-capabilities ./grant.json` 替换一个成员的专项权限。配置文件包含 `org_id`、`member_id`、`expected_version`、`operator`、`reason`、`request_id` 和 `capabilities`（例如 `["catalog.manage"]`）。实际变更会递增成员版本。相同请求可安全重放，授权变更会出现在成员的 `GET /me/access` 结果中。

获权成员可用 `POST /api/v1/partners` 建立供应商、客户或生产方，提交 `code`、`name` 和至少一个为真的身份字段（`is_supplier`、`is_customer`、`is_producer`）。用 `POST /api/v1/skus` 创建商品时，系统自动建立换算率为 1 的基本单位，也可在 `units` 中登记其他包装单位。例如：

```json
{
  "code": "TEA-250",
  "name": "茶饮料",
  "specification": "250 mL",
  "base_unit": "瓶",
  "qty_scale": 0,
  "tracking_mode": "lot",
  "expiry_required": true,
  "min_receipt_days": 30,
  "min_ship_days": 7,
  "warning_days": 14,
  "units": [{"unit_code": "箱", "measure_mode": "fixed", "base_per_unit": "12"}]
}
```

变重包装使用 `measure_mode=weighed`，换算率留空。尚未被单据或批次使用的商品可以通过 `PUT /api/v1/skus/{id}/tracking-policy` 切换追踪策略，请求携带当前 `rule_version` 作为 `expected_version`。

## 采购订单

| 方法 | 路径（相对于 `/api/v1`） | 功能 |
| --- | --- | --- |
| GET | `/me/organizations` | 分页列出已加入的企业 |
| GET | `/warehouses`、`/warehouses/{id}` | 查询当前岗位和仓授权可见的业务仓 |
| GET | `/skus`、`/partners` 及其 `/{id}` | 查询本企业商品、单位换算及供应商等往来档案 |
| POST | `/purchase-orders` | 创建草稿，返回订单 ID、单号和版本 |
| GET | `/purchase-orders`、`/purchase-orders/{id}` | 查询采购单、可见来源和明细行；部分仓可见时返回 `coverage=partial` |
| POST | `/purchase-orders/{id}/confirm` | 请求体为 `{"expected_version":1}`，成功后返回新版本 |

创建前，当前企业应已有采购成员、仓授权、启用的供应商、仓库、SKU 及其计量单位。下例中的 UUID 替换为本企业的档案 ID。数量和单价通过十进制字符串传入，单价按基本单位计，行净额以人民币分保存。固定包装会核对单位换算，称重包装按传入的基本量计算。

```json
{
  "partner_id": "019a0000-0000-7000-8000-000000000001",
  "business_date": "2026-11-27",
  "due_on": "2026-12-15",
  "lines": [
    {
      "warehouse_id": "019a0000-0000-7000-8000-000000000002",
      "sku_id": "019a0000-0000-7000-8000-000000000003",
      "unit_code": "件",
      "unit_qty": "3",
      "ordered": "3",
      "net_price_per_base": "2.345"
    }
  ]
}
```

## 收货与质检

| 方法 | 路径（相对于 `/api/v1`） | 功能 |
| --- | --- | --- |
| POST | `/receipts`、`/receipts/{id}/post` | 创建收货草稿；用当前 `expected_version` 过账并返回 `posting_id` |
| GET | `/receipts`、`/receipts/{id}` | 查询可见来源、实收数量、入仓质态和财务状态 |
| POST | `/lots/{id}/verify-dates` | 质检员核验授权仓待检批次的生产日和到期日 |
| POST、GET | `/inspections` | 登记质检结论，或按仓库、批次、状态查询质检单 |
| GET、PUT | `/inspections/{id}` | 查询质检及处置明细，或由原质检员更新草稿及凭证 |
| POST | `/inspections/{id}/approve`、`/inspections/{id}/post` | 独立质控主管复核效期品放行；质检员按来源剩余数量和实际库存转桶 |

以下示例从已确认采购单的一行收货。用采购单详情中的 `lines[].line_id` 填写 `purchase_line_id`。批次追踪商品另传 `internal_no` 或已有的 `lot_id`，逐件追踪商品每行传一个字符串 `serial_no`。

```json
{
  "business_date": "2026-11-27",
  "lines": [{
    "purchase_line_id": "019a0000-0000-7000-8000-000000000004",
    "warehouse_id": "019a0000-0000-7000-8000-000000000002",
    "sku_id": "019a0000-0000-7000-8000-000000000003",
    "base_qty": "2"
  }]
}
```

收货成功后，`finance_status=pending` 表示库存已过账、财务回执尚待处理。财务确认所有行后变为 `booked`，整单业务拒绝则变为 `needs_review`。质检在同仓的待检、合格和隔离库存之间移动数量与货值。

批次核验传入 `warehouse_id`、`expected_version`、`produced_on`、`expires_on`、`date_source`、`date_rule_version` 和 `evidence_ref`。收货明细返回批次版本和 SKU 的规则版本。使用最佳食用日推算时，提交 `date_source=gs1_ai15_derived` 及 `best_before_on`，SKU 的 `shelf_life_rule.best_before_to_expiry_days` 指定经确认的日历日差。

创建质检草稿时传入 `source_stock_line_id`、`inspected_at`、`result`、`qualified_qty`、`quarantined_qty`。数量以基本单位的十进制字符串传入。温度与单位成对填写，效期品放行需附 `evidence_ref`。修改草稿时提交完整结论和 `expected_version`。核验依据或结论变更后需重新复核，过账时每个非零处置量产生一对等量、等值的库存分录。

## 销售订单与库存预留

`POST /api/v1/sales-orders` 使用客户 ID、业务日、预计交付日和商品行创建草稿。行数量、包装单位与成交单价的格式与采购订单一致。行内可用 `delivery_on` 约定单独交付日，用 `min_remaining_days` 提高客户的最低剩余效期要求。用 `POST /api/v1/sales-orders/{id}/confirm` 确认后，从订单详情读取 `line_id` 和订单版本。

向 `POST /api/v1/sales-orders/{id}/reserve` 提交以下数据可为一条订单行预留库存。示例请求预留 2 个基本单位。一次申请须全额满足，库存不足返回 `409 STOCK_INSUFFICIENT`，可改用较小数量重新申请。

```json
{
  "sales_line_id": "019a0000-0000-7000-8000-000000000010",
  "expected_version": 2,
  "quantity": "2"
}
```

回执返回新订单版本、尚待分配的数量和每笔预留的 ID、库存桶及到期时刻。效期品优先选最早到期且满足交付要求的批次，无效期批次按首次收货时间分配；逐件品返回保留前导零的序列号。预留只占用可用库存，实物量和货值在实际发货过账时扣减。

`POST /api/v1/reservations/{id}/release` 提交 `expected_version`（预留版本）、`expected_order_version`、`quantity` 和 `reason`，可释放部分或全部占用。`POST /api/v1/reservations/{id}/reallocate` 额外提交同仓同 SKU 的 `target_bucket_id`，成功后回执含来源及目标的新版本，目标缺货则保留原预留。预留期限为约定交付日后第七个当地日结束时，业务 Worker 自动释放仍有余量的到期预留。

## 订单取消、关闭余量与重开

采购员和销售员分别通过 `/api/v1/purchase-orders/{id}` 和 `/api/v1/sales-orders/{id}` 办理本类订单。以下三个动作均使用 POST，提交当前 `expected_version`、非空 `reason` 和幂等键。

| 路径后缀 | 适用场景 |
| --- | --- |
| `/cancel` | 整单尚未履约时取消，须覆盖订单全部仓库。取消后为终态 |
| `/close-remainder` | 关闭已确认订单的剩余量。可用 `line_ids` 指定授权行；省略时检查整单权限并处理全部未结行 |
| `/reopen` | 仓储主管恢复选中行的已关闭量。指定单个行 ID 时可用十进制字符串 `quantity` 部分重开，省略数量则恢复选中行的全部关闭量 |

销售取消或关闭余量时，同一事务释放相关行尚未发货的预留。实发、实收和已过账货值保持原记录。重开后要重新申请配货。回执列出每行本次办理量、剩余关闭量和已释放的预留 ID。

## 销售发货与客户应收

仓管员向 `POST /api/v1/shipments` 提交 `business_date` 和拣货行。每行填写 `reservation_id`、`warehouse_id`、`sku_id`、计划基本量 `base_qty`。按包装录入时附上 `unit_code` 和 `unit_qty`。若提交现场发货时间 `occurred_at`，还需附凭据引用 `evidence_ref`。

实际发货时，向 `POST /api/v1/shipments/{id}/post` 提交版本和整张单的实拣结果。下例是按数量管理的商品。批次品每行另填实际扫描的 `lot_id`，序列号商品另填 `serial_no`，每件占一行。同一预留在草稿中拆成多行时，用发货单详情中的 `line_id` 标明对应关系。

```json
{
  "expected_version": 1,
  "lines": [{
    "reservation_id": "019a0000-0000-7000-8000-000000000011",
    "actual_qty": "2"
  }]
}
```

整单可见时，已确认订单的 `fulfillment_status` 区分待履约（`pending`）、部分履约（`partially_fulfilled`）、全部履约（`fulfilled`）和余量关闭（`remainder_closed`）。部分发货保留未用的预留。变重商品实称量超过原预留时，服务会在同一事务检查订单待配量和该桶可用量，补足后才扣库存。若任一行过期、被召回、错扫或超量，整单回滚。

`GET /api/v1/shipments/{id}` 可查看实发量、成交金额与财务回执状态。有成本权限的成员还可看到出库成本。财务确认前为 `pending`，建好客户应收后为 `booked`。库存流水、销售订单和财务应收都可用同一 `posting_id` 核对。

## 销售退货与采购退供

仓管员用 `POST /api/v1/sales-returns` 或 `POST /api/v1/purchase-returns` 创建草稿。两种单据均填写 `business_date` 和 `lines`。每行填原发货或收货的实物行 `original_line_id`、`warehouse_id`、`sku_id` 和退货数量。批次品须带原 `lot_id`，序列号商品逐件提交原 `serial_no`。采购退供还须指定实际扣货的 `bucket_id`。

按基本单位退货时传 `base_qty`。按原固定包装退货时传 `unit_code` 和 `unit_qty`，系统用累计包装量算出本次基本量。变重包装另填实称 `base_qty`。

对草稿调用 `POST /{id}/post` 并提交 `expected_version` 后，销售退回按原发货成本入待检桶；异常退回可指定 `quality=quarantined`，召回批次及隔离仓强制入隔离桶。采购退供按所选桶的可用量和加权成本扣库存。退货价款按原履约行累计分摊。用同一资源的 `GET /{id}` 可查看来源和财务回执。具有成本权限的成员还可查看 `cost_minor` 和采购退供价差 `variance_minor`（原价款冲减额减去出库成本，单位为分）。

身份待查的实物按标签单独收件。仓管向 `POST /api/v1/unidentified-returns` 提交保管仓 `warehouse_id`、标签 `custody_tag`、描述 `description`、清点单位 `unit_code`、数量 `quantity` 和凭据 `evidence_ref`。收件阶段只记录保管事实。查明来源后，向 `POST /api/v1/unidentified-returns/{id}/claim` 提交 `expected_version`、原发货行 `original_line_id`、实物数量及相应的批次或序列号。认领人须有两仓权限。整件核对后，系统在同一事务生成原仓销售退货并绑定收件记录，`GET /api/v1/unidentified-returns/{id}` 可查看认领状态。

## 临期告警和站内通知

仓管员、仓储主管、质检员及质控主管可查看授权仓库的临期告警。每个仓库按当地日历日计算剩余天数。例如，临期阈值为 2 天、12 月 5 日到期的批次，12 月 3 日进入提醒范围，12 月 6 日显示为已过期。同一天重复扫描只更新发生次数和当前库存。确认后停止该条告警的新提醒，下一业务日有余额且仍符合条件的批次会产生新告警。

| 接口 | 用法 |
| --- | --- |
| `GET /api/v1/alerts` | 列出授权仓库的告警，含批次、实际库存仓、结存量、到期日、剩余天数和状态。支持 `limit`、`cursor` |
| `GET /api/v1/notifications` | 列出已投递给当前成员的站内通知，撤销仓库权限后，对应通知也从查询结果中消失 |
| `POST /api/v1/alerts/{id}/ack` | 携带 `Idempotency-Key`，请求体如 `{"expected_version":1}`，成功后状态为 `acked` |
| `POST /api/v1/alerts/{id}/resolve` | 携带 `Idempotency-Key`，提交当前 `expected_version` 和非空的 `resolution`。解决后，若当天扫描确认风险曾消失又出现，同一条告警会重开 |

### 邮件和 Webhook 投递

Worker 从 `PSI_ALERT_CHANNELS_FILE` 指定的 JSON 文件读取目标。所有副本挂载相同配置，启动时生效。每个目标绑定一个企业、一名成员和一个渠道引用。扫描时只为当前有权的成员登记任务，发送前再次检查告警、岗位与仓库授权。确认告警后停止领取新发送，已提交给渠道的请求仍会登记回执。

```json
{
  "targets": [
    {
      "org_id": "00000000-0000-0000-0000-000000000001",
      "member_id": "00000000-0000-0000-0000-000000000002",
      "channel": "email",
      "target_ref": "warehouse-lead",
      "endpoint": "https://mail.example.test/emails",
      "bearer_token": "replace-with-provider-token",
      "from": "inventory@example.test",
      "to": "warehouse@example.test"
    },
    {
      "org_id": "00000000-0000-0000-0000-000000000001",
      "member_id": "00000000-0000-0000-0000-000000000002",
      "channel": "webhook",
      "target_ref": "warehouse-duty",
      "endpoint": "https://hooks.example.test/inventory",
      "idempotency_window_seconds": 86400
    }
  ]
}
```

邮件投递到支持 `from`、`to`（地址数组）、`subject`、`text` 字段的 HTTPS 邮件 API。Webhook 收到 `ExpiryAlert.v1`，含企业、告警编号、业务日、告警等级和库存批次详情。接收端返回 2xx 后记录为 `sent`，邮件的这一状态表示邮件服务商已受理。自建 CA 可通过 JSON 顶层的 `ca_file` 指定。收件地址和凭据保存在挂载文件中。

两个渠道各自携带 `Idempotency-Key`，后续重试沿用原键和首次登记的正文。只有接收端承诺按该键去重时才填写 `idempotency_window_seconds`，数值取接收端实际保证的秒数。省略或设为零时，连接建立失败和明确限流仍可退避重试，回执不明则转为 `review`。后台按指数退避，并遵守接收端的 `Retry-After`；同一轮最多尝试 12 次。更换成员、目的地址或去重约定时使用新的 `target_ref`，单独轮换访问令牌可以沿用原引用。

运维可用迁移工具检查某条告警的各渠道结果。向接收方核对投递键后，在复核文件填写 `org_id`、`alert_id`、`channel`、`target_ref`、`expected_attempts`、`operator`、`request_id`、`evidence_ref` 和 `decision`。对端确认已收妥时选 `confirmed_sent`；确认未收到时选 `confirmed_not_sent`，允许 Worker 重新校验授权后发送。复核结果写入审计，同一请求号可重放。

```sh
psi-migrate inspect-alert-deliveries "$ORG_ID" "$ALERT_ID"
psi-migrate review-alert-delivery review.json
```

### 告警归档

后台将已解决满一年、且所有投递都已结束的告警归档。告警和完整投递记录在同一事务内写入 `psi_archive.alert`，校验摘要后移出在线列表。运维可按企业和告警编号读取归档，命令会核验 SHA-256 并返回原告警及每个渠道的投递状态。

```sh
psi-migrate read-archived-alert "$ORG_ID" "$ALERT_ID"
```

## 财务拒账后的重投

仓管员或仓储主管可以通过 `GET /api/v1/trade-postings/{posting_id}` 查看当前的 `aggregate_version`、`finance_status`、回执号和拒账原因。有整单仓库权限的仓管员在财务明确整单拒账后，向 `POST /api/v1/trade-postings/{posting_id}/retry` 提交 `expected_version`、`rejected_event_id` 和 `reason`。如需纠正交付给财务的到期日，可同时提交 `due_on`。

重投从原交易快照逐行取数，包括零分行。响应中的 `posting_id` 仍指向原库存过账，`event_id` 和 `aggregate_version` 标识本次财务投递。仓管员可以按同一幂等键重试，或查询过账号查看财务回执。

交易事件已投递五分钟仍未收到回执时，Worker 按企业、过账号和版本向财务查询。财务确认查无时，Worker 校验原信封摘要后补投。已有回执时，核对来源事件、行键、金额、成本和币种，再把原回执交给 Inbox。Worker 将不符的行和值记入 `trade_receipt_discrepancy`，后续检查仍能追溯第一次发现的差异。

终态事件正文在线保留 90 天，Worker 把到期正文归档到独立的 `psi_archive` schema。进销存保留事件号、摘要和归档引用，财务回执也可从财务自己的归档中取回。已有外部归档引用但当前库缺少原正文时，检查结果为 `source_archive_required`。

### 拒账后发现实物数量或库存桶有误

例如，采购收货单登记了 2 件，实际收到 3 件。仓管员创建更正单时在 `POST /api/v1/reversals` 中附上 `replacement`，并由另一名有权主管审批。制单和审批都需要原单及替代单所涉及仓库的权限。

| 请求字段 | 填写内容 |
| --- | --- |
| `replacement.expected_version` | 原过账当前的 `aggregate_version` |
| `replacement.rejected_event_id` | 原过账详情里的拒账回执号 `finance_reply_event_id` |
| `replacement.corrected.kind` | 与原单一致，支持 `receipt`、`shipment`、`sales_return`、`purchase_return` |
| `replacement.corrected.document` | 对应单据的完整创建请求，按实际收发、退货数量和库存桶填写。本例填实收 3 件 |

审批后查询更正单的 `proof_status`。后台从财务取得当前整单拒账且无分录的确认后，状态变为 `verified`，此时可调用 `/post`。若仍为 `awaiting` 或 `unconfirmed`，过账返回 409。过账成功时，原单的 −2 件与替代单的 +3 件同时提交，财务按新单入账。更正单详情中的 `posting_id` 指向反向库存分录，`replacement_posting_id` 指向可查询财务回执的新过账号。同号重投与登记替代过账并发时，仅一方能成功。

## 跨服务死信查询与重放

设置 `PSI_OPS_ADDR` 后，API 在独立的内网地址启动 `ops.v1.DeadLetterService`。同时配置 `PSI_OPS_CA_FILE`、`PSI_OPS_CERT_FILE`、`PSI_OPS_KEY_FILE` 和 `PSI_OPS_GRANTS_FILE`。授权文件以 mTLS 证书 URI 为键，例如 `spiffe://psi.local/ops/reviewer`。值包含 `org_ids`（可操作的企业 UUID 数组）和 `replay`（是否允许重放）。同一证书上的授权按企业检查。设置 `PSI_OPS_DATABASE_URL` 可使用单独的运维数据库角色。

```sh
grpcurl -cacert "$OPS_CA" -cert "$OPS_CERT" -key "$OPS_KEY" \
  -import-path proto -proto ops.proto \
  -d "{\"orgId\":\"$ORG_ID\",\"direction\":\"outbox\",\"status\":\"pending\"}" \
  "$OPS_ADDR" ops.v1.DeadLetterService/List
```

查询结果按故障时间与事件号倒序排列。可按 `from`、`until` 限定左闭右开的时间范围，按 `eventType` 过滤，或将响应的 `nextCursor` 传入下一页的 `cursor`。响应只包含定位和故障分类字段。用 `direction=inbox` 查询进销存已接收但处理失败的财务回执。

修复后调用 `Replay`。请求体的 `key` 沿用查询返回的完整定位键，`expectedFailedAt` 填该条记录的 `failedAt`，并提供新的 `idempotencyKey` 和原因 `reason`。重放核对原信封摘要并恢复本轮处理次数，原事件号、聚合序号和正文沿用。成功响应 `queued` 表示已交回后台处理。同请求号可重放原回执，故障时间已经变化时须重新查询后提交。审计记录使用证书 URI 标识操作方。

交易和财务回执占用连续序号，`Discard` 会拒绝跳过这类消息。Outbox 重放并确认送达满 180 天后，后台校验原信封摘要并归档。用 `direction=outbox`、`status=archived` 可继续按原事件查看归档元数据。[失败队列与字段定义](docs/运行与数据生命周期.md#失败队列与重放)

## 原单冲销

仓管员用 `POST /api/v1/reversals` 创建更正草稿，提交 `original_posting_id`、`business_date`、`reason`，可以附 `evidence_ref`。系统复制整张原过账。传入 `original_line_ids` 时，必须列出全部原执行行。原库存流水和财务快照可继续按原过账号查询。

在 `/api/v1/reversals/{id}` 下调用下列动作。写请求带 `Idempotency-Key`，动作请求使用上次回执中的 `version` 作为 `expected_version`。

| 动作 | 处理结果 |
| --- | --- |
| `POST /submit`、`POST /reject` | 仓管员将草稿送审。主管填写原因可驳回至草稿，重新送审时使用新版本。 |
| `POST /approve` | 由制单人以外的主管复核。直接审批草稿时，同一事务先记录送审、再记录批准，两次状态变化各产生一个版本。已有有效退货、质检或后续调拨时，409 回执的 `details.blocking_refs` 列出可见的阻塞单据。 |
| `POST /post` | 按原桶、原数量和原货值写反向分录。已入账的收发货和退货同时发出财务冲销事件。发货恢复订单待发量，有效预留恢复占用，已过期或已有后继预留时记录释放。 |
| `POST /cancel` | 填写取消原因。已申请财务冻结时，进销存记录取消决定，后台按原请求释放冻结。已过账返回 409。 |
| `GET /api/v1/reversals/{id}` | 返回当前 `status`、`version`、原过账号和来源行。涉及财务时可查看 `hold_state`、`hold_error` 和 `finance_status`，已过账时返回 `posting_id`。 |

冻结或释放仍在处理时，接口返回 202。客户端可查询进度，或以同一幂等键和原请求体重试。Worker 重启后沿用已登记的财务请求号。进销存与财务确认的行集合一致后才继续。两个更正单竞争同一原行时，成功的单据可重放原过账回执，另一张返回 `409 ALREADY_REVERSED`。

库存期初更正另需 `expected_opening_version`，取自期初批次详情。制单与送审、审批、过账分别校验 `opening.import`、`opening.approve`、`opening.post`。过账成功后，原批次的 `reversal_ref` 指向更正过账，原导入行保留，再次导入同一文件会得到新的批次号。

## 仓内报损

仓管员向 `POST /api/v1/losses` 提交 `business_date` 和 `lines`。每行填写 `warehouse_id`、`sku_id`、`base_qty`；批次商品填 `lot_id`，逐件商品按原样扫入 `serial_no`。提交审批前补全实际出库桶 `loss_bucket_id`、损耗分类 `loss_reason_code`、原因 `reason`、责任成员 `responsible_member_id` 和凭据 `evidence_ref`。仓内破损用 `damaged`，过期用 `expired`。

| 操作 | 接口 | 结果 |
| --- | --- | --- |
| 改草稿 | `PUT /api/v1/losses/{id}` | 提交业务日期、完整行集合和 `expected_version`，保存新版本 |
| 送审与复核 | `POST /api/v1/losses/{id}/submit`、`/approve` | 仓管员送审，另一名仓储主管按该版源桶、质态和证据批准 |
| 驳回、撤回或作废 | `POST /api/v1/losses/{id}/reject`、`/withdraw-approval`、`/cancel` | 提交版本与原因。已提交或已批准的单据须先回到草稿才能调整桶或数量 |
| 扣库存 | `POST /api/v1/losses/{id}/post` | 仓管员提交批准后的版本。按指定桶可用量扣减，货值取该桶的移动加权成本，同单多行按行号累计取整 |
| 查单 | `GET /api/v1/losses`、`GET /api/v1/losses/{id}` | 列表支持状态、仓库及单号筛选。详情返回可见明细、审批记录、库存分录和可执行动作 |

在隔离测试企业中，可用 [报损联调脚本](tests/loss_roundtrip.py) 验证一笔真实扣库。指定 `--psi`、`--org`、`--bucket` 和 `--responsible-member`，以 `PSI_TEST_WAREHOUSE_TOKEN` 和 `PSI_TEST_SUPERVISOR_TOKEN` 提供两个账号的令牌。脚本会扣除所选桶的一个基本单位。

## 库存期初导入

向 `POST /api/v1/opening-imports` 提交盘点表的来源引用、业务日、总货值和逐行数据。总货值和行货值都以分为单位，数量保留为十进制字符串。以下示例导入 3 件合格品，总货值 12.50 元。仓库和 SKU 使用本企业实际建档的 ID。

```json
{
  "source_ref": "stocktake/2026-11-27",
  "business_date": "2026-11-27",
  "total_minor": "1250",
  "rows": [{
    "warehouse_id": "019a0000-0000-7000-8000-000000000002",
    "sku_id": "019a0000-0000-7000-8000-000000000003",
    "unit_code": "件",
    "unit_qty": "3",
    "base_qty": "3",
    "quality": "qualified",
    "input_value_minor": "1250"
  }]
}
```

创建后，向 `/api/v1/opening-imports/{id}` 下的 `validate`、`approve`、`post` 依次发起 POST。每一步都带上前一步返回的版本（`expected_version`）和本次操作的幂等键。录入人需要 `opening.import`，另一名成员以 `opening.approve` 批准，过账人需要 `opening.post`。三步均要求覆盖批次内所有仓库。

用 GET 查询批次详情或其 `/rows` 子路径，可按来源行号核对错误或过账回执。审批前发现问题可取消批次再提交。整批过账成功后，可从库存流水的 `opening_import_id` 和 `opening_row_id` 查回盘点来源。

## 库存查询

`GET /api/v1/inventory/balances` 按库存桶返回在库量、预留量和当前可配量。可配量按仓库当地日期检查发货效期，同时考虑仓库类型、质态、召回和盘点冻结。取一行的 `bucket_id` 请求 `GET /api/v1/inventory/entries?bucket_id=…`，可查该桶的收货或质检分录、来源采购单和供应商。两端均按仓授权过滤，仅有成本权限的成员能看到货值。

`GET /api/v1/lots/expiring` 返回授权仓内有余额的效期批次，默认使用各 SKU 的临期提醒天数。传 `cutoff=YYYY-MM-DD` 可查看到期日在指定日期及以前的批次。同名参数在余额查询中筛选到期日，在流水查询中筛选单据业务日期。

## 批次召回与追溯

质控主管向 `POST /api/v1/recalls` 提交 `lot_ids` 和 `reason` 创建草稿，再向 `/recalls/{id}/activate` 提交 `expected_version`。每个目标批次都须能从主管的授权仓查到。激活对整批货生效，所有仓内和在途库存同时停止销售，已有预留转为待改配；释放或改配前，原桶仍保留相应数量。另一个案件可以引用同一批次。

- `GET /api/v1/lots/{id}/trace` 查询真实批次，支持 `warehouse_id`、`limit` 和 `cursor`。每页含批次信息和可见的库存桶、库存流水、在途余量、预留、发货去向、案件与处置凭据。发货行分列已发、已退、现场销毁和待追回量。库存流水保留历史腿，当前在库量取 `balance`。在途按发运行列示，只有授权的端点会出现在响应里。
- `GET /api/v1/recalls` 可按状态、批次和仓筛选。`GET /api/v1/recalls/{id}` 包含本案可见的批次和发货去向首页，发货行的后续页从 `/recalls/{id}/shipments` 读取。仓范围、成本权限和独立的 `recall.contact.read` 联系方式权限在每次读取时重新核对。
- 质控主管向 `POST /api/v1/recalls/{id}/dispositions` 登记实物处置，指定 `shipment_line_id`、`customer_id`、`lot_id`、`quantity`、`evidence_line_key` 和 `evidence_ref`。`kind=returned` 还要提交已过账、数量相等的 `return_line_id`；`kind=destroyed` 记录现场销毁。一个销售退回行只计一次，同一凭据在多个案件共用同一处置 ID。有效销售退回与销毁合计最多等于原实发量。

客户收到召回通知后，质检员或质控主管通过 `PUT /recalls/{id}/notifications/{shipment_line_id}` 登记 `notified_at`、`evidence_ref` 和案件 `expected_version`。仍有货在客户手里时，用 `outstanding_reason` 记下原因。案件发货列表的 `closure_issue` 指向需要补充的通知、原因或退回凭据。

结案和解禁各自走一次独立审批。质检员或质控主管向 `POST /recalls/{id}/reviews` 提交 `kind`、`expected_version`、`reason` 和 `evidence_ref`。结案使用 `kind=close`；单批解禁使用 `kind=release` 并指定 `lot_id`。另一名质控主管读取 `GET /recalls/{id}/reviews/{review_id}` 核对发货、处置凭证、在库及在途数量，再向其 `/decision` 提交 `decision=approve` 和案件当前版本。核对数据变化时须重新申请。驳回用 `reject`，原申请人撤回用 `withdraw`，两者均填写原因。审批人须覆盖审批快照中的全部业务仓。

结案后批次继续冻结。只有该批次所有已生效案件都批准解禁，才可重新分配合格库存；原先待改配的预留仍须释放或改配。解禁后新发的货只出现在该批次追溯中，原案件保留激活时的发货范围。

### 批次追溯导出

在 API 和 Worker 设置同一个 `PSI_TRACE_EXPORT_BUCKET`，使用私有 S3 兼容桶。通过 `AWS_REGION` 和工作负载身份配置签名。兼容服务可另设 `AWS_ENDPOINT_URL`。对象接口须使用 HTTPS；使用内部 CA 时可通过 `PSI_TRACE_EXPORT_CA_FILE` 挂载 PEM 信任链。

在 `trace-exports/` 前缀内，API 的对象身份只需 `s3:GetObject`。Worker 需要 `s3:PutObject`、`s3:AbortMultipartUpload` 和 `s3:DeleteObject`。为该前缀禁用公开访问，并配置生命周期清理超过两天的对象及未完成分片，覆盖 Worker 中断时遗留的对象。如启用版本控制，还需清理历史对象版本。Worker 临时目录须可写，容量应覆盖单次导出的文件大小。应用会在任务到期后尝试主动删除文件。

设置桶后，通过 `psi-migrate set-capabilities` 授予 `trace.export`。若已启用独立业务数据库角色，应用迁移后重新运行 `psi-migrate configure-roles`。接口和权限见[批次追溯文件](docs/接口设计.md#批次追溯文件)。

## 验证

集成测试使用有建库权限的本地测试账号。SQLx 为用例创建独立数据库、执行迁移，再检验并发重放、仓授权撤回、行金额舍入和整单回滚。

```sh
DATABASE_URL="$PSI_TEST_DATABASE_URL" cargo test --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
```

### 发货收款与部分退款联调

[发货联调脚本](tests/shipment_roundtrip.py)通过正在运行的账号、进销存和财务服务验证整条链路。准备一个测试企业、一个客户和一个按数量追踪的 SKU，授权仓中至少有 3 个基本单位可配。脚本下单 3 个单位，实发 2 个，释放剩余 1 个预留，再将 4.69 元客户应收全额核销。每次运行都会在该测试企业留下真实的业务记录。

设置进销存令牌 `PSI_TEST_SALES_TOKEN`、`PSI_TEST_WAREHOUSE_TOKEN`，以及财务令牌 `FINANCE_TEST_CASHIER_TOKEN`、`FINANCE_TEST_APPROVER_TOKEN`。出纳和审批人使用不同账号。标准测试账套还需 `FINANCE_TEST_ALLOCATOR_TOKEN` 和已启用的银行账户。令牌使用各自服务的受众。

```sh
python3 tests/shipment_roundtrip.py \
  --psi "$PSI_TEST_API_BASE" --finance "$FINANCE_TEST_API_BASE" \
  --org "$TEST_ORG_ID" --customer "$TEST_CUSTOMER_ID" \
  --warehouse "$TEST_WAREHOUSE_ID" --sku "$TEST_SKU_ID" --unit "$TEST_BASE_UNIT" \
  --bank "$TEST_BANK_ACCOUNT_ID"
```

两个 API 地址均包含 `/api/v1`。在隔离的支付模拟账套中，将最后一项替换为 `--merchant "$TEST_MERCHANT_ID"` 即可验证收款指令、独立审批、模拟支付回执和自动核销。附上 `--with-return` 后，脚本再将其中 1 个单位退回待检，核对 2.35 元客户贷项，并验证银行退款核销或模拟渠道原路退款。脚本输出单据、往来项和资金凭证的 ID。

### 订单数量、成本与往来验收

[订单验收脚本](tests/order_acceptance.py)复现[一笔订单的验收样例](docs/业务流程与验收.md#一笔订单的验收样例)。准备一个标准测试账套、尚无往来项的客户，以及在测试仓没有库存记录的批次 SKU。商品使用固定基本单位，关闭效期管理和采购到货必检。脚本用一笔前一业务日的收货建立 10 件、100 元的起点，再按 14 元补进同批次 10 件。

使用上节的三个财务令牌和销售、仓管令牌，另设 `PSI_TEST_PURCHASER_TOKEN`、`PSI_TEST_QUALITY_TOKEN` 和 `PSI_TEST_SUPERVISOR_TOKEN`。仓管需要成本查看权限，审批报损的仓储主管与制单人使用不同账号。

```sh
python3 tests/order_acceptance.py \
  --psi "$PSI_TEST_API_BASE" --finance "$FINANCE_TEST_API_BASE" --org "$TEST_ORG_ID" \
  --customer "$TEST_CUSTOMER_ID" --supplier "$TEST_SUPPLIER_ID" --warehouse "$TEST_WAREHOUSE_ID" \
  --sku "$TEST_SKU_ID" --unit "$TEST_BASE_UNIT" --bank "$TEST_BANK_ACCOUNT_ID" \
  --responsible-member "$TEST_MEMBER_ID"
```

脚本逐笔核对库存、应收和原始流水。最终合格库存 14 件，其中 3 件仍预留，可用 11 件，货值 168 元；客户尚欠 20 元，销售贡献差额 32 元，报损 24 元。运行结果包含订单、批次、银行凭证、直接抵扣和报损单的 ID。


### 跨批次分配与召回验收

[召回验收脚本](tests/recall_acceptance.py)使用真实收货、日期核验和独立复核放行两批货物。在测试仓准备一个全新的效期批次 SKU，基本单位按 kg 计，收货和发货最低剩余天数均不超过 2，客户最低交付天数不超过 2。设置采购、销售、仓管令牌，以及分别属于质检员和质控主管的 `PSI_TEST_QUALITY_TOKEN`、`PSI_TEST_QUALITY_SUPERVISOR_TOKEN`。

```sh
python3 tests/recall_acceptance.py \
  --psi "$PSI_TEST_API_BASE" --org "$TEST_ORG_ID" --supplier "$TEST_SUPPLIER_ID" \
  --customer "$TEST_CUSTOMER_ID" --warehouse "$TEST_WAREHOUSE_ID" --sku "$TEST_SKU_ID" --unit kg
```

脚本核对 2 天和 3 天的交付门槛、跨批发货整单回滚、释放后重新分配 8 kg。另取一批发出 2 kg 后召回，检查仓内仍有 3 kg，随后分别登记退回和现场销毁各 1 kg，核对两个案件的待追回量都归零。

## 库存盘点

仓管员向 `POST /api/v1/counts` 提交 `business_date` 和 `scopes`，每个范围包含一个 `warehouse_id` 和一个 `sku_id`。对单据执行 `freeze` 后，详情的 `scopes` 和 `lines` 列出可清点的范围和库存桶。清点页面隐藏账面数量。所有写入都需要幂等键，修改已有盘点单还需传入最新的 `expected_version`。

| 操作 | 路径（相对于 `/api/v1/counts/{id}`） | 填写与复核 |
| --- | --- | --- |
| 登记实盘 | `PUT /results` | 在 `results` 中传入 `scope_id`、`bucket_id`、`actual_qty`。现场数量为零时填字符串 `"0"`。没有库存桶的范围经现场确认后列入 `empty_scope_ids` |
| 登记新发现库存 | `POST /discoveries` | 传入 `scope_id`、`quality`、`actual_qty`，并按 SKU 追踪方式填写批次或序列号。盘盈过账后才增加在库量 |
| 处理差异 | `POST /submit`、`POST /approve`、`POST /post` | 实盘量低于预留时先由仓储主管释放超额预留。独立主管审批时，为每个账面为零的盘盈桶在 `estimates` 中填写 `bucket_id` 与总货值 `value_minor`（整数字符串，单位为分）。差异过账时同步解冻 |
| 驳回或撤回 | `POST /reject`、`POST /withdraw-approval` | 主管填写 `reason`，退回草稿后可重新清点。原审批保留在历史中 |
| 确认零差异或取消 | `POST /confirm`、`POST /cancel` | 主管填写 `reason`。全范围清点相符方可零差异结案。取消会保留实盘记录。这两种结案都解除冻结，不产生调整分录 |

[盘点验收脚本](tests/count_acceptance.py)使用指定测试仓内已有合格库存的整数计量批次 SKU，验证盲盘、空桶盘盈估价、并发过账、零差异结案及取消。用 `PSI_TEST_WAREHOUSE_TOKEN` 和 `PSI_TEST_SUPERVISOR_TOKEN` 分别提供仓管员和具备成本权限的独立仓储主管令牌。

```sh
python3 tests/count_acceptance.py --psi "$PSI_API" --org "$ORG_ID" --warehouse "$WAREHOUSE_ID" --sku "$SKU_ID"
```

## 跨仓调拨

仓管员向 `POST /api/v1/transfers` 提交 `business_date`、`source_warehouse_id`、`destination_warehouse_id` 和 `lines`。每行包含 `bucket_id`、`base_qty`。企业内两个业务仓分别承担发运与签收。在途仓由系统按发运行分配，盘点冻结、预留余额和仓库权限都在写入时复核。

| 操作路径（写操作相对于 `/api/v1/transfers/{id}`） | 办理方式 |
| --- | --- |
| `POST /dispatch`、`POST /cancel` | 发仓仓管传单头 `expected_version`。发运按源桶成本转入各行专用在途仓。草稿取消需填 `reason` |
| `POST /receive` | 收仓仓管填写 `dispatch_line_id`、该行的 `expected_version`、`base_qty` 和 `business_date`。可分次签收，余量继续在途。签收保留原质态，遇召回或隔离仓则转隔离，效期不满足放行条件时转待检 |
| `POST /send-back` | 发仓仓管按同一套行参数登记实际退回的数量，并填写 `reason`。库存回到原发仓 |
| `POST /losses` | 收仓仓管按同一套行参数登记短少，加填 `reason`、`evidence_ref` 和 `responsible_member_id`。返回报损草稿 ID，在 `/api/v1/losses/{id}` 依次提交、独立审批和过账。只有报损过账才扣减在途 |
| `GET /api/v1/transfers/{id}` | 明细的 `version` 是下次处理该行时的版本，`legs` 可核对逐次签收、退回和途损。成本字段需要成本权限。列表支持按 `status=in_transit` 或 `status=completed` 查询已发运单据的进度 |

每次签收、退回和报损的货值按同一发运行的累计已处理数量分摊，末次结清尾差。调拨和途损均不生成往来单。序列号商品可通过 `GET /api/v1/serials/{serial_id}/trace` 查询发运、在途和到货记录。

[调拨验收脚本](tests/transfer_acceptance.py)使用至少有 10 个可配基本单位的测试库存桶，验证分次签收、超量拦截、独立报损审批和并发重放。设置发仓仓管 `PSI_TEST_WAREHOUSE_TOKEN`、收仓仓管 `PSI_TEST_RECEIVER_TOKEN` 和收仓独立主管 `PSI_TEST_SUPERVISOR_TOKEN`。发仓经办人与收仓主管需能读取成本。

```sh
python3 tests/transfer_acceptance.py --psi "$PSI_API" --org "$ORG_ID" \
  --source "$SOURCE_WAREHOUSE" --destination "$DESTINATION_WAREHOUSE" \
  --bucket "$BUCKET_ID" --responsible-member "$MEMBER_ID"
```

## 库存期间报表与日结

`POST /api/v1/reports/inventory-period` 返回每个 SKU 的基本单位、期初、本期收发、期末、净损耗及证据引用。请求携带幂等键。同一快照保存 15 分钟，翻页时继续核验成员、原仓库范围和当前成本权限。

```json
{
  "basis": "posted_at",
  "start": "2026-11-16T00:00:00+08:00",
  "end": "2026-11-23T00:00:00+08:00",
  "timezone": "Asia/Shanghai"
}
```

- 默认按实际过账时刻取数，含起点、不含终点。`basis=business_date` 时两个边界填写日期，例如 `2026-11-16` 和 `2026-11-23`。服务按库存桶取起始日前、最早待重算日前的最近可信日结，再补算流水。历史补录归入其业务日。
- 可传 `sku_ids` 和 `warehouse_ids`。指定业务仓时默认只统计这些仓的实物。省略仓库过滤时包括可见调拨发运行的在途库存，也可用 `include_transit` 显式控制。在途余额单列，每个在途桶只计一次。同一执行行两端都在查询范围内时，内部移动在期间收发量中相互抵消。证据页仍保留两条分录。
- `GET /api/v1/reports/inventory-period/{id}` 读取原汇总，`GET /api/v1/reports/inventory-period/{id}/evidence` 逐页核对期间库存分录。失去原范围内任一仓的权限后，该用户须按新范围重新生成报表。成本权限变更立即作用于后续读取。过期快照返回 HTTP 410。
- 有授权且确无交易的指定 SKU 返回零。历史分录和库存桶无法核平时，相应 SKU 返回 `missing=INVENTORY_HISTORY_INCOMPLETE`。历史可配量还受当时的预留、冻结与召回影响，实时可配量请查库存余额接口。

Worker 按企业租约处理已过仓库当地午夜的业务日。在一致性快照内计算后，Worker 复核租约并按版本清除已经发布的标记。遇到历史补录会重算受影响库存桶的后续日结。迁移会准备当前月和未来三个月的分区。要回算更早月份，用迁移账号逐月执行以下命令。

```sh
DATABASE_URL="$PSI_MIGRATION_DATABASE_URL" cargo run --locked -p psi-migrate -- prepare-month 2026-10
```

在订单验收算例结束时，[库存报表验收脚本](tests/inventory_report_acceptance.py)可核对期末 14 件、货值 168 元、净损耗 2 件及 24 元损耗成本，并逐页复算证据金额。

## 销售贡献报表

`POST /api/v1/reports/sales-contribution` 接受与库存期间报表相同的时间、SKU 和仓库条件。可按 `customer_id` 或 `order_id` 筛选。`group_by` 支持 `sku`（默认）、`customer`、`order` 或 `warehouse`，每组内仍按 SKU 和基本单位分行。销售员、仓管员或仓储主管需要同时具备成本查看权限。通过 `GET /api/v1/reports/sales-contribution/{id}/evidence` 分页核对确认行、发货行、退货行和损耗分录。

| 指标 | 金额与时间口径 |
| --- | --- |
| `confirmed_amount_minor` | 期间首次确认的订单行含税净额。关单、重开及取消保留曾经确认的金额。旧单缺少确认时刻时，按时刻查询会标记 `order_time_missing` 并省略该组订单量和订单额 |
| `net_sales_minor`、`sales_cost_minor` | 按发货行的含税成交金额和实际库存成本累计，退货按原发货行扣回，冲销按自身过账日反向计入 |
| `contribution_minor` | 含税净销售额减库存销售成本，金额单位为人民币分 |
| `loss_value_minor` | 仓内报损和盘亏按实际仓库列示，在途短少归收仓。按客户或订单分组时，未归属损耗单列；筛选某个客户或订单时省略损耗 |

默认按确认或过账时刻取数，`basis=business_date` 时按各单据的业务日期取数。在订单算例中，确认订单额 160 元，净销售额 80 元，销售成本 48 元，贡献差额 32 元，另列仓库损耗 24 元。[销售贡献验收脚本](tests/sales_report_acceptance.py)

开发环境仍在初始化阶段，如已执行旧版基线，清空该环境的进销存数据库后应用当前基线。使用独立数据库角色的环境，在初始迁移后执行 `configure-roles`。Worker 将超过 180 天的完整回执替换为最小过期记录，重复键仍保留，过期报表仍可向原所有者返回 410。
