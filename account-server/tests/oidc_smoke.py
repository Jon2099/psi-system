#!/usr/bin/env python3
"""Exercise the account API using disposable accounts in an isolated database."""

import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
from html.parser import HTMLParser
import http.cookiejar
import json
import os
import secrets
import ssl
import sys
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import HTTPCookieProcessor, HTTPRedirectHandler, HTTPSHandler, Request, build_opener

ISSUER = os.environ["PSI_SMOKE_ISSUER"]
ADMIN = os.environ["PSI_SMOKE_ADMIN"]
ADMIN_PASSWORD = os.environ["PSI_SMOKE_PASSWORD"]
CA = os.environ.get("PSI_SMOKE_CA")
PROXY_TOKEN = os.environ["PSI_SMOKE_PROXY_TOKEN"]
CLIENT_IP = os.environ.get("PSI_SMOKE_CLIENT_IP", "203.0.113.10")
REDIRECT = "https://psi-smoke.example/callback"
LOGOUT = "https://psi-smoke.example/logged-out"
VERIFIER = secrets.token_urlsafe(48)
CHALLENGE = base64.urlsafe_b64encode(hashlib.sha256(VERIFIER.encode()).digest()).decode().rstrip("=")


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class Form(HTMLParser):
    def __init__(self, html):
        super().__init__()
        self.values = {}
        self.feed(html)

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == "input" and attrs.get("type") == "hidden":
            self.values[attrs["name"]] = attrs["value"]


def opener(cookies=None):
    return build_opener(HTTPSHandler(context=ssl.create_default_context(cafile=CA)), NoRedirect(),
                        HTTPCookieProcessor(cookies or http.cookiejar.CookieJar()))


def call(client, path, expected=200, method="GET", payload=None, form=False, token=None, key=None, extra_headers=None):
    headers = dict(extra_headers or {})
    data = None
    if payload is not None:
        headers["Content-Type"] = "application/x-www-form-urlencoded" if form else "application/json"
        data = (urlencode(payload) if form else json.dumps(payload)).encode()
    if path.startswith("/session/"):
        headers["Origin"] = ISSUER
    headers["X-PSI-Proxy-Token"] = PROXY_TOKEN
    headers["X-PSI-Client-IP"] = CLIENT_IP
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if key:
        headers["Idempotency-Key"] = key
    request = Request(ISSUER + path, method=method, data=data, headers=headers)
    try:
        result = client.open(request, timeout=10)
    except HTTPError as response:
        result = response
    with result:
        text = result.read().decode()
        if result.status not in (expected if isinstance(expected, tuple) else (expected,)):
            # Print only error identifiers, never tickets or credentials returned by successes.
            detail = json.loads(text) if result.headers.get_content_type() == "application/json" else {}
            sys.exit(f"{method} {path.split('?')[0]} returned {result.status}. {detail.get('code') or detail.get('error')}")
        data = json.loads(text) if result.headers.get_content_type() == "application/json" and text else text
        return result.status, result.headers, data


def auth(client, app, scope="openid", prompt=None, resource=None, org_id=None, extra_status=(), dpop_jkt=None):
    query = dict(client_id=app, redirect_uri=REDIRECT, response_type="code", scope=scope,
                 state=secrets.token_urlsafe(16), nonce=secrets.token_urlsafe(16),
                 code_challenge=CHALLENGE, code_challenge_method="S256")
    if dpop_jkt is not None:
        query["dpop_jkt"] = dpop_jkt
    if prompt:
        query["prompt"] = prompt
    if resource:
        query["resource"] = f"{ISSUER}/resources/{resource}"
    if org_id:
        query["org_id"] = org_id
    _, headers, body = call(client, "/oauth/authorize?" + urlencode(query), (200, 302, *extra_status))
    return query, headers, body


def location(headers, key):
    return parse_qs(urlsplit(headers["Location"]).query)[key][0]


def login(client, html, user, password):
    response = call(client, "/session/login", (200, 303), "POST",
                    {**Form(html).values, "login_name": user, "password": password}, form=True)
    cookie = response[1].get_all("Set-Cookie")
    assert any("__Host-psi_sso=" in value and "Secure" in value and "HttpOnly" in value for value in cookie)
    return response


def approve(client, html):
    return call(client, "/session/authorize", 303, "POST",
                {**Form(html).values, "decision": "allow"}, form=True)


def exchange(client, name, code, expected=200, verifier=VERIFIER):
    return call(client, "/oauth/token", expected, "POST",
                {"grant_type": "authorization_code", "client_id": name, "code": code,
                 "redirect_uri": REDIRECT, "code_verifier": verifier}, form=True)


def refresh(client, name, value, expected=200):
    return call(client, "/oauth/token", expected, "POST",
                {"grant_type": "refresh_token", "client_id": name, "refresh_token": value}, form=True)


def claim(jwt):
    encoded = jwt.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)))


def smoke():
    admin_browser = opener()
    _, _, discovery = call(admin_browser, "/.well-known/openid-configuration")
    assert discovery["issuer"] == ISSUER
    _, _, jwks = call(admin_browser, "/jwks")
    assert jwks["keys"] and all("d" not in key for key in jwks["keys"])
    admin_scope = "openid account.admin account.read client.write"
    params, _, html = auth(admin_browser, "smoke-admin", admin_scope)
    _, headers, _ = login(admin_browser, html, ADMIN, ADMIN_PASSWORD)
    assert location(headers, "state") == params["state"]
    _, _, body = exchange(admin_browser, "smoke-admin", location(headers, "code"))
    assert claim(body["id_token"])["nonce"] == params["nonce"]
    assert claim(body["id_token"])["aud"] == "smoke-admin"
    assert claim(body["access_token"])["aud"] == "psi-account-admin"
    admin_token = body["access_token"]

    def write(path, data, expected, key, method="POST"):
        return call(admin_browser, path, expected, method, data, token=admin_token, key=key)[2]

    for audience in ("psi-account-admin", "agent-api"):
        result = write("/admin/v1/clients", {"client_id": "smoke-managed", "name": "Managed", "kind": "public",
                       "redirect_uris": [REDIRECT], "audiences": [audience], "allow_refresh": False},
                       403, f"managed-{audience}")
        assert result["code"] == "CLIENT_MANAGED_BY_OPERATOR"
    for name, audience in (("smoke-stock", "psi-api"), ("smoke-finance", "finance-api")):
        write("/admin/v1/clients", {"client_id": name, "name": name, "kind": "public",
                                   "redirect_uris": [REDIRECT], "post_logout_redirect_uris": [LOGOUT],
                                   "audiences": [audience], "allow_refresh": True},
              201, f"client-{name}")

    name = "smoke-" + secrets.token_hex(4)
    base = "/admin/v1/accounts"
    created = write(base, {"login_name": name}, 201, "account")
    assert write(base, {"login_name": name}, 201, "account") == created
    assert write(base, {"login_name": name + "-other"}, 409, "account")["code"] == "IDEMPOTENCY_CONFLICT"
    assert write(base, {"login_name": name.upper()}, 409, "account-duplicate")["code"] == "LOGIN_NAME_CONFLICT"
    path = f"{base}/{created['sub']}"
    assert call(admin_browser, path, token=admin_token)[2]["activated_at"] is None

    ticket_body = write(f"{path}/activation-tickets", {"expected_version": created["version"]}, 201, "activate")
    replay = write(f"{path}/activation-tickets", {"expected_version": created["version"]}, 409, "activate")
    assert replay["code"] == "TICKET_ALREADY_ISSUED" and "ticket" not in replay
    password = secrets.token_urlsafe(24)
    completion = {"ticket": ticket_body["ticket"], "new_password": password}
    call(admin_browser, "/activation/complete", 204, "POST", completion)
    call(admin_browser, "/activation/complete", 400, "POST", completion)

    user = opener()
    _, headers, _ = auth(user, "smoke-stock", prompt="none")
    assert location(headers, "error") == "login_required"
    _, _, html = auth(user, "smoke-stock", "openid offline_access")
    _, _, consent = login(user, html, name, password)
    _, headers, _ = approve(user, consent)
    code = location(headers, "code")
    exchange(user, "smoke-stock", code, 400, verifier="incorrect" + VERIFIER)
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(lambda _: exchange(opener(), "smoke-stock", code, (200, 400)), range(2)))
    assert sorted(result[0] for result in results) == [200, 400]
    stock_token = next(result[2] for result in results if result[0] == 200)
    stock = claim(stock_token["access_token"])
    assert stock["aud"] == "psi-api" and 0 < stock_token["expires_in"] <= 300
    first = stock_token["refresh_token"]
    _, _, renewed = refresh(user, "smoke-stock", first)
    refresh(user, "smoke-stock", first, 400)
    refresh(user, "smoke-stock", renewed["refresh_token"], 400)

    _, headers, _ = auth(user, "smoke-finance", prompt="none")
    _, _, finance_token = exchange(user, "smoke-finance", location(headers, "code"))
    finance = claim(finance_token["access_token"])
    assert finance["aud"] == "finance-api" and finance["sid"] == stock["sid"]
    assert call(user, "/admin/v1/accounts", 401, token=finance_token["access_token"])[0] == 401

    _, _, consent = auth(user, "smoke-finance", "openid offline_access")
    _, headers, _ = approve(user, consent)
    _, _, finance_token = exchange(user, "smoke-finance", location(headers, "code"))
    path_logout = "/oauth/logout?" + urlencode({"client_id": "smoke-finance",
                                                "post_logout_redirect_uri": LOGOUT, "state": "logout"})
    _, _, html = call(user, path_logout)
    form = Form(html).values
    _, headers, _ = call(user, "/session/logout", 303, "POST", form, form=True)
    assert location(headers, "state") == "logout"
    call(user, "/session/logout", 303, "POST", form, form=True)
    refresh(user, "smoke-finance", finance_token["refresh_token"], 400)

    _, _, row = call(admin_browser, path, token=admin_token)
    changes = {"status": "disabled", "expected_version": row["version"], "reason": "smoke verification"}
    disabled = write(path + "/status", changes, 200, "disable", "PUT")
    assert disabled["status"] == "disabled"
    assert write(path + "/status", changes, 200, "disable", "PUT") == disabled
    assert write(path + "/status", changes, 409, "stale-version", "PUT")["code"] == "VERSION_CONFLICT"
    print("OIDC smoke passed: activation, idempotency, PKCE, concurrent redemption, refresh replay, cross-app SSO, logout, disable.")


if __name__ == "__main__":
    smoke()
