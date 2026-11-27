# /// script
# requires-python = ">=3.10"
# dependencies = ["cryptography>=43", "grpcio-tools>=1.70"]
# ///
"""Account HTTP + mTLS gRPC integration. All credentials must belong to a test deployment."""

import base64
import hashlib
import json
import os
import sys
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import grpc
import oidc_smoke as oidc
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils
from grpc_tools import protoc


def b64(value):
    return base64.urlsafe_b64encode(value).rstrip(b"=").decode()


def hash_text(value):
    return b64(hashlib.sha256(value.encode()).digest())


def encode(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"))


def public(key):
    nums = key.public_key().public_numbers()
    return {
        "kty": "EC",
        "crv": "P-256",
        "x": b64(nums.x.to_bytes(32, "big")),
        "y": b64(nums.y.to_bytes(32, "big")),
    }


def sign(key, header, payload):
    body = b64(encode(header).encode()) + "." + b64(encode(payload).encode())
    r, s = utils.decode_dss_signature(key.sign(body.encode(), ec.ECDSA(hashes.SHA256())))
    return body + "." + b64(r.to_bytes(32, "big") + s.to_bytes(32, "big"))


def proof(key, nonce=None, **changes):
    claims = {
        "htu": oidc.ISSUER + "/oauth/token",
        "htm": "POST",
        "iat": int(time.time()),
        "jti": str(uuid.uuid4()),
    }
    if nonce:
        claims["nonce"] = nonce
    return sign(key, {"typ": "dpop+jwt", "alg": "ES256", "jwk": public(key)}, {**claims, **changes})


def token(form, signed, status=200):
    headers = {"DPoP": signed} if signed else {}
    return oidc.call(
        oidc.opener(), "/oauth/token", status, "POST", form, form=True, extra_headers=headers
    )


def denied(fn):
    try:
        fn()
    except grpc.RpcError as error:
        assert error.code() in (
            grpc.StatusCode.UNAUTHENTICATED,
            grpc.StatusCode.PERMISSION_DENIED,
        ), error.code()
    else:
        raise AssertionError("expected gRPC rejection")


class CallbackPage(HTMLParser):
    refresh = None
    link = None

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == "meta" and attrs.get("http-equiv") == "refresh":
            self.refresh = attrs["content"]
        if tag == "a":
            self.link = attrs["href"]


def smoke(messages, services):
    client = os.environ.get("PSI_SMOKE_DPOP_CLIENT", "smoke-agent")
    _, _, discovery = oidc.call(oidc.opener(), "/.well-known/openid-configuration")
    assert discovery["dpop_signing_alg_values_supported"] == ["ES256"]
    browser, org = oidc.opener(), str(uuid.uuid4())
    key, wrong = (ec.generate_private_key(ec.SECP256R1()) for _ in range(2))
    jkt = hash_text(encode(public(key)))
    scopes = "openid offline_access account.self.read"
    _, headers, _ = oidc.auth(browser, client, scopes, org_id=org)
    assert oidc.location(headers, "error") == "invalid_request"
    auth_request, headers, login = oidc.auth(browser, client, scopes, org_id=org, dpop_jkt=jkt)
    assert headers["Referrer-Policy"] == "strict-origin"
    _, headers, consent = oidc.login(browser, login, oidc.ADMIN, oidc.ADMIN_PASSWORD)
    assert headers["Referrer-Policy"] == "strict-origin"
    _, headers, body = oidc.call(
        browser,
        "/session/authorize",
        200,
        "POST",
        {**oidc.Form(consent).values, "decision": "allow"},
        form=True,
        extra_headers={"Sec-Fetch-Mode": "navigate"},
    )
    assert headers["Referrer-Policy"] == "no-referrer"
    page = CallbackPage()
    page.feed(body)
    assert page.link and page.refresh == "0;url=" + page.link
    callback = urlsplit(page.link)
    assert callback._replace(query="").geturl() == oidc.REDIRECT
    params = parse_qs(callback.query)
    assert params["state"] == [auth_request["state"]] and params["iss"] == [oidc.ISSUER]
    form = {
        "grant_type": "authorization_code",
        "client_id": client,
        "code": params["code"][0],
        "redirect_uri": oidc.REDIRECT,
        "code_verifier": oidc.VERIFIER,
    }
    assert token(form, None, 400)[2]["error"] == "invalid_dpop_proof"
    assert token(form, proof(wrong), 400)[2]["error"] == "invalid_grant"
    _, headers, challenge = token(form, proof(key), 400)
    assert challenge["error"] == "use_dpop_nonce"
    nonce = headers["DPoP-Nonce"]
    for mismatch in [
        {"htm": "GET"},
        {"htu": oidc.ISSUER + "/jwks"},
        {"iat": int(time.time()) - 120},
    ]:
        assert token(form, proof(key, nonce, **mismatch), 400)[2]["error"] == "invalid_dpop_proof"
    claims = {
        "htu": oidc.ISSUER + "/oauth/token",
        "htm": "POST",
        "iat": int(time.time()),
        "jti": str(uuid.uuid4()),
        "nonce": nonce,
    }
    header = {"typ": "dpop+jwt", "alg": "ES256", "jwk": public(key)}
    for invalid_header in [
        {**header, "typ": "JWT"},
        {**header, "alg": "HS256"},
        {**header, "jwk": {**public(key), "d": "synthetic"}},
    ]:
        assert (
            token(form, sign(key, invalid_header, claims), 400)[2]["error"] == "invalid_dpop_proof"
        )
    assert token(form, sign(wrong, header, claims), 400)[2]["error"] == "invalid_dpop_proof"
    shared = sign(
        key, {**header, "jwk": {**public(key), "ext": True, "key_ops": ["verify"]}}, claims
    )
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(lambda _: token(form, shared, (200, 400)), range(2)))
    success, replay = sorted(results, key=lambda result: result[0])
    assert success[0] == 200 and replay[2]["error"] == "invalid_dpop_proof"
    issued = success[2]
    assert (
        issued["token_type"] == "DPoP" and oidc.claim(issued["access_token"])["cnf"]["jkt"] == jkt
    )
    refresh = {
        "grant_type": "refresh_token",
        "client_id": client,
        "refresh_token": issued["refresh_token"],
    }
    assert token(refresh, proof(wrong), 400)[2]["error"] == "invalid_grant"
    renewed = token(refresh, proof(key, nonce))[2]
    access = renewed["access_token"]
    claims = oidc.claim(access)
    assert renewed["token_type"] == "DPoP" and claims["cnf"]["jkt"] == jkt
    print("HTTP authorization, nonce challenge, proof replay, issuance and bound refresh passed")

    ca = Path(os.environ["PSI_SMOKE_CA"]).read_bytes()
    workloads = Path(os.environ["PSI_SMOKE_WORKLOADS"])

    def stub(actor):
        creds = grpc.ssl_channel_credentials(
            ca,
            (workloads / (actor + ".key")).read_bytes(),
            (workloads / (actor + ".crt")).read_bytes(),
        )
        return services.TokenServiceStub(grpc.secure_channel(os.environ["PSI_SMOKE_GRPC"], creds))

    worker, gateway, api, domain = map(
        stub, ["agent-worker", "agent-gateway", "agent-api", "account-server"]
    )
    status = api.Introspect(messages.IntrospectRequest(token=access), timeout=5)
    assert status.active and status.cnf_jkt == jkt and status.token_type == "DPoP"
    exchange = messages.ExchangeRequest(
        client_id="agent-worker",
        subject_token=access,
        audience="agent-mcp",
        scopes=["account.self.read"],
    )
    denied(lambda: worker.Exchange(exchange, timeout=5))
    signing_key = serialization.load_pem_private_key(
        Path(os.environ["PSI_SMOKE_ADMISSION_KEY"]).read_bytes(), None
    )
    operation = messages.AdmissionOperation(
        purpose="run", run_id=str(uuid.uuid4()), request_hash=hash_text("synthetic request")
    )
    expiry = min(int(time.time()) + 50, claims["exp"])
    receipt = {
        "iss": "agent-api",
        "aud": "account-exchange",
        "actor": "agent-worker",
        "purpose": operation.purpose,
        "run_id": operation.run_id,
        "request_hash": operation.request_hash,
        "sub": claims["sub"],
        "sid": claims["sid"],
        "grant_id": claims["grant_id"],
        "org_id": org,
        "scopes": list(exchange.scopes),
        "ath": hash_text(access),
        "jkt": jkt,
        "iat": int(time.time()),
        "exp": expiry,
    }
    header = {
        "typ": "psi-agent-admission+jwt",
        "alg": "ES256",
        "kid": os.environ.get("PSI_SMOKE_ADMISSION_KID", "smoke"),
    }

    def verified(receipt_claims, context=operation, signer=signing_key, upstream=exchange):
        return messages.ExchangeVerifiedRequest(
            exchange=upstream, admission=sign(signer, header, receipt_claims), operation=context
        )

    for changes in [
        {"purpose": "evidence_read"},
        {"run_id": str(uuid.uuid4())},
        {"org_id": str(uuid.uuid4())},
        {"ath": hash_text("different")},
        {"scopes": []},
        {"exp": int(time.time()) - 1},
    ]:
        denied(
            lambda changes=changes: worker.ExchangeVerified(
                verified({**receipt, **changes}), timeout=5
            )
        )
    denied(lambda: worker.ExchangeVerified(verified(receipt, signer=wrong), timeout=5))
    denied(lambda: gateway.ExchangeVerified(verified(receipt), timeout=5))
    first = worker.ExchangeVerified(verified(receipt), timeout=5)
    assert first.token_type == "Bearer" and 0 < first.expires_in <= 50
    second = gateway.Exchange(
        messages.ExchangeRequest(
            client_id="agent-gateway",
            subject_token=first.access_token,
            audience="account-mcp",
            scopes=["account.self.read"],
        ),
        timeout=5,
    )
    downstream = messages.IntrospectRequest(token=second.access_token)
    current = domain.Introspect(downstream, timeout=5)
    assert current.active and current.expires_at_unix <= expiry and current.org_id == org
    read = messages.AdmissionOperation(
        purpose="evidence_read",
        run_id=operation.run_id,
        read_id=str(uuid.uuid4()),
        evidence_id=str(uuid.uuid4()),
        request_hash=hash_text("read"),
    )
    read_receipt = {
        **receipt,
        "purpose": read.purpose,
        "read_id": read.read_id,
        "evidence_id": read.evidence_id,
        "request_hash": read.request_hash,
    }
    assert worker.ExchangeVerified(verified(read_receipt, read), timeout=5).expires_in > 0
    denied(lambda: worker.ExchangeVerified(verified(read_receipt, operation), timeout=5))
    assert token(refresh, proof(key, nonce), 400)[2]["error"] == "invalid_grant"
    assert not domain.Introspect(downstream, timeout=5).active
    denied(lambda: worker.ExchangeVerified(verified(receipt), timeout=5))
    print(
        "mTLS introspection, verified run/read admissions, both delegation hops and revocation passed"
    )


if __name__ == "__main__":
    proto = Path(__file__).resolve().parents[1] / "proto"
    with tempfile.TemporaryDirectory() as directory:
        assert (
            protoc.main(
                [
                    "protoc",
                    f"-I{proto}",
                    f"--python_out={directory}",
                    f"--grpc_python_out={directory}",
                    str(proto / "account.proto"),
                ]
            )
            == 0
        )
        sys.path.insert(0, directory)
        import account_pb2
        import account_pb2_grpc

        smoke(account_pb2, account_pb2_grpc)
