# 账号服务

Rust 工作区实现账号生命周期、OIDC 单点登录、客户端与受众管理、内网令牌判活与委托，以及账号 MCP。所有会话、授权、一次性凭据、限流计数和审计写入 PostgreSQL。表结构由 Flyway 迁移管理。HTTP 契约见[账号服务接口](docs/接口设计.md)，内网接口见 [account.v1](proto/account.proto) 和 [directory.v1](proto/directory.proto)。

## 首次启动

完整启动本地部署时，Flyway 迁移成功后，`account-bootstrap` 从环境变量 `ACCOUNT_INITIAL_ADMIN_PASSWORD` 读取初始密码，创建并激活账号 `admin`、授予平台超级管理员角色并写入审计。初始化成功后账号 API 才启动。已有管理员记录（包括已撤回的记录）时直接跳过，再次启动会沿用账号当前的密码。

部署脚本会在 Docker 宿主机的 `本地部署/.local/compose.env` 中生成随机初始密码。如需指定密码，可在首次完整启动前编辑环境文件。也可以在 Docker 宿主机导出同名变量，Compose 在本次启动中优先使用导出的值，文件中保留原默认值。密码长度为 12–128 个字符，须通过现有的弱密码和泄露密码检查。空库上密码缺失或不合格时，初始化任务报错退出，修正后重新启动即可。

初始管理员拥有平台角色，可新建企业并绑定企业管理员。平台账号的浏览器授权限于 `organization.admin`。需要维护登录账号时，通过运维命令 `account-api grant-account-operator SUBJECT` 向独立账号授予账号运维角色，该账号使用工作台 `/access/accounts`。角色变更会撤销原会话。

独立运行账号 API 时，可在迁移后以相同的初始化任务执行 `account-api ensure-initial-admin`，向任务提供初始密码、`ACCOUNT_NAME_HMAC_KEY` 和 `ACCOUNT_MAINTENANCE_DATABASE_URL`。

管理前端还需要登记自己的客户端。通过 SSH 部署时，在宿主机的 `~/psi-system-local` 目录执行，回调和退出地址替换为实际地址。

```bash
python3 本地部署/setup.py --ops register-client psi-admin \
  https://admin.example.com/oidc/callback psi-account-admin https://admin.example.com/logged-out
```

已登记的应用可请求 `openid account.admin account.read client.write`。后台写入发送 `Idempotency-Key`，修改操作还应携带当前 `expected_version`。手动初始化可使用 `--ops bootstrap-admin LOGIN`。后续授予或撤回管理员身份使用 `--ops grant-admin SUB` 或 `--ops revoke-admin SUB`。

为每个应用登记实际使用的 HTTPS 回调地址。默认资源 URI 是 `{issuer}/resources/psi-api`、`{issuer}/resources/finance-api`、`{issuer}/resources/psi-account-admin` 和 `{issuer}/resources/agent-api`。跨不同 Web 源调用令牌和管理接口时，将对应 HTTPS Origin 作为空格分隔列表设置到宿主机环境的 `PSI_ACCOUNT_ALLOWED_ORIGINS`，再执行部署。

`/activation/complete` 和 `/password/reset/complete` 接收 JSON `{"ticket":"…","new_password":"…"}`。用户名使用 NFKC 和 Unicode case folding 比较，账号后续改名或清除登录名时保留旧名称占用。较大的泄露密码库可从 `ACCOUNT_COMPROMISED_PASSWORDS_SHA1` 注入，每行一个 SHA-1 摘要或 `摘要:出现次数`，上限为 500 万个摘要。口令校验只在进程内匹配摘要。

## Agent 客户端持钥授权

空库使用 Flyway 应用 V1 基线。运行过旧版基线的开发库先按部署说明重建，再启动账号服务。每个登记的 Agent 客户端初始模式为 `off`，通过运维命令按客户端切换。命令的第三个参数可选 `off`、`optional` 或 `required`。

```sh
account-api configure-agent-dpop CLIENT_ID optional
```

`optional` 允许新授权带 `dpop_jkt`，旧授权可以继续使用。切到 `required` 会在同一事务内撤销该客户端已有的未绑钥 Agent 根授权及其派生票的使用权。已绑钥的授权始终按原公钥续期。生产切换前须确认 Web 和 Agent 已能验证并使用持钥票。其他受众按原有配置签发。

账号各副本使用同一规范 HTTPS issuer 和 nonce 密钥。`ACCOUNT_DPOP_NONCE_KEY` 为至少 32 字节的十六进制密钥，缺省以现有 ACCOUNT_HMAC_KEY 加独立用途标签计算挑战。正常轮换时部署新主密钥并通过 `ACCOUNT_DPOP_PREVIOUS_NONCE_KEY` 保留旧密钥，待所有副本升级且旧挑战的最长 120 秒窗口过去后移除。临时失配时客户端可用新挑战重签。授权码或刷新请求发送到 discovery 公布的 token URL。首次返回 400 `use_dpop_nonce` 时读取 DPoP-Nonce，重新签名并重试。

`ACCOUNT_AGENT_ADMISSION_KEYS_JSON` 是从 Agent API 受信任配置取得的 **kid 到 ES256 公钥 JWK 的 JSON 映射**，每个值含 `kty=EC`、`crv=P-256`、`x` 和 `y`。可同时配置新旧 kid 并滚动升级。未配置任何验签键时，首跳 ExchangeVerified 返回 UNAVAILABLE。Compose 对应变量为 `PSI_ACCOUNT_AGENT_ADMISSION_KEYS_JSON`、`PSI_ACCOUNT_DPOP_NONCE_KEY` 和 `PSI_ACCOUNT_DPOP_PREVIOUS_NONCE_KEY`。

Worker SDK 的 `verified_ticket` 使用独立 RPC 和与受理凭证及操作绑定的缓存。签名凭证格式、截止点、历史读取上下文及账号侧冒烟用例见[持钥令牌与异步委托](docs/Agent持钥令牌与异步委托.md)。

## gRPC 和 MCP

本地工作负载证书通过 `python3 本地部署/setup.py --workload agent-worker` 或相同命令指定对应服务签发。签发结果保存在部署主机的 `本地部署/.local/workloads/`。客户端安装所需的证书、私钥和 `workload-ca.crt` 后，通过服务发现场景中的 `account` 名称连接。账号服务识别证书 URI SAN `spiffe://psi.local/<工作负载名>`，每个工作负载只可使用授予的方法和受众。

通过受控运维命令启用 Agent 委托路径。

```bash
python3 本地部署/setup.py --ops configure-agent-edge agent-mcp enable
python3 本地部署/setup.py --ops configure-agent-edge account-mcp enable
```

按需使用相同命令启用 `psi-mcp`、`finance-mcp` 或 `payment-mcp`。Agent 的授权请求选择 `agent-api`，提供用户选择的 `org_id` 和所需只读 scope。用户批准后，授权记录绑定该企业和已批准路径版本。域服务随后根据当前的企业成员权限决定返回范围。

账号状态工具用 `account-mcp` 票据和 `agent-gateway` 工作负载证书访问内网 `/mcp`。经理或管理员跨主体查询还需要账号目录权限和业务域签发的 `target_ref`。引用使用 `psi-server:<opaque>` 或 `finance-server:<opaque>` 作为路由前缀。账号服务按 `ACCOUNT_PSI_DIRECTORY_URL` 或 `ACCOUNT_FINANCE_DIRECTORY_URL` 找到对应业务域，使用 `ACCOUNT_DIRECTORY_CLIENT_CERT` 和 `ACCOUNT_DIRECTORY_CLIENT_KEY` 配置的工作负载凭据，调用 `ValidateTargetRef` 复核当前的成员可见性。

gRPC 使用 [Tonic 的客户端证书认证](https://github.com/hyperium/tonic/blob/master/examples/src/tls_client_auth/server.rs) 获取已验证的证书，应用再做 URI SAN 与受众授权。MCP 使用 [Rust SDK](https://github.com/modelcontextprotocol/rust-sdk) 的无状态 Streamable HTTP 模式，每次 HTTP 请求校验委托票，工具返回前再次检查票据。无需依赖特定副本保存协议会话。联调覆盖了缺少证书、跨受众、两跳换票、MCP 工具、父票撤销及后继票失效。

调用方可使用 [Rust 委托客户端](crates/delegation-client/src/lib.rs)。Worker 和网关各自共享用本工作负载 mTLS 通道构造的实例，调用 `ticket(grant, upstream, audience, scopes)` 后以 `ticket.bearer()` 发送请求。同一权限和上游凭据可复用有效票，收到票据失效的 401 时调用 `discard(&ticket)`。账号服务收到实际换票 RPC 时仍签发新票。[换票与判活约定](docs/接口设计.md#业务域权限)

## 部署配置

授权确认页从客户端登记信息获取应用名，并显示权限的业务名称。部署方可通过 `ACCOUNT_CONSENT_ORGANIZATIONS_JSON` 登记授权页的企业名称，格式为以企业 UUID 为键、企业名称为值的 JSON 对象。Compose 使用 `PSI_ACCOUNT_CONSENT_ORGANIZATIONS_JSON` 传入同一份数据。名称与企业绑定由部署配置提供，授权仍以请求中校验后的企业标识和权限为准。

浏览器提交已过期的授权确认时，账号服务返回 HTTP 409 中文页面和工作台链接。默认返回签发方的站点首页。账号服务与工作台分开部署时，用 `ACCOUNT_WORKBENCH_ORIGIN` 指定工作台的 HTTPS origin。Compose 对应变量为 `PSI_ACCOUNT_WORKBENCH_ORIGIN`。

- 本地部署用 PEM 私钥签名。生产可提供 `ACCOUNT_TRANSIT_SIGN_URL`、`ACCOUNT_TRANSIT_TOKEN_FILE` 和 `ACCOUNT_TRANSIT_KEY_VERSION` 使用 Vault Transit 的 RSA PKCS#1 v1.5 SHA-256 签名。两种方式均用 `ACCOUNT_PUBLIC_KEY` 核对签名能力。滚动发布前，通过 `ACCOUNT_VERIFICATION_KEYS_DIR` 在所有副本预发布新公钥，并保留仍需验证的旧 PEM。签名接口约定见 [Vault Transit](https://developer.hashicorp.com/vault/api-docs/secret/transit#sign-data)。
- 账号登录只接受配对的 `X-PSI-Client-IP` 和网关注入的 `X-PSI-Proxy-Token`。公网入口覆盖客户端同名请求头。生产还应按设计在公网入口独立做来源限流。名称占用密钥和限流密钥分别配置为 `ACCOUNT_NAME_HMAC_KEY`、`ACCOUNT_RATE_HMAC_KEY`。
- r-nacos 在 `PSI_ACCOUNT / api.runtime.toml` 发布整个运行参数快照。每次更新增加 `revision`。固定窗口长度在同一环境使用同一基线，运行时可更新配额及锁超时。SDK 监听变更并补读。服务在配置中心短时不可达时使用最近一次有效快照或基线。
- 外部票据投递通过 `ACCOUNT_DELIVERY_URL`、`ACCOUNT_DELIVERY_CREDENTIAL`、`ACCOUNT_DELIVERY_KEY` 和 `ACCOUNT_DELIVERY_DATABASE_URL` 接入 HTTPS 通知适配器。适配器按 `Idempotency-Key` 里的 `delivery_ref` 去重，应答 2xx 表示接受投递。账号服务提交 `delivery_ref`、`sub`、`ticket`、`purpose` 与 `expires_at`，由适配器按 `sub` 查找已登记的收件方式。失败任务可用 `POST /admin/v1/accounts/{sub}/ticket-deliveries/{reference}/retry` 重新排队，JSON 包含 `expected_version` 和 `reason`。
- 审计日志按 UTC 月分区，维护任务补齐当前月和未来三个月并清理过期会话、凭据、命令回执和计数。运行账号数据库的迁移角色之外，单独授权归档流程读取和卸载旧审计分区。
- 生产部署分别注入运行、投递、维护和迁移数据库角色的凭据。独立部署时先创建角色并分配数据库 CONNECT 权限，再以迁移角色运行 Flyway。

## 验证

```bash
cargo fmt --manifest-path account-server/Cargo.toml --all -- --check
cargo clippy --manifest-path account-server/Cargo.toml --workspace --all-targets --locked -- -D warnings
cargo test --manifest-path account-server/Cargo.toml --workspace --locked
```

`tests/oidc_smoke.py` 用独立数据库覆盖真实口令、激活票据、幂等、并发换码、刷新重放、受众切换和统一退出。运行脚本前在隔离环境登记 `smoke-admin` 客户端，回调为 `https://psi-smoke.example/callback`。传入 `PSI_SMOKE_ISSUER`、`PSI_SMOKE_ADMIN`、`PSI_SMOKE_PASSWORD`、与网关注入一致的 `PSI_SMOKE_PROXY_TOKEN`，按需要改 `PSI_SMOKE_CLIENT_IP`（默认 `203.0.113.10`），使用测试 CA 时另设 `PSI_SMOKE_CA`。脚本对所有请求带上配对的 `X-PSI-Proxy-Token` 与 `X-PSI-Client-IP`；缺少代理令牌时账号 API 会按设计返回 503。


### 在隔离环境执行账号侧 DPoP 验收

先登记 `smoke-agent` 公共客户端，回调使用 `https://psi-smoke.example/callback`，受众为 agent-api，允许刷新，启用 agent-mcp 和 account-mcp 两跳及 `account.self.read`，将客户端 DPoP 模式设为 required。为测试签发方生成独立的 P-256 私钥，在账号副本登记其公钥，kid 默认为 `smoke`。生产环境使用独立的服务签名密钥。

沿用 oidc_smoke 的 `PSI_SMOKE_ISSUER`、`PSI_SMOKE_ADMIN`、`PSI_SMOKE_PASSWORD`、`PSI_SMOKE_PROXY_TOKEN` 和测试 CA 文件 `PSI_SMOKE_CA`。另设 `PSI_SMOKE_GRPC`（账号 gRPC 的主机及端口）、`PSI_SMOKE_WORKLOADS`（agent-worker、agent-gateway、agent-api、account-server 各自的 .crt 与 .key 所在目录）、`PSI_SMOKE_ADMISSION_KEY`（上述测试签名方的 PEM 私钥）。两个副本共用 issuer、密钥及主库；测试入口可轮流转发 HTTP 请求到两个副本。

```sh
uv run --script tests/dpop_smoke.py
```

脚本经真实 HTTP 完成授权、换码与刷新，再以 mTLS 调用账号 gRPC 检查两跳换票、两种用途、判活与撤权。受理凭证由独立测试签发方生成。Web 持钥与续期、Agent HTTP 入口、SSE 和 Worker 租约的验收记录见整体设计。[Agent 验收记录](../psi-agent/agent-service/docs/经营Agent总体设计与验收.md)

每个账号 API 副本为浏览器授权入口保留 4 个并发名额，每 60 秒最多接纳 600 次格式有效的授权请求，其中每个由可信代理识别的来源最多 120 次。超过本地额度时，入口返回 `429` 和 `Retry-After`。生产网关仍需按来源和入口流量限速。维护进程每分钟清理最多 1000 条过期超过一天的浏览器交互记录。多副本部署应根据实际流量及清理告警核对容量。

运维命令登记的客户端默认禁用刷新。工作台客户端如需续期，在可选登出地址之后或直接在受众之后加 `--allow-refresh`。部署账号进程时需分别提供名称与限流 HMAC 密钥。升级既有数据库时保持原有名称密钥值，已登记的登录名摘要依赖该密钥。
