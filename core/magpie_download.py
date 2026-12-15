"""Bounded npm transfers and the single worker's live install status."""
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPException
import re
import threading
import time
import urllib.error
import urllib.request

NPM = "https://registry.npmjs.org/"
MIRROR = "https://registry.npmmirror.com/"
_PART = 512 * 1024
_BUFFER = 64 * 1024


class PackageError(ValueError):
    pass


class SourceUnavailable(PackageError):
    """A read or connection failure, as opposed to an invalid package."""


class InstallProgress:
    def __init__(self, package, version, mirror=False):
        self.package = package
        self.version = version
        self.mirror = mirror
        self._lock = threading.Lock()
        self._started = time.monotonic()
        self._stage = "resolve"
        self._source = ""
        self._received = self._retries = 0
        self._total = self._since = None
        self._last = self._started

    def stage(self, stage):
        with self._lock:
            self._stage = stage

    def connecting(self, mirror, community=False, github=False):
        with self._lock:
            self._stage = "connect"
            self._source = "github" if github else "community" if community else "npmmirror" if mirror else "npm"
            self._received = 0
            self._total = self._since = None
            self._last = time.monotonic()

    def receiving(self, total):
        with self._lock:
            self._stage = "download"
            self._total = total
            self._last = self._since = time.monotonic()

    def advance(self, size):
        with self._lock:
            self._received += size
            self._last = time.monotonic()

    def retry(self):
        with self._lock:
            self._retries += 1

    def snapshot(self):
        with self._lock:
            now = time.monotonic()
            duration = now - self._since if self._since is not None else 0
            rate = int(self._received / duration) if duration >= 0.25 and self._stage == "download" else 0
            return {"package": self.package, "version": self.version, "stage": self._stage,
                    "source": self._source, "fallback": self.mirror and self._source == "npm",
                    "received": self._received, "total": self._total, "bytes_per_second": rate,
                    "retries": self._retries, "elapsed": int(now - self._started), "idle": int(now - self._last)}


class _Redirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if req.full_url.startswith(MIRROR) and newurl.startswith("https://cdn.npmmirror.com/packages/"):
            return super().redirect_request(req, fp, code, msg, headers, newurl)
        raise PackageError("插件源发生重定向，已停止下载")


def _open(url, span=None):
    headers = {"User-Agent": "bit-api/plugin-market", "Accept-Encoding": "identity"}
    if span:
        headers["Range"] = f"bytes={span[0]}-{span[1] - 1}"
    try:
        req = urllib.request.Request(url, headers=headers)
        return urllib.request.build_opener(_Redirects()).open(req, timeout=9 if span else 15)
    except urllib.error.HTTPError as exc:
        exc.close()
        if span and not span[0] and exc.code == 416:
            return _open(url)
        if exc.code == 404 and url.startswith("https://codeload.github.com/"):
            raise PackageError("GitHub 归档不可用，请核对仓库和提交版本") from None
        if exc.code == 404:
            raise PackageError("未找到对应的 npm 包或版本，请核对包名或稍后再试") from None
        error = SourceUnavailable if exc.code in (502, 503, 504) else PackageError
        raise error(f"插件源暂不可用（HTTP {exc.code}）") from None
    except (OSError, HTTPException):
        raise SourceUnavailable("连接插件源失败，请检查服务端网络后重试") from None


def _content_length(response, limit):
    value = response.headers.get("Content-Length")
    if value is None:
        return None
    if not re.fullmatch(r"\d{1,12}", value) or int(value) > limit:
        raise PackageError("插件源返回的数据超过大小限制")
    return int(value)


def _range(response, start, stop, limit, expected=None):
    match = re.fullmatch(r"bytes (\d{1,12})-(\d{1,12})/(\d{1,12})", response.headers.get("Content-Range", ""))
    if response.status != 206 or not match:
        raise PackageError("插件源没有返回请求的分段")
    first, last, total = map(int, match.groups())
    if (not 0 < total <= limit or first != start or last != min(stop, total) - 1 or
            expected is not None and total != expected or
            _content_length(response, limit) not in (None, last + 1 - first)):
        raise PackageError("插件下载分段大小不符，请重试")
    return total


def _read(response, out, stop, progress):
    while len(out) < stop:
        block = response.read1(min(_BUFFER, stop - len(out)))
        if not block:
            break
        out.extend(block)
        progress.advance(len(block))


def _archive(url, limit, progress):
    # The first request both discovers the size and transfers the first part.
    # A server that ignores Range returns the entire archive in the same request.
    with _open(url, (0, _PART)) as first:
        if first.status == 200:
            size = _content_length(first, limit)
            progress.receiving(size)
            data = bytearray()
            _read(first, data, limit + 1, progress)
            if len(data) > limit:
                raise PackageError("插件源返回的数据超过大小限制")
            if size is not None and len(data) != size:
                raise SourceUnavailable("插件下载中断")
            return bytes(data)
        total = _range(first, 0, _PART, limit)
        progress.receiving(total)
        stopped = threading.Event()

        def part(start):
            stop = min(start + _PART, total)
            out = bytearray()
            for attempt in range(2):
                if stopped.is_set():
                    return b""
                offset = start + len(out)
                try:
                    with first if not start and not attempt else _open(url, (offset, stop)) as response:
                        _range(response, offset, stop, limit, total)
                        _read(response, out, stop - start, progress)
                    if len(out) == stop - start:
                        return bytes(out)
                except (SourceUnavailable, OSError, HTTPException):
                    pass
                if not attempt:
                    progress.retry()
            stopped.set()
            raise PackageError("插件分段下载中断，续传失败，请重试")

        if total <= _PART:
            return part(0)
        with ThreadPoolExecutor(max_workers=4, thread_name_prefix="npm") as pool:
            return b"".join(pool.map(part, range(0, total, _PART)))


def download(url, limit, progress=None):
    if progress is None:
        try:
            with _open(url) as response:
                _content_length(response, limit)
                data = response.read(limit + 1)
        except (OSError, HTTPException):
            raise SourceUnavailable("连接插件源失败，请检查服务端网络后重试") from None
        if len(data) > limit:
            raise PackageError("插件源返回的数据超过大小限制")
        return data
    mirror = url.startswith(MIRROR)
    for attempt in range(2):
        progress.connecting(mirror, url.startswith("https://raw.githubusercontent.com/magpie-community/plugins/dist/"),
                            url.startswith("https://codeload.github.com/"))
        try:
            return _archive(url, limit, progress)
        except (SourceUnavailable, OSError, HTTPException):
            if mirror or attempt:
                raise SourceUnavailable("下载插件失败，请检查服务端网络后重试") from None
            progress.retry()
