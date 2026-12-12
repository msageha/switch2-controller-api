class NotConnectedError(RuntimeError):
    pass


class AlreadyConnectedError(RuntimeError):
    pass


class AdapterUnavailableError(RuntimeError):
    pass


class InputBacklogError(RuntimeError):
    def __init__(self, message: str, *, retry_after: float) -> None:
        super().__init__(message)
        # 入力を受け付けられるようになるまでの見込みの秒数
        self.retry_after = retry_after
