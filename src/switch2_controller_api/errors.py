class NotConnectedError(RuntimeError):
    pass


class AlreadyConnectedError(RuntimeError):
    """Switch に接続していて、接続し直すと、link key が無いので Switch から接続してくるまで戻らない。"""


class AdapterUnavailableError(RuntimeError):
    pass


class InputBacklogError(RuntimeError):
    def __init__(self, message: str, *, retry_after: float) -> None:
        super().__init__(message)
        # 入力を受け付けられるようになるまでの見込みの秒数
        self.retry_after = retry_after
