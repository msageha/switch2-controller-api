class NotConnectedError(RuntimeError):
    pass


class AlreadyConnectedError(RuntimeError):
    """Switch に接続していて、接続し直すと、link key が無いので Switch から接続してくるまで戻らない。"""


class StaleInputEpochError(RuntimeError):
    """要求に付いた input_epoch が今の値と違う (読んだ後に、接続が変わったか、入力が止められた)。"""

    def __init__(self) -> None:
        super().__init__(
            "the connection changed or the input was cleared after input_epoch was read; "
            "read /api/status again"
        )


class AdapterUnavailableError(RuntimeError):
    pass


class InputBacklogError(RuntimeError):
    def __init__(self, message: str, *, retry_after: float) -> None:
        super().__init__(message)
        # 入力を受け付けられるようになるまでの見込みの秒数
        self.retry_after = retry_after
