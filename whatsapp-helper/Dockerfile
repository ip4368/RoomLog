# The WhatsApp helper: one static binary, its session in /data/whatsapp.db.
#   docker build -t roomlog-whatsapp whatsapp-helper
#   docker run -it -v roomlog-whatsapp:/data roomlog-whatsapp     # scan the QR code it prints
FROM golang:1.27-bookworm AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY *.go ./
RUN CGO_ENABLED=0 go build -trimpath -ldflags='-s -w' -o /whatsapp-helper .

# distroless/static has the CA certificates needed to reach WhatsApp, and nothing else.
FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /whatsapp-helper /usr/local/bin/whatsapp-helper
WORKDIR /data
ENV WA_DB=/data/whatsapp.db WA_LISTEN=0.0.0.0:8090
VOLUME /data
EXPOSE 8090
ENTRYPOINT ["whatsapp-helper"]
