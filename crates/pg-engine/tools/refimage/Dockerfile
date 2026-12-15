# The reference image ref-containers.sh runs (its IMG): the pinned PostgreSQL 18.6 image with
# pgvector compiled in, the version roll's vector extension follows, so isolation specs over vector
# indexes have a reference. Built in a stage of its own and copied in (its library, control and SQL
# files): every package of the pinned image is as it was (installing the build tools in it would
# upgrade its musl). Built by ref-containers.sh when missing; by hand:
#   docker build -t roll-pgref:18.6-vector0.8.7 crates/pg-engine/tools/refimage
FROM postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873 AS build
ARG PGVECTOR_TAG=v0.8.7
ARG PGVECTOR_COMMIT=f37c13f68b57d2c3472b2214fbcff699d6d34876
RUN set -eux; \
    apk add --no-cache build-base git; \
    git clone --depth 1 --branch "$PGVECTOR_TAG" https://github.com/pgvector/pgvector.git /tmp/pgvector; \
    test "$(git -C /tmp/pgvector rev-parse HEAD)" = "$PGVECTOR_COMMIT"; \
    make -C /tmp/pgvector OPTFLAGS="" with_llvm=no; \
    make -C /tmp/pgvector install with_llvm=no DESTDIR=/out

FROM postgres@sha256:77f585114c32fbca283dc835b0596f4e52b51b4c6662d7810b2f4084f60a1873
COPY --from=build /out/usr/local/lib/postgresql/ /usr/local/lib/postgresql/
COPY --from=build /out/usr/local/share/postgresql/extension/ /usr/local/share/postgresql/extension/
