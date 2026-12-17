# Lightweight container image for nikgobd (x86_64 or aarch64).
# Build from an unpacked nikgobd-<version>-linux-<arch>/ release folder:
#   docker build -t nikgobd:latest .
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends libasound2 ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -r -m -d /data -s /usr/sbin/nologin -G audio nikgobd

COPY nikgobd /usr/local/bin/nikgobd
COPY nikgobd.toml /etc/nikgobd/nikgobd.toml
RUN chmod 755 /usr/local/bin/nikgobd && chmod 644 /etc/nikgobd/nikgobd.toml

USER nikgobd
WORKDIR /data
VOLUME ["/data"]

ENV NIKGOBD_DATA_DIR=/data
ENV NIKGOBD_LOG=info

# 47210/tcp: local REST API (/docs)
# 47220/udp: mesh peer transport
EXPOSE 47210/tcp 47220/udp

ENTRYPOINT ["/usr/local/bin/nikgobd"]
CMD ["--config", "/etc/nikgobd/nikgobd.toml"]
