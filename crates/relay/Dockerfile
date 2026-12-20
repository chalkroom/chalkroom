# chalkroom-relay container image. Build from the repository root:
#   docker build -f crates/relay/Dockerfile -t chalkroom-relay .
FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p relay

FROM debian:trixie-slim
RUN useradd --system --no-create-home --shell /usr/sbin/nologin chalkroom
COPY --from=build /src/target/release/chalkroom-relay /usr/local/bin/chalkroom-relay
USER chalkroom
# Plain WebSocket; put a TLS proxy (see deploy/relay) in front for wss://.
ENV CHALKROOM_RELAY_LISTEN=0.0.0.0:7447
EXPOSE 7447
ENTRYPOINT ["chalkroom-relay"]
