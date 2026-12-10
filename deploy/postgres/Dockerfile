# roll's Postgres compute: the pinned Postgres image with PgBouncer beside it, the pooled URL's
# pooler (docs/postgres/pooled-url.md, "Phase 2b"). One image a major:
#
#   docker build --build-arg BASE=<IMAGES' entry for the major> -t <tag> deploy/postgres
#
# pg-control reads the `sh.roll.pooler` label: an image without it has no pooled URL.
ARG BASE=postgres:18.7-alpine@sha256:ff64c9e3bdf8e2120107d3559de8db314e8305f7e38c5105903c6295876738ff

# PgBouncer from its release tarball, checked by sha256, built on the same Alpine as the compute
# (Alpine replaces a package's -rN in place, so a pinned `apk add` stops building). Only the
# binary and the one library it links that the compute lacks (libevent) leave this stage.
# libevent is Alpine's package: signed by Alpine, but not pinned to a version.
# Without OpenSSL: the proxy reaches the pooler in plaintext on the compute's private network, as
# it reaches Postgres on 5432 (TLS ends at the edge), and Postgres is the pooler's local socket.
FROM ${BASE} AS pgbouncer
ARG PGBOUNCER_VERSION=1.25.2
ARG PGBOUNCER_SHA256=924ad35113fd0a71c8e2dbe85b5d03445532e2b7b37a9f8a48983beea238b332
RUN apk add --no-cache build-base libevent-dev pkgconf \
 && wget -q -O /tmp/pgbouncer.tar.gz "https://www.pgbouncer.org/downloads/files/${PGBOUNCER_VERSION}/pgbouncer-${PGBOUNCER_VERSION}.tar.gz" \
 && echo "${PGBOUNCER_SHA256}  /tmp/pgbouncer.tar.gz" | sha256sum -c - \
 && mkdir /tmp/src && tar -xzf /tmp/pgbouncer.tar.gz -C /tmp/src --strip-components=1 \
 && cd /tmp/src \
 && ./configure --prefix=/usr/local --without-openssl --without-cares --without-pam --without-ldap --without-systemd \
 && make -j"$(nproc)" pgbouncer \
 && mkdir -p /out/bin /out/lib && cp pgbouncer /out/bin/ && cp -L /usr/lib/libevent-2.1.so.7 /out/lib/ \
 && /out/bin/pgbouncer --version

FROM ${BASE}
ARG PGBOUNCER_VERSION=1.25.2
COPY --from=pgbouncer /out/bin/pgbouncer /usr/local/bin/pgbouncer
COPY --from=pgbouncer /out/lib/ /usr/lib/
COPY roll-start.sh roll-pool-size.sh check-hba.sh /usr/local/bin/
COPY pg_hba.conf pg_ident.conf pgbouncer.ini pgbouncer_hba.conf /etc/roll/
# The build fails on a `trust` line in either HBA file, and on a binary that doesn't start.
RUN check-hba.sh /etc/roll/pg_hba.conf /etc/roll/pgbouncer_hba.conf && pgbouncer --version
LABEL sh.roll.pooler="pgbouncer-${PGBOUNCER_VERSION}"
ENTRYPOINT ["/usr/local/bin/roll-start.sh"]
CMD ["postgres"]
