# The donor image ships the helper @cloudflare/sandbox uses; keep its tag equal to the
# installed @cloudflare/sandbox version. Digests pin the exact image bytes.
ARG SANDBOX_TOOLS_IMAGE=docker.io/cloudflare/sandbox:1.0.1@sha256:e796e813de8213fb062bba279ddeddbf61277389a2cc7b3e4620075a9188843b
FROM ${SANDBOX_TOOLS_IMAGE} AS sandbox-tools

# A small Debian with Node, Python and Git, so agents can build and run most projects.
# The base image is digest-pinned and apt reads the Debian snapshot from 2026-12-21, so a
# rebuild installs the same packages instead of whatever the rolling mirrors hold.
FROM node:22-bookworm-slim@sha256:c88745c2d38bc82ba20d2bdfdb18423b1d2b8968dbcfc6dbae140044ed14b31e
RUN sed -i \
    -e 's|http://deb.debian.org/debian-security|https://snapshot.debian.org/archive/debian-security/20261221T000000Z|' \
    -e 's|http://deb.debian.org/debian|https://snapshot.debian.org/archive/debian/20261221T000000Z|' \
    /etc/apt/sources.list.d/debian.sources
RUN apt-get -o Acquire::Check-Valid-Until=false update \
  && apt-get install -y --no-install-recommends bash ca-certificates curl git python3 python3-pip unzip \
  && rm -rf /var/lib/apt/lists/*
COPY --from=sandbox-tools /usr/local/bin/sandbox-shim /usr/local/bin/sandbox-shim
RUN mkdir -p /workspace
CMD ["sleep", "infinity"]
