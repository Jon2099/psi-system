# 经营 Agent 防注入措施

经营 Agent 将模型的输出限制为意图分类。服务端根据本轮确认的条件生成查询，源服务按当前权限执行，最终答案由核验后的证据生成。用户提问可能包含直接注入，历史消息、摘要和单据备注也可能带入间接注入。内容策略拦截已登记的模式，实际能查什么仍由工具契约、本轮范围和源端授权共同决定。[分类提示词](../config/intent-system-prompt.txt) · [经营对话运行流程](经营对话运行流程.md#提示词注入与敏感词处理)

## 消息受理与内容策略

API 对新消息核验会话归属，在写入消息和运行前检查内容。命中阻断规则时返回 `422 CONTENT_BLOCKED`。没有可用策略时，受影响的内容请求返回 `503 CONTENT_POLICY_UNAVAILABLE`。API 和 Worker 加载版本化策略，支持全局和企业规则。匹配会做 Unicode NFKC 归一化、ASCII 小写转换，并去掉空白和部分不可见字符。新版本先通过配置中的样例校验，发布失败时继续使用上一个有效版本。审计记录运行、阶段、策略版本和规则编号，省略命中文本。[API 受理](../src/api.rs#L524) · [策略实现](../src/policy.rs#L100) · [部署配置](部署与运行.md#内容策略)

## 模型输入与输出

服务端单独发送系统指令。当前问题放入 `current_question`，近期轮次和摘要作为同一 JSON 对象中的历史字段。历史事实进入模型前按来源复核，源端不可用、权限已撤回或内容已受限的相关字段会被省略。模型端点由宿主配置，并按企业限制可选目标。发送前再次检查当前问题，确认历史来源和内容策略的修订版本仍然有效。[模型请求组装](../src/model.rs#L814) · [模型端点选择](../src/model.rs#L420) · [历史来源复核](../src/history.rs#L698) · [发送前检查](../src/model.rs#L983)

模型响应必须正常结束，正文必须是只含一个 `intent` 字段的 JSON 对象。该字段只能是已登记的意图枚举或表示不明确的 `null`。缺字段、重复字段、额外字段，以及响应中的工具或函数调用都会被拒绝。格式合法的分类仍可能有语义错误，因此查询对象、企业、日期和工具参数由确定性业务规划生成。[输出校验](../src/model.rs#L878) · [业务计划生成](../src/worker.rs#L1045)

## 工具执行与证据交付

- **计划与派发。** Worker 使用本轮已确认的查询范围，发送前复查问题和工具参数。MCP 网关只接受登记的工具名称，校验必填字段、额外字段、UUID、枚举和数值范围，并检查请求企业与已验证票据一致，再按工具所需 scope 换取目标来源的委托票据。[派发前检查](../src/worker.rs#L747) · [网关工具入口](../src/gateway.rs#L243) · [工具参数校验](../src/business.rs#L288)
- **源端授权。** 业务服务按实际身份、资源和字段权限执行。进销存 MCP 在执行前读取当前成员权限，执行后再次核验身份、仓库范围和成本权限等状态。发生变化时拒绝交付该次结果。[进销存 MCP 权限检查](../../../psi-server/crates/http/src/mcp/mod.rs#L126)
- **证据和答案。** 库存回执需与查询的来源、快照、期间、仓库及 SKU 条件一致。服务端从结构化事实生成答案，对被屏蔽的证据移除相应事实或链接，再复检完整答复。随后读取会话详情、历史和证据时，继续使用当前权限和策略。采购付款请求可以提供财务办理入口，用户点击后由工作台复核财务权限和采购单状态，再打开财务页面。[库存回执校验](../src/business.rs#L2873) · [答案生成与复检](../src/policy.rs#L492) · [历史读取](../src/api.rs#L764) · [付款入口权限检查](../../../psi-web/src/App.vue#L331)

以库存查询为例，用户本轮选了 A 仓，即使历史摘要或单据备注提到 B 仓，模型也只能返回库存意图。夹带 B 仓参数的响应会被拒绝。合法库存分类沿用 A 仓条件，范围与 A 仓不符的库存回执也会被拒绝。用户同时拥有两仓权限时，本轮查询仍受已确认范围约束。[分类与仓库范围回归](../src/model.rs#L1633) · [A13 联调记录](经营Agent总体设计与验收.md#2026-11-28-实现联调)

## SQL 注入与浏览器脚本注入

- **SQL 参数绑定。** Agent 的会话历史查询和进销存的商品、仓库目录查询使用 SQLx `.bind()` 传入会话 ID、企业 ID 和搜索词等数据。[Agent 历史查询](../src/api.rs#L745) · [进销存目录查询](../../../psi-server/crates/http/src/mcp/tools.rs#L248)
- **文本渲染与站内链接。** 工作台对 Agent 答案和事实使用 Vue 文本插值。收货单证据链接由前端校验来源、目标类型、企业和 UUID 后，使用固定站内路径和 `URLSearchParams` 生成。[工作台文本渲染](../../../psi-web/src/AgentView.vue#L1065) · [证据链接构造](../../../psi-web/src/AgentView.vue#L798)

## 验证记录

本地分类器和内容策略共 5 项回归通过，覆盖异常模型响应、已选仓库保持、内容屏蔽以及无效策略发布。仓库中的 A13 和 A14 联调记录另覆盖入队阻断、主备切换、Worker 接管和历史内容复核。SQL 参数绑定及 Vue 渲染部分列出的是上述路径的源码核查结果。[模型回归](../src/model.rs#L1573) · [内容策略回归](../src/policy.rs#L550) · [联调记录](经营Agent总体设计与验收.md#2026-11-28-实现联调)

从仓库根目录复跑本地回归。

```sh
cargo test --locked --manifest-path psi-agent/Cargo.toml -p psi-agent-service classifier_cannot_propose_tools_or_replace_the_selected_warehouse
cargo test --locked --manifest-path psi-agent/Cargo.toml -p psi-agent-service complete_invalid_model_output_retains_reported_usage
cargo test --locked --manifest-path psi-agent/Cargo.toml -p psi-agent-service policy::tests
```
