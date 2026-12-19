FROM rust:1.97-slim-trixie AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY assets ./assets
COPY examples ./examples
COPY tests ./tests
RUN cargo build --release --bin lamp-nine

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /app/target/release/lamp-nine /usr/local/bin/lamp-nine
RUN mkdir -p /data && chown nobody /data
ENV DATA_DIR=/data
EXPOSE 8080
USER nobody
CMD ["lamp-nine", "serve"]
