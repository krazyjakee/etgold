# Default ETGold Dedicated Server (etgold-ded) — linux/amd64.
# Expands official ET:Legacy 2.86.2, preserving /legacy/server/legacy
# (qagame.mp.x86_64.so, legacy_v2.86.2.pk3, Omni-Bot 0.93, WolfAdmin 1.2.1),
# UID/GID 1000 (legacy), and standard volume paths while replacing etlded with etgold-ded.
FROM etlegacy/server:v2.86.2@sha256:89b68619e9c1f92cf56e60a4f47f9e2503dcccc79b075b0bd4b2bf530234afe3

ARG APP_VERSION=dev

LABEL org.opencontainers.image.title="ETGold Dedicated Server" \
      org.opencontainers.image.description="ETGold etgold-ded server expanding ET:Legacy 2.86.2 (legacy mod, Omni-Bot, WolfAdmin) with ETGold Native and QUIC downloads" \
      org.opencontainers.image.url="https://github.com/krazyjakee/etgold" \
      org.opencontainers.image.source="https://github.com/krazyjakee/etgold" \
      org.opencontainers.image.licenses="GPL-3.0-or-later" \
      org.opencontainers.image.version="${APP_VERSION}"

USER root
COPY --chown=legacy:legacy --chmod=755 bin/linux-amd64/etgold-ded /usr/local/bin/etgold-ded
COPY --chown=legacy:legacy --chmod=755 dist/docker/entrypoint.sh /legacy/server/entrypoint.sh
COPY --chown=legacy:legacy --chmod=644 packs/ironvalley.pk3 /legacy/server/legacy/ironvalley.pk3

WORKDIR /legacy/server
VOLUME ["/legacy/homepath", "/legacy/server/etmain"]
EXPOSE 27960/udp

USER legacy
ENTRYPOINT ["./entrypoint.sh"]
