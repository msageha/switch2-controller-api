"""環境変数で書く設定 (README「設定」)。誤った値は、API を起動する前に失敗させる。"""

from pathlib import Path

import pytest
from pydantic import ValidationError

from switch2_controller_api.settings import Settings


@pytest.mark.parametrize(
    ("name", "value"),
    [
        ("SWITCH_ADDRESS", "AA:BB:CC:DD:EE"),
        ("RETRY_INTERVAL", "9.9"),
        ("RETRY_INTERVAL", "inf"),
        ("ALLOWED_HOSTS", "switch2.local:8000"),
        ("ALLOWED_HOSTS", "http://switch2.local"),
    ],
)
def test_invalid_value_is_rejected(
    *, monkeypatch: pytest.MonkeyPatch, name: str, value: str
) -> None:
    monkeypatch.setenv(name, value)
    with pytest.raises(ValidationError):
        Settings()


def test_values_at_the_limits_are_accepted(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("SWITCH_ADDRESS", "aa:bb:cc:dd:ee:ff")
    monkeypatch.setenv("RETRY_INTERVAL", "10")
    settings = Settings()
    assert settings.retry_interval == 10


def test_allowed_hosts_are_comma_separated_and_ignore_case_and_a_trailing_dot(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("ALLOWED_HOSTS", " Switch2.local , pi.lan. ")
    assert Settings().allowed_hosts == {"switch2.local", "pi.lan"}


def test_state_directory_is_the_one_systemd_gives(
    *, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # unit の StateDirectory= を、systemd は環境変数 STATE_DIRECTORY で渡す
    monkeypatch.setenv("STATE_DIRECTORY", str(tmp_path))
    assert Settings().state_directory == tmp_path


def test_empty_values_mean_the_defaults(monkeypatch: pytest.MonkeyPatch) -> None:
    for name in ("SWITCH_ADDRESS", "RETRY_INTERVAL", "ALLOWED_HOSTS"):
        monkeypatch.setenv(name, "")
    settings = Settings()
    assert settings.switch_address is None
    assert settings.retry_interval == 60
    assert settings.allowed_hosts == frozenset()
