"""Regenerate expected.json with the frozen app. Store only public keys and signed test tokens."""
from contextlib import nullcontext
from datetime import datetime, timezone
from itertools import product
import asyncio
import base64
import json
from pathlib import Path
from unittest.mock import MagicMock, patch

import httpx
import jwt
from cryptography.hazmat.primitives.asymmetric import ec, rsa

from starlette.requests import Request

from hr_leave_mcp import oauth
from hr_leave_mcp.oauth_routes import _extract_basic_auth
from hr_leave_mcp.auth import issue_access_token
from hr_leave_mcp.config import Settings


def result(fn, *args, **kwargs):
    try:
        return fn(*args, **kwargs)
    except oauth.OAuthError as exc:
        return [exc.status_code, exc.error, exc.description]


s = Settings(_env_file=None, token_secret="test-key-" * 5, token_issuer="https://issuer.test//",
             google_client_id="google-id", google_client_secret="secret", google_workspace_domain="work.test",
             google_jwks_uri="https://keys.test/google", google_token_endpoint="https://token.test",
             access_token_ttl_seconds=927, app_base_url="")
db = MagicMock()
service = oauth.OAuthService(db, None, s)
out = {"metadata_errors": [], "gate": [], "tokens": [], "google": [], "assertions": [], "addresses": []}
for enabled, cid, secure in product([False, True], ["", "id"], [False, True]):
    cfg = s.model_copy(update=dict(dev_login_enabled=enabled, google_client_id=cid, session_cookie_secure=secure))
    out["gate"].append([enabled, cid, secure, oauth.OAuthService(None, None, cfg).is_dev_login_active()])

for base, client in [("", None), ("https://hr.test/portal//", "client/東京")]:
    cfg = s.model_copy(update=dict(app_base_url=base))
    token = issue_access_token("emp-é", cfg, client_id=client, scope="read write",
                               now=datetime.fromtimestamp(1700000000.7, timezone.utc))
    claims = jwt.decode(token, cfg.token_secret, algorithms=["HS256"], audience=cfg.mcp_resource_url,
                        options={"verify_exp": False})
    out["tokens"].append([base, client, claims])

for ip in ["127.0.0.1", "100.100.100.200", "::ffff:100.64.1.2", "192.0.0.9", "192.0.0.11",
           "198.19.0.1", "8.8.8.8", "2001:1::1", "2001:db8::1", "2002::1", "3fff::",
           "2001:20::1", "fd00::1", "fe80::1", "fec0::1", "2606:4700:4700::1111"]:
    with patch("socket.getaddrinfo", return_value=[(None, None, None, None, (ip, 443))]):
        out["addresses"].append([ip, result(oauth._assert_public_hostname, ip) is None])

keys = {"RS256": rsa.generate_private_key(public_exponent=65537, key_size=2048),
        "ES256": ec.generate_private_key(ec.SECP256R1())}
out["jwks"] = {"keys": [dict(jwt.PyJWK.from_dict(j)._jwk_data, kid=alg, use="sig")
                        for alg, key in keys.items()
                        for j in [json.loads(jwt.algorithms.get_default_algorithms()[alg].to_jwk(key.public_key()))]]}


def sign(alg, claims):
    return jwt.encode(claims, keys[alg], algorithm=alg, headers={"kid": alg})


host = "https://8.8.8.8"
cid = host + "/metadata.json"
doc = dict(client_id=cid, redirect_uris=["https://client.test/callback"], client_name="Test ⚡",
           jwks_uri=host + "/keys", token_endpoint_auth_method="private_key_jwt",
           token_endpoint_auth_signing_alg="RS256", grant_types=["other"], ignored=True)
conn = MagicMock()
db.connection.return_value = nullcontext(conn)
conn.execute.return_value.fetchone.side_effect = [None, {}]
with patch("httpx.Client.get", return_value=httpx.Response(200, json=doc)) as get:
    service.resolve_client(cid)
    args = list(conn.execute.call_args.args[1])
    out["cimd"] = [doc, get.call_args.args[0], get.call_args.kwargs["headers"]["Accept"], args]

for status, data in [(302, ""), (200, "x" * 65537), (200, "bad"), (200, "[]"), (200, "{}"),
                     (200, json.dumps({"client_id": cid})),
                     (200, json.dumps(doc | {"jwks_uri": "http://keys.test"})),
                     (200, json.dumps(doc | {"token_endpoint_auth_method": "client_secret_post"}))]:
    with patch("httpx.Client.get", return_value=httpx.Response(status, content=data)):
        conn.execute.return_value.fetchone.side_effect = [None]
        expected = result(service.resolve_client, cid)
        out["metadata_errors"].append([status, data[:1] if len(data) > 65536 else data, len(data), expected])

with patch.object(jwt.PyJWKClient, "fetch_data", return_value=out["jwks"]):
    for overrides in [{}, {"email_verified": False}, {"email_verified": 1}, {"hd": "wrong"},
                      {"iss": "wrong"}, {"nonce": "wrong"}, {"aud": "wrong"}, {"iat": 4102444800}, {"exp": 1}, {"tamper": True}]:
        claims = dict(sub="sub", iss="accounts.google.com", aud=s.google_client_id, exp=4102444800,
                      email="  USER@WORK.TEST ", nonce="nonce", email_verified=True, hd="work.test")
        tamper = overrides.pop("tamper", False)
        token = sign("RS256", claims | overrides)
        if tamper:
            message, signature = token.rsplit(".", 1)
            token = message + "." + ("A" if signature[0] != "A" else "B") + signature[1:]
        with patch("httpx.Client.post", return_value=httpx.Response(200, json={"id_token": token})):
            out["google"].append([token, result(service._google_oidc.verify_callback_code, code="abc",
                                                expected_nonce="nonce", callback_uri="https://hr.test")])
    for alg in keys:
        for aud in [s.public_issuer, [None, s.public_issuer + "/token///"], "wrong", "tamper"]:
            assertion = sign(alg, dict(sub=cid, iss=cid, aud=aud, exp=4102444800))
            if aud == "tamper":
                message, signature = assertion.rsplit(".", 1)
                assertion = message + "." + ("A" if signature[0] != "A" else "B") + signature[1:]
            client = dict(client_id=cid, metadata={"jwks_uri": doc["jwks_uri"]})
            out["assertions"].append([assertion, result(service._verify_private_key_jwt, client, assertion)])

Path(__file__).with_name("expected.json").write_text(json.dumps(out, ensure_ascii=False, indent=2) + "\n")

cases = []
for plain in [b"a:", b"a:b", b"a:bc", b"bad", b"%40id+:%C3%A9%2B:", b"\xff:"]:
    raw = base64.b64encode(plain).decode()
    tests = [raw, raw.rstrip("="), raw + "abc", raw + "===", raw.replace("=", "! = ")]
    tests += [raw[:i] + padding + raw[i:] for i in range(len(raw)) for padding in ("=", "==", " !: ")]
    for token in tests:
        cases.append(f"Basic {token}")
cases += ["Basic YTr=", "Basic YTo===X", "bAsIc  Og==", "Basic O/==", "Basic Og=", "Basic Og==é", "Bearer abc",
          "Basic \xa0Y2lkOnNlYw==", "Basic Og==\x85", "Basic é Og=="]
def basic(header):
    req = Request({"type": "http", "headers": [(b"authorization", header.encode("latin1"))]})
    pair = _extract_basic_auth(req)
    return None if pair[0] is None else pair
Path(__file__).with_name("basic.json").write_text(json.dumps([[v, basic(v)] for v in dict.fromkeys(cases)]) + "\n")


async def multipart(body, charset):
    content_type = f"multipart/form-data; boundary=z; charset={charset}"

    async def receive():
        return {"type": "http.request", "body": body}

    req = Request({"type": "http", "headers": [(b"content-type", content_type.encode())]}, receive)
    async with req.form() as form:
        return [content_type, list(body), [(k, str(v)) for k, v in form.multi_items()]]


field = b'--z\r\nContent-Disposition: form-data; name="grant_type"\r\n\r\ncaf\xc3\xa9\r\n'
upload = b'--z\r\nContent-Disposition: form-data; name="employee_id"; filename="test.txt"\r\nContent-Type: text/plain\r\n\r\nemp-hr\r\n'
forms = [asyncio.run(multipart(body, charset)) for body in [field + upload + b'--z--\r\n', field + upload[:-3]]
         for charset in ["UTF-8", "iso-8859-1"]]
Path(__file__).with_name("multipart.json").write_text(json.dumps(forms) + "\n")
