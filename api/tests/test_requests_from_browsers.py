"""ブラウザで開いた外部のサイトのページから操作させない防御 (README「デプロイ」) と、要求が API に届くこと (Swagger UI を含む)。"""

from collections.abc import AsyncIterator

import pytest

from tests.support import BASE_URL, StartApi, Switches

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
