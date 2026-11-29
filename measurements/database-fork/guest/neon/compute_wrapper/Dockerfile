# Origin: github.com/neondatabase/neon, docker-compose/compute_wrapper/Dockerfile at commit 59e393aef35f (Apache-2.0, see LICENSE and NOTICE in this directory).
# Changed for this measurement: the base image is pinned by digest (PostgreSQL 17) instead of being chosen by build arguments.
FROM ghcr.io/neondatabase/compute-node-v17@sha256:13ab146d3e7bbabb25a8532f315ac443e7512351d1ede0bab586def5c70e26c3

USER root
RUN echo 'Acquire::Retries "5";' > /etc/apt/apt.conf.d/80-retries && \
    apt-get update &&       \
    apt-get install -y curl \
                       jq   \
                       netcat-openbsd
#This is required for the pg_hintplan test
RUN mkdir -p /ext-src/pg_hint_plan-src /postgres/contrib/file_fdw /ext-src/postgis-src/ && chown postgres /ext-src/pg_hint_plan-src /postgres/contrib/file_fdw /ext-src/postgis-src

USER postgres
