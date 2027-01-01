FROM golang:1.22-alpine AS builder
WORKDIR /src
COPY go.mod main.go ./
RUN CGO_ENABLED=0 go build -o /out/server .

FROM alpine:3.20
RUN addgroup -S app && adduser -S -G app app
COPY --from=builder /out/server /usr/local/bin/server
ENV ADDR=0.0.0.0:8080
EXPOSE 8080
USER app
ENTRYPOINT ["/usr/local/bin/server"]
