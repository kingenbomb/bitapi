"""单 worker 的 SQLite 写入队列。只合并已在等待的同一连接集合的短写操作。

空闲时由调用线程直接执行，不启动后台线程，也不等凑够一批。回调只使用传入的连接，
不提交、不发布事件、不等待外部 I/O。所有调用者都在事务提交或回滚后才返回。
"""
import os
import threading
import weakref
from collections import deque
from contextvars import copy_context
from dataclasses import dataclass, field
from itertools import islice, takewhile


_FILES = weakref.WeakValueDictionary()
_LOCK = threading.Lock()
_BATCH_SIZE = 16


def writer_for(path):
    # 号池和用户库可指向同一 WAL。共享排队顺序，保留各自的连接参数。
    key = os.path.normcase(os.path.realpath(path))
    with _LOCK:
        return _FILES.setdefault(key, _Writer())


@dataclass
class _Write:
    owner: object
    action: object
    args: tuple
    ready: threading.Event = field(default_factory=threading.Event)
    context: object = field(default_factory=copy_context)
    done: bool = False
    result: object = None
    error: BaseException | None = None

    def run(self, conn):
        self.result = self.context.run(self.action, conn, *self.args)


def _commit(conn, batch):
    with conn:
        conn.execute("BEGIN IMMEDIATE")
        if len(batch) == 1:
            batch[0].run(conn)
            return
        for job in batch:
            conn.execute("SAVEPOINT gateway_item")
            try:
                job.run(conn)
            except Exception as error:
                # SQLite 若已自行回滚整个事务，不能继续或通知前面的请求成功。
                if not conn.in_transaction:
                    raise
                conn.execute("ROLLBACK TO gateway_item")
                job.error = error
            conn.execute("RELEASE gateway_item")


class _Writer:
    def __init__(self):
        self._lock = threading.Lock()
        self._pending = deque()

    def execute(self, owner, action, *args):
        job = _Write(owner, action, args)
        with self._lock:
            first = not self._pending
            self._pending.append(job)
        if not first:
            job.ready.wait()
        if not job.done:
            # 队首只执行同库、同连接配置的连续请求，不跨队列插队。
            with self._lock:
                batch = list(takewhile(lambda w: w.owner is owner,
                                       islice(self._pending, _BATCH_SIZE)))
            try:
                # 仅队首需要连接。短命流式生产线程若只是随批写入，不必单独打开 WAL。
                _commit(owner.get(), batch)
            except BaseException as error:
                for item in batch:
                    item.error = error
            finally:
                with self._lock:
                    for item in batch:
                        self._pending.popleft()
                        item.done = True
                        item.ready.set()
                    if self._pending:
                        self._pending[0].ready.set()
        if job.error is not None:
            raise job.error
        return job.result
