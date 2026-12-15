"""One lazily started worker per trusted provider. No listening socket or database handle."""
import itertools
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import threading
import time

from adapters.openai_compat import UpstreamError
from core.account_runtime import bounded_timeout

_WORKER = Path(__file__).with_name("provider_worker.py")
_MAX_ACTIVE = 128


class _Worker:
    def __init__(self, script, launch):
        # Do not forward the platform secrets, admin tokens, or proxy environment.
        env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "TEMP", "TMP") if k in os.environ}
        args = launch(script) if launch else [sys.executable, "-I", "-B", "-u", str(_WORKER), str(script)]
        self.process = subprocess.Popen(
            args,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            env=env, cwd=script.parent, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        self.lock = threading.Lock()
        self.write_lock = threading.Lock()
        self.pending = {}
        self.ids = itertools.count()
        self.retired = False
        threading.Thread(target=self._read, name="provider-replies", daemon=True).start()

    def _read(self):
        try:
            for line in self.process.stdout:
                frame = json.loads(line)
                if not isinstance(frame, dict) or type(frame.get("id")) is not int:
                    break
                with self.lock:
                    inbox = self.pending.get(frame["id"])
                    if inbox is None:
                        continue
                    # Reserve the final slot for an error or worker exit. Only this thread writes.
                    if inbox.qsize() >= inbox.maxsize - 1:
                        self.pending[frame["id"]] = None
                        inbox.put_nowait({"error": 503, "message": "插件响应积压", "cancel": True})
                    else:
                        inbox.put_nowait(frame)
        except (OSError, ValueError, RecursionError):
            pass  # Invalid worker output ends this worker, never log raw lines or credentials.
        finally:
            with self.lock:
                self.retired = True
                for inbox in self.pending.values():
                    if inbox is not None:
                        inbox.put_nowait({"error": 502, "message": "插件进程已退出"})
            self.process.stdout.close()
            self._close()

    def _write(self, data):
        packet = json.dumps(data, ensure_ascii=False, separators=(",", ":")).encode() + b"\n"
        try:
            with self.write_lock:
                self.process.stdin.write(packet)
                self.process.stdin.flush()
        except (OSError, ValueError):
            raise UpstreamError(502, "插件进程不可用") from None

    def _close(self):
        with self.write_lock:
            try:
                self.process.stdin.close()
            except OSError:
                # Windows may report EINVAL while flushing a pipe whose child has exited.
                if self.process.poll() is None:
                    raise
        try:
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()

    def retire(self):
        with self.lock:
            self.retired = True
            idle = not self.pending
        if idle:
            self._close()

    def reserve(self):
        with self.lock:
            if self.retired:
                raise UpstreamError(503, "插件正在停止")
            if len(self.pending) >= _MAX_ACTIVE:
                raise UpstreamError(503, "插件并发已满")
            ident = next(self.ids)
            inbox = self.pending[ident] = queue.Queue(maxsize=512)
            return ident, inbox

    def exchange(self, ident, inbox, request, on_chunk, on_auth):
        finished = False
        try:
            self._write({"id": ident, "request": request})
            while True:
                try:
                    frame = inbox.get(timeout=bounded_timeout(request["timeout"] + 2))
                except queue.Empty:
                    # A plugin may ignore cancellation and leave its event loop
                    # blocked. Drain its other requests on the old process only.
                    self.retire()
                    raise UpstreamError(504, "插件响应超时") from None
                if "auth" in frame:
                    if not on_auth:
                        raise UpstreamError(502, "插件无法更新账号")
                    on_auth(frame["auth"])
                    continue
                if "chunk" in frame:
                    on_chunk(frame["chunk"])
                    continue
                finished = not frame.get("cancel")
                if "error" in frame:
                    raise UpstreamError(frame["error"], frame["message"])
                return frame["result"]
        finally:
            with self.lock:
                self.pending.pop(ident, None)
                close = self.retired and not self.pending
            if not finished and not close:
                try:
                    self._write({"cancel": ident})
                except UpstreamError:
                    pass
            if close:
                self._close()


class ProviderHost:
    """Stop accepting work immediately on disable. Keep existing streams on their worker."""

    def __init__(self, filename, *, launch=None):
        self.script = Path(filename) if launch else Path(__file__).resolve().parents[1] / "plugins" / filename
        self.launch = launch
        self.lock = threading.Lock()
        self.enabled = False
        self.worker = None
        self.active = self.calls = self.errors = 0
        self.last_ms = self.last_error = None

    def configure(self, enabled, *, restart=False):
        old = None
        with self.lock:
            self.enabled = enabled
            if not enabled or restart:
                old, self.worker = self.worker, None
        if old:
            old.retire()

    def stats(self):
        with self.lock:
            return {"running": bool(self.worker and not self.worker.retired),
                    "active": self.active, "calls": self.calls, "errors": self.errors,
                    "last_ms": self.last_ms, "last_error": self.last_error}

    def call(self, request, on_chunk=None, *, on_auth=None):
        with self.lock:
            if not self.enabled:
                raise UpstreamError(503, "反代插件未启用")
            if not self.worker or self.worker.retired:
                try:
                    self.worker = _Worker(self.script, self.launch)
                except OSError:
                    raise UpstreamError(503, "无法启动插件进程") from None
            worker = self.worker
            ident, inbox = worker.reserve()
            self.active += 1
            self.calls += 1
        started = time.monotonic()
        try:
            return worker.exchange(ident, inbox, request, on_chunk, on_auth)
        except UpstreamError as exc:
            with self.lock:
                self.errors += 1
                self.last_error = "插件调用失败" if request.get("auth") else str(exc)
            raise
        finally:
            with self.lock:
                self.active -= 1
                self.last_ms = round(1000 * (time.monotonic() - started))
