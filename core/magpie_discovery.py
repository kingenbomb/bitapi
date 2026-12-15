"""Marketplace discovery. Search hits do not grant installation rights."""
from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache
import re
import threading
import time
from urllib.parse import urlencode

import config
from core import magpie_packages as pkg
from core.magpie_packages import PackageError

_RAW = "https://raw.githubusercontent.com/"
_SEARCH = "https://api.github.com/search/repositories?"
_POOL = ThreadPoolExecutor(4, thread_name_prefix="market")
_LOCK = threading.Lock()
_custom = {}
_dist = (0, {})


def sources(db):
    return (db.get_setting("magpie_sources") or []) if db else []


def change_sources(db, urls):
    """Only public raw GitHub JSON from the UI. Other origins are operator settings."""
    cleaned = []
    for url in urls:
        if (not re.fullmatch(r"https://raw\.githubusercontent\.com/[\w.-]+/[\w.-]+/[\w.-]+/(?:[\w.-]+/)*[\w.-]+\.json", url, re.ASCII)
                or {"..", "."}.intersection(url.split("/"))):
            raise PackageError("请填写 GitHub Raw 的 HTTPS 目录链接，文件须为 JSON")
        if url != pkg.REGISTRY and url not in cleaned:
            cleaned.append(url)
    for url in cleaned:
        if url not in sources(db):
            custom_catalog(url, True)
    db.set_setting("magpie_sources", cleaned)
    return cleaned


def custom_catalog(url, refresh):
    with _LOCK:
        until, rows = _custom.get(url, (0, []))
        if refresh or time.monotonic() >= until:
            rows = pkg._catalog(url)
            if len(_custom) >= 16:
                _custom.pop(next(iter(_custom)))
            _custom[url] = time.monotonic() + 900, rows
        return rows


def extra(db, refresh):
    urls = dict.fromkeys([*config.env_list("MAGPIE_MARKETS"), *sources(db)])
    rows, errors = [], []
    for index, url in enumerate(urls, 1):
        try:
            if not url.startswith("https://"):
                raise PackageError("目录地址必须使用 HTTPS")
            rows.extend({**item, "source": "custom"} for item in custom_catalog(url, refresh))
        except PackageError as exc:
            errors.append(f"自定义源 {index} · {exc}")
    return rows, errors


def community(package, version):
    """Some community packages ship only in the project's dist branch."""
    global _dist
    base = _RAW + "magpie-community/plugins/dist/"
    with _LOCK:
        until, index = _dist
        if time.monotonic() >= until:
            import json
            try:
                doc = json.loads(pkg._download(base + "index.json", 24 << 20))
            except (ValueError, RecursionError):
                raise PackageError("社区发布索引格式异常") from None
            index = doc.get("packages") if isinstance(doc, dict) else None
            if not isinstance(index, dict):
                raise PackageError("社区发布索引格式异常")
            _dist = time.monotonic() + 900, index
    try:
        record = index[package]
        version = version or record["latest"]
        release = record["versions"][version]
        manifest, integrity = release["manifest"], release["integrity"]
        name = "tgz/magpie-community-" + package.split("/")[1] + "-" + version + ".tgz"
        if (not package.startswith("@magpie-community/") or not pkg.VERSION.fullmatch(version)
                or release["file"] != name or manifest["name"] != package or manifest["version"] != version
                or not re.fullmatch(r"sha512-[A-Za-z0-9+/]{86}==", integrity)):
            raise ValueError()
    except (TypeError, ValueError, KeyError, IndexError):
        raise PackageError("社区发布仓库没有匹配的版本") from None
    return {**manifest, "dist": {"tarball": base + name, "integrity": integrity}}


def _npm(q, kind, page):
    text = {"opencode": q+" opencode", "pi": "keywords:pi-package "+q, "magpie": q+" magpie"}[kind]
    data = pkg._document(pkg.NPM + "-/v1/search?" + urlencode({"text": text, "size": 60, "from": (page-1)*60}))
    rows = []
    for result in data.get("objects", []):
        item = result.get("package", {}) if isinstance(result, dict) else {}
        if not isinstance(item, dict):
            continue
        name = item.get("name")
        if not isinstance(name, str) or not pkg.PACKAGE.fullmatch(name) or len(name) > 214:
            continue
        tags = (name + " " + str(item.get("keywords", ""))).lower()
        if not ("magpie" in tags or ("opencode" in tags and any(k in tags for k in ("plugin", "auth", "provider")))
                or ("pi-package" in tags and ("provider" in tags or "auth" in tags))):
            continue
        row = pkg._plugin_entry(name, {"summary": item.get("description")})
        rows.append({**row, "source": "npm", "version": pkg._label(item.get("version"), 80)})
    return rows, data.get("total", 0) > page*60


def _github(q, page):
    data = pkg._document(_SEARCH + urlencode({
        "q": "topic:magpie-plugin archived:false fork:false " + q, "sort": "stars", "per_page": 100, "page":page}))
    rows = []
    for hit in data.get("items", []):
        if not isinstance(hit, dict) or hit.get("archived") or hit.get("fork"):
            continue
        repo = hit.get("full_name")
        if (not isinstance(repo, str) or not re.fullmatch(r"[\w.-]+/[\w.-]+", repo, re.ASCII)
                or repo.lower().startswith("magpie-community/") or {"..", "."}.intersection(repo.split("/"))):
            continue
        row = pkg._plugin_entry("github:" + repo.lower(), {"name": hit.get("name"), "summary": hit.get("description")})
        row["kind"] = "github"
        rows.append({**row, "source": "github", "repository": "https://github.com/"+repo})
    return rows, min(data.get("total_count", 0), 1000) > page*100


@lru_cache(maxsize=64)
def _cached(q, source, bucket, page):
    return _github(q, page) if source == "github" else _npm(q, source, page)


def search(db, query, source, page):
    q = query.strip()
    if not 1 <= page <= 10:
        raise PackageError("搜索页码超出范围")
    if source == "github":
        from core import magpie_github
        parsed = magpie_github.parse(q)
        if parsed:
            return {"items": [magpie_github.lookup(*parsed)], "more": False, "error": ""}
    if not q and source != "github":
        raise PackageError("请输入关键词")
    if not re.fullmatch(r"[\w. @/+-]{0,80}", q):
        raise PackageError("请输入插件名或关键词")
    jobs = ["github"] if source == "github" else ["magpie", "opencode", "pi"]
    results = {job: _POOL.submit(_cached, q.lower(), job, int(time.monotonic()/600), page) for job in jobs}
    entries, errors, more = {}, [], False
    trusted = {} if source == "github" else {
        item["package"]: item for item in pkg.catalog(include_extensions=True, db=db)[0]}
    for job, future in results.items():
        try:
            rows, have_more = future.result()
            more = more or have_more
            for hit in rows:
                name = hit["package"]
                if job != "github":
                    if name in trusted:
                        hit = {**trusted[name], "source": "npm"}
                    elif not name.startswith("@magpie-community/"):
                        hit["blocked"] = "未加入受信任目录"
                entries.setdefault(name, hit)
        except PackageError as exc:
            if job == "github" and any(code in str(exc) for code in ("403", "429")):
                errors.append("GitHub 搜索暂时受限，仍可粘贴公开仓库链接直接安装")
            else:
                errors.append(f"{job} · {exc}")
    return {"items": list(entries.values()), "more": more and page < 10, "error": "，".join(errors)}
