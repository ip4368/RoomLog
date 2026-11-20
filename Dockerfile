# RoomLog: one binary, one SQLite file in /data.
#   docker build -t roomlog .
#   docker run -p 8080:8080 -v roomlog-data:/data -e ADMIN_PASSWORD=... roomlog
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY static static
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --home-dir /data roomlog && mkdir /data && chown roomlog /data
COPY --from=build /src/target/release/roomlog /usr/local/bin/roomlog
USER roomlog
WORKDIR /data
ENV DATABASE_PATH=/data/roomlog.db BIND=0.0.0.0:8080
EXPOSE 8080
VOLUME /data
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["roomlog", "healthcheck"]
CMD ["roomlog"]
