# PSI Web 工作台

Vue 3 和 Vite 提供浏览器工作台。当前包含账号登录与统一退出、进销存和财务企业目录、企业切换、仓库库存筛选与分页、批次和序列号追溯、采购收货，当前财务岗位，以及带来源证据和个人偏好的经营对话。

## 构建

在 `psi-web` 目录使用 Node.js 24 和 npm。

```sh
npm ci
npm run typecheck
npm test
npm run build
```

部署 `dist/` 到登记的 HTTPS 工作台站点。对页面路由回退到 `index.html`，包括 `/auth/callback`、`/auth/logged-out`、`/warehouse/inventory`、`/purchasing/receipts` 、`/finance` 和 `/agent`。静态资源和 API 各自使用对应的路由。只有已登记的浏览器 HTTP 接口经过站点网关。 [公网网关](../psi-server/docs/分布式部署与运行.md#公网-https-网关)

| 构建变量 | 默认值与用途 |
| --- | --- |
| `VITE_ACCOUNT_ISSUER` | 默认工作台站点的 origin。账号使用单独的入口时，填写公开 HTTPS 签发方，并将工作台的 origin 加入账号服务的跨域白名单。 |
| `VITE_OIDC_CLIENT_ID` | 默认 `psi-web`。登记为 OIDC 公共客户端，配置工作台站点上的完整回调和退出 URI。 |
| `VITE_PSI_PATH` | 默认同源 `/api/v1`，由工作台网关转发到进销存的 `/api/v1`。 |
| `VITE_FINANCE_PATH` | 可选同源路径，例如 `/finance/api/v1`。网关去掉 `/finance` 后转发到财务的 `/api/v1`。启用后为客户端增加 `finance-api` 受众。 |
| `VITE_AGENT_PATH` | 可选同源路径，例如 `/agent/api/v1`。网关剥离 `/agent` 后转发，并在 API 配置同一公网前缀。 |
| `VITE_AGENT_SCOPES`、`VITE_AGENT_RESOURCE` | 按已开启的源域登记只读 scopes 和 `agent-api` 资源 URI。客户端需登记为持钥模式，可加入 `offline_access` 以续期浏览器内存会话。 |
| `VITE_PSI_RESOURCE`、`VITE_FINANCE_RESOURCE` | 默认使用签发方的 `/resources/psi-api` 和 `/resources/finance-api`。账号服务另有资源映射时填写已登记的 URI。 |

日常开发可把工作台 HTTPS 入口指向 `npm run dev`，业务和账号路由继续由网关转发。运行情况按各目标服务实际返回的权限判定。账号登录类型与登记方法见[登录与权限设计](docs/接口接入与权限设计.md)。

## 采购收货

从采购单列表打开草稿，可按当前权限确认。已确认订单的收货，从对应采购行开始录入。仓库沿用来源行，可以拆为多个收货行。固定包装的基本量按商品精度换算，变重包装填写每行实收净量。批次行可录入标签数据或引用已有批次，序列号行每件一条，扫码回车进入下一件。

收货先保存草稿，再提交过账。结果待确认时保留原参数和幂等键，过账重试先查询原单。过账后采购单重新读取已收和待收数量，收货单显示各行入库质态、过账号和独立的财务入账状态。已保存的收货单可从采购单的关联记录重新打开。[采购与收货接口](../psi-server/docs/接口设计.md)

## 联调核对

- 同一个账号在两家进销存企业有不同仓库和成本权限。在企业之间切换，库存和追溯明细应立即清除，再显示目标企业的仓库和库存。撤回成本权限后重新读取，应隐藏货值列。
- 再为同一会话授权财务。只有财务岗位的企业应出现在合并目录，选中后只展示相应业务模块。
- 刷新带企业和筛选条件的库存链接，通过账号会话重新授权后应回到该范围。刷新页面时内存令牌随页面销毁。
- 从工作台发起退出，在账号中心确认后核对回跳状态。退出后重新打开受保护页面，应要求登录。

静态容器通过构建参数 `VITE_ACCOUNT_ISSUER` 选择独立账号签发方。若它与工作台跨域，运行时将 `WORKBENCH_ACCOUNT_ORIGIN` 设置为该 HTTPS 来源（含协议、主机与非默认端口，不含路径），使 CSP 允许 discovery 和换票。默认同源部署无需配置此项。

业务域在账号服务公布 `offline_access` 时请求续期授权。请为工作台客户端登记刷新权限。如登记禁止续期，构建时设置 `VITE_BUSINESS_REFRESH=false`。访问令牌与轮换刷新票保存在当前页面内存，会话退出、切换账号或重载后重新授权。
