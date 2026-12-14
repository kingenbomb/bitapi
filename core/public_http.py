"""Public HTTP(S) transport with pinned DNS and no proxies or redirects."""
import http.client
import ipaddress
import json
import socket
import urllib.request


def _public_socket(host, port, timeout):
    """解析一次并连接到已校验的数值地址，避免二次 DNS 查询产生重绑定。"""
    addresses = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    for _family, _kind, _proto, _canon, sockaddr in addresses:
        ip = ipaddress.ip_address(sockaddr[0])
        ip = ip.ipv4_mapped if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped else ip
        if not ip.is_global or ip.is_multicast:
            raise ValueError("endpoint must resolve to public addresses")
    error = None
    for _family, _kind, _proto, _canon, sockaddr in addresses:
        try:
            return socket.create_connection((sockaddr[0], port), timeout)
        except OSError as exc:
            error = exc
    raise error or ValueError("endpoint has no address")


class _PublicHTTPConnection(http.client.HTTPConnection):
    def connect(self):
        self.sock = _public_socket(self.host, self.port, self.timeout)


class _PublicHTTPSConnection(http.client.HTTPSConnection):
    def connect(self):
        sock = _public_socket(self.host, self.port, self.timeout)
        try:
            self.sock = self._context.wrap_socket(sock, server_hostname=self.host)
        except BaseException:
            sock.close()
            raise


class _PublicHTTPHandler(urllib.request.HTTPHandler):
    def http_open(self, req):
        return self.do_open(_PublicHTTPConnection, req)


class _PublicHTTPSHandler(urllib.request.HTTPSHandler):
    def https_open(self, req):
        return self.do_open(_PublicHTTPSConnection, req)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, _fp, code, msg, headers, _newurl):
        # 签名由 urllib 的基类定死(它按位置调),用不到的参数加下划线标明是刻意不用
        raise ValueError("endpoint redirects are not allowed")


opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
    _PublicHTTPHandler(), _PublicHTTPSHandler(), _NoRedirect())


def post_json_response(request):
    with opener.open(request, timeout=8) as response:
        result = json.loads(response.read(65536))
        if not isinstance(result, dict):
            raise ValueError("invalid provider response")
        return result
