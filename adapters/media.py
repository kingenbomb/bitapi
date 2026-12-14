"""显式启用的同步图片、视频和语音渠道。每次生成只提交一次。"""
import json
import urllib.error
import urllib.request

from adapters.openai_compat import OpenAICompatAdapter, UpstreamError
from core.adapter import BILL_PER_REQUEST


class MediaAdapter(OpenAICompatAdapter):
    capabilities = []
    streaming = False

    def supports_chat(self, model):
        return False

    def supports_images(self, model):
        return self.kind == "image" and model in self.models

    def _submit(self, account, body, accept):
        payload = {**body, "model": self.upstream_model(body["model"])}
        headers = {**self._headers(self._api_key(account)), "Accept": accept}
        request = urllib.request.Request(self._url(), data=json.dumps(payload).encode(), headers=headers, method="POST")
        slot = self._acquire_slot(account)
        try:
            try:
                response = self._open(request, self._timeout())
            except urllib.error.HTTPError as exc:
                exc.close()
                raise UpstreamError(exc.code, "上游拒绝了媒体请求") from exc
            try:
                return response.read(), response.headers.get("Content-Type", "").split(";")[0].lower()
            finally:
                response.close()
        finally:
            self._release_slot(slot)


class ImageAdapter(MediaAdapter):
    kind = "image"
    billing_mode = BILL_PER_REQUEST

    def images(self, acct, body):
        data, _ = self._submit(acct, body, "application/json")
        result = json.loads(data)
        if not isinstance(result, dict) or not result.get("data") or not isinstance(result["data"], list) or not all(
                isinstance(i, dict) and (i.get("url") or i.get("b64_json")) for i in result["data"]):
            raise UpstreamError(502, "上游没有返回图片")
        return result


class VideoAdapter(MediaAdapter):
    kind = "video"
    billing_mode = BILL_PER_REQUEST

    def video(self, acct, body):
        data, _ = self._submit(acct, body, "application/json")
        result = json.loads(data)
        if not isinstance(result, dict) or not result.get("data") or not isinstance(result["data"], list) or not all(
                isinstance(i, dict) and (i.get("url") or i.get("b64_json")) for i in result["data"]):
            raise UpstreamError(502, "上游未同步返回视频，请核对任务状态，勿重复提交")
        return result


class SpeechAdapter(MediaAdapter):
    kind = "speech"
    billing_mode = BILL_PER_REQUEST

    def speech(self, acct, body):
        data, mime = self._submit(acct, body, "audio/*")
        if not data or not mime.startswith("audio/"):
            raise UpstreamError(502, "上游没有返回可播放的音频")
        return data, mime
