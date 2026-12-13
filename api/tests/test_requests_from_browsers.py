"""ブラウザで開いた外部のサイトのページから操作させない防御 (README「デプロイ」) と、要求が API に届くこと (Swagger UI を含む)。"""

from collections.abc import AsyncIterator

import pytest
from hypothesis import given, strategies as st

from tests.support import BASE_URL, StartApi, StartFreshApi, Switches

ALLOWED_NAME = "switch2.local"


def test_health_answers_without_touching_bluetooth(
    *, api: StartApi, switches: Switches
) -> None:
    with api() as client:
        connections = switches.bus_connections
        response = client.get("/api/health")
        assert switches.bus_connections == connections
    assert response.status_code == 200
    assert response.json() == {"status": "ok"}


def test_swagger_ui_and_the_openapi_schema_of_every_endpoint_are_served(
    api: StartApi,
) -> None:
    with api() as client:
        docs = client.get("/docs")
        schema = client.get("/openapi.json")
    assert docs.status_code == 200
    assert schema.status_code == 200
    assert schema.json()["paths"].keys() >= {
        "/api/health",
        "/api/status",
        "/api/pair",
        "/api/reconnect",
        "/api/disconnect",
        "/api/press",
        "/api/stick",
        "/api/macro",
        "/api/clear",
    }


@pytest.mark.parametrize(
    "host",
    [
        "127.0.0.1:8000",
        "[::1]:8000",
        "localhost:8000",
        "LOCALHOST",
        "switch2.local:8000",
        "Switch2.Local",
        # 末尾に dot の付いた名前 (FQDN) も同じ名前として扱う
        "switch2.local.:8000",
        "localhost.",
    ],
)
def test_request_with_ip_address_localhost_or_allowed_name_is_served(
    *, api: StartApi, host: str
) -> None:
    with api(allowed_hosts=frozenset({ALLOWED_NAME})) as client:
        response = client.get("/api/health", headers={"Host": host})
    assert response.status_code == 200


@pytest.mark.parametrize(
    "host",
    [
        # DNS rebinding では、ブラウザは攻撃者の名前を Host に入れる
        "attacker.example",
        "switch2.local.attacker.example",
        # 読めない Host
        "",
        "[::1",
        "localhost:abc",
        "localhost:65536",
    ],
)
def test_request_with_other_or_unreadable_host_is_rejected(
    *, api: StartApi, host: str
) -> None:
    with api(allowed_hosts=frozenset({ALLOWED_NAME})) as client:
        response = client.get("/api/health", headers={"Host": host})
    assert response.status_code == 400


@pytest.mark.parametrize(
    "origin",
    [
        "http://attacker.example",
        "http://127.0.0.1:9000",
        "https://127.0.0.1:8000",
        "null",
        "http://[",
    ],
)
def test_post_from_another_origin_is_rejected_without_effect(
    *, api: StartApi, switches: Switches, origin: str
) -> None:
    with api() as client:
        response = client.post("/api/pair", headers={"Origin": origin})
    assert response.status_code == 403
    assert switches.created == []


@pytest.mark.parametrize("origin", [None, BASE_URL])
def test_post_from_the_api_origin_or_without_origin_is_served(
    *, api: StartApi, switches: Switches, origin: str | None
) -> None:
    headers = {} if origin is None else {"Origin": origin}
    with api() as client:
        response = client.post("/api/pair", headers=headers)
    assert response.status_code == 202
    assert switches.created == [None]


async def _chunks(size: int) -> AsyncIterator[bytes]:
    for _ in range(size // 1024):
        yield b"x" * 1024


@pytest.mark.parametrize("framing", ["content-length", "chunked"])
def test_body_over_one_mebibyte_is_rejected_without_effect(
    *, api: StartApi, switches: Switches, framing: str
) -> None:
    size = 1024 * 1024 + 1024
    body = b"x" * size if framing == "content-length" else _chunks(size)
    with api() as client:
        response = client.post("/api/pair", content=body)
    assert response.status_code == 413
    assert switches.created == []


# ALLOWED_HOSTS に書けるホスト名。最後の label を英字で始め、IP アドレスにならないようにする
HOST_NAMES = st.from_regex(
    r"([a-z0-9]([a-z0-9-]{0,6}[a-z0-9])?\.){0,3}[a-z]([a-z0-9-]{0,7}[a-z0-9])?",
    fullmatch=True,
).filter(lambda name: name != "localhost")
IP_ADDRESSES = st.ip_addresses(v=4).map(str) | st.ip_addresses(v=6).map(
    lambda address: f"[{address}]"
)
# Origin の property では、同じ origin かの判断が仕様の比べ方と分かれうる書き方 (既定の port 80・443 の省略) を避けるため、
# port を 1024 以上に限る
PORTS = st.integers(1024, 65535)


@st.composite
def _cased(draw: st.DrawFn, *, text: str) -> str:
    """``text`` の英字を、大文字と小文字のどちらでも書いたもの。"""
    return "".join(
        character.upper() if draw(st.booleans()) else character for character in text
    )


@st.composite
def _host_header(draw: st.DrawFn, *, host: str) -> str:
    """``host`` を、大文字と小文字と port を変えて書いた Host。"""
    written = draw(_cased(text=host))
    port = draw(st.none() | st.integers(0, 65535))
    return written if port is None else f"{written}:{port}"


def _with_or_without_trailing_dot(name: str) -> st.SearchStrategy[str]:
    """ホスト名 ``name`` と、同じ名前の FQDN 表記 (末尾の dot)。"""
    return st.sampled_from([name, f"{name}."])


@given(data=st.data(), allowed=st.frozensets(HOST_NAMES, min_size=1, max_size=3))
def test_request_with_any_ip_address_localhost_or_allowed_name_is_served(
    *, start_fresh_api: StartFreshApi, data: st.DataObject, allowed: frozenset[str]
) -> None:
    name = data.draw(
        IP_ADDRESSES
        | st.sampled_from(["localhost", *sorted(allowed)]).flatmap(
            _with_or_without_trailing_dot
        )
    )
    host = data.draw(_host_header(host=name))
    with start_fresh_api(allowed_hosts=allowed) as (client, _):
        response = client.get("/api/health", headers={"Host": host})
    assert response.status_code == 200


@given(data=st.data(), allowed=st.frozensets(HOST_NAMES, max_size=3))
def test_request_with_a_name_not_allowed_is_rejected_without_effect(
    *, start_fresh_api: StartFreshApi, data: st.DataObject, allowed: frozenset[str]
) -> None:
    name = data.draw(HOST_NAMES.filter(lambda name: name not in allowed))
    host = data.draw(_host_header(host=data.draw(_with_or_without_trailing_dot(name))))
    with start_fresh_api(allowed_hosts=allowed) as (client, switches):
        health = client.get("/api/health", headers={"Host": host})
        pair = client.post("/api/pair", headers={"Host": host})
    assert health.status_code == 400
    assert pair.status_code == 400
    assert switches.created == []


def _authority(name: str, *, port: int | None) -> str:
    return name if port is None else f"{name}:{port}"


@given(
    data=st.data(),
    allowed=HOST_NAMES,
    port=st.none() | PORTS,
)
def test_post_from_the_origin_of_the_url_it_is_sent_to_is_served(
    *,
    start_fresh_api: StartFreshApi,
    data: st.DataObject,
    allowed: str,
    port: int | None,
) -> None:
    name = data.draw(IP_ADDRESSES | st.sampled_from(["localhost", allowed]))
    host = _authority(name, port=port)
    origin = data.draw(_cased(text=f"http://{host}"))
    with start_fresh_api(allowed_hosts=frozenset({allowed})) as (client, _):
        response = client.post("/api/pair", headers={"Host": host, "Origin": origin})
    assert response.status_code == 202


@given(
    data=st.data(),
    allowed=HOST_NAMES,
    port=st.none() | PORTS,
    changed=st.sets(st.sampled_from(["scheme", "name", "port"]), min_size=1),
)
def test_post_from_an_origin_differing_in_scheme_name_or_port_is_rejected_without_effect(
    *,
    start_fresh_api: StartFreshApi,
    data: st.DataObject,
    allowed: str,
    port: int | None,
    changed: set[str],
) -> None:
    names = IP_ADDRESSES | st.sampled_from(["localhost", allowed]) | HOST_NAMES
    name = data.draw(IP_ADDRESSES | st.sampled_from(["localhost", allowed]))
    other_scheme = "https" if "scheme" in changed else "http"
    other_name = name
    if "name" in changed:
        other_name = data.draw(names)
        # 同じ名前を引いたときは、IP アドレスと localhost のどれとも違う名前にする
        if other_name == name:
            other_name = data.draw(HOST_NAMES.filter(lambda other: other != name))
    other_port = port
    if "port" in changed:
        other_port = data.draw(
            PORTS
            if port is None
            else st.none() | PORTS.filter(lambda other: other != port)
        )
    origin = f"{other_scheme}://{_authority(other_name, port=other_port)}"
    with start_fresh_api(allowed_hosts=frozenset({allowed})) as (client, switches):
        response = client.post(
            "/api/pair", headers={"Host": _authority(name, port=port), "Origin": origin}
        )
    assert response.status_code == 403
    assert switches.created == []
