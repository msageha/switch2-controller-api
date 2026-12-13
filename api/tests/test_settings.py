"""環境変数で書く設定 (README「設定」)。誤った値は、API を起動する前に失敗させる。"""

from pathlib import Path

import pytest
from hypothesis import given, strategies as st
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


def _settings_from(name: str, *, value: str) -> Settings:
    """環境変数 ``name`` を ``value`` にして読んだ設定。"""
    with pytest.MonkeyPatch.context() as monkeypatch:
        monkeypatch.setenv(name, value)
        return Settings()


@given(st.floats(min_value=10, allow_infinity=False))
def test_retry_interval_of_10_seconds_or_more_is_accepted(seconds: float) -> None:
    assert (
        _settings_from("RETRY_INTERVAL", value=repr(seconds)).retry_interval == seconds
    )


@given(st.floats(max_value=10, exclude_max=True, allow_nan=False))
def test_retry_interval_under_10_seconds_is_rejected(seconds: float) -> None:
    with pytest.raises(ValidationError):
        _settings_from("RETRY_INTERVAL", value=repr(seconds))


OCTET = st.from_regex(r"[0-9A-Fa-f]{2}", fullmatch=True)


@given(st.lists(OCTET, min_size=6, max_size=6).map(":".join))
def test_bluetooth_address_in_either_case_is_accepted(address: str) -> None:
    configured = _settings_from("SWITCH_ADDRESS", value=address).switch_address
    assert configured is not None
    assert configured.upper() == address.upper()


@st.composite
def _malformed_addresses(draw: st.DrawFn) -> str:
    """16 進 2 桁を : で区切って 6 つ並べた形でない address。数が違う・2 桁でない・16 進でない文字を含む・区切りが : でない。"""
    octets = draw(st.lists(OCTET, min_size=1, max_size=8))
    separator = ":"
    if len(octets) == 6:
        match draw(st.sampled_from(["digit", "separator"])):
            case "digit":
                at = draw(st.integers(0, 5))
                octets[at] = draw(
                    st.from_regex(r"[0-9A-Fa-f]?[g-zG-Z][0-9A-Fa-f]?", fullmatch=True)
                    | st.from_regex(r"[0-9A-Fa-f]|[0-9A-Fa-f]{3}", fullmatch=True)
                )
            case _:
                separator = draw(st.sampled_from(["-", ".", " ", ""]))
    return separator.join(octets)


@given(_malformed_addresses())
def test_bluetooth_address_without_six_hexadecimal_octets_is_rejected(
    address: str,
) -> None:
    with pytest.raises(ValidationError):
        _settings_from("SWITCH_ADDRESS", value=address)


HOST_NAME = st.from_regex(
    r"[a-z0-9]([a-z0-9-]{0,8}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,8}[a-z0-9])?){0,3}",
    fullmatch=True,
)
SPACES = st.text(" \t", max_size=2)


@st.composite
def _written_host_name(draw: st.DrawFn, *, name: str) -> str:
    """``name`` を、大文字と小文字・末尾の dot・前後の空白を変えて書いたもの。"""
    cased = "".join(
        character.upper() if draw(st.booleans()) else character for character in name
    )
    dot = draw(st.sampled_from(["", "."]))
    return draw(SPACES) + cased + dot + draw(SPACES)


@given(data=st.data(), names=st.lists(HOST_NAME, min_size=1, max_size=4))
def test_allowed_hosts_are_comma_separated_names_regardless_of_case_and_trailing_dot(
    *, data: st.DataObject, names: list[str]
) -> None:
    value = ",".join(data.draw(_written_host_name(name=name)) for name in names)
    assert _settings_from("ALLOWED_HOSTS", value=value).allowed_hosts == set(names)


@given(data=st.data(), names=st.lists(HOST_NAME, min_size=1, max_size=4))
def test_allowed_host_with_a_port_a_scheme_or_a_path_is_rejected(
    *, data: st.DataObject, names: list[str]
) -> None:
    at = data.draw(st.integers(0, len(names) - 1))
    names[at] = data.draw(
        st.integers(0, 65535).map(lambda port: f"{names[at]}:{port}")
        | st.sampled_from(["http", "https"]).map(
            lambda scheme: f"{scheme}://{names[at]}"
        )
        | st.from_regex(r"/[a-z0-9]{0,8}", fullmatch=True).map(
            lambda path: f"{names[at]}{path}"
        )
    )
    with pytest.raises(ValidationError):
        _settings_from("ALLOWED_HOSTS", value=",".join(names))
