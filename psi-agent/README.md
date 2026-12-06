# PSI 经营对话

`psi-agent` 分为两层：`agent-framework` 负责固定受理时钟下的时间解析、截止点计算和只读工具执行循环；`agent-service` 作为业务宿主，提供 API、Worker、经营查询 MCP 网关和数据库迁移。工作台通过 HTTPS 访问 `/agent`，按当前企业完成持钥授权后即可发起查询。

## 本地启动

启动前，先按 [账号服务本地部署](../本地部署/README.md) 跑通账号服务，登记好 `psi-web` 公共客户端以及当前站点的 `/auth/callback` 和 `/auth/logged-out` 回调地址，并在测试账号下至少准备一个可见的进销存或财务企业。

进销存和财务来源至少要配一个，API 需要靠它来核验当前企业的成员身份。注意源服务的 HTTPS 证书必须覆盖 MCP 地址的主机名，网关侧则使用 `agent-gateway` 工作负载证书。在本地部署目录执行：

```sh
python3 agent_setup.py \
  --psi-web host.docker.internal:8081 \
  --psi-mcp https://host.docker.internal:9444/mcp
```

脚本会自动为已启用的来源登记委托关系和 Web 请求 scope：

- 进销存来源的 HTTP 默认走 `host.docker.internal:8081`，端口或域名不同时用 `--psi-web` 覆盖。
- 财务来源通过 `--finance-mcp` 启用，HTTP 默认走 `host.docker.internal:8082`，可用 `--finance-web` 指定其他地址。如果只接入财务，工作台会直接从财务登录并选企业进入经营对话。
- 支付渠道来源需要单独登记。未配置时系统仍可运行，只是查询结果会标出渠道侧数据缺口；资金指令则可以通过财务的授权渠道投影展示隔离账套的模拟标记。

如果不用 Compose，直接跑 Rust 进程时，先执行 `psi-agent-service migrate` 完成迁移，再分别启动 `api`、`worker` 和 `gateway`。各进程用到的环境变量可对照 [Compose 配置](../本地部署/agent.compose.yaml)。

## 运行配置与环境变量

### 数据库、网关鉴权与内容策略

`AGENT_DATABASE_URL` 存放运行记录、证据、个人偏好和事件流；`AGENT_VAULT_DATABASE_URL` 只由 API 持有，保存短期加密原票以及独立恢复所需的删除日志。执行迁移的数据库账号需要有 DDL 权限。

网关准入方面，`AGENT_ADMISSION_KEY` 使用 PKCS#8 P-256 命名曲线 PEM，对应的公钥配在账号服务的 `ACCOUNT_AGENT_ADMISSION_KEYS_JSON` 中，并通过 `AGENT_ADMISSION_KID` 关联。网关会剥离 `AGENT_PUBLIC_PREFIX`，Agent 随后结合该前缀与 `AGENT_PUBLIC_ORIGIN` 校验浏览器签名。

工作台的内容策略由 `AGENT_CONTENT_POLICY` 指定。每次调整都要递增 `version`，并把同一版本原子发布到 API 和 Worker；如果两边拿不到有效版本，内容接口会直接返回策略不可用。详见 [配置和发布样例](agent-service/docs/部署与运行.md#内容策略)。

### 队列唤醒、Nacos 与 Redis

把 API 和 Worker 的 `AGENT_QUEUE_NOTIFY` 设为 `true`，就能用 PostgreSQL 通知唤醒空闲 Worker（每个 Worker 占一条专用监听连接，并每 2 秒兜底扫一次库）。不开启时默认纯轮询，每 300 毫秒扫描一次。

动态配置和企业日历走 r-nacos：

- 通过 `AGENT_NACOS_URL` 和 `AGENT_NACOS_NAMESPACE` 接入 r-nacos。Worker 会用 `nacos-sdk` 订阅 `PSI_AGENT` 组并定期向服务端补读；gRPC 默认端口为 HTTP 端口加 1000（可用 `AGENT_NACOS_GRPC_PORT` 覆盖），遇到 `https://` 入口则走 HTTPS 补读。
- 开启 OpenAPI 鉴权时，注入访客账号 `AGENT_NACOS_USERNAME` 和 `AGENT_NACOS_PASSWORD`，并在 r-nacos 放开对应命名空间白名单，Worker 会在服务端令牌到期前主动续期。注意 r-nacos v0.8.8 按命名空间控制读取权限，同一命名空间下的组共用可见范围；配额与日历则统一以主库提交的修订为准（见 [r-nacos 配置权限](https://github.com/nacos-group/r-nacos/blob/v0.8.8/src/openapi/config/api.rs)）。
- `PSI_AGENT / tenant-calendars.toml` 用于发布企业时区、周首和账期。Agent 会在首次受理提问时记录当前日历修订和适用账期，后续澄清选项沿用原问题的日期范围。`PSI_AGENT / worker.runtime.toml` 里的 `[worker].max_concurrent_runs` 默认为 8，调低时会等已领取的运行先跑完。

如果需要使用 Redis，设置 `AGENT_REDIS_CONTEXT_URL` 可让 API 和 Worker 共用 `AGENT_REDIS_NAMESPACE` 与 `AGENT_REDIS_CONTEXT_KEY` 开启短期轮次索引缓存，但路由发送前仍会回查 PostgreSQL 和权威业务源。`AGENT_REDIS_QUEUE_URL` 则用于独立的 Redis 队列唤醒，启用后请关闭 `AGENT_QUEUE_NOTIFY`。远程连接使用 `rediss://`，必要时用 `AGENT_REDIS_CA_FILE` 指定专用 CA（在 Compose 中对应变量带 `PSI_` 前缀）。缓存与唤醒默认都是关闭的，配置方式见 [Redis 配置与回退](agent-service/docs/工作进程唤醒与记忆缓存.md)。

### 模型路由与提示词

配置模型后，经营对话会根据问题选择业务意图，并按指标目录决定是否汇总、计数或取极值。程序校验指标与操作，按本轮确认的条件查询授权数据并核验凭证。应收、应付、库存成本和净报损成本复用这套流程。使用已有来源新增指标时，可在目录中登记业务口径及字段映射。[统计指标目录](agent-service/config/analysis-metrics.json)

本地部署时，可以用 `AGENT_MODELS_JSON` 直接指定候选模型列表，每项填写 `url`（兼容 Chat Completions 的完整 HTTPS 路径）、`model`、`key_env`、允许调用的企业 UUID 数组 `organizations`，以及可选的 `alias`。Compose 环境下也支持通过 `PSI_AGENT_MODELS_FILE=/run/psi/models.json` 挂载配置文件，凭据既可用 `key_env`，也可写成 `"key_file": "/run/psi/model-key"`；如需专用 CA，配置 `AGENT_MODEL_CA_FILE`（Compose 为 `PSI_AGENT_MODEL_CA_FILE`）。主备切换顺序与尝试预算通过递增 `PSI_AGENT / worker.runtime.toml` 版本来发布，已经开始的运行沿用当时落盘的配置。

线上或树莓派环境通常改用 Nacos 托管模型目录：设置 `AGENT_NACOS_MODELS_DATA_ID=worker.models.json` 后，Worker 启动时会读取 `dev / PSI_AGENT` 下的配置并每 10 秒补读一次，有效配置会整体覆盖本地候选和主备顺序。配置里用 `providers` 声明供应商接口和 `api_key`，用 `primary` 和 `fallbacks` 排列主备模型，并为每个模型绑定 `provider` 和获准企业 UUID（同一 provider 共用密钥，密钥留空即停用该供应商下的模型，填好发布后立即生效）。启用托管目录时，别忘了在 `AGENT_NACOS_MODEL_ORIGIN` 配好空格分隔的 HTTPS 来源白名单（Compose 为 `PSI_AGENT_NACOS_MODEL_ORIGIN`）。样例见 [配置样例](agent-service/config/worker.models.example.json)。

目前树莓派默认使用 DeepSeek V4.1 Flash 作为主模型、GLM-5.3-Flash 作为备用模型，两者都引用 `opencode-go`。在 r-nacos 控制台填好 `providers.opencode-go.api_key` 并发布即可生效，同时确认 OpenCode Go 工作区已放行对应数据区域（见 [OpenCode Go 文档](https://opencode.ai/docs/console/go/)）。在同一份文件里还可以做这些调整：

- 新增兼容供应商，或在 `routing` 中修改调用次数、时限、并发和健康探测参数。
- 将模型别名加入 `routing.disabled` 并递增 `revision`，拦住后续业务请求和探测（在途请求仍按原运行结算）。
- 更换模型、供应商或数据区域时换用新别名并递增 `revision`；如果只是换密钥，沿用当前 `revision` 即可。

上下文窗口和摘要裁剪方面，每个模型可通过 `context_tokens` 单独设置总窗口（省略时默认 8192，树莓派上的 DeepSeek 和 GLM 都设为 500,000）。适配器从实际出站 JSON 估算输入 token，并单独限制请求体大小，Worker 在预留输出与余量后，把剩余窗口依次分配给本轮问题、近期完整轮次和历史摘要。会话摘要保存在 Agent 库中，只留类型化字段和证据引用，切到备选模型前会按各自窗口重新装配，当前授权无法复核的历史值不会发给模型（见 [上下文压缩验收](agent-service/docs/经营Agent总体设计与验收.md#会话摘要验收)）。

主模型、备用模型和健康探测共用同一份意图分类提示词。Compose 默认以只读方式挂载项目自带配置；如果想在本地单独改，可以把文件放到 `.local/agent/worker` 下并设置 `PSI_AGENT_MODEL_PROMPT_FILE=/run/psi/文件名`，改完重跑一次 `agent_setup.py` 让 Compose 重建 Worker 即可。直接运行 Worker 时则通过 `AGENT_MODEL_PROMPT_FILE` 指定路径并重启，省略变量时会使用随二进制构建的默认配置。显式指定的文件必须可读且为非空 UTF-8，可对照 [提示词文件](agent-service/config/intent-system-prompt.txt) 和 [本地部署说明](../本地部署/README.md#经营对话与-web-工作台)。

每条本地模型配置或 Nacos 的供应商配置都可指定 `chat`。默认发送 `temperature: 0` 和 JSON 响应格式。兼容端点拒绝这些字段时，可设置 `"chat": {"json_object": false, "temperature": null}`。关闭 `json_object` 时，响应可返回裸 JSON，或用一层 Markdown 代码围栏包住完整的 JSON。两种返回方式均须通过结构校验。调整 Nacos 供应商的 `chat` 时请递增目录修订号。

每次模型请求都会在 `agent_model_attempt` 记录请求字节数、提示词和输出结构指纹、预留的输入与输出 token、调用结果及供应商返回的用量。接管时保留原收据。供应商未报告的用量保持为空，配额继续使用该项预留估算。

### 备份、恢复与测试

备份时记得单独留存删除归档，里面记录着最后确认的 `agent_delete_archive_head.last_seq`。恢复 Agent 业务库时，先为本次恢复生成新的 UUID，再把同一个 `AGENT_RESTORE_ID` 和 `AGENT_DELETE_ARCHIVE_REQUIRED_SEQ` 传给重放任务、API 和 Worker；等重放全部完成后，再启动接入该恢复库的 API 和 Worker。细节见 [备份与恢复](agent-service/docs/部署与运行.md#备份与恢复)。

日常改动后，可以用这三条命令跑完后端单测、前端单测和构建检查：

```sh
cargo test --locked --manifest-path psi-agent/Cargo.toml
npm --prefix psi-web test
npm --prefix psi-web run build
```

资源受限的本机可在 Docker 中单项验证 Agent，编译和测试均设为单并发：

```sh
docker build --build-arg JOBS=1 -f 本地部署/release.Dockerfile --target agent-tests -t psi-release-agent-tests:local .
docker build --build-arg JOBS=1 -f 本地部署/release.Dockerfile --target agent -t psi-release-agent:local .
```

两条命令依次执行，期间不要同时运行主机 Cargo 或其他镜像构建。需要独立 PostgreSQL 或外部服务的集成测试由 CI 或专用环境按需运行。发布时让 Compose 引用对应镜像，并使用 `--no-build`。

应收和应付追问可用 `golden_business.py --finance-continuation` 单独验收。夹具填写测试企业的 `org_id`、已结束的 `finance_cutoff_date`，以及部署所需的 `client_id` 和 `redirect_uri`。脚本在同一会话验证总额、明细、核销筛选和换业务主题，并通过 Agent 库的只读连接核对计划和来源轮次。

## 中文经营评测

[黄金问题脚本](tests/golden_business.py) 用于在同源入口的隔离环境中做端到端验收。脚本会走通账号授权、Agent 公网 API 和真实业务 MCP，再用 Agent 库的只读连接核对工具计划与模型收据，最后输出脱敏后的运行编号、用例状态、调用次数、落盘路由修订、模型目标指纹和 token 用量。

### 准备夹具与环境变量

跑脚本前先备好联调环境变量：需要已有账号参数 `PSI_SMOKE_ISSUER`、`PSI_SMOKE_ADMIN`、`PSI_SMOKE_PASSWORD`、`PSI_SMOKE_PROXY_TOKEN`（如用自签证书再加 `PSI_SMOKE_CA`），以及 Agent 库只读连接 `PSI_GOLDEN_AGENT_DATABASE_URL`。

夹具 JSON 必须包含 `org_id`、`warehouse_id`、`sku_id`、`weighed_sku_id`、`other_warehouse_id`、`period_start`、`period_end` 和 `offset_order_id`。统计区间用带时区偏移的 RFC 3339 时间指定固定 7 天（起点包含、截止不含，均落在当地零点），时区通过 `timezone` 指定，默认为 `Asia/Shanghai`。库里需准备好本周和前一周的固定流水、两种计量单位、两个可见的同名「中心仓」，以及一张全额退货抵扣的采购订单；前一周指定的仓库与商品应没有可按数量排行的净报损批次，这样能顺带验证空排行依然保留原统计期快照（0 批且覆盖完整）。如果要顺便测权限隔离，可以再加 `hidden_warehouse_id`，验证系统只提示重选而不透出任何事实或证据。

另外，夹具可用 `client_id` 指定已登记的账号客户端，省略时默认 `psi-web`；测 Mac 原生工作台时请设为 `psi-mac-dev-web`。

### 常见评测跑法

#### 全量与固定模型验收

```sh
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json --model-version VERSION --repeat 2
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json --model-version VERSION --repeat 2 --expected-model-target MODEL_ALIAS --expected-route-revision REVISION
```

涉及模型的用例要求 Worker 已为该隔离企业配好模型端点。发布验收需要固定模型别名和路由修订，一旦只有备用模型成功、成功目标不唯一或修订与指定值不符，脚本就会判失败。撤回夹具主体的成本权限后，可以加 `--cost-hidden` 重跑；正式部署环境也仍需用获准的模型版本再执行同一组用例。

#### 仅跑进销存用例（`--inventory-only`）

如果只测库存和报损，可以在完成迁移的空业务库加载 [库存夹具](tests/golden_inventory.sql)，用评测账号的签发方、主体和已授权企业生成 JSON，再让隔离进销存 MCP 指向该库（Mac 原生工作台记得在生成的 JSON 里加上 `"client_id": "psi-mac-dev-web"`）。库存夹具包含了期初导入、采购收货和报损过账，覆盖两种计量单位、两个可见同名仓和一个未授权仓：

```sh
psql -XqAt "$FIXTURE_PSI_DATABASE_URL" -v org_id="$FIXTURE_ORG" -v issuer="$FIXTURE_ISSUER" -v subject="$FIXTURE_SUBJECT" -f psi-agent/tests/golden_inventory.sql > fixture.json
uv run --script psi-agent/tests/golden_business.py fixture.json --inventory-only --model-version VERSION --repeat 2 --expected-model-target MODEL_ALIAS --expected-route-revision REVISION
```

#### 完整采购退货与财务核销

完整黄金集可以沿用上面的库存夹具，在第二个可见仓加载 [采购退货单据](tests/golden_purchase_offset.sql)，再把生成的关联信息导入已完成标准模式迁移的 [财务夹具库](tests/golden_purchase_finance.sql)（两个业务服务使用同一组夹具账号和企业）。采购用例会检查已收货与退货、原单所属企业、财务应付和退货贷项的关联，以及生效的往来核销，确认应付原额和抵扣均为 72 元、实付与未核销应付均为 0 元：

```sh
psql -XqAt "$FIXTURE_PSI_DATABASE_URL" -v org_id="$FIXTURE_ORG" \
  -v warehouse_id="$(jq -r .other_warehouse_id fixture.json)" -v sku_id="$(jq -r .sku_id fixture.json)" \
  -f psi-agent/tests/golden_purchase_offset.sql > fixture-offset.json
psql -XqAt "$FIXTURE_FINANCE_DATABASE_URL" -v link="$(cat fixture-offset.json)" \
  -v issuer="$FIXTURE_ISSUER" -v subject="$FIXTURE_SUBJECT" -f psi-agent/tests/golden_purchase_finance.sql
jq --slurpfile offset fixture-offset.json '.offset_order_id = $offset[0].offset_order_id' fixture.json > fixture-business.json
uv run --script psi-agent/tests/golden_business.py fixture-business.json
```

#### 财务中断与恢复演练（`--finance-outage`）

在同一隔离环境加上 `--finance-outage` 可单独复验财务来源的中断和恢复。夹具需要 `org_id`、`warehouse_id`、`sku_id`、`offset_order_id`，并额外用 `inventory_period_question` 指定固定日期的库存问题（所选仓库和商品的期末库存应为 14 件）。脚本会先读取正常结果，再按提示暂停和恢复财务服务，期间交叉核对独立库存、新旧采购答复以及恢复后的历史结果：

```sh
uv run --script psi-agent/tests/golden_business.py /path/to/fixture.json --finance-outage
```

更多细节参见 [整体设计与验收矩阵](agent-service/docs/经营Agent总体设计与验收.md) · [Web 对话与证据](../psi-web/docs/经营对话与证据交互.md)。
