#!/usr/bin/env bash
# The restore drill, inside the image of deploy/drill/Dockerfile as the postgres user, with the
# repository at /src. run.sh starts it.
set -euo pipefail

src=/src
pgdata=/var/lib/postgresql/18/main
work=$(mktemp -d)

# As the superuser over the socket.
super() {
	psql -X -q -v ON_ERROR_STOP=1 --dbname=lumio "$@"
}
# As a database role over TCP, like the API and lumio-migrate connect.
as_role() {
	local role=$1 password=$2
	shift 2
	PGPASSWORD=$password psql -X -q -v ON_ERROR_STOP=1 -h 127.0.0.1 -U "$role" --dbname=lumio "$@"
}

echo "== versions"
pgbackrest version
postgres --version

echo "== cluster with the repository's PostgreSQL and pgBackRest settings"
initdb -D "$pgdata" --auth-local=peer --auth-host=scram-sha-256 >/dev/null
cp "$src/deploy/postgresql/pg_hba.conf" "$pgdata/pg_hba.conf"
echo "include '$src/deploy/postgresql/lumio.conf'" >>"$pgdata/postgresql.conf"
cp "$src/deploy/pgbackrest/pgbackrest.conf" /etc/pgbackrest/pgbackrest.conf
# A posix repository is the default, and a file in conf.d shows that pgBackRest reads that folder.
printf '[global]\nrepo1-cipher-pass=drill-not-a-secret\n' >/etc/pgbackrest/conf.d/drill.conf
pg_ctl -D "$pgdata" -l "$work/postgres.log" -w start >/dev/null
pgbackrest --stanza=lumio stanza-create

echo "== database, roles and migrations"
createdb lumio
super --file="$src/db/bootstrap.sql"
super <<'SQL'
alter role lumio_owner password 'drill-owner';
alter role lumio_app password 'drill-app';
alter role lumio_operator password 'drill-operator';
SQL
for migration in "$src"/migrations/*.sql; do
	as_role lumio_owner drill-owner --single-transaction --file="$migration"
done

echo "== two tenants"
super --file="$src/deploy/drill/seed.sql"

echo "== full backup"
# --start-fast skips the wait for the next spread checkpoint, which takes about 2 minutes here.
pgbackrest --stanza=lumio --type=full --start-fast backup
# More writes, so the restore must replay archived WAL and not only copy the base backup.
super <<'SQL'
insert into category (tenant_id, id, name, sort_order, create_hash)
select t.id, uuidv7(), 'After backup ' || n, n, sha256(convert_to(t.id::text || 'after' || n, 'UTF8'))
from tenant t, generate_series(6, 7) as n
where t.name = 'Drill B';
SQL
# Switches the WAL segment and waits until it is archived.
pgbackrest --stanza=lumio check
super --tuples-only --no-align --field-separator='|' --file="$src/deploy/drill/counts.sql" >"$work/before.txt"

echo "== wipe and restore"
pg_ctl -D "$pgdata" -m fast -w stop >/dev/null
find "$pgdata" -mindepth 1 -delete
# archive_mode off, as the runbook's restore drill, so the restored cluster archives nothing.
pgbackrest --stanza=lumio --archive-mode=off restore
pg_ctl -D "$pgdata" -l "$work/postgres.log" -w start >/dev/null
for _ in $(seq 1 60); do
	if [[ $(psql -X -At --dbname=postgres -c 'select pg_is_in_recovery()') == f ]]; then
		break
	fi
	sleep 1
done
[[ $(psql -X -At --dbname=postgres -c 'select pg_is_in_recovery()') == f ]] ||
	{ echo "the restored cluster did not finish recovery" >&2; exit 1; }
super --tuples-only --no-align --field-separator='|' --file="$src/deploy/drill/counts.sql" >"$work/after.txt"

echo "== row counts per table and tenant, before the wipe and after the restore"
if ! diff -u "$work/before.txt" "$work/after.txt"; then
	echo "the restored counts differ" >&2
	exit 1
fi
echo "$(wc -l <"$work/before.txt") count rows match. Those with data:"
awk -F'|' '$3 > 0' "$work/before.txt"

echo "== row-level security after the restore"
tenant_a=$(super --tuples-only --no-align --command="select id from tenant where name = 'Drill A'")
probe() {
	as_role lumio_app drill-app --tuples-only --no-align -v tenant="$1" <<'SQL'
begin;
\o /dev/null
select set_config('app.tenant_id', :'tenant', true);
\o
select count(*) || ' categories of ' || count(distinct tenant_id) || ' tenant' from category;
commit;
SQL
}
[[ $(probe "$tenant_a") == "3 categories of 1 tenant" ]] || { echo "tenant A does not see only its categories" >&2; exit 1; }
[[ $(probe "") == "0 categories of 0 tenant" ]] || { echo "a connection with no tenant sees rows" >&2; exit 1; }
echo "tenant A sees its 3 categories and no connection without a tenant sees any"
echo "== the drill passed"
