#!/usr/bin/env python3
"""Configure the local Agent overlay after the existing account deployment."""

import argparse
import base64
import fcntl
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import secrets
import subprocess
import tempfile

from setup import ENV, HERE, LOCAL, compose_base, operations, run, workload_certificate, write_private

KID = "local-agent-v1"
CLIENT = "psi-web"
TLS_FILES = ("AGENT_MTLS_CA", "AGENT_MTLS_CERT", "AGENT_MTLS_KEY",
             "AGENT_MTLS_SERVER_CERT", "AGENT_MTLS_SERVER_KEY")
STARTUP_FILES = {
    "api": TLS_FILES + ("AGENT_ADMISSION_KEY", "AGENT_REDIS_CA_FILE"),
    "worker": TLS_FILES + ("AGENT_REDIS_CA_FILE", "AGENT_MODELS_FILE", "AGENT_MODEL_CA_FILE",
                            "AGENT_MODEL_PROMPT_FILE"),
    "gateway": TLS_FILES,
}


def encode(raw):
    return base64.urlsafe_b64encode(raw).decode().rstrip("=")


def openssl(*arguments):
    return run(["openssl", *arguments], capture_output=True).stdout


def server_key(folder, name):
    cert, key = folder / "server.crt", folder / "server.key"
    if cert.exists() and key.exists() and subprocess.run(
        ["openssl", "x509", "-checkend", "1209600", "-in", str(cert), "-noout"],
        capture_output=True,
    ).returncode == 0:
        return
    with tempfile.TemporaryDirectory(dir=folder) as raw:
        tmp = Path(raw)
        ext = tmp / "server.conf"
        ext.write_text("basicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n"
                       f"subjectAltName=DNS:{name},DNS:localhost,IP:127.0.0.1\n")
        openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={name}",
                "-keyout", str(tmp / "key"), "-out", str(tmp / "csr"))
        openssl("x509", "-req", "-sha256", "-days", "365", "-in", str(tmp / "csr"),
                "-CA", str(LOCAL / "keys/workload-ca.crt"), "-CAkey", str(LOCAL / "workloads/ca.key"),
                "-set_serial", "0x" + secrets.token_hex(16), "-extfile", str(ext), "-out", str(tmp / "cert"))
        write_private(cert, (tmp / "cert").read_bytes())
        write_private(key, (tmp / "key").read_bytes())


def configure_keys(values):
    directory = LOCAL / "agent"
    directory.mkdir(mode=0o700, exist_ok=True)
    for role in ["api", "worker", "gateway"]:
        folder = directory / role
        folder.mkdir(mode=0o700, exist_ok=True)
        cert = workload_certificate(f"agent-{role}")
        write_private(folder / "client.crt", cert.read_bytes())
        write_private(folder / "client.key", cert.with_suffix(".key").read_bytes())
        write_private(folder / "workload-ca.crt", (LOCAL / "keys/workload-ca.crt").read_bytes())
        server_key(folder, f"agent-{role}")
    for role in ["api", "worker"]:
        policy = directory / role / "content.json"
        if not policy.exists():
            write_private(policy, (HERE / "gateway/agent-content.json").read_bytes())
    signer = directory / "api/admission.key"
    if not signer.exists():
        write_private(signer, openssl("genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-pkeyopt", "ec_param_enc:named_curve"))
    point = openssl("pkey", "-in", str(signer), "-pubout", "-outform", "DER")[-65:]
    if point[0] != 4 or len(point) != 65:
        raise ValueError("签名密钥必须是 P-256")
    keys = json.loads(values.get("PSI_ACCOUNT_AGENT_ADMISSION_KEYS_JSON", "{}"))
    keys[KID] = {"kty": "EC", "crv": "P-256", "x": encode(point[1:33]), "y": encode(point[33:])}
    values["PSI_ACCOUNT_AGENT_ADMISSION_KEYS_JSON"] = json.dumps(keys, separators=(",", ":"))


def mounted_file(service, name):
    if not name:
        return None
    container = PurePosixPath(name)
    for volume in service.get("volumes", []):
        if volume["type"] != "bind":
            continue
        try:
            relative = container.relative_to(volume["target"])
        except ValueError:
            continue
        root = Path(volume["source"]).resolve()
        path = (root / relative).resolve()
        try:
            path.relative_to(root)
        except ValueError:
            raise ValueError(f"Agent 配置文件超出绑定目录 {name}") from None
        return path
    return None


def startup_file_digests(services):
    digests = {}
    for role, variables in STARTUP_FILES.items():
        service = services[f"agent-{role}"]
        environment = service["environment"]
        names = [environment.get(variable) for variable in variables]
        if role == "worker":
            models = mounted_file(service, environment.get("AGENT_MODELS_FILE"))
            if models is not None:
                targets = json.loads(models.read_bytes())
                if not isinstance(targets, list) or any(not isinstance(target, dict) for target in targets):
                    raise ValueError("Agent 模型配置必须是对象数组")
                names.extend(target.get("key_file") for target in targets)
        digest = hashlib.sha256()
        for name in sorted({name for name in names if name}):
            path = mounted_file(service, name)
            if path is not None:
                content = path.read_bytes()
                if name == environment.get("AGENT_MODEL_PROMPT_FILE") and not content.decode("utf-8").strip():
                    raise ValueError("Agent 系统提示词不能为空")
                digest.update(name.encode() + b"\0")
                digest.update(hashlib.sha256(content).digest())
        digests[f"PSI_AGENT_{role.upper()}_STARTUP_FILES_DIGEST"] = digest.hexdigest()
    return digests


def configure_nacos_models(values, requested):
    if not requested and values.get("PSI_AGENT_MODELS_FROM_NACOS") != "true":
        return False
    for key in ("PSI_AGENT_NACOS_USERNAME", "PSI_AGENT_NACOS_PASSWORD"):
        if not values.get(key, "").strip():
            raise ValueError(f"请在 .local/compose.env 配置 {key}")
    values["PSI_AGENT_MODELS_FROM_NACOS"] = "true"
    values.pop("PSI_AGENT_MODELS_FILE", None)
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--psi-mcp", help="由 Docker 网络访问的进销存 MCP HTTPS 地址")
    parser.add_argument("--psi-web", help="由 Docker 网络访问的进销存 HTTP 上游")
    parser.add_argument("--finance-mcp", help="由 Docker 网络访问的财务 MCP HTTPS 地址")
    parser.add_argument("--finance-web", help="由 Docker 网络访问的财务 HTTP 上游")
    parser.add_argument("--payment-mcp", help="由 Docker 网络访问的支付 MCP HTTPS 地址")
    parser.add_argument("--models-from-nacos", action="store_true", help="从 Nacos 读取模型目录并保留此设置")
    args = parser.parse_args()
    if not ENV.exists():
        parser.error("先用 setup.py 初始化本地账号服务")

    with (LOCAL / "setup.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        values = dict(line.split("=", 1) for line in ENV.read_text().splitlines())
        try:
            use_nacos_models = configure_nacos_models(values, args.models_from_nacos)
        except ValueError as error:
            parser.error(str(error))
        values.setdefault("PSI_AGENT_VAULT_PASSWORD", secrets.token_hex(32))
        values.setdefault("PSI_ACCOUNT_DPOP_NONCE_KEY", secrets.token_hex(32))
        for key in ["EDGE_TOKEN", "DPOP_NONCE_KEY", "CURSOR_KEY", "VAULT_KEY", "REDIS_CONTEXT_KEY"]:
            values.setdefault("PSI_AGENT_" + key, secrets.token_urlsafe(32))
        for key in ["psi_mcp", "psi_web", "finance_mcp", "finance_web", "payment_mcp"]:
            option = getattr(args, key)
            if option:
                if any(char.isspace() for char in option):
                    parser.error(f"无效上游 {key}")
                values["PSI_AGENT_" + key.upper() + ("_URL" if key.endswith("_mcp") else "")] = option
        if not any(values.get(f"PSI_AGENT_{name}_MCP_URL") for name in ("PSI", "FINANCE")):
            parser.error("至少配置一个进销存或财务 MCP 来源以核验企业成员身份")
        if values.get("PSI_AGENT_FINANCE_MCP_URL") and not values.get("PSI_AGENT_FINANCE_WEB"):
            values["PSI_AGENT_FINANCE_WEB"] = "host.docker.internal:8082"
        values["PSI_AGENT_PSI_PATH"] = (
            "/api/v1" if values.get("PSI_AGENT_PSI_MCP_URL") or values.get("PSI_AGENT_PSI_WEB") else ""
        )
        values["PSI_AGENT_FINANCE_PATH"] = "/finance/api/v1" if values.get("PSI_AGENT_FINANCE_WEB") else ""
        scopes = ["offline_access", "account.self.read"]
        if values.get("PSI_AGENT_PSI_MCP_URL"):
            scopes += ["psi.inventory.read", "psi.order.read", "psi.lot.read", "psi.member.read"]
        if values.get("PSI_AGENT_FINANCE_MCP_URL"):
            scopes += ["finance.items.read", "finance.allocations.read", "finance.instructions.read",
                       "finance.differences.read", "finance.member.read"]
        if values.get("PSI_AGENT_PAYMENT_MCP_URL"):
            scopes += ["payment.operations.read", "payment.refunds.read", "payment.differences.read"]
        values["PSI_AGENT_WEB_SCOPES"] = " ".join(scopes)
        configure_keys(values)

        base = compose_base(False)
        compose = base + ["-f", "agent.compose.yaml"]
        if use_nacos_models:
            compose += ["-f", "agent-nacos.compose.yaml"]
        with tempfile.NamedTemporaryFile(dir=LOCAL) as staged:
            staged.write("".join(f"{key}={value}\n" for key, value in values.items()).encode())
            staged.flush()
            rendered = run(compose + ["--env-file", staged.name, "config", "--format", "json"],
                           capture_output=True)
        values.update(startup_file_digests(json.loads(rendered.stdout)["services"]))
        write_private(ENV, "".join(f"{key}={value}\n" for key, value in values.items()).encode())

        provision = base + ["exec", "-T", "-e", "PSI_AGENT_VAULT_PASSWORD", "postgres", "psql", "-X",
                            "-v", "ON_ERROR_STOP=1", "-U", "psi_postgres", "-d", "postgres"]
        with (HERE / "postgres/agent.sql").open("rb") as sql:
            run(provision, stdin=sql,
                env={**os.environ, "PSI_AGENT_VAULT_PASSWORD": values["PSI_AGENT_VAULT_PASSWORD"]})
        run(base + ["build", "account"])
        operations(["add-client-audience", CLIENT, "agent-api"])
        if values["PSI_AGENT_PSI_PATH"]:
            operations(["add-client-audience", CLIENT, "psi-api"])
        if values.get("PSI_AGENT_FINANCE_PATH"):
            operations(["add-client-audience", CLIENT, "finance-api"])
        operations(["configure-agent-dpop", CLIENT, "required"])
        for target in ["agent-mcp", "account-mcp", *[f"{name}-mcp" for name in ["psi", "finance", "payment"]
                       if values.get(f"PSI_AGENT_{name.upper()}_MCP_URL")]]:
            operations(["ensure-agent-edge", target, "enable"])

        run(compose + ["up", "--build", "-d", "--wait", "--wait-timeout", "180"])
        run(compose + ["exec", "-T", "gateway", "caddy", "reload",
                       "--config", "/etc/caddy/AgentCaddyfile", "--adapter", "caddyfile"], capture_output=True)
        print(values["PSI_ACCOUNT_ISSUER"] + "/agent")


if __name__ == "__main__":
    main()
