class NotConnectedError(RuntimeError):
    pass


class AdapterUnavailableError(RuntimeError):
    pass


class InputBacklogError(RuntimeError):
    """実行を待つ入力が多すぎて、新しい入力を受け付けない。"""

    def __init__(self, message: str, *, retry_after: float) -> None:
        super().__init__(message)
        # 入力を受け付けられるようになるまでの見込みの秒数
        self.retry_after = retry_after
