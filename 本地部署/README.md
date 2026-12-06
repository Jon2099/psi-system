# PSI 本地部署

需要装有 Docker Compose v2、Python 3.8+、OpenSSL 和 OpenSSH。脚本参照相邻 `class-teacher-server` 项目的 SSH 部署方式，用系统 OpenSSH 传输源码并在目标机器执行 Compose。

在项目根目录运行以下任一命令。

```bash
python3 本地部署/setup.py
python3 本地部署/setup.py --ssh pi@192.168.31.56
```

远端部署使用已有 SSH 密钥或 OpenSSH 的密码提示。脚本在宿主机的 `本地部署/.local/` 生成并保存本环境的数据库口令、签名密钥和开发证书。重跑沿用这些文件与 Docker 数据卷。首次构建 Rust 镜像需要下载依赖并在目标架构编译。已有镜像时可用 `--no-build` 只重跑配置和就绪检查。

| 组件 | 开发端口和用途 |
| --- | --- |
| PostgreSQL 16 | 宿主机回环 `55432`，Compose 内 `postgres:5432`。分别初始化 `psi_account`、`psi_business`、`psi_finance` 和 `psi_agent` |
| r-nacos | 配置 API 和 gRPC 在宿主机回环的 `18848`、`19848`。网页后台默认从宿主机 `http://127.0.0.1:20848/rnacos/` 打开。自动初始化 `dev / PSI_ACCOUNT / api.runtime.toml` |
| Flyway | 启动时执行账号库迁移，运行记录保存在 `flyway_schema_history` |
| 管理员初始化 | 迁移成功后读取 `ACCOUNT_INITIAL_ADMIN_PASSWORD`，首次创建 `admin`。成功后再启动账号 API |
| 账号 API 和 Caddy | 本机默认签发方 `https://localhost:8443`，SSH 部署默认使用目标主机地址。可用 `--account-host` 和 `--https-port` 在首次部署时选定 |
| gRPC 和 MCP | 宿主机回环 `15051` 和 `19443`，Compose 内 `account:50051` 和 `account:9443`。使用工作负载 mTLS |
| 账号维护任务 | 使用独立数据库角色预建审计分区、清理过期记录和失效的客户端旧密钥 |

`--infra-only` 启动共享服务并初始化逻辑数据库。`--migrate-only` 初始化数据库和配置中心后运行 Flyway。完整部署等待迁移成功和账号 API 就绪。配置中心已有的账号参数会被沿用。需要从其他开发机连接回环端口时，可通过 SSH 转发。

## Caddy 网关

Caddy 是用 Go 编写的开源 Web 服务器，也可作为反向代理。它能自动签发和续期 HTTPS 证书，通常用 `Caddyfile` 配置站点和转发规则。[Caddy 官方文档](https://caddyserver.com/docs/) · [自动 HTTPS](https://caddyserver.com/docs/automatic-https)

本地 Compose 的 HTTPS 入口运行 `caddy:2-alpine`。Caddy 通过 `tls internal` 使用自己的本地 CA 签发开发证书。基础配置将请求转发给账号 API。启用经营对话后，网关切换到 Agent 配置，由 `handle` 匹配路径，再用 `reverse_proxy` 转发到账号、进销存、财务或 Agent，其他请求交给 Web 工作台。[Compose 配置](account.compose.yaml) · [Caddyfile](gateway/Caddyfile) · [AgentCaddyfile](gateway/AgentCaddyfile)

脚本会导出 Caddy 开发 CA 到 `本地部署/.local/gateway-ca.crt`。通过 SSH 部署时也会把这张公开证书取回当前工作区。

```bash
curl --cacert 本地部署/.local/gateway-ca.crt \
  https://192.168.31.56:8443/.well-known/openid-configuration
```

用浏览器联调时，在开发浏览器的信任库中导入该 CA。其他应用使用已选定的原始 HTTPS 签发方。首次完整部署时，初始密码默认由脚本随机生成，保存在 Docker 宿主机的 `本地部署/.local/compose.env`。账号配置及客户端登记见[账号服务说明](../account-server/README.md)。

## Flyway 版本

空账号库由 [V1 初始迁移](../account-server/migrations/V1__account_schema.sql) 一次建立表、索引、审计分区和角色权限。迁移使用 `psi_account_migrator`，API 使用 `psi_account_runtime`，后台维护使用 `psi_account_cleanup`。已经运行旧迁移链的开发账号库需要重建后再执行这份 V1。后续结构变更使用更高版本的新文件，Flyway 会校验已应用迁移的 checksum。

在 Docker 宿主机的项目根目录中查询迁移版本。

```bash
cd 本地部署
docker compose --env-file .local/compose.env --profile account run --rm flyway info
```

用 `python3 本地部署/setup.py --migrate-only --ssh pi@192.168.31.56` 重试远端迁移或进行仅数据库的发布。

## 经营对话与 Web 工作台

在账号服务、业务企业和 `psi-web` 公共客户端就绪后运行 `python3 agent_setup.py --help`。Agent 覆盖配置增加对话 API、Worker、内网 MCP 网关、独立凭据库和工作台静态站点。配置进销存或财务 MCP 上游后，使用同一账号 HTTPS 地址打开 `/agent`。业务来源的端口与证书须在 Docker 网络中可用。[Agent 启动说明](../psi-agent/README.md)

同路径更新本地绑定目录中的系统提示词、模型配置、模型密钥或启动证书后，重跑 `python3 agent_setup.py`。脚本按服务记录启动文件内容，Compose 重新创建配置发生变化的容器。内容策略继续按版本动态读取。提示词文件无法读取或为空时，部署在保存本次环境参数和启动容器之前报错。

启动时先检查工作台容器能够提供 `/agent`，随后应用 Caddy 网关配置。

### 树莓派 Nacos 模型目录

在树莓派的私有文件 `本地部署/.local/compose.env` 中填写 `PSI_AGENT_NACOS_USERNAME` 和 `PSI_AGENT_NACOS_PASSWORD`，使用能读取模型目录所在命名空间的 Nacos 账号。保留此文件及 Nacos 数据卷以供重部署。Compose 覆盖文件 [agent-nacos.compose.yaml](agent-nacos.compose.yaml) 默认使用 Docker 网络中的 `http://nacos:8848`，读取 `dev / PSI_AGENT / worker.models.json`，允许的供应商来源为 `https://opencode.ai`。如部署环境有不同的地址、命名空间、目录名或供应商来源，可分别用 `PSI_AGENT_NACOS_URL`、`PSI_AGENT_NACOS_NAMESPACE`、`PSI_AGENT_NACOS_MODELS_DATA_ID` 和 `PSI_AGENT_NACOS_MODEL_ORIGIN` 覆盖。

用 `agent_setup.py` 部署时在原命令追加 `--models-from-nacos`。脚本会在私有环境文件中保存 `PSI_AGENT_MODELS_FROM_NACOS=true`，之后重跑会自动沿用。直接用 Compose 重部署树莓派时，从 `本地部署` 目录执行，沿用现有项目名、`--env-file .local/compose.env` 和镜像覆盖配置，并将 `-f agent-nacos.compose.yaml` 放在最后一个 `-f` 参数。模型由对话后台统一从 Nacos 读取。

模型主备、供应商凭据和企业授权在 Nacos 模型目录中维护。发布模型目录时递增 `revision`。对话后台启动时加载目录，此后每 10 秒重新读取，新的对话轮次会自动采用已生效的修订。可在 `agent-worker` 日志中核对加载的修订。

## Mac 原生开发与树莓派数据库

Mac 原生进程可以直接连接树莓派的 PSI PostgreSQL。已有 PostgreSQL 的回环映射继续供树莓派本机使用。将 [LAN 映射配置](mac-dev.compose.yaml) 放入树莓派的现有 PSI Compose 目录，并将 [转发程序](postgres/postgres-lan.py) 复制到远端 `.local/mac-dev/postgres-lan.py`。在树莓派设置 `PSI_MAC_DEV_LAN_IP` 为设备的局域网地址，再使用现有 PSI 项目名和环境文件运行 `docker compose -p psi-local --env-file .local/compose.env -f compose.yaml -f mac-dev.compose.yaml up -d --no-deps postgres-mac-dev`。Mac 的开发连接串指向树莓派的 LAN 地址与端口，数据库仍按 PSI、财务、Agent 和凭据库分开。

Mac 的数据库连接串放在私有的 `本地部署/.local/mac-dev/database.env`。加载文件后，在 Mac 分别运行 `psi-migrate`、`finance-server migrate` 和 `psi-agent-service migrate`，再启动本地进程。r-nacos 可通过 SSH 转发回环端口 `18848` 和 `19848`，Agent 的模型配置与本地密钥见 [Agent 启动说明](../psi-agent/README.md#本地启动)。

Mac 对话后台读取树莓派的模型目录时，可在私有文件 `本地部署/.local/mac-dev/agent-nacos.env` 中设置 `AGENT_NACOS_URL=http://127.0.0.1:18848`、`AGENT_NACOS_GRPC_PORT=19848`、`AGENT_NACOS_NAMESPACE`、`AGENT_NACOS_MODELS_DATA_ID`、`AGENT_NACOS_MODEL_ORIGIN` 及 Nacos 读取账号密码。此文件覆盖 `psi-agent/.env.local` 中的同名设置，重启本地 Worker 后即可直读模型目录。

需要从局域网直接打开 r-nacos 网页后台时，在树莓派的 `本地部署/.local/compose.env` 中将 `PSI_NACOS_CONSOLE_BIND` 设为树莓派的 LAN 地址。`PSI_NACOS_CONSOLE_PORT` 默认 `20848`。从 `本地部署` 目录执行 `docker compose --env-file .local/compose.env -f compose.yaml up -d --no-deps nacos` 应用映射。当前开发树莓派的后台地址为 `http://192.168.31.56:20848/rnacos/`。

已有本机工作负载证书与 `service.env` 时，用 `bash 本地部署/mac-dev.sh run` 在 Mac 前台运行进销存 API 和 Worker、财务 API 和 Agent 进程。若私有配置里包含 `account.env`，同时启动本机账号 API。另开终端运行 `bash 本地部署/mac-dev.sh web`。HTTPS 本地配置的工作台入口为 `https://localhost:5173/agent`，Vite 在同一站点代理账号与业务 API。浏览器首次访问需信任本机 `tls/web-local.crt` 中的开发证书。账号端为 Mac 工作台客户端登记登录回跳 `https://localhost:5173/auth/callback`、退出回跳 `https://localhost:5173/auth/logged-out`、Agent 持钥权限与受理公钥。

通过 `PSI_MAC_DEV_LOCAL_CONFIG=1 bash 本地部署/mac-dev.sh run` 可用默认配置或私有环境中的本地配置启动 Mac 进程。该模式跳过 r-nacos，Agent 需要本地模型配置才可调用模型。

## 数据库基线

账号、进销存、财务、Agent 和独立凭据库分别保留一份版本 1 初始迁移。首次建库只应用对应基线。曾应用本次合并前迁移的开发库从空库重建，由 Flyway 或 SQLx 生成新的迁移记录。各域仍使用各自数据库、角色与迁移目录。

本地 r-nacos 的兼容 API 和控制台均启用认证。新数据卷的管理员密码由部署脚本写入私有配置。升级现有 r-nacos 数据卷时，私有配置中的 `PSI_NACOS_ADMIN_USERNAME` 和 `PSI_NACOS_ADMIN_PASSWORD` 必须与卷内已设置的管理员凭据一致，初始化参数只对新卷生效。

账号与 Agent 默认使用本地配置。需要热更新时，为各服务分别配置 r-nacos 地址和专用读取凭据。账号 Compose 使用 `PSI_ACCOUNT_NACOS_ADDR`、`PSI_ACCOUNT_NACOS_USERNAME` 和 `PSI_ACCOUNT_NACOS_PASSWORD`，Agent 使用 `PSI_AGENT_NACOS_URL`、`PSI_AGENT_NACOS_USERNAME` 和 `PSI_AGENT_NACOS_PASSWORD`。管理员凭据由部署脚本用于初始化，运行时服务使用各自获准的读取身份。各命名空间下的配置文件与参数明细见 [Nacos 配置与参数说明](Nacos配置与参数说明.md)。

账号网关默认发布到宿主机回环地址。部署脚本选用非回环账号主机名时，首次配置默认开放 IPv4 网卡。可通过 `PSI_ACCOUNT_BIND_IP` 显式选择服务网卡或保留回环地址。

## 部署脚本测试

在仓库根目录使用 Linux 或 macOS 的 Python 运行 `python3 -B -m unittest discover -s 本地部署 -p 'test_*.py'`，检查部署脚本和跨服务契约。
