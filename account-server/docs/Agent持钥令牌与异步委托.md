# Agent 持钥令牌与异步委托

**实施状态（2026-11-28）。** 账号服务已实现授权码及刷新链绑钥、nonce、共享防重放、内省和 ExchangeVerified。Worker SDK 已提供独立首跳调用。Web 工作台在顶层授权窗口跳转前暂存不可导出的密钥句柄，并在回调后将同一把钥绑定到当前企业和根授权。隔离浏览器实测完成同钥续期、密钥丢失、企业切换及多标签页退出。[配置和验收入口](../README.md#agent-客户端持钥授权) · [Agent 验收记录](../../psi-agent/agent-service/docs/经营Agent总体设计与验收.md)

本设计针对第三方复制 Web 令牌后，从另一台机器调用经营 Agent 的情形。DPoP 将访问令牌及公共客户端的刷新授权绑定到密钥。持钥客户端仍能替别人提问，同源恶意脚本也可能借用密钥签名；共享账号的成本控制沿用主体和企业配额。源站继续只接受登记入口。DPoP proof 不覆盖请求体、查询串或 SSE 游标，这些参数仍须经过 TLS、请求摘要、归属和业务权限校验。[RFC 9449 §§4、11](https://www.rfc-editor.org/rfc/rfc9449.html) · [反向代理与账号转发](../../psi-agent/agent-service/docs/部署与运行.md#第三方反向代理与账号转发)

## DPoP 基本原理与防反代边界

**DPoP**（Demonstrating Proof of Possession，[RFC 9449](https://www.rfc-editor.org/rfc/rfc9449.html)）是一种工作在 HTTP 应用层的发送方约束（Sender-Constrained）令牌机制。与在 TLS 握手层绑定客户端证书的 mTLS 不同，DPoP 通过在每次 HTTP 请求头中附带非对称签名证明，将 Access Token 及公共客户端的 Refresh Token 绑定到客户端本地持有的私钥，避免不记名（Bearer）令牌被复制后在异地直接重放。

### 核心机制与两步绑定

客户端在本地生成一对非对称密钥（如 ES256 / P-256；浏览器中设为不可导出），私钥始终留在客户端本地。每次请求时，客户端在 HTTP 头 `DPoP: <proof>` 中携带一个短时效、单次使用的 JWT（DPoP Proof）：

- **Header**：包含 `typ="dpop+jwt"`、非对称算法 `alg`（本系统固定 `ES256`）和客户端公钥 `jwk`（严禁私钥成员、对称算法及外部密钥引用）。
- **Payload**：包含唯一随机标识 `jti`（防重放）、HTTP 方法 `htm`、不含查询串与片段的目标 URI `htu`、签发时间戳 `iat`、服务端下发的挑战 `nonce`（防预计算），以及访问资源时必填的访问令牌摘要 `ath`（`base64url(SHA-256(access_token))`）。
- **Signature**：由客户端本地私钥对 Header 与 Payload 签名。

授权与校验分两步完成密钥绑定：

1. **签发绑定（AS 侧）**：客户端携带 `DPoP` 头向授权服务器请求令牌。AS 校验 Proof 签名与声明后，计算 `jwk` 的 RFC 7638 SHA-256 指纹 `jkt`，将其写入所签发访问令牌的 `cnf.jkt` 声明（及授权码、刷新链记录），并返回 `token_type=DPoP`。
2. **资源校验（RS 侧）**：客户端使用 `Authorization: DPoP <access_token>` 和针对本次请求新签的 `DPoP: <proof>` 调用 API。RS 除校验访问令牌合法性及 Proof 的签名、`htm`、`htu`、`iat`、`jti`、`nonce` 外，还必须验证两项绑定关系：**Proof 内 `jwk` 指纹等于令牌 `cnf.jkt`**，且 **Proof 内 `ath` 等于请求头中 `access_token` 的摘要**。

### 防反向代理的能力与边界

DPoP 解决的是“令牌被窃取后脱离原客户端被盗用”，**不能完全防止反向代理**。针对不同代理和攻击情形的防护边界如下：

| 情形 | DPoP 能否防住 | 原因与配套防线 |
| --- | --- | --- |
| 令牌被复制到另一台机器重放 | **能** | 攻击者没有客户端私钥，无法为新请求生成有效的 `DPoP` proof |
| 截获单次请求后跨接口调用或事后重放 | **能** | proof 绑定了 `htm`、`htu`、`ath`，并受 `jti` 去重、`iat` 窗口及 `DPoP-Nonce` 限制 |
| 钓鱼反向代理（AiTM，如恶意登录代理站） | **不能** | 反代服务器可自行生成公私钥作为“客户端”完成整套 DPoP 认证并代持会话；抗钓鱼需依赖绑定浏览器 Origin 的 WebAuthn / Passkeys |
| 中间代理原样实时透传合法请求 | **不能** | 在有效窗口内未改写 `htm`、`htu` 的原样转发仍可通过验签；需依赖端到端 HTTPS 与受控公网入口 |
| 第三方套壳或爬虫反代（自行扮演客户端） | **不能** | 只要登录和入口对访客开放，反代即可动态生成密钥并走完授权流程，仅提高了硬编码静态令牌分发的门槛；需依靠主体与企业配额、速率限制和授权撤销处置 |
| 篡改 Query 参数或 HTTP 请求体（无 TLS 时） | **不能** | RFC 9449 中 `htu` 不含 query 且 proof 不签名 Body，必须依赖 HTTPS，以及业务侧请求摘要与权限校验 |
| 同源恶意脚本（XSS）借用本地签名 | **不能** | 不可导出私钥可防私钥被导出带走，但无法阻止同源脚本在当前会话内借用签名接口；需配合 XSS 防护与 CSP |

> [!NOTE]
> 当系统自身位于合法反向代理（如 Nginx、Envoy、CDN）之后时，不可直接信任客户端自报的 `Host` 或 `Forwarded` 头，而应基于已登记的公网 HTTPS origin 与固定路由映射还原期望的 `htu`，详见[验证器、代理和重放](#验证器代理和重放)。

## 从授权到第一次提问

| 阶段 | 谁做什么 | 失败后的状态 |
| --- | --- | --- |
| 发起授权 | Web 在安全上下文用 WebCrypto 生成 ES256 / P-256 密钥对，私钥设为不可导出。为跨顶层 OIDC 跳转，将 CryptoKey 句柄按当前来源及随机授权事务保存在 IndexedDB，回调后归入该客户端、主体、企业和 Agent 授权。令牌仍仅在内存保存。沿用 state、OIDC nonce、精确回调 URI 和 PKCE S256，向授权端点额外提交公钥的 RFC 7638 SHA-256 指纹 `dpop_jkt`。 | 缺失或格式错误的指纹在强制模式下拒绝授权。取消、退出、切号或密钥丢失时清理对应句柄；密钥丢失须重新走授权码流程。 |
| 签发 | 账号服务依据已登记客户端、资源与灰度策略决定是否强制 DPoP，在授权交互、授权码及根授权间固化模式和指纹。浏览器向 `POST /oauth/token` 发只针对该端点的新 proof。账号服务校验签名和指纹与授权码一致，再按既有事务核对并消费 code 和 PKCE。签发的访问 JWT 继续使用账号签发密钥，增加 `cnf.jkt`，token 响应返回 `token_type=DPoP`。 | 无效 proof 返回 400 `invalid_dpop_proof`，有效 proof 与授权码绑钥不符返回 400 `invalid_grant`。均不消费授权码。强制模式客户端丢弃意外的 Bearer 响应。 |
| 续期 | 向同一 token 端点出示同一私钥签的新 proof。公共客户端的整个刷新链继承根授权 jkt，签发新访问票和新刷新票时维持绑定。先验证持钥，再执行现有刷新令牌轮换及已用刷新票的重用检测。 | 错钥不轮换、不触发合法刷新链撤销。同钥再次使用已消费的刷新票则按原撤销规则处理。不同标签页协调同一刷新链的一次续期。 |
| 访问资源 | 对每次实际 HTTP 请求发送 `Authorization: DPoP <access_token>` 和单独的 `DPoP: <proof>`。覆盖消息、取消、会话、个人偏好、事件、历史及证据。Agent API 校验账号签名、受众、有效期、在线根授权和企业，再验证 proof 与访问票。业务幂等命中也须先认证。 | 无效或重复 proof 返回 401 及 DPoP challenge；过期票或错钥绑定返回 401 `invalid_token`；认证后 scope 不足沿用 403。错误响应不回显凭据。 |

账号的 discovery 增加 `dpop_signing_alg_values_supported=["ES256"]`。共享 Web 客户端按已登记的 `client_id + agent-api` 策略强制，其他受众沿用原契约。标准客户端元数据 `dpop_bound_access_tokens=true` 仅用于该客户端所有受众均实施绑钥的登记。账号仍用自己的 JWKS 验访问票；浏览器的公钥只能验证本次 proof。账号侧落点为授权交互、码兑换与刷新事务、JWT claims、discovery 与 CORS。[授权入口](../apps/api/src/browser.rs) · [令牌事务](../apps/api/src/token.rs) · [访问票类型](../crates/oidc/src/lib.rs) · [HTTP 入口](../apps/api/src/main.rs)

## 验证器、代理和重放

1. 限制头大小并拒绝重复的认证头或重复的 JWT 成员。在独立的 proof 验证器中要求 `typ=dpop+jwt`，固定允许 ES256，使用内嵌的 EC/P-256 公钥验签。拒绝私钥成员、对称算法及外部密钥引用。取规范化公钥成员计算 RFC 7638 指纹，与已验证票内或账号受信内省返回的 `cnf.jkt` 比较；gRPC 内省新增可选绑定指纹和令牌类型。只返回 `active=true` 不足以授权 HTTP 请求。[RFC 9449 §4.3](https://www.rfc-editor.org/rfc/rfc9449.html#section-4.3)
2. 校验 `htm`、`htu`、非空且有长度上限的 `jti` 和整数 `iat`。资源端另校验 `ath=base64url(SHA-256(本次访问票的 ASCII 字节))`，无填充。token 端点的授权码和刷新请求不要求 ath。htu 由已登记的公网 HTTPS origin 和客户端访问的路径按 RFC 3986 规范化形成，排除查询和片段。网关若重写前缀，须提供可验证的固定路由映射；客户端自报的 Host、Forwarded 与内部服务地址不能决定期望 URI。路径编码无法唯一还原时拒绝匹配。
3. 首版各验证服务接受 `now−60s ≤ iat ≤ now+5s`。验签、绑定与 nonce 通过后，以（验证服务命名空间、jkt、jti）在本服务共享主库原子占用，所有副本共用唯一约束。记录至少保留到 `iat+60s` 之后并计入集群最大时钟偏差；占用时用权威时钟复核仍在窗口内。只有唯一插入成功且已提交才能继续，业务失败也不释放已使用 proof。AS 和 Agent 有各自的共享记录。过期分批清除，共享存储不可用返回 503，不转本机缓存。业务同键重试换新 proof 并复用原幂等键；连接中断后只重放已提交回执。
4. AS 和 Agent 分别强制短时服务端 nonce。每方用自己共享的密钥生成并校验含验证方标识与到期时间的完整性保护挑战，密钥轮换覆盖有效窗口，允许并行请求共用有效 nonce，每次仍须有新 jti。缺少或过期时，AS 返回 400 与 OAuth 错误 `use_dpop_nonce`；Agent 返回 401 和 `WWW-Authenticate: DPoP error="use_dpop_nonce"`。两者都带 `DPoP-Nonce`、`Cache-Control: no-store`。Web 分验证方缓存挑战。oauth4webapi 按 origin 缓存 nonce，若账号与 Agent 共用域名但占不同路径，应为两个验证方分别创建使用同一 CryptoKey 的 DPoP handle。对一次业务操作最多重新签名重试一次，不自动跟随到另一 origin。跨域预检允许官方 Web 的 DPoP、Authorization、幂等键、企业头和 Last-Event-ID 等实际请求头，暴露 DPoP-Nonce、WWW-Authenticate、Retry-After。挑战本身不消费授权码、刷新票、运行额度或游标。[RFC 9449 §§8–9](https://www.rfc-editor.org/rfc/rfc9449.html#section-8)

SSE 使用可带认证头的 fetch 流。首次订阅、刷新票后续读、网络重连均用新的 proof，请求保留最后已消费的 Last-Event-ID；每次建连只消费一次 proof。服务端继续逐批核对授权，原访问票到期则关流。来源域名或 proxy 路由变化时一并核对外部 htu 与浏览器 CORS 配置。

## 浏览器离线后的两跳委托

用户在“查 A 仓上周库存”收到 202 后就可以关闭浏览器。Agent API 是验证用户实际出示 proof 的资源服务器；账号服务是签发下游委托票的授权服务器。两者之间增加**受理凭证**，即由 Agent API 对一次已验证的业务受理签名。它属于本项目的内部契约。浏览器私钥和 HTTP proof 都不上交给 Worker。

| 边界 | DPoP 运行的契约 |
| --- | --- |
| API 完成受理 | 完成公网验票、proof 一次性占用、会话授权和内容检查后，API 用专用服务签名密钥签发受理凭证。凭证使用固定类型、受信 issuer、账号换票端专用 audience、kid、签发及到期时间，并绑定访问票摘要、jkt、根 grant、sid、主体、企业、Worker 身份、允许的只读 scope、用途、run_id 和请求摘要。最晚到期取原票到期与运行截止的较早者。API 与账号侧通过部署密钥配置分发验证公钥，轮换覆盖凭证最长寿命。该凭证不可用于公网读写或登录。 |
| 托管和接管 | 短时凭据托管以同一 credential_ref 加密保存原票与受理凭证。仍按已提交运行、租约、领取凭证和 epoch 取回；同键并发、孤立条目、取消和清理沿用 A1/A2。凭证绑定稳定 run_id，接管者用新租约读取。认证头、proof、原票和受理凭证不进模型、业务库、日志或 SSE。 |
| 账号第一跳 | 新增版本化 gRPC 方法 `TokenService/ExchangeVerified`，仅开放给 mTLS 身份 agent-worker。请求含原票、受理凭证、用途与相应运行或读取 ID、目标 agent-mcp 及最小 scope。账号校验固定类型和签发方、签名、时间、原票摘要与 cnf.jkt、身份及全部作用域绑定，再执行现有根授权在线判活、登记路径版本和 scope 交集检查。旧 Exchange 明确拒绝 cnf 票；新 RPC 缺失或依赖不可用即停止。Worker SDK 仅在同一受理凭证摘要和操作范围内复用第一跳票。 |
| 网关第二跳与历史 | 网关仍以 mTLS 和第一跳的 G 调用现有 Exchange，业务域继续在线核验父票及 actor。G 和下游票到期上限均受受理凭证、原票、会话及各自 120 秒上限约束，授权缩窄和撤销沿用原链。历史下钻由 API 为本次已验证的 GET 签发用途为 evidence_read 的短凭证，绑定新的读取 ID、原运行、已交付证据、查询摘要和本次时限，凭当前读者原票复核；只读入口据此限制可执行的查询。历史凭证与 run 用途不可互换。 |

内部 RPC 的请求上下文按用途取值，run 使用 run_id，evidence_read 另携带 read_id、原 run_id 与 evidence_id。请求参数须与签名凭证逐项一致；重复换取只允许同一操作、同一原票、未到期、仍持有效运行租约或仍在读取时限内，并计入原外呼预算。账号实现的签名头为 `{"typ":"psi-agent-admission+jwt","alg":"ES256","kid":"已登记的键标识"}`。JWT 的 `iss=agent-api`、`aud=account-exchange`、`actor=agent-worker` 为固定值，时间戳为 Unix 秒。字段 `sub、sid、grant_id、org_id、run_id` 使用 UUID，`scopes` 为字符串数组，`ath、jkt、request_hash` 为无填充 base64url SHA-256 值。读操作额外包含 UUID 格式的 `read_id、evidence_id`；run 用途省略这两项。完整构造与调用样例见[账号集成测试](../tests/dpop_smoke.py)。

工作负载身份说明是谁在换票，受理凭证说明它可替哪次已验证请求换票。API 签名密钥因此属于委托信任边界，凭证中的 scope 只可进一步收窄账号侧已有授权。授权服务或密钥服务不可用时报告依赖故障；访客缺少持钥证明或绑定失效时要求重新认证。协议演进采用独立方法名，使旧账号副本只能返回 UNIMPLEMENTED，不会忽略新增字段后继续换票。[现有账号协议](../proto/account.proto) · [当前换票实现](../apps/api/src/delegation.rs) · [Worker 委托客户端](../crates/delegation-client/src/lib.rs)

## 分批上线与回退

1. 先使所有账号副本、API 验证器、Worker 和内网入口能识别绑钥票并关闭旧首跳对绑钥票的入口。部署独立 RPC、服务公钥、共享重放存储、代理外部路径及 Web 持钥客户端，通过混合版本验收后才开始签发。尚不能验证绑定的旧 Agent 副本从承接这类请求的路由摘除。
2. 仅在指定客户端与 Agent 受众上开始签发。过渡期按服务端已记录的授权模式路由；已绑钥授权的访问和刷新永久遵从原绑定。旧 Bearer 授权在明确的兼容期限内继续原协议，到期或强制切换点撤销旧 Agent 根授权和刷新链，用户用已有 SSO 会话重新走 PKCE + DPoP。强制点之后停止新旧 Bearer 入站和该类旧首跳，既有 SSE、排队及在途运行按授权撤销契约收尾。其他受众照原策略运行。
3. 异常时暂停新签发或摘除故障副本，保持所有已签发绑钥票的校验和已撤销授权的终态。按验证方、版本及错误类别观察 nonce 重试率、重放拒绝数、验签与共享写入 P95、每次成功受理的凭证签发数、旧首跳拒绝与 SSE 恢复率。只记录经过脱敏的请求关联标识和计数。部署演练包括密钥轮换、时钟偏差、主库切换和业务峰值；主库切换须保留整个有效窗口内已提交的防重放记录，不能确认连续性时暂停受理至窗口过去。

主库切换时可对所有账号副本设置 `ACCOUNT_DPOP_INTAKE_AFTER`，对所有 Agent API 副本设置 `AGENT_DPOP_INTAKE_AFTER`。设置为覆盖有效 proof 窗口和部署时钟偏差的 RFC 3339 时间。账号服务在该时间前暂停 Agent 令牌兑换和续期，其他受众沿用各自的配置。Agent 从备份完成删除重放后，用本次恢复 UUID 生成独立的资源端 nonce。[切换操作与恢复时钟](../../psi-agent/agent-service/docs/部署与运行.md#时钟异常与对话恢复)

[开源选型与互操作验证](../../psi-agent/agent-service/docs/开源调研与验证.md#dpop-开源选型与验证) · [发布验收 A16–A19](../../psi-agent/agent-service/docs/经营Agent总体设计与验收.md#同一次发布的验收矩阵)
