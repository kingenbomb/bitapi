"""Render a plugin's bundled HTML in an opaque-origin iframe, never on the portal origin."""
import base64
from datetime import datetime
from html import escape
from html.parser import HTMLParser
import json
from urllib.parse import unquote, urlsplit

from core.clock import day_start, SITE_TZ
from core.magpie_packages import PackageError
from core.usage_reports import USAGE_SNAPSHOT_SQL

_TYPES = {".js":"text/javascript", ".mjs":"text/javascript", ".css":"text/css",
          ".svg":"image/svg+xml", ".jpg":"image/jpeg", ".png":"image/png", ".webp":"image/webp"}
_CSP = ("default-src 'none'; script-src data:; style-src data: 'unsafe-inline'; "
        "img-src data:; font-src data:; form-action 'none'; base-uri 'none'; connect-src 'none'")
_BRIDGE = """
const seed = SEED;
const theme = {lang:"zh", dark:seed.dark, theme:seed.dark?"dark":"light"};
document.documentElement.style.colorScheme=theme.theme;
let settings=seed.options;
globalThis.magpie = {
  ready:Promise.resolve(theme),onTheme:fn=>{fn(theme);return ()=>{};},
  read:async (what,{period="today"}={})=>{
    if(what!=="usage:summary" || !seed.summary[period]) throw Error("Permission unavailable");
    return seed.summary[period];
  },
  options:{get:async()=>settings,set:async next=>{
    if (!next || typeof next!=="object" || Array.isArray(next)) throw Error("Invalid settings");
    settings=next;
    parent.postMessage({type:"bit-api.page-options",options:next},"*");
    return settings;
  }}
};
"""


def _uri(mime, data):
    return "data:"+mime+";base64,"+base64.b64encode(data).decode()


def _summary(db):
    # Read each log once. As in the portal, input includes cached tokens when known.
    today = day_start()
    starts = {"today": today, "7d": today - 6 * 86400, "30d": today - 29 * 86400}
    fields = ("calls", "errors", "input", "output", "cacheRead", "cost")
    with db._conn() as c:
        buckets = c.execute(f"""
            SELECT model, CASE WHEN created_at>=? THEN 0 WHEN created_at>=? THEN 1 ELSE 2 END AS age,
                   count(*) calls,
                   sum(CASE WHEN COALESCE(json_extract(snap,'$.end_reason'),'done')='done'
                            THEN 0 ELSE 1 END) errors,
                   sum(COALESCE(json_extract(snap,'$.total_ctx'),input_tokens,0)) input,
                   COALESCE(sum(output_tokens),0) output,
                   COALESCE(sum(json_extract(snap,'$.cache_read_tokens')),0) cacheRead,
                   COALESCE(sum(actual_cost),0) cost
            FROM (SELECT model, created_at, input_tokens, output_tokens, actual_cost,
                         {USAGE_SNAPSHOT_SQL} snap FROM usage_logs WHERE created_at>=?)
            GROUP BY model, age""", tuple(starts.values())).fetchall()
    out = {}
    for age, (period, since) in enumerate(starts.items()):
        by_model = {}
        for row in buckets:
            if row["age"] <= age:
                model = row["model"]
                item = by_model.setdefault(model, {"model": model, **dict.fromkeys(fields, 0)})
                for key in fields:
                    item[key] += row[key]
        rows = sorted(by_model.values(), key=lambda r: -r["calls"])
        totals = {key: sum(r[key] for r in rows) for key in fields}
        out[period] = {**totals, "models": rows, "since": datetime.fromtimestamp(since, SITE_TZ).isoformat()}
    return out


class _Document(HTMLParser):
    def __init__(self, folder):
        super().__init__(convert_charrefs=False)
        self.folder = folder
        self.parts = []
        self.bytes = 0

    def resource(self, value):
        if value.startswith(("data:", "#")):
            return value
        loc = urlsplit(value)
        if loc.scheme or loc.netloc:
            return ""
        path = self.folder / unquote(loc.path)
        if path.resolve() != path or not path.is_relative_to(self.folder):
            raise PackageError("页面引用了目录外的资源")
        if not path.is_file() or path.suffix not in _TYPES:
            return ""
        self.bytes += path.stat().st_size
        if self.bytes > 8 << 20:
            raise PackageError("页面资源超过 8 MiB")
        return _uri(_TYPES[path.suffix], path.read_bytes())

    def handle_starttag(self, tag, attrs):
        if tag == "base" or (tag == "meta" and "http-equiv" in dict(attrs)):
            return
        output = []
        for name, value in attrs:
            if value is None:
                output.append(name)
                continue
            if (name == "src" or (name == "href" and tag == "link")):
                if tag == "script" and value.removeprefix("./") == "_magpie/bridge.js":
                    value = _uri("text/javascript", b"")
                else:
                    value = self.resource(value)
            output.append(name+'="'+escape(value,quote=True)+'"')
        self.parts.append("<"+tag+" "+" ".join(output)+">")

    def handle_endtag(self, tag):
        self.parts.append("</"+tag+">")

    def handle_data(self, data):
        self.parts.append(data)

    def handle_entityref(self, name):
        self.parts.append("&"+name+";")

    def handle_charref(self, name):
        self.parts.append("&#"+name+";")


def document(folder, file, *, db=None, options=None, permissions=(), dark=False):
    html = folder / file
    if (not file or not html.is_relative_to(folder) or html.resolve()!=html or not html.is_file()
            or html.suffix.lower() not in (".htm", ".html") or html.stat().st_size > 2 << 20):
        raise PackageError("无法读取扩展的 HTML 入口")
    parser = _Document(html.parent)
    try:
        parser.feed(html.read_text("utf-8"))
        parser.close()
    except (ValueError, OSError):
        raise PackageError("页面资源无效") from None
    seed = {"summary":_summary(db) if db and "usage:summary" in permissions else {},
            "options":options or {}, "dark":bool(dark)}
    bridge = _uri("text/javascript", _BRIDGE.replace("SEED", json.dumps(seed)).encode())
    return ('<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="'
            +_CSP+'"><script src="'+bridge+'"></script>'+"".join(parser.parts))
