FROM rust:1.96-bookworm AS builder
WORKDIR /src
COPY Cargo.toml ./
COPY src ./src
RUN cargo build --release

FROM debian:bookworm-slim
RUN groupadd --system app && useradd --system --gid app --no-create-home app
COPY --from=builder /src/target/release/rust-axum-postgres /usr/local/bin/rust-axum-postgres
ENV ADDR=0.0.0.0:8080
EXPOSE 8080
USER app
ENTRYPOINT ["/usr/local/bin/rust-axum-postgres"]
