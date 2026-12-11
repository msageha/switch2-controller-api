"""環境変数から読む設定。import 時に検証し、不正なら起動前に失敗する。"""

from typing import Annotated

from pydantic import Field, StringConstraints, field_validator
from pydantic_settings import BaseSettings, NoDecode

BLUETOOTH_ADDRESS_PATTERN = r"^[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}$"


class Settings(BaseSettings):
    switch_address: str | None = Field(
        default=None,
        pattern=BLUETOOTH_ADDRESS_PATTERN,
        description=(
            "起動時と切断の後に再接続する Switch の Bluetooth アドレス。"
            "切断の直後は nuxbt が 2 回再接続を試し、その後は、link key を BlueZ が保存している (Bonded) ならこちらから再接続を試し、"
            "保存していない (Switch 2) なら本体からの接続を待ち受ける。"
            "省略すると、ペアリングしてから再接続の対象が決まる (再起動すると忘れる)"
        ),
    )
    retry_interval: float = Field(
        default=60.0,
        gt=0,
        allow_inf_nan=False,
        description=(
            "Switch に接続できないときに controller を作り直す間隔 (秒)。"
            "link key のある Switch へはこちらから再接続し、無い Switch には待ち受けを作り直す (待ち受けている間は作り直さない)"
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
        # 環境変数ではカンマ区切りで書く。ホスト名は大文字と小文字を区別しないので、小文字にそろえる
        if isinstance(value, str):
            return frozenset(
                name.strip().lower() for name in value.split(",") if name.strip()
            )
        return value


settings = Settings()
