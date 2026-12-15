"""Trusted Messages provider. Runs in the provider worker, never opens the site DB."""
import asyncio
import json
import time


def _blocks(content):
    if isinstance(content, str):
        return [{"type": "text", "text": content}] if content else []
    result = []
    for part in content or []:
        if part["type"] == "text":
            block = {"type": "text", "text": part["text"]}
        elif part["type"] == "image_url":
            image = part["image_url"]
            url = image["url"] if isinstance(image, dict) else image
            if url.startswith("data:image/"):
                media, data = url[5:].split(";base64,", 1)
                source = {"type": "base64", "media_type": media, "data": data}
            elif url.startswith("https://"):
                source = {"type": "url", "url": url}
            else:
                raise NotImplementedError
            block = {"type": "image", "source": source}
        else:
            raise NotImplementedError
        if part.get("cache_control"):
            block["cache_control"] = part["cache_control"]
        result.append(block)
    return result


def _messages(body):
    system, messages = [], []
    for item in body["messages"]:
        role = item["role"]
        content = _blocks(item.get("content"))
        if role in ("system", "developer"):
            system.extend(content)
            continue
        if role == "tool":
            content = [{"type": "tool_result", "tool_use_id": item["tool_call_id"], "content": content}]
            role = "user"
        elif role == "assistant":
            for call in item.get("tool_calls") or []:
                if call.get("type", "function") != "function":
                    raise NotImplementedError
                fn = call["function"]
                args = fn.get("arguments") or {}
                content.append({"type": "tool_use", "id": call["id"], "name": fn["name"],
                                "input": json.loads(args) if isinstance(args, str) else args})
        elif role != "user":
            raise NotImplementedError
        if messages and messages[-1]["role"] == role:
            messages[-1]["content"].extend(content)
        else:
            messages.append({"role": role, "content": content})
    return system, messages


def payload(body, model, stream):
    if body.get("n", 1) != 1 or body.get("functions") or body.get("function_call"):
        raise NotImplementedError
    if (body.get("response_format") or {}).get("type", "text") != "text":
        raise NotImplementedError
    system, messages = _messages(body)
    limit = body.get("max_completion_tokens") or body.get("max_tokens") or 4096
    result = {"model": model, "stream": stream, "max_tokens": limit, "messages": messages}
    if system:
        result["system"] = system
    for key in ("temperature", "top_p", "top_k", "cache_control", "thinking"):
        if body.get(key) is not None:
            result[key] = body[key]
    if stop := body.get("stop"):
        result["stop_sequences"] = [stop] if isinstance(stop, str) else stop
    tools = []
    for tool in body.get("tools") or []:
        if tool.get("type", "function") != "function":
            raise NotImplementedError
        fn = tool["function"]
        definition = {"name": fn["name"], "description": fn.get("description") or "",
                      "input_schema": fn.get("parameters") or {"type": "object", "properties": {}}}
        if "strict" in fn:
            definition["strict"] = fn["strict"]
        if tool.get("cache_control"):
            definition["cache_control"] = tool["cache_control"]
        tools.append(definition)
    if tools:
        result["tools"] = tools
        choice = body.get("tool_choice") or "auto"
        if isinstance(choice, dict) and choice.get("type") == "function":
            selected = {"type": "tool", "name": choice["function"]["name"]}
        elif choice in ("auto", "none", "required"):
            selected = {"type": "any" if choice == "required" else choice}
        else:
            raise NotImplementedError
        if body.get("parallel_tool_calls") is False and selected["type"] != "none":
            selected["disable_parallel_tool_use"] = True
        result["tool_choice"] = selected
    return result


def _usage(raw):
    # Messages only counts uncached input here. Chat includes reads and writes.
    if not raw or "input_tokens" not in raw or "output_tokens" not in raw:
        return None
    fields = {"cache_read_input_tokens": "cached_tokens", "cache_creation_input_tokens": "cache_write_tokens"}
    details = {name: int(raw[key]) for key, name in fields.items() if raw.get(key) is not None}
    prompt = int(raw["input_tokens"]) + sum(details.values())
    output = int(raw["output_tokens"])
    usage = {"prompt_tokens": prompt, "completion_tokens": output, "total_tokens": prompt + output}
    if details:
        usage["prompt_tokens_details"] = details
    return usage


def _finish(reason):
    return {"tool_use": "tool_calls", "max_tokens": "length", "model_context_window_exceeded": "length",
            "end_turn": "stop", "stop_sequence": "stop", "refusal": "content_filter"}[reason]


def _function(block, arguments):
    return {"id": block["id"], "type": "function",
            "function": {"name": block["name"], "arguments": arguments}}


def completion(message, model):
    text, reasoning, calls = [], [], []
    for block in message["content"]:
        if block["type"] == "text":
            text.append(block["text"])
        elif block["type"] == "thinking":
            reasoning.append(block["thinking"])
        elif block["type"] == "tool_use":
            calls.append(_function(block, json.dumps(block["input"], ensure_ascii=False)))
        else:
            raise ValueError("unsupported response block")
    if not (any(text) or any(reasoning) or calls):
        raise ValueError("empty response")
    reply = {"role": "assistant", "content": "".join(text) or None}
    if calls:
        reply["tool_calls"] = calls
    if reasoning:
        reply["reasoning_content"] = "".join(reasoning)
    data = {"id": message["id"], "model": model, "created": int(time.time()), "object": "chat.completion",
            "choices": [{"index": 0, "finish_reason": _finish(message["stop_reason"]), "message": reply}]}
    if usage := _usage(message.get("usage")):
        data["usage"] = usage
    return data


def stream_decoder(model):
    """Convert one Messages event at a time, for HTTP lines and plugin RPC alike."""
    base = {"model": model, "object": "chat.completion.chunk", "created": int(time.time())}
    usage, blocks = {}, {}
    finish = None
    tool_index = 0
    first = True
    def push(event):
        nonlocal finish, first, tool_index
        kind = event["type"]
        delta = {}
        if kind == "ping":
            return None
        if kind == "message_start":
            message = event["message"]
            base["id"] = message["id"]
            usage.update(message.get("usage") or {})
            # The initial output count is provisional until message_delta.
            usage.pop("output_tokens", None)
            return None
        if "id" not in base or kind == "error":
            raise ValueError("invalid stream")
        if kind == "content_block_start":
            block = event["content_block"]
            index = event["index"]
            blocks[index] = {"type": block["type"]}
            if block["type"] == "tool_use":
                blocks[index].update(index=tool_index, partial=False, initial=block.get("input") or {})
                delta["tool_calls"] = [{"index": tool_index, **_function(block, "")}]
                tool_index += 1
            elif block["type"] in ("text", "thinking"):
                if value := block.get(block["type"]):
                    delta["content" if block["type"] == "text" else "reasoning_content"] = value
            else:
                raise ValueError("unsupported block")
        elif kind == "content_block_delta":
            part, current = event["delta"], blocks[event["index"]]
            if part["type"] == "text_delta":
                if part["text"]:
                    delta["content"] = part["text"]
            elif part["type"] == "thinking_delta":
                if part["thinking"]:
                    delta["reasoning_content"] = part["thinking"]
            elif part["type"] == "input_json_delta":
                current["partial"] = True
                delta["tool_calls"] = [{"index": current["index"],
                                        "function": {"arguments": part["partial_json"]}}]
            elif part["type"] != "signature_delta":
                raise ValueError("unsupported delta")
        elif kind == "content_block_stop":
            current = blocks.pop(event["index"])
            if current["type"] == "tool_use" and not current["partial"]:
                delta["tool_calls"] = [{"index": current["index"],
                                        "function": {"arguments": json.dumps(current["initial"])}}]
        elif kind == "message_delta":
            usage.update(event.get("usage") or {})
            finish = _finish(event["delta"]["stop_reason"])
        elif kind == "message_stop":
            if blocks or not finish or first:
                raise ValueError("incomplete stream")
            final = {**base, "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]}
            if measured := _usage(usage):
                final["usage"] = measured
            return final
        if delta:
            if first:
                delta["role"] = "assistant"
                first = False
            return {**base, "choices": [{"index": 0, "delta": delta, "finish_reason": None}]}
    return push


async def chunks(lines, model):
    push = stream_decoder(model)
    async for line in lines:
        if not line.startswith("data:"):
            continue
        event = json.loads(line[5:])
        if chunk := push(event):
            yield chunk
        if event["type"] == "message_stop":
            return
    raise ValueError("missing message_stop")


async def _models(client, base, headers):
    names, params = [], {"limit": 100}
    for _ in range(10):
        response = await client.get(base + "/models", headers=headers, params=params, timeout=10)
        response.raise_for_status()
        page = response.json()
        names.extend(entry["id"] for entry in page["data"])
        if not page.get("has_more"):
            return list(dict.fromkeys(names))
        params["after_id"] = page["last_id"]
    raise ValueError("model list too large")


async def handle(client, request):
    base = request["base_url"]
    headers = {"x-api-key": request["key"], "anthropic-version": "2023-06-01"}
    if request["operation"] == "models":
        async with asyncio.timeout(request["timeout"]):
            yield await _models(client, base, headers)
        return
    model = request["model"]
    try:
        data = payload(request["body"], request["upstream_model"], request["stream"])
    except (ValueError, KeyError, TypeError, AttributeError):
        raise NotImplementedError from None
    async with client.stream("POST", base + "/messages", headers=headers, json=data,
                             timeout=request["timeout"]) as response:
        response.raise_for_status()
        if request["stream"]:
            async for chunk in chunks(response.aiter_lines(), model):
                yield chunk
        else:
            yield completion(json.loads(await response.aread()), model)
