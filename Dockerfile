FROM node:22-bookworm-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci --ignore-scripts
COPY web ./
RUN npm run build

FROM rust:1.99-bookworm@sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake zlib1g-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --locked -p railway-api

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 zlib1g && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/railway-api /usr/local/bin/railway-api
COPY --from=web /web/dist /srv/web
COPY ops/certs/rds-ap-south-1.pem /etc/ssl/rds.pem
USER 65532:65532
ENV BIND_ADDR=0.0.0.0:8080 WEB_DIR=/srv/web
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/railway-api"]
