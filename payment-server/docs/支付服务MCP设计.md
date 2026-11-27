# 支付服务 MCP 设计

支付服务的 MCP（供智能体调用的工具接口）会随着真实渠道能力一起上线。当前联调阶段用的是财务侧的支付占位回执，还没有真实的渠道状态或对账证据，因此本期不启用支付 MCP。[本期支付接口约定](接口设计.md#本期支付占位)

支付 MCP 主要用来向 Agent 提供境内商户的渠道执行证据，覆盖银联、支付宝和微信支付的收付款、部分退款和账单差异。简单来说，它回答的是「渠道到底确认了哪一笔、金额是多少、什么时候确认的」；至于客户欠款和核销余额，则由财务 MCP 负责。之前为财务 Worker 定义的内网查询接口 `PaymentService/GetInstruction` 只服务于内部财务调用，Agent 会走独立的脱敏只读入口。[支付接口](接口设计.md) · [支付模型](数据库表结构设计.md) · [国内渠道语义](国内支付渠道开源调研.md)

## 接入与工具

支付服务的内网 HTTPS 端点 `/mcp`（采用标准 MCP Streamable HTTP 协议）使用 mTLS 校验身份，受众限定为 `payment-mcp`。Agent 网关会带着自身的服务身份，以及限定了企业、商户和能力范围的用户委托凭据来连接这个端点。支付侧收到请求后，会先核对委托主体以及该用户是否拥有有效的企业/商户读授权（见下文），确认通过后才放行查询。

需要特别分清边界：现有的 `merchant_permission` 是用来授权哪个工作负载能替商户发起资金操作或触发对账的，它的授权记录不能直接套用给对话用户。如果还没配置用户委托或用户级读授权，网关只返回用户有权查看的财务指令状态，并明确告知「渠道状态未取得」。[网关调用约定](../../psi-agent/agent-service/docs/经营查询工具与指标口径.md)

| 工具 | 参数 | 投影输出与来源 |
| --- | --- | --- |
| payment_operation_status | `instruction_id` 必填 | 基于 `fund_operation`、`channel_result` 和 `payment_review` 拼装的只读投影。<br>返回 `kind`、`operation_id`、原支付关联、`requested_amount_minor`、`confirmed_amount_minor`、币种、`status`、`effective_status`、复核结论、已知确认来源和 `confirmed_at`；存在复核时返回 `review` 对象（`status/outcome/reason`），并按实际账号权限展示渠道名称和脱敏后的商户别名 |
| payment_refund_summary | `payment_id` 必填；`cursor`、`limit` 可选 | 读取已成功的原收款及其名下独立的退款单，在同一个查询快照里算出原成交额、已确认已退金额、在途占用和可退余额，并分页列出每笔退款的 `refund_id`、请求金额、确认金额和状态 |
| payment_statement_differences | `merchant_ref`、`statement_date`、`report_kind`、`report_scope` 必填；`revision_id` 和 `cursor` 可选 | 按授权商户与任务读取 `statement_revision`、`statement_line` 和 `payment_difference`；默认取 active 版，历史只读曾采用的 superseded 版，翻页固定 revision_id；<br>给出任务与版本状态、revision_id、`line_type`、差异 `reason_code` 与展示原因、`expected_minor`/`actual_minor`、可见金额、资金账户别名、清算批次、预计及实际到账日、处置状态和脱敏证据引用。它与财务侧的凭证差异分开呈现 |

每次查询都会重新核实目标操作是否属于当前请求的商户。这些工具都是纯只读的，绝对不会触发渠道查单、退款、重发通知或补跑账单；处于 `unknown` 或 `review` 状态的单据依然由支付 Worker 和人工复核流程继续跟进。返回结果只输出必要的业务标识，密钥引用、完整回调、渠道凭据和银行账户明文一律不吐出，渠道交易号也会按岗位权限做脱敏。无论是查商户整体状态还是往下钻取单笔证据，都受同一套商户范围约束。

## 用户级读授权

`merchant_permission` 只回答「哪个工作负载可以为哪个商户执行哪种资金操作或触发对账」，回答不了「哪个具体用户能看哪个商户的渠道证据」，所以这两套授权要分开管理：

- 用户级只读授权记录在 `payment_read_grant` 中，以 `(org_id, issuer, subject, merchant_id, scope)` 绑定只读范围。`scope` 分为三种：`payment.operations.read`、`payment.refunds.read` 和 `payment.differences.read`。
- 支付运维通过内网管理入口授予或撤销授权，调用方使用 mTLS 工作负载 `payment-admin`。Grant 必须带上 `operator_ref`、授予 `reason`，以及可选的 `expires_at` 和 `idempotency_key`；Revoke 必须带 `operator_ref` 和撤销 `revoke_reason`。这个身份权限很克制，只允许读写授权，既不能发起资金操作，也不向浏览器开放。撤销操作立即生效；之后若重新授予会生成新行，旧记录作为历史保留。撤销、到期关闭和重授都写 `payment_audit`，并用 `subject_type='read_grant'`、`subject_id=grant_id` 关联。
- 每次收到 `tools/call` 时都会实时重查有效的 grant，绝不缓存正向授权结果。如果缺少对应 grant，直接按 `RESOURCE_NOT_VISIBLE` 返回，避免泄露目标操作到底存不存在。
- 目标 instruction、payment 或 statement 必须属于被授权的商户，不开放跨商户聚合；账单差异也只允许按单商户、账单日、账单类型和范围查询。
- 拥有支付只读 grant 并不代表能看财务往来、做核销或审批指令；反过来，财务岗位也不会自动获得渠道证据的查看权。

| 工具或字段 | 必需的 `payment_read_grant.scope` |
| --- | --- |
| `payment_operation_status` 查收款或付款 | `payment.operations.read` |
| `payment_operation_status` 查退款 | 同时需要 `payment.refunds.read`（退款本身）和 `payment.operations.read`（原收款关联） |
| `payment_refund_summary` | 同时需要 `payment.operations.read`（原收款）和 `payment.refunds.read`（退款明细） |
| `payment_statement_differences` 及账单行 | `payment.differences.read` |
| `payment_operation_status` 中的复核结论 `review` | 按操作类型沿用上述 scope；复核证据引用只返回脱敏值 |
| 渠道交易号、商户别名 | 在上述 scope 基础上再按岗位字段权限脱敏；没有字段权限时返回掩码或省略 |

| 支付内网 gRPC 方法（payment.v1） | 契约 |
| --- | --- |
| `ReadGrantService/Grant` | 提交 `org_id`、`issuer`、`subject`、`merchant_id`、`scopes[]`、`expires_at` 和 `reason`；<br>各个 scope 及带键请求的 read_grant_receipt 在同一事务写入。按 scope 排序返回 grant_ids，同键同体（含 scopes 换序）返回首次整组 ID；撤销或到期后重放仍返回这组 ID，授权保持当前状态；<br>同键异体或使用新请求授予已有活动 scope 时返回 `ALREADY_EXISTS`。<br>如果遇到已经到期但尚未撤销的旧行，会在锁内先记为到期关闭，再插入新行 |
| `ReadGrantService/Revoke` | 按 `org_id`、`grant_id` 撤销，必须带 `revoke_reason`；重复撤销保持幂等，撤销后的记录行继续保留，原因写入 `payment_read_grant.revoke_reason` 并记审计 |
| `ReadGrantService/List` | 按 `org`、`merchant`、`subject`、`status` 分页查询，供审计排查使用 |

账单游标与企业、商户、任务和版本绑定。指定版本超出授权范围时按 RESOURCE_NOT_VISIBLE 处理。待审及拒绝的文件只在运维复核入口可见。当前尚无有效版时返回任务进度，差异数量保持未知。

网关传来的委托票里也必须带有对应的 `payment.*` scope，因为用户级 grant 不能替代受众、actor 或企业归属校验。另外，支付端 `GetInstruction` 接口仍然只服务财务工作负载，不会因为配置了用户级 grant 而放宽限制。

## 退款示例

```json
{"name":"payment_refund_summary","arguments":{"payment_id":"示例原收款"}}
```

原收款成功 100 元，第一笔退款 30 元已确认，第二笔 25 元查询超时。业务结果节选如下，金额单位为分。

```json
{"currency":"CNY","requested_amount_minor":"10000","confirmed_amount_minor":"10000","refunded_minor":"3000","refund_held_minor":"2500","refundable_minor":"4500","refunds":[{"refund_id":"R1","requested_amount_minor":"3000","confirmed_amount_minor":"3000","status":"succeeded"},{"refund_id":"R2","requested_amount_minor":"2500","confirmed_amount_minor":null,"status":"unknown"}]}
```

可退金额的计算规则依然是「原收款额 − 已成功退款额 − 在途占用额」。`refunds[].requested_amount_minor` 是请求金额，`confirmed_amount_minor` 是渠道确认的实际金额（未确认时为空）；已退金额按确认额累计，请求额与确认额的差额进入对账差异，不用请求额冒充实退额。

- 处于 `accepted`、`processing`、`unknown`、`review` 状态的单据都会如实返回当前状态；`review` 额外返回复核结论和原始证据状态，只有拿到了可信终态的记录才会附上 `confirmed_at`。`effective_status` 是叠加复核结论后的业务状态，回答用户时优先使用它，并说明是否仍在复核。
- 回答用户退款是否「已到账」时，只能以渠道实际证明的具体状态为准。
- 微信资金账单里的退款扣款只用于核对商户资金流水；如果两条回调通知指向同一笔退款，返回时也只会按它的操作 ID 展示一次。

## 时间与验收

首版状态工具只返回当前这一刻的观测结果：`read_at` 是本次查询时刻，`confirmed_at` 是渠道确认结果的时间。如果用户想问「上周日还剩多少可退」，这需要回溯历史上的额度占用和释放记录，首版暂不支持该历史指标，会明确提示不支持。

账单工具则按照商户签约日历的账单日或清算日，结合 `report_kind`（`trade`、`fund_flow`、`settlement`）和 `report_scope` 来查询同一个对账任务。这里的账单日会保留渠道原本的日期类型，并附上日历与范围，不套用通用的 UTC 交易时间来过滤。对于「账单还没生成」「期间没有交易」和「已经核清」这三种情况，工具会分别给出明确说明。[时间解析契约](../../psi-agent/agent-service/docs/经营查询时间口径.md)

| 场景 | 验收结果 |
| --- | --- |
| 示例里的第二笔退款从 `unknown` 转为确定失败或确认成功 | 确认失败后可退余额恢复为 7000 分；确认成功后已退变为 5500 分、可退仍为 4500 分。无论哪种结果，都会解除这笔 2500 分的在途占用 |
| 同一商户同一天同时存在交易账单与资金账单 | 按 `report_kind` 和 `report_scope` 分开查询；只看到资金账单里有扣款记录时，仍保持退款操作本身的实际状态 |
| 渠道支付成功，但财务侧尚未生成凭证 | 支付侧返回可信的执行终态及时间；网关在同一份回答里单独列出财务入账情况 |
| 跨商户请求、被撤权后继续回放引用，或普通读者查询对账差异 | 一律返回受限结果；读投影写 `payment_audit`（`subject_type` 按对象，`action='read_projection'`，记录调用主体和结果），且原支付单、渠道任务和财务 Outbox 都不会新增任何资金操作 |
