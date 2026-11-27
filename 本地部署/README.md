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
| r-nacos | 宿主机回环 `18848`、`19848`，容器内 `nacos:8848`、`nacos:9848`。自动初始化 `dev / PSI_ACCOUNT / api.runtime.toml` |
| Flyway | 启动时执行账号库迁移，运行记录保存在 `flyway_schema_history` |
| 管理员初始化 | 迁移成功后读取 `ACCOUNT_INITIAL_ADMIN_PASSWORD`，首次创建 `admin`。成功后再启动账号 API |
| 账号 API 和 Caddy | 本机默认签发方 `https://localhost:8443`，SSH 部署默认使用目标主机地址。可用 `--account-host` 和 `--https-port` 在首次部署时选定 |
| gRPC 和 MCP | 宿主机回环 `15051` 和 `19443`，Compose 内 `account:50051` 和 `account:9443`。使用工作负载 mTLS |
| 账号维护任务 | 使用独立数据库角色预建审计分区、清理过期记录和失效的客户端旧密钥 |

`--infra-only` 启动共享服务并初始化逻辑数据库。`--migrate-only` 初始化数据库和配置中心后运行 Flyway。完整部署等待迁移成功和账号 API 就绪。配置中心已有的账号参数会被沿用。需要从其他开发机连接回环端口时，可通过 SSH 转发。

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
