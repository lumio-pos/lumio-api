#!/usr/bin/env bash
# Runs the API of this checkout with its own PostgreSQL and a demo shop until Ctrl-C.
# dev/api.sh [--reset], where --reset starts from an empty database.
# macOS has bash 3.2 and BSD tools, so nothing newer is used here.
# The single quoted texts with $ are jq programs.
# shellcheck disable=SC2016
# shellcheck source-path=SCRIPTDIR
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DIR=$ROOT/target/dev
# Two checkouts must not share a container or its data.
SUM=$(printf %s "$ROOT" | cksum | cut -d ' ' -f 1)
CONTAINER=lumio-dev-db-$SUM
VOLUME=$CONTAINER
PORT=${LUMIO_DEV_PORT:-8080}
DB_PORT=${LUMIO_DEV_DB_PORT:-15432}
WEB_ORIGIN=${LUMIO_DEV_WEB_ORIGIN:-http://localhost:5173}

# Made up for this local database, which listens on localhost only.
DB_PASSWORD=lumio-dev-only
EMAIL=owner@example.com
PASSWORD=password123
MANAGER="Manajer Demo"
MANAGER_PIN=704263
CASHIER="Kasir Demo"
CASHIER_PIN=583920

# Who calls: the owner by COOKIE and CSRF, or a till by TOKEN, with STAFF_PROOF when it acts for a
# staff member. curl leaves out a header that has no value.
COOKIE=
CSRF=
TOKEN=
STAFF_PROOF=
# Where api() writes the response headers, which only the sign-in reads.
HEADERS=/dev/null
API_PID=
TAIL_PID=

die() {
    echo "$*" >&2
    exit 1
}

need() {
    local tool
    for tool in "$@"; do
        command -v "$tool" >/dev/null || die "$tool is missing. Install it and run this again."
    done
    docker info >/dev/null 2>&1 || die "Docker is not running."
}

busy() {
    (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null
}

ready() {
    curl -fs --noproxy '*' -m 5 -o /dev/null "http://127.0.0.1:$PORT/health/ready"
}

sql() {
    docker exec -i "$CONTAINER" psql -qAt -v ON_ERROR_STOP=1 -U postgres -d "$1"
}

# The id of the demo outlet, written as the comment of the database once the whole shop is made. It
# lives with the data, so a half made shop is never taken for a whole one.
shop_outlet() {
    echo "select shobj_description(oid, 'pg_database') from pg_database where datname = 'lumio'" | sql postgres
}

# api <method> <path> [body]: the answer goes to BODY, and any status but 2xx ends the script.
api() {
    local reply status
    reply=$(curl -sS --noproxy '*' -m 60 -X "$1" "http://127.0.0.1:$PORT$2" -D "$HEADERS" \
        -H 'Content-Type: application/json' -H "Cookie: $COOKIE" -H "x-csrf-token: $CSRF" \
        -H "Authorization: ${TOKEN:+Bearer $TOKEN}" -H "x-lumio-app: ${TOKEN:+cashier-desktop}" \
        -H "x-lumio-staff: $STAFF_PROOF" ${3:+--data @-} -w '\n%{http_code}' <<<"${3:-}") || die "$1 $2 got no answer. The log is $DIR/api.log"
    status=${reply##*$'\n'}
    BODY=${reply%$'\n'*}
    case $status in
        2??) ;;
        *) die "$1 $2 answered $status: $BODY" ;;
    esac
}

result() {
    jq -r ".result$1" <<<"$BODY"
}

# Sets ID instead of printing it: bash before 5 repeats RANDOM in every $( ).
new_id() {
    printf -v ID '%04x%04x-%04x-4%03x-8%03x-%04x%04x%04x' $RANDOM $RANDOM $RANDOM \
        $((RANDOM % 4096)) $((RANDOM % 4096)) $RANDOM $RANDOM $RANDOM
}

# create <path> <jq object> [jq arguments]: posts the object with a new id, which is left in ID.
create() {
    local path=$1 filter=$2
    shift 2
    new_id
    api POST "$path" "$(jq -nc --arg id "$ID" "$@" "{id: \$id} + $filter")"
}

sign_in() {
    local HEADERS=$DIR/headers
    api POST /auth/sign-in/email "{\"email\":\"$EMAIL\",\"password\":\"$PASSWORD\"}"
    CSRF=$(result .csrfToken)
    COOKIE=$(grep -i '^set-cookie:' "$HEADERS" | head -n 1 | sed 's/^[^:]*: *//; s/;.*//')
    rm -f "$HEADERS"
}

# shellcheck source=shop.sh
. "$ROOT/dev/shop.sh"

# The shop is always 10 days before the end of its trial. So the billing page has an open invoice, and
# the shop does not become read only some weeks after it was made. The API has no call for either date.
# A shop whose invoice was marked paid stays as it is.
renew_trial() {
    sql lumio <<SQL
with renewed as (
    update subscription set trial_ends_at = now() + interval '10 days'
    where tenant_id = (select tenant_id from account where email = '$EMAIL') and current_period_end is null
    returning tenant_id, trial_ends_at
)
update invoice i set period_start = trial_ends_at, due_at = trial_ends_at,
    period_end = ((trial_ends_at at time zone 'Asia/Jakarta')
        + case billing_interval when 'yearly' then interval '1 year' else interval '1 month' end) at time zone 'Asia/Jakarta'
from renewed where i.tenant_id = renewed.tenant_id and i.status = 'open';
SQL
}

start_api() {
    local tries=0
    # The build can take minutes, in which another program may have taken the port.
    ! busy "$PORT" || die "Port $PORT is in use. Set LUMIO_DEV_PORT to another one."
    env -i PATH="$PATH" HOME="${HOME:-}" \
        LUMIO_ENV=development LUMIO_BIND_ADDR="127.0.0.1:$PORT" LUMIO_WEB_ORIGIN="$WEB_ORIGIN" \
        LUMIO_DATABASE_URL="postgres://lumio_app:$DB_PASSWORD@127.0.0.1:$DB_PORT/lumio" \
        LUMIO_PLAN_MONTHLY_PER_OUTLET=100000 LUMIO_PLAN_YEARLY_PER_OUTLET=1000000 \
        LUMIO_BANK_NAME="Bank Demo" LUMIO_BANK_ACCOUNT_NUMBER=0000000000 LUMIO_BANK_ACCOUNT_HOLDER="Lumio Demo" \
        "$API" >"$DIR/api.log" 2>&1 </dev/null &
    API_PID=$!
    until ready && kill -0 "$API_PID" 2>/dev/null; do
        tries=$((tries + 1))
        if [ "$tries" -ge 60 ] || ! kill -0 "$API_PID" 2>/dev/null; then
            tail -n 20 "$DIR/api.log" >&2
            die "The API did not start."
        fi
        sleep 0.5
    done
}

stop_api() {
    kill "$API_PID" 2>/dev/null || true
    wait "$API_PID" 2>/dev/null || true
    API_PID=
}

print_shop() {
    local shop
    shop=$(shop_outlet)
    cat <<TEXT

API             http://127.0.0.1:$PORT
Owner           $EMAIL / $PASSWORD
Manager         $MANAGER, PIN $MANAGER_PIN
Cashier         $CASHIER, PIN $CASHIER_PIN
TEXT
    # A shop that was changed by hand can refuse either call, which must not stop the API.
    (
        sign_in
        api POST "/outlets/$shop/enrolment-codes" '{}'
        echo "Enrolment code  $(result .code), ends $(result .expiresAt)"
    ) || true
}

# Runs on every way out, so nothing of this script stays behind.
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
    trap '' INT TERM HUP
    if [ -n "$TAIL_PID" ]; then kill "$TAIL_PID" 2>/dev/null || true; fi
    if [ -n "$API_PID" ]; then stop_api; fi
    docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
}

case ${1:-} in
    "" | --reset) ;;
    *) die "Use: dev/api.sh [--reset]" ;;
esac
need docker cargo curl jq

[ "$(docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null)" != true ] ||
    die "This checkout runs already. If no terminal shows it, remove it: docker rm -f $CONTAINER"
docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
if [ "${1:-}" = --reset ]; then
    docker volume rm -f "$VOLUME" >/dev/null
fi
! busy "$PORT" || die "Port $PORT is in use. Set LUMIO_DEV_PORT to another one."
! busy "$DB_PORT" || die "Port $DB_PORT is in use. Set LUMIO_DEV_DB_PORT to another one."

# Before the database, because a stop while PostgreSQL sets up a new volume leaves a broken one. cargo
# names the files it made, wherever its config puts them.
built=$(cd "$ROOT" && cargo build --locked --bin lumio-api --bin lumio-migrate \
    --message-format=json-render-diagnostics | jq -r 'select(.executable != null) | .executable') ||
    die "The build failed."
API=$(grep '/lumio-api$' <<<"$built")
MIGRATE=$(grep '/lumio-migrate$' <<<"$built")

# Created before the trap is set: a second run that loses the race for the name removes nothing.
docker create --name "$CONTAINER" -e POSTGRES_PASSWORD="$DB_PASSWORD" -p "127.0.0.1:$DB_PORT:5432" \
    -v "$VOLUME:/var/lib/postgresql" postgres:18.7 >/dev/null || die "The database container was not made."
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
docker start "$CONTAINER" >/dev/null || die "The database container did not start."

# Over TCP, because the server that sets up a new volume listens on the socket only.
tries=0
until docker exec "$CONTAINER" pg_isready -q -h 127.0.0.1 -U postgres; do
    tries=$((tries + 1))
    if [ "$tries" -ge 120 ]; then
        docker logs --tail 20 "$CONTAINER" >&2
        die "PostgreSQL did not start. 'dev/api.sh --reset' starts with an empty database."
    fi
    sleep 0.5
done

shop=$(shop_outlet)
if [ -z "$shop" ]; then
    echo "set client_min_messages = warning; drop database if exists lumio with (force)" | sql postgres
    echo "create database lumio" | sql postgres
fi
sql lumio <"$ROOT/db/bootstrap.sql"
echo "alter role lumio_owner password '$DB_PASSWORD'; alter role lumio_app password '$DB_PASSWORD'" | sql lumio
# A clean environment for both programs, so that no key in this shell reaches a real mail or check
# service, and no PGHOSTADDR another database.
env -i PATH="$PATH" LUMIO_OWNER_DATABASE_URL="postgres://lumio_owner:$DB_PASSWORD@127.0.0.1:$DB_PORT/lumio" \
    "$MIGRATE" || die "The migration failed. 'dev/api.sh --reset' starts with an empty database."
if [ -n "$shop" ]; then renew_trial; fi

mkdir -p "$DIR"
start_api

if [ -z "$shop" ]; then
    echo "Making the demo shop."
    make_shop
    # A job that runs at the start of the API writes the invoice.
    stop_api
    renew_trial
    start_api
fi
print_shop

printf '\nThe log of the API follows. Ctrl-C stops it and keeps the data.\n'
tail -n +1 -f "$DIR/api.log" &
TAIL_PID=$!
# wait, unlike a command in the foreground, lets a signal through at once.
wait "$API_PID" || true
sleep 1
die "The API stopped."
