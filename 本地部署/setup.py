#!/usr/bin/env python3
"""初始化 PSI 本地服务。仅使用 Python 标准库。"""

import argparse
import fcntl
import io
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import socket
import ssl
import subprocess
import sys
import tarfile
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import build_opener, ProxyHandler, Request

HERE = Path(__file__).resolve().parent
LOCAL = HERE / ".local"
ENV = LOCAL / "compose.env"
SECRET_KEYS = (
    "ACCOUNT_INITIAL_ADMIN_PASSWORD",
    "PSI_POSTGRES_PASSWORD", "PSI_MIGRATION_PASSWORD", "PSI_RUNTIME_PASSWORD",
    "PSI_BUSINESS_PASSWORD", "PSI_FINANCE_PASSWORD", "PSI_AGENT_PASSWORD", "PSI_ACCOUNT_HMAC_KEY",
    "PSI_CLEANUP_PASSWORD", "PSI_DELIVERY_PASSWORD",
    "PSI_NACOS_ADMIN_PASSWORD",
    "PSI_ACCOUNT_PROXY_TOKEN", "PSI_ACCOUNT_NAME_HMAC_KEY", "PSI_ACCOUNT_RATE_HMAC_KEY",
)


def run(args, **kwargs):
    return subprocess.run(args, cwd=HERE, check=True, **kwargs)


def write_private(path, content):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as file:
        temporary = Path(file.name)
        try:
            file.write(content)
            file.flush()
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)


def settings(args):
    values = dict(line.split("=", 1) for line in ENV.read_text().splitlines()) if ENV.exists() else {}
    if "PSI_ACCOUNT_HMAC_KEY" in values:
        values.setdefault("PSI_ACCOUNT_NAME_HMAC_KEY", values["PSI_ACCOUNT_HMAC_KEY"])
    for name in SECRET_KEYS:
        if name not in values:
            values[name] = secrets.token_hex(32)
    if args.account_host:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.-]{0,252}", args.account_host):
            raise ValueError("账号主机必须为域名或 IPv4 地址")
        values["PSI_ACCOUNT_HOST"] = args.account_host.lower()
    values.setdefault("PSI_ACCOUNT_HOST", os.environ.get("PSI_ACCOUNT_DEFAULT_HOST", "localhost"))
    if args.https_port:
        values["PSI_HTTPS_PORT"] = str(args.https_port)
    values.setdefault("PSI_HTTPS_PORT", "8443")
    if values["PSI_ACCOUNT_HOST"] not in ("localhost", "127.0.0.1"):
        values.setdefault("PSI_ACCOUNT_BIND_IP", "0.0.0.0")
    authority = values["PSI_ACCOUNT_HOST"]
    if values["PSI_HTTPS_PORT"] != "443":
        authority += ":" + values["PSI_HTTPS_PORT"]
    values["PSI_ACCOUNT_ISSUER"] = "https://" + authority
    values["PSI_RUN_USER"] = f"{os.getuid()}:{os.getgid()}"
    write_private(ENV, "".join(f"{name}={value}\n" for name, value in values.items()).encode())
    return values


def signing_key():
    keys = LOCAL / "keys"
    keys.mkdir(mode=0o700, exist_ok=True)
    private, public = keys / "signing-private.pem", keys / "signing-public.pem"
    if not private.exists():
        result = run(["openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"], capture_output=True)
        write_private(private, result.stdout)
    if not public.exists():
        result = run(["openssl", "pkey", "-in", str(private), "-pubout"], capture_output=True)
        write_private(public, result.stdout)


def workload_certificate(name):
    operator, keys = LOCAL / "workloads", LOCAL / "keys"
    operator.mkdir(mode=0o700, exist_ok=True)
    keys.mkdir(mode=0o700, exist_ok=True)
    ca_key, ca = operator / "ca.key", keys / "workload-ca.crt"
    with tempfile.TemporaryDirectory(dir=LOCAL) as folder:
        tmp = Path(folder)
        if not ca.exists():
            root_config = tmp / "ca.conf"
            root_config.write_text(
                "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=ca\n"
                "[dn]\nCN=PSI local workload CA\n[ca]\n"
                "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n"
            )
            run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                 "-days", "3650", "-config", str(root_config), "-keyout", str(tmp / "ca.key"),
                 "-out", str(tmp / "ca.crt")], capture_output=True)
            write_private(ca_key, (tmp / "ca.key").read_bytes())
            write_private(ca, (tmp / "ca.crt").read_bytes())
        server = name is None
        basename = "workload-server" if server else name
        directory = keys if server else operator
        cert, key = directory / (basename + ".crt"), directory / (basename + ".key")
        if cert.exists() and key.exists():
            checked = subprocess.run(["openssl", "x509", "-checkend", "1209600",
                                      "-in", str(cert), "-noout"], capture_output=True)
            if checked.returncode == 0:
                return cert
        san = "DNS:account,DNS:localhost,IP:127.0.0.1" if server else f"URI:spiffe://psi.local/{name}"
        extension = tmp / "leaf.conf"
        extension.write_text(
            "basicConstraints=critical,CA:FALSE\n"
            "keyUsage=critical,digitalSignature,keyEncipherment\n"
            f"extendedKeyUsage={'serverAuth' if server else 'clientAuth'}\n"
            f"subjectAltName={san}\n"
        )
        run(["openssl", "req", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={basename}",
             "-keyout", str(tmp / "leaf.key"), "-out", str(tmp / "leaf.csr")], capture_output=True)
        run(["openssl", "x509", "-req", "-sha256", "-days", "365", "-CA", str(ca),
             "-CAkey", str(ca_key), "-set_serial", "0x" + secrets.token_hex(16),
             "-extfile", str(extension), "-in", str(tmp / "leaf.csr"),
             "-out", str(tmp / "leaf.crt")], capture_output=True)
        write_private(key, (tmp / "leaf.key").read_bytes())
        write_private(cert, (tmp / "leaf.crt").read_bytes())
        return cert


def provision_nacos(port, username, password):
    base = f"http://127.0.0.1:{int(port)}/nacos/v1"
    http = build_opener(ProxyHandler({}))
    credentials = urlencode({"username": username, "password": password}).encode()
    for attempt in range(30):
        try:
            with http.open(base + "/auth/login", credentials, timeout=2) as result:
                token = json.load(result)["accessToken"]
                if not token:
                    raise ValueError("r-nacos 管理员鉴权返回空令牌")
            break
        except HTTPError as error:
            if error.code in (400, 401, 403):
                raise ValueError("r-nacos 拒绝管理员凭据，请检查已有数据卷的管理员设置") from None
            if attempt == 29:
                raise
        except (URLError, OSError):
            if attempt == 29:
                raise
        time.sleep(1)

    def request(path, data=None):
        return http.open(Request(base + path, data=data, headers={"accessToken": token}), timeout=4)

    namespaces = "/console/namespaces"
    with request(namespaces) as result:
        rows = json.load(result)["data"]
    if not any(row.get("namespace") == "dev" for row in rows):
        payload = urlencode({"customNamespaceId": "dev", "namespaceName": "dev",
                             "namespaceDesc": "PSI local development"}).encode()
        with request(namespaces, payload) as result:
            if result.read().strip() != b"true":
                raise ValueError("r-nacos dev 命名空间创建失败")
    configs = "/cs/configs"
    selector = {"dataId": "api.runtime.toml", "group": "PSI_ACCOUNT", "tenant": "dev"}
    try:
        with request(configs + "?" + urlencode(selector)):
            return
    except HTTPError as error:
        if error.code != 404:
            raise
    content = (HERE.parent / "account-server" / "config" / "default.toml").read_text()
    with request(configs, urlencode({**selector, "type": "text", "content": content}).encode()) as result:
        if result.read().strip() != b"true":
            raise ValueError("r-nacos 账号参数初始化失败")


def operations(arguments):
    if not arguments or not ENV.is_file():
        raise ValueError("先运行部署，再通过 --ops 指定账号运维命令")
    values = dict(line.split("=", 1) for line in ENV.read_text().splitlines())
    role, secret = ("psi_account_cleanup", "PSI_CLEANUP_PASSWORD") if arguments[0] in {
        "maintain", "maintain-loop"
    } else ("psi_account_migrator", "PSI_MIGRATION_PASSWORD")
    connection = f"postgres://{role}:{values[secret]}@postgres:5432/psi_account"
    run(compose_base(False) + ["run", "--rm", "--no-deps", "-e", "ACCOUNT_MAINTENANCE_DATABASE_URL",
                              "account", *arguments],
        env={**os.environ, "ACCOUNT_MAINTENANCE_DATABASE_URL": connection})


def compose_base(infra_only):
    command = ["docker", "compose", "--env-file", str(ENV), "-f", "compose.yaml"]
    if not infra_only:
        command += ["-f", "account.compose.yaml", "--profile", "account"]
    return command


def check_gateway(values):
    host = values["PSI_ACCOUNT_HOST"]
    port = int(values["PSI_HTTPS_PORT"])
    authority = values["PSI_ACCOUNT_ISSUER"][len("https://"):]
    request = f"GET /readyz HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    context = ssl.create_default_context(cafile=str(LOCAL / "gateway-ca.crt"))
    for attempt in range(10):
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=3) as tcp:
                with context.wrap_socket(tcp, server_hostname=host) as tls:
                    tls.sendall(request.encode("ascii"))
                    with tls.makefile("rb") as response:
                        status = response.readline().split()
            if len(status) > 1 and status[1] == b"204":
                return
        except OSError:
            if attempt == 9:
                raise
        time.sleep(1)
    raise ValueError("账号 HTTPS 网关未通过就绪检查")


def prepare_audit(compose):
    run(compose + ["exec", "-T", "postgres", "psql", "-X", "-v", "ON_ERROR_STOP=1",
                   "-U", "psi_postgres", "-d", "psi_account", "-c", "select prepare_audit_partitions()"])


def deploy(args):
    LOCAL.mkdir(mode=0o700, exist_ok=True)
    with (LOCAL / "setup.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        values = settings(args)
        if args.workload:
            print(workload_certificate(args.workload))
            return
        compose = compose_base(args.infra_only or args.migrate_only)
        run(compose + ["up", "-d", "--wait", "postgres", "nacos"])
        with (HERE / "postgres" / "provision.sql").open("rb") as sql:
            run(compose + ["exec", "-T", "postgres", "psql", "-X", "-v", "ON_ERROR_STOP=1",
                           "-U", "psi_postgres", "-d", "postgres"], stdin=sql)
        provision_nacos(
            os.environ.get("PSI_NACOS_PORT", values.get("PSI_NACOS_PORT", "18848")),
            os.environ.get("PSI_NACOS_ADMIN_USERNAME", values.get("PSI_NACOS_ADMIN_USERNAME", "admin")),
            os.environ.get("PSI_NACOS_ADMIN_PASSWORD", values["PSI_NACOS_ADMIN_PASSWORD"]),
        )
        if args.migrate_only:
            run(compose + ["--profile", "account", "run", "--rm", "flyway"])
            prepare_audit(compose)
        elif not args.infra_only:
            signing_key()
            workload_certificate(None)
            (LOCAL / "runtime").mkdir(mode=0o700, exist_ok=True)
            build = "--no-build" if args.no_build else "--build"
            run(compose + ["up", build, "-d", "--wait", "--wait-timeout", "120"])
            run(compose + ["exec", "-T", "gateway", "caddy", "reload",
                           "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"], capture_output=True)
            prepare_audit(compose)
            certificate = compose + ["exec", "-T", "gateway", "cat",
                                     "/data/caddy/pki/authorities/local/root.crt"]
            for attempt in range(10):
                try:
                    ca = run(certificate, capture_output=True)
                    break
                except subprocess.CalledProcessError:
                    if attempt == 9:
                        raise
                    time.sleep(1)
            write_private(LOCAL / "gateway-ca.crt", ca.stdout)
            check_gateway(values)
            print(f"账号签发方 {values['PSI_ACCOUNT_ISSUER']}")
        run(compose + ["ps", "-a"])


def sync_to_remote(args):
    if not re.fullmatch(r"[A-Za-z_][\w.-]*@[A-Za-z0-9][A-Za-z0-9.-]*", args.ssh, re.ASCII):
        raise ValueError("--ssh 使用 user@host 格式")
    data = io.BytesIO()

    def source_only(entry):
        excluded = {".local", "target", "__pycache__", "docs"}
        parts = Path(entry.name).parts
        if excluded.intersection(parts) or Path(entry.name).name in {".env", ".DS_Store"}:
            return None
        return entry

    with tarfile.open(fileobj=data, mode="w:gz") as archive:
        for name in (HERE.name, "account-server"):
            archive.add(HERE.parent / name, arcname=name, filter=source_only)
    target_host = args.ssh.split("@", 1)[1].lower()
    options = ["--account-host", args.account_host] if args.account_host else []
    if args.https_port:
        options += ["--https-port", str(args.https_port)]
    if args.infra_only:
        options.append("--infra-only")
    if args.migrate_only:
        options.append("--migrate-only")
    if args.no_build:
        options.append("--no-build")
    with tempfile.TemporaryDirectory(prefix="psi-ssh-") as temporary:
        ssh = ["ssh", "-T", "-o", "StrictHostKeyChecking=accept-new", "-o", "ConnectTimeout=10",
               "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=12",
               "-o", "ControlMaster=auto", "-o", "ControlPersist=60",
               "-o", f"ControlPath={Path(temporary) / 'control'}", args.ssh]
        # Tar overlays files. Prune obsolete Flyway versions only after successful extraction.
        migrations = HERE.parent / "account-server" / "migrations"
        versions = sorted(migrations.glob("V*__*.sql"))
        if not versions:
            raise ValueError("缺少账号库迁移")
        prune = ["find", "account-server/migrations", "-maxdepth", "1", "-type", "f", "-name", "V*__*.sql"]
        for version in versions:
            prune.extend(["!", "-name", version.name])
        prune.append("-delete")
        command = ('umask 077 && mkdir -p "$HOME/psi-system-local" && cd "$HOME/psi-system-local"'
                   f" && tar -xpzf - && {shlex.join(prune)} && {shlex.join(['env', 'PSI_ACCOUNT_DEFAULT_HOST=' + target_host, 'python3', HERE.name + '/setup.py', *options])}")
        run(ssh + [command], input=data.getvalue())
        if not args.infra_only and not args.migrate_only:
            LOCAL.mkdir(mode=0o700, exist_ok=True)
            path = f'cat "$HOME/psi-system-local"/{shlex.quote(HERE.name + "/.local/gateway-ca.crt")}'
            ca = run(ssh + [path], capture_output=True)
            write_private(LOCAL / "gateway-ca.crt", ca.stdout)
            print(f"本地开发 CA 已保存到 {LOCAL / 'gateway-ca.crt'}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ssh", metavar="USER@HOST", help="同步并部署到可通过 OpenSSH 访问的主机")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--infra-only", action="store_true", help="仅配置共享服务和逻辑数据库")
    mode.add_argument("--migrate-only", action="store_true", help="初始化共享服务并运行 Flyway")
    parser.add_argument("--account-host", help="账号签发地址的域名或 IPv4 地址")
    parser.add_argument("--no-build", action="store_true", help="沿用宿主机上已构建的账号镜像")
    parser.add_argument("--https-port", type=int, choices=range(1, 65536), metavar="PORT")
    mode.add_argument("--ops", nargs=argparse.REMAINDER, help="在 Docker 宿主机上执行账号运维命令")
    mode.add_argument("--workload", choices=("psi-server", "finance-server", "payment-server",
                      "agent-api", "agent-worker", "agent-gateway", "account-server"),
                      help="在 Docker 宿主机签发一个本地联调用的工作负载证书")
    args = parser.parse_args()
    try:
        if args.ssh and (args.ops is not None or args.workload):
            raise ValueError("--ops 和 --workload 应在 Docker 宿主机上执行")
        if args.ops is not None:
            operations(args.ops)
        elif args.ssh:
            sync_to_remote(args)
        else:
            deploy(args)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f"部署失败。{error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
