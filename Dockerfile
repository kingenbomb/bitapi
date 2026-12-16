FROM rust:bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src/ ./src/
COPY data/pricing_seed.json ./data/
RUN cargo build --release --locked

FROM oven/bun:1.3.10 AS bun
FROM node:24-bookworm-slim
WORKDIR /srv/bit-api
RUN mkdir -p /data && chown 10001:10001 /data
COPY --from=builder /build/target/release/bit-api /usr/local/bin/bit-api
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
COPY core/magpie_*.mjs ./core/
COPY home.html portal.html portal-app.js mcp.html ./
COPY static/ ./static/
ENV HOME=/tmp BITAPI_HOST=0.0.0.0 BITAPI_PORT=8080 AUTO_SETUP=true \
    BITAPI_DB=/data/bitapi.db BITAPI_PRICING_PATH=/data/litellm_pricing.json \
    BITAPI_SITE_URL=http://127.0.0.1:8080
EXPOSE 8080
VOLUME ["/data"]
USER 10001:10001
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["node", "-e", "fetch('http://127.0.0.1:'+process.env.BITAPI_PORT+'/health',{signal:AbortSignal.timeout(4000)}).then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))"]
ENTRYPOINT ["/usr/local/bin/bit-api"]
