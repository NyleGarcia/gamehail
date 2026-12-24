"""Calling the engine without the Qt thread ever waiting for its answer."""

from __future__ import annotations

import logging
import threading
from collections.abc import Callable
from queue import SimpleQueue

from PyQt6 import QtCore

from ..engine_client import EngineClient, EngineError, EngineUnsupported

log = logging.getLogger(__name__)


def explain(exc: Exception) -> str:
    """Why a call failed, as part of a sentence."""
    if isinstance(exc, EngineUnsupported):
        return "this engine cannot do that yet"
    return str(exc) or type(exc).__name__


class Jobs(QtCore.QObject):
    """Runs engine calls and brings what comes back to the Qt thread.

    With the engine in this process a call is immediate and simply made. With a socket in
    between calls go through one thread, in the order they were made; that thread starts
    with the first call. A job whose owner has been deleted meanwhile reports to nobody.
    """

    _finished = QtCore.pyqtSignal(object, object)

    def __init__(self, engine: EngineClient, parent: QtCore.QObject | None = None):
        super().__init__(parent)
        self._inline = engine.in_process
        self._queue: SimpleQueue = SimpleQueue()
        self._thread: threading.Thread | None = None
        self._finished.connect(self._deliver)

    def call(self, job: Callable, done: Callable | None = None,
             failed: Callable[[Exception], None] | None = None) -> None:
        """A quick one. `done(result)` or `failed(error)` follows on the Qt thread."""
        if self._inline:
            self._deliver(*self._outcome(job, done, failed))
            return
        if self._thread is None:
            self._thread = threading.Thread(target=self._work, name="engine-calls",
                                            daemon=True)
            self._thread.start()
        self._queue.put((job, done, failed))

    def spawn(self, job: Callable, done: Callable | None = None,
              failed: Callable[[Exception], None] | None = None) -> None:
        """One that takes seconds: on a thread of its own, begun after the calls so far."""
        def begin() -> None:
            threading.Thread(target=self._run, args=(job, done, failed), name="engine-job",
                             daemon=True).start()

        self.call(begin)

    def _work(self) -> None:
        while True:
            self._run(*self._queue.get())

    def _run(self, job, done, failed) -> None:
        outcome = self._outcome(job, done, failed)
        try:
            self._finished.emit(*outcome)
        except RuntimeError:  # the window is gone
            pass

    @staticmethod
    def _outcome(job, done, failed) -> tuple:
        try:
            return done, job()
        except EngineError as exc:
            log.info("the engine could not: %s", exc)
            return failed, exc
        except Exception as exc:  # noqa: BLE001 - must not end the thread
            log.exception("engine call failed")
            return failed, exc

    @QtCore.pyqtSlot(object, object)
    def _deliver(self, callback, value) -> None:
        if callback is not None:
            callback(value)
