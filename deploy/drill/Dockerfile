# Same PostgreSQL as the tests (tests/common/mod.rs). The image already lists PGDG as an apt source,
# so pgBackRest is PGDG's current build. The drill prints its version.
FROM postgres:18.7

RUN apt-get update \
    && apt-get install -y --no-install-recommends pgbackrest \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o postgres -g postgres \
        /var/spool/pgbackrest /var/lib/pgbackrest /var/log/pgbackrest /etc/pgbackrest /etc/pgbackrest/conf.d
