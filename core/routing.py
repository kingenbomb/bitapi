"""编译模型候选档位。静态目录与逐请求不放回抽签分开，实际作答渠道由转发层记录。"""
from types import MappingProxyType


class RouteIndex:
    def __init__(self, channels, enabled, rank):
        primary, tiers = {}, {}
        for channel, models in channels:
            priority, weight = rank(channel)
            for model in dict.fromkeys((*models, channel)):
                if not enabled(channel, model):
                    continue
                if model not in primary or (priority, weight) > rank(primary[model]):
                    primary[model] = channel
                tiers.setdefault(model, {}).setdefault(priority, []).append((channel, weight))
        self.primary = MappingProxyType(primary)
        self._tiers = {
            model: tuple(_Tier(groups[p]) for p in sorted(groups, reverse=True))
            for model, groups in tiers.items()
        }

    def order(self, model, rng):
        return [name for tier in self._tiers.get(model, ()) for name in tier.draw(rng)]


class _Tier:
    def __init__(self, candidates):
        self.live = tuple((n, w) for n, w in candidates if w > 0)
        self.fallback = tuple(n for n, w in candidates if w == 0)
        self.total = sum(w for _, w in self.live)

    def draw(self, rng):
        live, total = list(self.live), self.total
        while live:
            pick = rng.random() * total
            for i, (name, weight) in enumerate(live):
                pick -= weight
                if pick < 0 or i == len(live) - 1:
                    live.pop(i)
                    total -= weight
                    yield name
                    break
        yield from self.fallback
