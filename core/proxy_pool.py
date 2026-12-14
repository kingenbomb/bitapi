"""号池代理的管理视图和检测结果；地址中不回传用户凭据。"""
import time
from urllib.parse import urlsplit

from core import account_management


def catalog(db):
    with db._conn() as c:
        items = {}
        for row in c.execute("""SELECT p.id,p.name,p.enabled,p.url,i.region,i.exit_ip,i.expires_at,i.created_at,
                i.checked_at,i.ok,i.latency_ms,i.http_status,i.message FROM pool_proxies p
                LEFT JOIN pool_proxy_info i ON i.proxy_id=p.id ORDER BY p.id DESC"""):
            item = dict(row)
            address = urlsplit(item.pop("url"))
            item.update(address=address.netloc.rsplit("@", 1)[-1], authenticated=address.username is not None,
                        protocol=address.scheme, references=[])
            items[row["id"]] = item
        for ref in c.execute("SELECT id, channel,status,proxy_id FROM accounts WHERE proxy_id IS NOT NULL ORDER BY id"):
            if ref["proxy_id"] in items:
                items[ref["proxy_id"]]["references"].append(dict(ref))
        return list(items.values())


def check(db, proxy):
    report = account_management.test_proxy(proxy)
    with db._conn() as c:
        c.execute("""INSERT INTO pool_proxy_info(proxy_id,checked_at,ok,latency_ms,http_status,message)
            SELECT id,?,?,?,?,? FROM pool_proxies WHERE id=? AND url=?
            ON CONFLICT(proxy_id) DO UPDATE SET checked_at=excluded.checked_at,ok=excluded.ok,
            latency_ms=excluded.latency_ms,http_status=excluded.http_status,message=excluded.message""",
            (int(time.time()), report["ok"], report.get("latency_ms"), report.get("http_status"),
             report.get("message"), proxy["id"], proxy["url"]))
    return report


def save(db, req):
    urls = []
    for n, line in enumerate(req.urls, 1):
        try:
            urls.append(account_management.normalize_proxy_url(line))
        except ValueError as exc:
            raise ValueError(f"第 {n} 行代理格式无效") from exc
    if req.id and len(urls) > 1 or not req.id and not urls:
        raise ValueError("请检查代理地址数量")
    if len(set(urls)) != len(urls):
        raise ValueError("列表中存在重复地址")
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        ids = []
        for i, url in enumerate(urls or [None], 1):
            name = req.name
            if len(urls) > 1 and name:
                name += f" {i}"
            if req.id:
                old = c.execute("SELECT url FROM pool_proxies WHERE id=?", (req.id,)).fetchone()
                if not old:
                    raise LookupError("该代理已移除")
                pid = req.id
                if url and old["url"] != url:
                    c.execute("""UPDATE pool_proxy_info SET checked_at=NULL,ok=NULL,latency_ms=NULL,
                        http_status=NULL,message=NULL WHERE proxy_id=?""", (pid,))
                c.execute("UPDATE pool_proxies SET name=?,url=COALESCE(?,url),enabled=? WHERE id=?",
                          (name or f"代理 {pid}", url, req.enabled, pid))
            else:
                pid = c.execute("INSERT INTO pool_proxies(name,url,enabled) VALUES(?,?,?)",
                                (name, url, req.enabled)).lastrowid
                if not name:
                    c.execute("UPDATE pool_proxies SET name=? WHERE id=?", (f"代理 {pid}", pid))
            c.execute("""INSERT INTO pool_proxy_info(proxy_id,region,exit_ip,expires_at,created_at)
                VALUES(?,?,?,?,?) ON CONFLICT(proxy_id) DO UPDATE SET region=excluded.region,
                exit_ip=excluded.exit_ip,expires_at=excluded.expires_at""",
                (pid, req.region, str(req.exit_ip) if req.exit_ip else None, req.expires_at,
                 None if req.id else int(time.time())))
            ids.append(pid)
        return ids
