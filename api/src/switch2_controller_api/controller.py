"""
nuxbt で Pro Controller を模し、Switch 2 との接続と入力を受け持つ。

nuxbt の API は multiprocessing の Manager の proxy を共有するので、呼び出しは 1 つの lock で直列化する。
"""

import dataclasses
import logging
import math
import os
import secrets
import signal
import threading
import time
from collections import deque
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Any, Literal, NamedTuple, cast

from nuxbt import PRO_CONTROLLER
from pydantic import BaseModel, ConfigDict, Field, ValidationError

from switch2_controller_api import mgmt, systemd
from switch2_controller_api.bluez import (
    Adapter,
    BluetoothStatus,
    bluetooth_status,
    find_adapter,
    is_bonded,
)
from switch2_controller_api.errors import (
    AdapterUnavailableError,
    AlreadyConnectedError,
    InputBacklogError,
    NotConnectedError,
    StaleInputEpochError,
)
from switch2_controller_api.macro import CYCLES_PER_SECOND, Macro, release_macro
from switch2_controller_api.nuxbt_patches import (
    CLEAR_INPUT,
    Nuxbt,
    connection_number,
    finished_input,
    input_for_connection,
    process_exited,
)
from switch2_controller_api.settings import (
    BLUETOOTH_ADDRESS_PATTERN,
    MIN_RETRY_INTERVAL,
)

logger = logging.getLogger(__name__)

# nuxbt の reconnect() は PSM 17 と 19 へ順に L2CAP で接続し、kernel は応答の無い L2CAP の接続を 40 秒で打ち切る
# (L2CAP_CONN_TIMEOUT)。接続した後に Switch が handshake をしないときの待ちには期限が無い。reconnect() 1 回分 (2 本分) より
# 長く reconnecting が続いたら、止まったものとして controller を作り直す。切断の後の nuxbt は reconnect() を最大 2 回試すので、
# 2 回目の途中で作り直すことがあるが、作り直した controller が再接続か待ち受けを続ける
_RECONNECTING_TIMEOUT = 90.0
# こちらが接続を切った直後にこちらから接続すると、Switch は central になる role switch に失敗し、接続を切る。接続は API が
# 切るほか、kernel も controller の process が終わった後に切る (起動し直す前の API の controller を含む) ので、切った時刻は
# 分からない。こちらから接続するときは毎回、接続が無いことを確かめてからこの秒数を待つ
_DELAY_AFTER_DISCONNECT = 2.0
# 実行を待つ入力がこの秒数分を超えている間は、新しい入力を受け付けない。nuxbt は受け取った入力を上限なく溜めるので、
# 実行より速く送り続けると、入力が遅れ続け、controller の process の memory が増え続ける。1 つの入力はこの秒数より長くてよい
MAX_PENDING_INPUT_SECONDS = 60.0


class _PendingInput(NamedTuple):
    macro_id: str
    cycles: int
    sent_at: float


class ConnectionState(StrEnum):
    """
    Switch との接続の状態。

    - disconnected: controller が無い (再接続の対象が無い、mode が stopped、作るのに失敗した後、起動の直後の最初の確認の前)
    - initializing: controller を作っている。作り終えるまで controller を使う要求 (/api/status を含む) は待たされるので、
      応答には現れない
    - connecting: Switch からの接続 (ペアリング・再接続) を待ち受けている。接続してきた Switch との初期化の間と、
      mode が reconnect の待ち受けに対象と別の Switch が接続してから切るまでも含む
    - reconnecting: こちらから Switch へ接続している。接続した後、Switch が handshake で player 番号を決めるまでを含む
    - connected: 再接続の対象の Switch に接続し、Switch が player 番号を決めた。入力を受け付ける
    - crashed: controller の process が終わった。mode が pairing か、再接続の対象があれば、RETRY_INTERVAL 秒以内に作り直す
    """

    DISCONNECTED = "disconnected"
    INITIALIZING = "initializing"
    CONNECTING = "connecting"
    RECONNECTING = "reconnecting"
    CONNECTED = "connected"
    CRASHED = "crashed"


class ConnectionMode(StrEnum):
    """
    API が保とうとする接続。

    - reconnect: 再接続の対象があれば、その Switch との接続を保つ (切れたら、待ち受けるか、こちらから再接続する)。
      待ち受けに対象と別の Switch が接続したら、入力を送らずに切る。対象が無ければ何もしない
    - pairing: ペアリングを待ち受ける (/api/pair の後)。最初に接続した Switch を再接続の対象にして reconnect に戻る
    - stopped: 接続しない (/api/disconnect の後)。/api/reconnect か /api/pair を送るまで続く

    reconnect と stopped は、API が起動し直しても続く。pairing の途中で起動し直すと、ペアリングを始める前の対象を残して
    stopped になる。
    """

    RECONNECT = "reconnect"
    PAIRING = "pairing"
    STOPPED = "stopped"


class _Snapshot(NamedTuple):
    """今の controller の index と、1 回で読んだその nuxbt の state の写し。"""

    index: int
    details: dict[str, Any]


@dataclass(frozen=True, slots=True)
class Status:
    state: ConnectionState
    mode: ConnectionMode
    switch_address: str | None
    error: str | None
    player: int | None
    pending_input_seconds: float
    input_epoch: str | None
    bluetooth: BluetoothStatus | None


class _PairedKey(BaseModel):
    """ペアリングで決まった link key と、ペアリングしたこちらのアダプタ。key はそのアダプタでしか使えない。"""

    # file を読めないときの message (journal に出す) に、link key の値を含めない
    model_config = ConfigDict(frozen=True, hide_input_in_errors=True)

    adapter_address: str = Field(
        pattern=BLUETOOTH_ADDRESS_PATTERN,
        description="ペアリングしたこちらのアダプタの address (英字は大文字)",
    )
    key: mgmt.LinkKey = Field(description="link key")


class _SavedTarget(BaseModel):
    """API が起動し直しても使えるよう file に残す、再接続の対象と mode と link key。"""

    # file を読めないときの message (journal に出す) に、link key の値を含めない
    model_config = ConfigDict(hide_input_in_errors=True)

    switch_address: str | None = Field(
        pattern=BLUETOOTH_ADDRESS_PATTERN, description="再接続の対象の Switch"
    )
    mode: Literal[ConnectionMode.RECONNECT, ConnectionMode.STOPPED] = Field(
        description="次に起動したときの mode。pairing は stopped として残す"
    )
    link_key: _PairedKey | None = Field(
        default=None,
        description="再接続の対象とのペアリングで決まった link key。受け取っていなければ null",
    )


class _SavedTargetFile:
    """
    再接続の対象と mode と link key を残す file。内容が変わったときだけ書き、書けなかった内容は次に save を呼んだときに
    書き直す。link key を含むので、所有者だけが読める mode で書く。
    """

    def __init__(self, directory: Path) -> None:
        self._path = directory / "reconnect-target.json"
        # file の内容。分からなければ None
        self._saved: _SavedTarget | None = None
        # 最後に書けなかった内容。同じ内容で失敗し続ける間、ログを 1 回だけ出す
        self._unsaved: _SavedTarget | None = None

    def load(self) -> _SavedTarget | None:
        """
        残した内容。file が無ければ None。

        :raises ValueError: file を読めない
        """
        try:
            self._saved = _SavedTarget.model_validate_json(self._path.read_bytes())
        except FileNotFoundError:
            return None
        except (OSError, ValidationError) as e:
            raise ValueError(
                f"cannot read the saved reconnect target {self._path}: {e}"
            ) from e
        return self._saved

    def save(self, target: _SavedTarget) -> None:
        """``target`` を、残した内容と違えば書く。書けなくても例外にしない (書けないまま起動し直すと、前に残した内容に戻る)。"""
        if target == self._saved:
            return
        # 書きかけの file を残さないよう、同じ directory に書いてから置き換える。電源が切れても、長さ 0 の file (読めない
        # file があると API は起動しない) や前の内容が残らないよう、置き換える前に file を、置き換えた後に directory を
        # fsync する。置き換えは失敗すると何も変えないので、失敗した後も file は前の内容のまま
        temporary = self._path.with_name(f".{self._path.name}.tmp")
        try:
            # 前に書きかけた file が残っていても、mode を作り直す
            temporary.unlink(missing_ok=True)
            with os.fdopen(
                os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600),
                "w",
                encoding="utf-8",
            ) as file:
                file.write(target.model_dump_json())
                file.flush()
                os.fsync(file.fileno())
            temporary.replace(self._path)
        except OSError:
            if target != self._unsaved:
                logger.exception("cannot save the reconnect target to %s", self._path)
                self._unsaved = target
            return
        self._saved = target
        if self._unsaved is not None:
            logger.info("saved the reconnect target to %s", self._path)
            self._unsaved = None
        try:
            directory = os.open(self._path.parent, os.O_RDONLY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
        except OSError:
            # file は置き換わっているので書き直さない。電源が切れると前の内容に戻りうる
            logger.exception("cannot sync the directory of %s", self._path)


def _crash_reason(details: dict[str, Any]) -> str:
    """終わった controller の process が残した理由 (``Controller._refresh_from_controller`` の写しから)。"""
    # nuxbt は、理由を書くまで False を置く
    errors = cast("str | Literal[False]", details["errors"])
    return errors or "controller process exited"


def _peer_is_other_switch(details: dict[str, Any], *, target: str | None) -> bool:
    """
    再接続の対象と別の Switch に接続しているか、切断の後にその Switch へ再接続しているか。

    待ち受けにはどの Switch も接続でき、nuxbt は切断の後、最後に接続した Switch (``last_connection``) へ再接続する。
    作ったばかりの controller が対象へ再接続している間は、接続先がまだ記録されていない (None)。
    """
    peer = details["last_connection"]
    return details["state"] in {"connected", "reconnecting"} and peer not in {
        None,
        target,
    }


def _connection_state(
    details: dict[str, Any] | None, *, target: str | None
) -> ConnectionState:
    """controller の nuxbt の state の写し (``Controller._refresh_from_controller``) と再接続の対象から決めた接続の状態。"""
    if details is None:
        return ConnectionState.DISCONNECTED
    state = ConnectionState(details["state"])
    if state is not ConnectionState.CRASHED and process_exited(details):
        return ConnectionState.CRASHED
    # 対象と別の Switch は入力を送る相手ではないので、対象の接続を待っている状態とする (watcher が切る)
    if _peer_is_other_switch(details, target=target):
        return ConnectionState.CONNECTING
    # Switch は handshake で player 番号を決めるまで入力を受け付けないので、connected でも player 番号が無い間は再接続の途中
    # とする。nuxbt はこちらから再接続すると、決まるのを待たずに connected にする
    if state is ConnectionState.CONNECTED and details.get("player_number") is None:
        return ConnectionState.RECONNECTING
    return state


class Controller:
    """
    Switch 2 に 1 台の Pro Controller として接続し、接続が切れたら再接続を待つ。

    再接続の対象は、ペアリングで接続した Switch か、``reconnect`` で渡した address。
    ペアリングで決まった link key を kernel から受け取って残す (Switch 2 はペアリングで No Bonding を指定するので、kernel は
    接続が切れると key を消し、BlueZ も保存しない)。対象の key をこの API か BlueZ が持つときは、こちらから再接続を試し続ける
    (失敗した直後は短い間隔で試し直し、続けて失敗するたびに retry_interval まで延ばす)。key が無いときは、こちらから接続しても
    認証できないので、待ち受けを続けて本体からの再接続・再ペアリングを待つ。
    ``state_directory`` を渡すと、再接続の対象と mode と、対象の link key をそこに残し、次に作ったときに使う。
    ``switch_address`` は、残した対象が無いとき (最初の起動等) の対象にする。

    :raises ValueError: ``state_directory`` に残した file を読めない
    :raises RuntimeError: ペアリングを承認する nuxbt の agent を BlueZ に登録できない (bluetoothd が応答しない等)
    :raises PermissionError: link key を受け取るのに要る CAP_NET_ADMIN が無い
    :raises OSError: link key を受け取る kernel の socket を開けない (kernel が Bluetooth に対応していない等)
    """

    def __init__(
        self,
        *,
        switch_address: str | None,
        retry_interval: float,
        state_directory: Path | None,
    ) -> None:
        self._target_file = (
            _SavedTargetFile(state_directory) if state_directory is not None else None
        )
        # 読めない file で失敗するときは、nuxbt の process を作る前に失敗させる
        saved = self._target_file.load() if self._target_file is not None else None
        # nuxbt が fork する子プロセスは、呼び出し元 (uvicorn) の Python の signal handler を引き継ぎ、
        # SIGTERM を受けても終了しなくなる。fork の間だけ既定の動作に戻し、子プロセスを SIGTERM で終わらせる。
        handlers = {
            sig: signal.signal(sig, signal.SIG_DFL)
            for sig in (signal.SIGTERM, signal.SIGINT)
        }
        try:
            # nuxbt 自身の handler は付けず、ログは root の handler (main) で出す。
            self._nx = Nuxbt(disable_logging=True)
        finally:
            for sig, handler in handlers.items():
                signal.signal(sig, handler)
        # ペアリングを承認できるようになってから、起動を終えたことにする (lifespan はこの後に systemd へ READY=1 を送る)
        self._nx.wait_for_agent()
        # nuxbt が process を fork した後に開き、socket を子の process に引き継がせない
        self._link_key_events = mgmt.LinkKeyEvents()
        self._lock = threading.Lock()
        self._index: int | None = None
        # 最後に controller を作ったアダプタ。link key はこのアダプタのものだけを受け取る
        self._adapter: Adapter | None = None
        saved_address = saved.switch_address if saved is not None else None
        # SWITCH_ADDRESS を書き換えて起動し直しても対象は替わらないので、使わなかったことを journal に残す
        if (
            saved_address is not None
            and switch_address is not None
            and switch_address.upper() != saved_address.upper()
        ):
            logger.warning(
                "SWITCH_ADDRESS %s is not used: the saved reconnect target %s takes precedence "
                "(change it with /api/reconnect or /api/pair)",
                switch_address,
                saved_address,
            )
        # file が無いときに加えて、対象の無い file (SWITCH_ADDRESS を設定せずに起動した後に残る) のときも SWITCH_ADDRESS を使う
        address = saved_address or switch_address
        # address は大文字で持つ (nuxbt が記録する接続先と比べるため)
        self._switch_address = address.upper() if address is not None else None
        # Switch の address ごとの、ペアリングで決まった link key。file には再接続の対象の key だけを残す
        self._link_keys: dict[str, _PairedKey] = (
            {saved_address.upper(): saved.link_key}
            if saved_address is not None
            and saved is not None
            and saved.link_key is not None
            else {}
        )
        self._mode = ConnectionMode.RECONNECT if saved is None else saved.mode
        self._retry_interval = retry_interval
        self._next_retry = 0.0
        # こちらからの次の再接続の試行が失敗したときに、その次の試行までに待つ秒数。試行の成否は時間帯で大きく変わり、続けて
        # 試すと通ることがあるので、失敗の直後は作り直す間隔の下限から試し直し、続けて失敗するたびに倍にして retry_interval まで
        # 延ばす
        self._reconnect_retry_interval = MIN_RETRY_INTERVAL
        self._error: str | None = None
        # 送った順の、完了を確かめていない入力と、それを送った接続 (controller の index と接続の番号)。
        # controller の process は、切断と作り直しで積んだ入力を捨てる
        self._pending_inputs: deque[_PendingInput] = deque()
        self._pending_connection: tuple[int, int] | None = None
        # input_epoch に含める値。controller の index と接続の番号は API を起動し直すと 0 から数え直すので、起動ごとに
        # 変わる値も含める。clear_input の回数は、止めた前に作った入力を見分けるため
        self._boot_id = secrets.token_hex(16)
        self._input_clears = 0
        # watcher が最後に見た controller の index と状態、その状態を見始めた時刻
        self._observed: tuple[int | None, ConnectionState] = (
            None,
            ConnectionState.DISCONNECTED,
        )
        self._observed_since = time.monotonic()
        self._stopped = threading.Event()
        self._watcher = threading.Thread(target=self._watch, daemon=True)
        self._link_key_receiver = threading.Thread(
            target=self._receive_link_keys, daemon=True
        )

    def start(self) -> None:
        self._watcher.start()
        self._link_key_receiver.start()

    def close(self) -> None:
        self._stopped.set()
        # close() から戻った後に watcher が systemd へ通知しないよう、周期の途中なら終えるまで待つ
        self._watcher.join()
        # 受け取りの途中だった key も file に残すよう、受け取りを終えてから最後に保存する
        self._link_key_events.close()
        self._link_key_receiver.join()
        with self._lock:
            self._refresh_from_controller()
            self._save_target()
            self._detach()

    def pair(self) -> None:
        """
        今の接続を切ってペアリングを待ち受け、最初に接続した Switch を再接続の対象にする。

        Switch 2 で「コントローラー」→「持ちかた/順番を変える」を開くと接続される。接続するまでは今の対象を残す。
        待ち受けを作れなかったときや待ち受けが落ちたときは、RETRY_INTERVAL ごとに作り直す。

        :raises AdapterUnavailableError: Bluetooth のアダプタを使えない
        """
        with self._lock:
            self._refresh_from_controller()
            self._mode = ConnectionMode.PAIRING
            self._save_target()
            self._attach(reconnect_address=None)

    def reconnect(self, switch_address: str | None) -> None:
        """
        ``switch_address`` (省略すると今の再接続の対象) の Switch へ接続し直し、mode を reconnect に戻す。

        link key をこの API も BlueZ も持たない Switch には、こちらから接続せず、待ち受けを作り直す。

        :raises NotConnectedError: address を省略し、再接続の対象も無い
        :raises AlreadyConnectedError: Switch に接続していて、接続し直す相手の link key が無い。今の接続を切ると、
            本体から接続してくるまで戻らない
        :raises AdapterUnavailableError: Bluetooth のアダプタを使えない
        """
        with self._lock:
            self._refresh_from_controller()
            address = switch_address or self._switch_address
            if address is None:
                raise NotConnectedError(
                    "no Switch to reconnect to: pair first or pass switch_address"
                )
            address = address.upper()
            bonded = self._has_link_key(address)
            # bluetoothd の応答を待つ間に接続を終えた Switch も切らないよう、待った後の状態で決める
            _, state = self._refresh_from_controller()
            if not bonded and state is ConnectionState.CONNECTED:
                raise AlreadyConnectedError(
                    f"connected to a Switch, and {address} has no stored link key: reconnecting would drop the "
                    "connection until the Switch connects again; send /api/disconnect first"
                )
            self._switch_address = address
            self._mode = ConnectionMode.RECONNECT
            self._save_target()
            # 接続し直すよう頼まれたときは、それまでに失敗が続いていても、失敗の直後から早く試し直す
            self._reconnect_retry_interval = MIN_RETRY_INTERVAL
            self._attach(reconnect_address=address if bonded else None)

    def disconnect(self) -> None:
        """接続を切り、/api/reconnect か /api/pair を送るまで接続しない。再接続の対象は残す。"""
        with self._lock:
            self._refresh_from_controller()
            self._mode = ConnectionMode.STOPPED
            self._save_target()
            self._detach()

    def clear_input(self, *, input_epoch: str | None) -> str | None:
        """
        実行中と待ち行列の入力を捨て、押している入力を離し、新しい input_epoch を返す。

        ``input_epoch`` を渡すと、今の input_epoch と同じときだけ捨てる。None なら確かめない。Switch に接続していなければ、
        何もせず None を返す。

        :raises StaleInputEpochError: ``input_epoch`` が今の値と違う (接続していないときを含む)
        """
        with self._lock:
            snapshot, state = self._refresh_from_controller()
            connected = snapshot if state is ConnectionState.CONNECTED else None
            if input_epoch is not None and (
                connected is None or input_epoch != self._input_epoch(connected)
            ):
                raise StaleInputEpochError
            # 積んだ入力は切断のときに捨てているので、接続していなければ捨てるものが無い
            if connected is None:
                return None
            macro_id = self._nx.macro(
                connected.index,
                input_for_connection(connected.details, macro=CLEAR_INPUT),
                block=False,
            )
            # controller の process は、捨てた入力の代わりに入力を離す macro を clear と同じ ID で積む
            self._pending_inputs.clear()
            self._pending_inputs.append(
                _PendingInput(macro_id, release_macro().cycles, time.monotonic())
            )
            self._pending_connection = (
                connected.index,
                connection_number(connected.details),
            )
            self._input_clears += 1
            return self._input_epoch(connected)

    def status(self) -> Status:
        with self._lock:
            snapshot, state = self._refresh_from_controller()
            connected = snapshot if state is ConnectionState.CONNECTED else None
            # player 番号は接続している間にしか書かないので、切断の後も前の接続の番号が state に残る
            player = (
                connected.details.get("player_number")
                if connected is not None
                else None
            )
            # 切断と controller の作り直しで、controller の process は積んだ入力を捨てる
            pending_input_seconds = (
                self._settle_pending_inputs(connected, now=time.monotonic())
                if connected is not None
                else 0.0
            )
            input_epoch = (
                self._input_epoch(connected) if connected is not None else None
            )
            adapter_path = (
                snapshot.details["adapter_path"] if snapshot is not None else None
            )
            mode = self._mode
            switch_address = self._switch_address
            error = self._error
            paired = (
                self._link_keys.get(switch_address)
                if switch_address is not None
                else None
            )
        # bluetoothd が応答しないと D-Bus の呼び出しは数秒待つので、その間 watcher と入力を止めないよう
        # lock の外で読む
        bluetooth = bluetooth_status(adapter_path, switch_address=switch_address)
        # BlueZ は Switch 2 の link key を保存しないので、この API が使うアダプタで残した key も含めて答える
        if bluetooth is not None and paired is not None:
            try:
                adapter_address = bluetooth.adapter_address or find_adapter().address
            except AdapterUnavailableError:
                adapter_address = None
            if paired.adapter_address == adapter_address:
                bluetooth = dataclasses.replace(bluetooth, switch_bonded=True)
        return Status(
            state=state,
            mode=mode,
            switch_address=switch_address,
            error=error,
            player=player,
            pending_input_seconds=pending_input_seconds,
            input_epoch=input_epoch,
            bluetooth=bluetooth,
        )

    def send_macro(self, macro: Macro, *, input_epoch: str | None) -> str:
        """
        macro を入力の列に積み、完了を待たずに macro の ID を返す。

        ``input_epoch`` を渡すと、今の input_epoch と同じときだけ積む。None なら確かめない。

        :raises NotConnectedError: 再接続の対象の Switch に接続していない
        :raises StaleInputEpochError: ``input_epoch`` が今の値と違う
        :raises InputBacklogError: 実行を待つ入力が多すぎる
        """
        with self._lock:
            snapshot, state = self._refresh_from_controller()
            if snapshot is None or state is not ConnectionState.CONNECTED:
                raise NotConnectedError(f"controller is {state}")
            if input_epoch is not None and input_epoch != self._input_epoch(snapshot):
                raise StaleInputEpochError
            now = time.monotonic()
            pending_seconds = self._settle_pending_inputs(snapshot, now=now)
            if pending_seconds > MAX_PENDING_INPUT_SECONDS:
                raise InputBacklogError(
                    f"{pending_seconds:.0f}s of input is waiting; wait or send /api/clear",
                    retry_after=pending_seconds - MAX_PENDING_INPUT_SECONDS,
                )
            macro_id = cast(
                "str",
                self._nx.macro(
                    snapshot.index,
                    input_for_connection(snapshot.details, macro=macro.text),
                    block=False,
                ),
            )
            self._pending_inputs.append(_PendingInput(macro_id, macro.cycles, now))
            return macro_id

    def _input_epoch(self, snapshot: _Snapshot) -> str:
        """
        接続している ``snapshot`` の input_epoch。接続が替わったとき (同じ Switch への再接続と API の起動し直しを含む) と、
        入力を止めたときに変わる。
        """
        return f"{self._boot_id}-{snapshot.index}-{connection_number(snapshot.details)}-{self._input_clears}"

    def _settle_pending_inputs(self, snapshot: _Snapshot, *, now: float) -> float:
        """
        完了した入力と前の接続に送った入力を外し、実行を待つ入力 (実行中の入力の残りを含む) の秒数の見込みを返す。

        見込みは、controller の process が報告した完了で確かめる。経過した時間だけで減らすと、controller の process が
        遅れた分 (CPU の不足、長い macro の展開) が見込みに入らず、実際に溜まる入力が上限を超えていく。
        """
        connection = (snapshot.index, connection_number(snapshot.details))
        if connection != self._pending_connection:
            self._pending_inputs.clear()
            self._pending_connection = connection
        finished_at = 0.0
        if (finished := finished_input(snapshot.details)) is not None:
            finished_id, finished_at = finished
            if any(entry.macro_id == finished_id for entry in self._pending_inputs):
                while self._pending_inputs.popleft().macro_id != finished_id:
                    pass
        if not self._pending_inputs:
            return 0.0
        # 先頭の入力は、送った時刻と、その前の入力が完了した時刻の遅い方に始まる。経過した分を見込みから引くが、
        # 完了の報告が無い間は、先頭の入力の見込みより多くは引かない
        head = self._pending_inputs[0]
        started_at = max(head.sent_at, finished_at)
        elapsed = min(
            max(math.floor((now - started_at) * CYCLES_PER_SECOND), 0), head.cycles
        )
        pending_cycles = sum(entry.cycles for entry in self._pending_inputs) - elapsed
        return pending_cycles / CYCLES_PER_SECOND

    def _refresh_from_controller(self) -> tuple[_Snapshot | None, ConnectionState]:
        """
        今の controller の nuxbt の state の写しと接続の状態を返し、接続の結果を再接続の対象・mode・error に写す。

        状態・接続先・接続の番号・pid は、別々に読むと間に切断と再接続が挟まりうるので、1 回で読んだ写しから決める。
        lock を持つどの入口もこれで読むので、watcher の周期を待たずに、応答と入力の判断が同じ写しにそろう。controller を
        外す・作り直す前にも呼び、ペアリングで接続した Switch を失わない。
        """
        if self._index is None:
            return None, ConnectionState.DISCONNECTED
        details = self._nx.state[self._index].copy()
        # ペアリングの待ち受けは作るたびに新しい controller なので、最初の接続先が記録されていれば、この待ち受けに最初に
        # 接続した Switch。接続した直後に切断されても対象を覚えるよう、connected を見たときに限らない
        paired = details.get("first_connection")
        if self._mode is ConnectionMode.PAIRING and paired:
            logger.info("paired with %s; reconnecting to it from now on", paired)
            self._switch_address = paired
            self._mode = ConnectionMode.RECONNECT
        state = _connection_state(details, target=self._switch_address)
        # 失敗の理由は作り直した後も接続するまで残し、再接続の試行の間隔は接続するまで延ばし続ける
        if state is ConnectionState.CONNECTED:
            self._error = None
            self._reconnect_retry_interval = MIN_RETRY_INTERVAL
        elif state is ConnectionState.CRASHED:
            self._error = _crash_reason(details)
        return _Snapshot(self._index, details), state

    def _has_link_key(self, address: str) -> bool:
        """
        こちらから ``address`` の Switch へ接続したときに認証できる link key があるか。API が使うアダプタでペアリングして
        この API が残した key か、BlueZ が保存した key。

        :raises AdapterUnavailableError: bluetoothd に問い合わせられないか、アダプタが無い
        """
        # アダプタを問い合わせるのは、この API が key を持つときだけ。持たない Switch では、アダプタが無くても判断できる
        paired = self._link_keys.get(address)
        if paired is not None and paired.adapter_address == find_adapter().address:
            return True
        return is_bonded(address)

    def _link_key_for(
        self, address: str, *, adapter_address: str
    ) -> mgmt.LinkKey | None:
        """``address`` の Switch との、``adapter_address`` のアダプタでのペアリングで残した link key。"""
        paired = self._link_keys.get(address)
        if paired is None or paired.adapter_address != adapter_address:
            return None
        return paired.key

    def _attach(self, *, reconnect_address: str | None) -> None:
        self._detach()
        # 待ち受けと、作り終えられなかったとき (アダプタを使えない等) は、RETRY_INTERVAL の後に作り直す
        retry_interval = self._retry_interval
        try:
            adapter = self._adapter = find_adapter()
            if (target := self._switch_address) is not None:
                # 前の接続 (ACL) が残っていると、Switch は張り直した HID の接続で handshake をせず、入力を受け付けない
                mgmt.disconnect(adapter.index, address=target)
                if reconnect_address is not None:
                    time.sleep(_DELAY_AFTER_DISCONNECT)
                # Switch は、こちらからの接続にも待ち受けへの接続にも、覚えている key で認証を求める。kernel はペアリングした
                # 接続が切れると key を消し、bluetoothd は起動すると kernel の key の一覧を置き換えるので、残した key を戻す。
                # 前の接続を切る前に戻すと、その接続の後始末で kernel が消す
                if (
                    key := self._link_key_for(target, adapter_address=adapter.address)
                ) is not None:
                    mgmt.load_link_key(adapter.index, address=target, key=key)
            self._index = self._nx.create_controller(
                PRO_CONTROLLER,
                adapter_path=adapter.path,
                reconnect_address=reconnect_address,
            )
            if reconnect_address is not None:
                retry_interval = self._reconnect_retry_interval
                self._reconnect_retry_interval = min(
                    retry_interval * 2, self._retry_interval
                )
        except AdapterUnavailableError as e:
            self._error = str(e)
            raise
        finally:
            # 次に作り直すのは、作り終えてから retry_interval の後。作成に長くかかっても (bluetoothd が応答しない等)、
            # 作り直しの間に要求が lock を取れる時間を残す
            self._next_retry = time.monotonic() + retry_interval

    def _detach(self) -> None:
        if self._index is None:
            return
        self._nx.remove_controller(self._index)
        self._index = None

    def _save_target(self) -> None:
        if self._target_file is None:
            return
        # pairing は stopped として残す。起動し直した後まで、接続した Switch を対象にする待ち受けを開かず、ペアリングを
        # 始める前の対象への入力も始めない
        mode = (
            ConnectionMode.STOPPED
            if self._mode is ConnectionMode.PAIRING
            else self._mode
        )
        self._target_file.save(
            _SavedTarget(
                switch_address=self._switch_address,
                mode=mode,
                link_key=self._link_keys.get(self._switch_address)
                if self._switch_address is not None
                else None,
            )
        )

    def _receive_link_keys(self) -> None:
        try:
            for event in self._link_key_events:
                with self._lock:
                    self._apply_link_key_event(event)
        except Exception:
            # 受け取れないまま動き続けると、次にペアリングした Switch へ再接続できなくなる
            logger.critical(
                "cannot receive link keys; exiting so that systemd restarts the API",
                exc_info=True,
            )
            os._exit(1)

    def _apply_link_key_event(self, event: mgmt.LinkKeyEvent) -> None:
        # ほかのアダプタの key は、そのアダプタでしか使えない
        adapter = self._adapter
        if adapter is None or event.adapter_index != adapter.index:
            return
        if event.key is not None:
            # ペアリングでは、接続した Switch を再接続の対象にするより先に key が届くので、相手によらず受け取る
            logger.info("received the link key for %s", event.address)
            self._link_keys[event.address] = _PairedKey(
                adapter_address=adapter.address, key=event.key
            )
            return
        # bluetoothd は一時のペアリングの接続が切れると、kernel の key を消す (Unpair Device)。その前に API が key を戻して
        # いたら消されるので、戻し直す。kernel は key を持っていたときだけ知らせる
        key = self._link_key_for(event.address, adapter_address=adapter.address)
        if event.address != self._switch_address or key is None:
            return
        try:
            mgmt.load_link_key(adapter.index, address=event.address, key=key)
        except AdapterUnavailableError as e:
            logger.warning(
                "cannot restore the link key for %s again: %s", event.address, e
            )

    def _watch(self) -> None:
        while not self._stopped.wait(1):
            try:
                with self._lock:
                    # 周期の待ちを終えた直後に close() が始まったときは、外される controller を作り直さずに終える
                    if self._stopped.is_set():
                        return
                    self._tick()
            except AdapterUnavailableError as e:
                # 次に試すのは RETRY_INTERVAL の後
                logger.warning("cannot connect to the Switch: %s", e)
            except Exception:
                # 想定外の例外の後は nuxbt の process や共有の state が壊れていて、自動の再接続を続けられない。
                # 非 0 で終了し、systemd に API ごと起動し直させる (unit の Restart=on-failure)。
                logger.critical(
                    "controller watcher failed; exiting so that systemd restarts the API",
                    exc_info=True,
                )
                os._exit(1)
            # watcher が回っていることを systemd に伝える。lock の待ちや nuxbt の呼び出しで止まると届かなくなり、
            # unit の WatchdogSec を過ぎると systemd が API を起動し直す。送れなかった 1 回は次の周期で送り直し、
            # 送れないまま WatchdogSec を過ぎたときも systemd が起動し直す
            try:
                systemd.notify("WATCHDOG=1")
            except OSError:
                logger.exception("cannot notify systemd")

    def _tick(self) -> None:
        if exited := self._nx.exited_processes():
            raise RuntimeError(f"nuxbt processes exited: {', '.join(exited)}")
        snapshot, state = self._refresh_from_controller()
        now = time.monotonic()
        # 作り直した controller は、前の controller と同じ状態でも、作り直した後から時間を数える
        changed = (self._index, state) != self._observed
        if changed:
            self._observed = (self._index, state)
            self._observed_since = now
        # file には今の対象と mode を写す (ペアリングで接続した Switch と、最初の起動で SWITCH_ADDRESS から決めた対象を含む)
        self._save_target()
        if state is ConnectionState.CONNECTED:
            return
        if state is ConnectionState.CRASHED and changed:
            logger.error("controller %d stopped: %s", self._index, self._error)
        if (
            snapshot is not None
            and state is ConnectionState.CONNECTING
            and _peer_is_other_switch(snapshot.details, target=self._switch_address)
        ):
            # 待ち受けを塞がないよう、RETRY_INTERVAL を待たずに切る。bluetoothd に問い合わせられないときも切り、
            # 作り直すのは問い合わせられるようになってから (下の再接続の経路) にする
            logger.warning(
                "%s connected instead of %s; disconnecting it",
                snapshot.details["last_connection"],
                self._switch_address,
            )
            self._detach()
            target = self._switch_address
            bonded = target is not None and self._has_link_key(target)
            self._attach(reconnect_address=target if bonded else None)
            return
        self._retry_connection(state, now=now)

    def _retry_connection(self, state: ConnectionState, *, now: float) -> None:
        if self._mode is ConnectionMode.STOPPED or now < self._next_retry:
            return
        if self._mode is ConnectionMode.PAIRING:
            if state is not ConnectionState.CONNECTING:
                logger.info("waiting for a Switch to pair")
                self._attach(reconnect_address=None)
            return
        # 試行に失敗して待ち受けに移ったばかりなら、本体からの接続を受けられるよう、作り直す間隔の下限が過ぎるまで作り直さない。
        # 試行に時間がかかると、作ったときから数えた次の試行の時刻を、待ち受けに移る前に過ぎている
        just_started_listening = (
            state is ConnectionState.CONNECTING
            and now - self._observed_since < MIN_RETRY_INTERVAL
        )
        if (
            self._switch_address is None
            or just_started_listening
            or (
                state is ConnectionState.RECONNECTING
                and now - self._observed_since < _RECONNECTING_TIMEOUT
            )
        ):
            return
        # bluetoothd に問い合わせられないときも、次に試すのは retry_interval の後にする
        self._next_retry = now + self._retry_interval
        if self._has_link_key(self._switch_address):
            logger.info("reconnecting to %s", self._switch_address)
            self._attach(reconnect_address=self._switch_address)
        elif state is not ConnectionState.CONNECTING:
            # link key が無い相手には、こちらから接続しても認証できないので、待ち受けを作って本体からの再接続を待つ。
            # 待ち受け (connecting) の間は、作り直すと本体からの接続を受けられない時間ができるので、そのまま続ける。
            logger.info("waiting for %s to reconnect", self._switch_address)
            self._attach(reconnect_address=None)
