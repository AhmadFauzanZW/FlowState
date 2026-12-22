FROM rust:1.95-bookworm AS api-build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY scripts/install.ps1 scripts/install.sh ./scripts/
RUN cargo build --release --locked -p forge-server

FROM node:24-bookworm-slim AS web-build
WORKDIR /src
COPY apps/web/package.json apps/web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY apps/web/ ./
ENV FLOWSTATE_API_URL=http://127.0.0.1:8080
ENV NEXT_TELEMETRY_DISABLED=1
RUN npm run build

FROM node:24-bookworm-slim
WORKDIR /app/web
ENV NODE_ENV=production NEXT_TELEMETRY_DISABLED=1
RUN groupadd -g 1001 forge && useradd -u 1001 -g forge -M forge
COPY --from=api-build /src/target/release/forge-server /usr/local/bin/forge-server
COPY --from=web-build /src/.next/standalone/ ./
COPY --from=web-build /src/.next/static/ ./.next/static/
COPY --from=web-build /src/public/ ./public/
RUN install -d -o node -g node .next/cache
COPY scripts/start-container.mjs /app/start-container.mjs
EXPOSE 3000
HEALTHCHECK --interval=30s --timeout=5s --start-period=45s CMD ["node", "-e", "fetch('http://127.0.0.1:3000/api/v1/setup/status',{signal:AbortSignal.timeout(4000)}).then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))"]
CMD ["node", "/app/start-container.mjs"]
