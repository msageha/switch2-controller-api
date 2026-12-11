"""環境変数から読む設定。import 時に検証し、不正なら起動前に失敗する。"""

from pydantic import Field
from pydantic_settings import BaseSettings

BLUETOOTH_ADDRESS_PATTERN = r"^[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}$"


class Settings(BaseSettings):
    switch_address: str | None = Field(
        default=None,
        pattern=BLUETOOTH_ADDRESS_PATTERN,
        description=(
            "起動時と切断時に再接続する Switch 2 の Bluetooth アドレス。"
            "省略すると、ペアリングしてから再接続の対象が決まる (再起動すると忘れる)"
        ),
    )
    retry_interval: float = Field(
        default=60.0,
        gt=0,
        description="Switch に接続できないときに再接続を試す間隔 (秒)",
    )


settings = Settings()
