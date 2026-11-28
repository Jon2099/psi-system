# PSI 经营对话

`agent-framework` 提供固定受理时钟的时间解析、截止时间和只读工具执行循环。业务宿主 `agent-service` 包含 API、Worker、经营查询 MCP 网关和数据库迁移。工作台通过 HTTPS 访问 `/agent`，按当前企业进行持钥授权。

## 本地启动

先运行 [账号服务本地部署](../本地部署/README.md)，登记 `psi-web` 公共客户端及当前站点的 `/auth/callback` 和 `/auth/logged-out`。至少在该账号下准备一个可见的进销存或财务企业。

在本地部署目录执行以下命令。源服务的 HTTPS 证书须覆盖 MCP 地址的主机名，网关使用 `agent-gateway` 工作负载证书。至少配置进销存或财务其中一个来源，API 通过来源核验当前企业成员身份。

```sh
python3 agent_setup.py \
  --psi-web host.docker.internal:8081 \
  --psi-mcp https://host.docker.internal:9444/mcp
```

使用财务时配置 `--finance-mcp`。财务 HTTP 默认使用 `host.docker.internal:8082`，地址不同时用 `--finance-web` 指定。只接入财务时，工作台从财务登录选择企业并进入经营对话。启用进销存时，其 HTTP 默认使用 `host.docker.internal:8081`，可用 `--psi-web` 指定。本地脚本为已启用的来源登记对应委托及 Web 请求 scope。支付源独立登记，未配置时运行会标出渠道缺口。资金指令可通过财务的授权渠道投影展示隔离账套的模拟标记。

直接运行 Rust 进程时，依次执行 `psi-agent-service migrate`，再独立启动 `api`、`worker` 和 `gateway`。各进程的环境变量参考 [Compose 配置](../本地部署/agent.compose.yaml)。

- `AGENT_DATABASE_URL` 保存运行、证据、偏好和事件。`AGENT_VAULT_DATABASE_URL` 由 API 持有，保存短期加密原票和独立恢复所需的删除日志。迁移使用有 DDL 权限的角色。
- `AGENT_ADMISSION_KEY` 使用 PKCS#8 P-256 命名曲线 PEM。`AGENT_ADMISSION_KID` 对应账号服务 `ACCOUNT_AGENT_ADMISSION_KEYS_JSON` 中的公钥。网关剥离 `AGENT_PUBLIC_PREFIX`，Agent 用该前缀和 `AGENT_PUBLIC_ORIGIN` 核验浏览器签名。
- `AGENT_CONTENT_POLICY` 为工作台指定内容策略文件。递增 `version`，将同一版本原子发布到 API 和 Worker。无有效版本时，内容请求返回策略不可用。[配置和发布样例](agent-service/docs/部署与运行.md#内容策略)
- `AGENT_NACOS_URL` 和 `AGENT_NACOS_NAMESPACE` 指向 r-nacos。Worker 用 `nacos-sdk` 订阅 `PSI_AGENT` 组并定期直接补读服务端。gRPC 默认使用 HTTP 端口加 1000，可用 `AGENT_NACOS_GRPC_PORT` 覆盖。使用 `https://` 入口时走 HTTPS 补读。启用 OpenAPI 鉴权时，同时注入访客身份的 `AGENT_NACOS_USERNAME` 和 `AGENT_NACOS_PASSWORD`，在 r-nacos 为该账号设定命名空间白名单。Worker 按服务端返回的令牌有效期提前续期。r-nacos v0.8.8 的配置读取授权按命名空间生效，同一命名空间内的组共用可见范围。配额和日历统一以主库提交的修订为准。[r-nacos 配置权限](https://github.com/nacos-group/r-nacos/blob/v0.8.8/src/openapi/config/api.rs)
- `PSI_AGENT / tenant-calendars.toml` 可发布企业时区、周首和账期。Agent 在首次受理时保存日历修订和适用账期，澄清选项沿用原问题的日期范围。`PSI_AGENT / worker.runtime.toml` 的 `[worker].max_concurrent_runs` 默认 8，调低时等待已领取的运行结束。
- 可将 API 和 Worker 的 `AGENT_QUEUE_NOTIFY` 设为 `true`，使用 PostgreSQL 通知唤醒空闲 Worker。每个开启通知的 Worker 使用一条专用监听连接，每 2 秒兜底补扫。纯轮询模式每 300 毫秒扫描一次。
- 可选的 `AGENT_MODELS_JSON` 指定有序候选模型。每项填写 `url`（兼容 Chat Completions 的 HTTPS 完整路径）、`model`、`key_env` 和允许使用该目标的 `organizations`（企业 UUID 数组），也可设置 `alias`。常见经营问题由确定性规则规划，其余问法可用模型分类。模型返回意图类别，实际筛选和凭证由程序落实。每个模型可配置 `context_tokens`（默认 8192）。适配器以实际出站 JSON 的 UTF-8 字节数保守计量输入，可通过 `AGENT_MODEL_CA_FILE` 配置专用 CA。通过 `PSI_AGENT / worker.runtime.toml` 发布递增版本的主备顺序与尝试预算。已开始的运行沿用落盘配置。

会话摘要保存在 Agent 库。摘要只留类型化字段和证据引用，主模型与备选模型每次发送前根据各自窗口重组。当前授权无法复核的历史值会从请求中省略。

可选 `AGENT_REDIS_CONTEXT_URL` 为 API 与 Worker 开启短期轮次索引缓存。两者使用同一个 `AGENT_REDIS_NAMESPACE` 和 `AGENT_REDIS_CONTEXT_KEY`，路由发送前仍读取 PostgreSQL 和权威业务源。`AGENT_REDIS_QUEUE_URL` 独立开启 Redis 唤醒，在使用这一通知通道时关闭 `AGENT_QUEUE_NOTIFY`。远程连接使用 `rediss://`，可用 `AGENT_REDIS_CA_FILE` 指定专用 CA。Compose 对应变量带 `PSI_` 前缀。缓存与唤醒默认关闭。[Redis 配置与回退](agent-service/docs/工作进程唤醒与记忆缓存.md)

Compose 可通过 `PSI_AGENT_MODELS_FILE=/run/psi/models.json` 加载 Worker 目录里的模型定义。每个目标可用 `key_env` 或 `key_file` 提供凭据。例如在模型定义里指定 `"key_file": "/run/psi/model-key"`。专用 CA 文件通过 `PSI_AGENT_MODEL_CA_FILE` 指定。

设置 `AGENT_NACOS_MODELS_DATA_ID=worker.models.json` 后，Worker 启动时读取 `dev / PSI_AGENT` 的模型配置，随后每 10 秒补读一次。有效配置整体覆盖本地候选和主备顺序。`providers` 定义供应商接口和 `api_key`，`primary` 定义主模型，`fallbacks` 按顺序列出备用模型。每个模型引用一个 provider 并列出获准企业 UUID。同一 provider 的模型共用一份 key。留空会禁用该 provider 的模型，填写并发布后自动生效。切换供应商、模型或数据区域时使用新别名。若部署需要额外限制出口，可在 `AGENT_NACOS_MODEL_ORIGIN` 设置空格分隔的 HTTPS 来源。[配置样例](agent-service/config/worker.models.example.json)

Nacos 中每个模型的 `context_tokens` 定义 Agent 使用的总窗口，可按模型单独设置，省略时为 8192。树莓派上的 DeepSeek 和 GLM 都配置为 500,000。Worker 先预留输出和余量，再按剩余窗口装配本轮问题、完整近期轮次和可复核的旧摘要。[上下文压缩验收](agent-service/docs/经营Agent总体设计与验收.md#会话摘要验收)

树莓派使用 DeepSeek V4.1 Flash 主模型和 GLM-5.3-Flash 备用模型，两者都引用 `opencode-go`。在 r-nacos 控制台填写 `providers.opencode-go.api_key` 并发布。改模型或供应商时使用新别名并递增 `revision`。配置同一份文件中的 `providers`、`primary` 和 `fallbacks` 即可增加其他兼容供应商。OpenCode Go 工作区需要允许相应区域。[OpenCode Go 文档](https://opencode.ai/docs/console/go/)

可在同一文件的 `routing` 调整调用次数、时限、并发和探测。将模型别名加入 `routing.disabled` 并递增 `revision`，可拦住该模型后续业务请求和探测；已发送的请求继续按原运行结算。单独更新密钥可以沿用当前 `revision`。[模型配置样例](agent-service/config/worker.models.example.json)

主模型、备用模型和健康探测共用意图分类系统提示词。Compose 默认只读挂载项目配置。若要为本环境单独配置，可把文件放入 `.local/agent/worker`，并设置 `PSI_AGENT_MODEL_PROMPT_FILE=/run/psi/文件名`。修改文件内容后重跑 `agent_setup.py`，Compose 重新创建 Worker 读取新版。直接运行 Worker 时使用 `AGENT_MODEL_PROMPT_FILE` 并重启进程，省略变量则使用随二进制构建的默认配置。显式配置的文件必须可读且为非空 UTF-8。[提示词文件](agent-service/config/intent-system-prompt.txt) · [本地部署](../本地部署/README.md#经营对话与-web-工作台)

模型请求在 `agent_model_attempt` 记录预留的输入和输出预算、调用结果及供应商返回的 token 用量。接管时保留已预留的预算，结果未知的记录保留为空，便于和已确认用量区分。

备份时单独保留删除归档，记录最后确认的 `agent_delete_archive_head.last_seq`。恢复 Agent 业务库时，为本次恢复生成 UUID，通过 `AGENT_RESTORE_ID` 和 `AGENT_DELETE_ARCHIVE_REQUIRED_SEQ` 为重放、API 和 Worker 指定同一个恢复标识和最小水位。重放完成后才能启动接入该恢复库的 API 和 Worker。[备份与恢复](agent-service/docs/部署与运行.md#备份与恢复)

```sh
cargo test --locked --manifest-path psi-agent/Cargo.toml
npm --prefix psi-web test
npm --prefix psi-web run build
```

## 中文经营评测

在使用同源入口的隔离环境运行 [黄金问题脚本](tests/golden_business.py)。脚本走账号授权、Agent 公网 API 和真实业务 MCP，再用 Agent 库的只读连接核对工具计划和模型收据。结果包含脱敏运行编号、用例状态、调用次数、落盘路由修订、模型目标指纹和 token 用量。

夹具 JSON 需要 `org_id`、`warehouse_id`、`sku_id`、`weighed_sku_id`、`other_warehouse_id`、`period_start`、`period_end` 和 `offset_order_id`。以带时区偏移的 RFC 3339 时间指定固定七天，起点包含、截止不含，均落在当地零点。可用 `timezone` 指定 IANA 时区，默认为 `Asia/Shanghai`。准备这一周和前一周的固定流水、两种计量单位、两个可见的同名「中心仓」，以及全额退货抵扣的采购订单。可加 `hidden_warehouse_id`，验证系统只要求重选，答复没有事实或证据。使用已有账号联调变量 `PSI_SMOKE_ISSUER`、`PSI_SMOKE_ADMIN`、`PSI_SMOKE_PASSWORD`、`PSI_SMOKE_PROXY_TOKEN` 和可选的 `PSI_SMOKE_CA`，另设 `PSI_GOLDEN_AGENT_DATABASE_URL`。

夹具可用 `client_id` 指定已登记的账号客户端，省略时用 `psi-web`。Mac 原生工作台用 `psi-mac-dev-web`。前一周的指定仓库与商品应没有可按数量排序的净报损批次。脚本核对空排行仍有原统计期的快照，数量为 0 批，覆盖状态为完整。

```sh
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json --model-version VERSION --repeat 2
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json --model-version VERSION --repeat 2 --expected-model-target MODEL_ALIAS --expected-route-revision REVISION
```

模型用例要求 Worker 已配置该隔离企业可用的模型端点。发布验收可固定模型别名和路由修订。若只有备用模型成功、成功目标不唯一或修订与指定值不符，固定模型的用例会失败。撤回夹具主体的成本权限后，加 `--cost-hidden` 重跑。部署环境仍需用获准的模型版本重复执行同一组用例。

进销存用例可在完成迁移的空业务库加载[库存夹具](tests/golden_inventory.sql)。用该评测账号的签发方、主体和已授权企业生成下列 JSON，并让隔离进销存 MCP 指向该库。若使用 Mac 原生工作台，在生成的 JSON 里加入 `"client_id": "psi-mac-dev-web"`。库存夹具包含期初导入、采购收货和报损过账，覆盖两种计量单位、两个可见同名仓和一个未授权仓。`--inventory-only` 只跑库存和报损用例，完整评测还需另配采购退货抵扣的订单和相应财务服务。

```sh
psql -XqAt "$FIXTURE_PSI_DATABASE_URL" -v org_id="$FIXTURE_ORG" -v issuer="$FIXTURE_ISSUER" -v subject="$FIXTURE_SUBJECT" -f psi-agent/tests/golden_inventory.sql > fixture.json
uv run --script psi-agent/tests/golden_business.py fixture.json --inventory-only --model-version VERSION --repeat 2 --expected-model-target MODEL_ALIAS --expected-route-revision REVISION
```

完整黄金集可沿用库存夹具，在第二个可见仓加载[采购退货单据](tests/golden_purchase_offset.sql)，再把生成的关联信息加载到已完成标准模式迁移的空[财务夹具库](tests/golden_purchase_finance.sql)。两个业务服务使用同一组夹具账号和企业。采购用例检查已收货与退货、原单所属企业、财务应付和退货贷项的关联，以及生效的往来核销。确认应付原额和抵扣均为 72 元、实付与未核销应付均为 0 元。

```sh
psql -XqAt "$FIXTURE_PSI_DATABASE_URL" -v org_id="$FIXTURE_ORG" \
  -v warehouse_id="$(jq -r .other_warehouse_id fixture.json)" -v sku_id="$(jq -r .sku_id fixture.json)" \
  -f psi-agent/tests/golden_purchase_offset.sql > fixture-offset.json
psql -XqAt "$FIXTURE_FINANCE_DATABASE_URL" -v link="$(cat fixture-offset.json)" \
  -v issuer="$FIXTURE_ISSUER" -v subject="$FIXTURE_SUBJECT" -f psi-agent/tests/golden_purchase_finance.sql
jq --slurpfile offset fixture-offset.json '.offset_order_id = $offset[0].offset_order_id' fixture.json > fixture-business.json
uv run --script psi-agent/tests/golden_business.py fixture-business.json
```

在同一隔离环境加 `--finance-outage`，可单独复验财务来源的中断和恢复。夹具使用 `org_id`、`warehouse_id`、`sku_id`、`offset_order_id`，另加 `inventory_period_question` 指定固定日期的库存问题，所选仓库和商品的期末库存应为 14 件。脚本先读取正常结果，再按提示暂停和恢复财务服务。它核对独立库存、新旧采购答复以及恢复后的历史结果。

```sh
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json --finance-outage
```

[整体设计与验收矩阵](agent-service/docs/经营Agent总体设计与验收.md) · [Web 对话与证据](../psi-web/docs/经营对话与证据交互.md)
