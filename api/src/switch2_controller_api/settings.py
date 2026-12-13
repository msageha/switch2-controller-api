"""環境変数から読む設定。import 時に検証し、不正なら起動前に失敗する。"""

from pathlib import Path
from typing import Annotated

from pydantic import Field, StringConstraints, field_validator
from pydantic_settings import BaseSettings, NoDecode, SettingsConfigDict

BLUETOOTH_ADDRESS_PATTERN = r"^[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}$"
# controller を作り直す間隔の下限。短いと、controller の作り直し (process の fork と BlueZ の設定) が続き、link key のある
# Switch の待ち受けが開いている時間も短くなって本体からの接続と handshake (通常は数秒) を作り直しで切りやすくなる
MIN_RETRY_INTERVAL = 10.0


class Settings(BaseSettings):
    # env file で値だけを消した行 (SWITCH_ADDRESS= 等) は、省略と同じに既定値にする
    model_config = SettingsConfigDict(env_ignore_empty=True)

    switch_address: str | None = Field(
        default=None,
        pattern=BLUETOOTH_ADDRESS_PATTERN,
        description=(
            "再接続の対象が決まっていないとき (state_directory に残した対象が無いとき) に、対象にする Switch の Bluetooth アドレス。"
            "対象を残した後は、/api/pair の後に最初に接続した Switch か /api/reconnect で渡した address が対象になり、この設定は使わない"
        ),
    )
    retry_interval: float = Field(
        default=60.0,
        ge=MIN_RETRY_INTERVAL,
        allow_inf_nan=False,
        description=(
            f"Switch に接続できないときに controller を作り直す間隔 (秒、{MIN_RETRY_INTERVAL:.0f} 以上)。"
            f"link key のある Switch へはこちらから再接続し (失敗した直後は {MIN_RETRY_INTERVAL:.0f} 秒の間隔から始め、続けて"
            "失敗するたびに倍にしてこの値まで延ばす)、無い Switch には待ち受けを作り直す (待ち受けている間は作り直さない)"
        ),
    )
    state_directory: Path | None = Field(
        default=None,
        description=(
            "再接続の対象と mode (/api/status の mode) と、対象とのペアリングで決まった link key を残し、API が起動し直しても使う directory。"
            "systemd の unit の StateDirectory= が設定する。無ければ残さない"
        ),
    )
    # port や scheme を付けた名前は Host のホスト名と一致せず、その名前で接続した要求がすべて 400 になるので、起動時に弾く
    allowed_hosts: Annotated[
        frozenset[
            Annotated[str, StringConstraints(pattern=r"^[a-z0-9-]+(\.[a-z0-9-]+)*$")]
        ],
        NoDecode,
    ] = Field(
        default=frozenset(),
        description=(
            "IP アドレスと localhost のほかに受け付ける、API の URL のホスト名 (例: switch2.local)。カンマで区切り、port は付けない。"
            "DNS rebinding を防ぐため、ここに無い名前の Host を付けた要求は断る"
        ),
    )

    @field_validator("allowed_hosts", mode="before")
    @classmethod
    def _split_host_names(cls, value: object) -> object:
        # 環境変数ではカンマ区切りで書く。Host と同じく、小文字にそろえ (ホスト名は大文字と小文字を区別しない)、
        # 末尾の dot (同じ名前の FQDN 表記) を外す
        if isinstance(value, str):
            return frozenset(
                name.strip().lower().removesuffix(".")
                for name in value.split(",")
                if name.strip()
            )
        return value


settings = Settings()
