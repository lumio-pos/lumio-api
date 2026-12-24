#!/usr/bin/env bash
# Runs the API of this checkout with its own PostgreSQL and a demo shop until Ctrl-C.
# dev/api.sh [--reset], where --reset starts from an empty database.
# macOS has bash 3.2 and BSD tools, so nothing newer is used here.
# The single quoted texts with $ are jq programs.
# shellcheck disable=SC2016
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
PASSWORD=demo-owner-password
MANAGER="Manajer Demo"
MANAGER_PIN=704263
CASHIER="Kasir Demo"
CASHIER_PIN=583920

COOKIE=
CSRF=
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
        ${3:+--data "$3"} -w '\n%{http_code}') || die "$1 $2 got no answer. The log is $DIR/api.log"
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

category() {
    create /categories '{name: $name, sortOrder: $order, isActive: true}' --arg name "$1" --argjson order "$2"
}

# item <name> <category id or ""> <price or null> <other fields as JSON>
item() {
    create /items '{name: $name, categoryId: (if $category == "" then null else $category end),
        price: $price, unit: "pcs", isStocked: false, isActive: true, unavailableOutletIds: []} + $other' \
        --arg name "$1" --arg category "$2" --argjson price "$3" --argjson other "$4"
}

stock() {
    STOCK=$(jq -c --arg item "$1" --arg quantity "$2" --arg cost "$3" \
        '. + [{itemId: $item, quantity: $quantity, unitCostAmount: $cost}]' <<<"$STOCK")
}

make_shop() {
    local outlet tenders roles name kind role pin shelf price cost barcode order
    local drinks food daily coffee services beans milk sugar cup size extras noodles

    api POST /auth/sign-up/email "{\"email\":\"$EMAIL\"}"
    # Nothing sends the code and only its hash is stored, so a known one is planted.
    echo "update pending_registration set code_hash = identity_code_hash(email, '000000') where email = '$EMAIL'" | sql lumio
    api POST /auth/verify-email "{\"email\":\"$EMAIL\",\"code\":\"000000\",\"password\":\"$PASSWORD\",\"businessName\":\"Toko Demo\"}"
    sign_in

    create /outlets '{name: "Outlet Pusat", timeZone: "Asia/Jakarta"}'
    outlet=$ID
    api PATCH /bill-settings '{"pbjtRate":"10"}'

    api GET /tenders
    tenders=$(jq -c '[.result[].id]' <<<"$BODY")
    order=1
    while IFS='|' read -r name kind; do
        create /tenders '{name: $name, kind: $kind, sortOrder: $order}' \
            --arg name "$name" --arg kind "$kind" --argjson order "$order"
        tenders=$(jq -c --arg id "$ID" '. + [$id]' <<<"$tenders")
        order=$((order + 1))
    done <<LIST
QRIS|static_qris
EDC|edc_card
Transfer|bank_transfer
LIST
    api PUT "/outlets/$outlet/tenders" "{\"tenderIds\":$tenders}"

    api GET /roles
    roles=$BODY
    while IFS='|' read -r name role pin; do
        role=$(jq -r --arg name "$role" '.result[] | select(.name == $name) | .id' <<<"$roles")
        create /staff '{name: $name, roleId: $role, hasAllOutlets: false, outletIds: [$outlet]}' \
            --arg name "$name" --arg role "$role" --arg outlet "$outlet"
        api PUT "/staff/$ID/pin" "{\"pin\":\"$pin\"}"
    done <<LIST
$MANAGER|Manager|$MANAGER_PIN
$CASHIER|Cashier|$CASHIER_PIN
LIST

    category Minuman 0
    drinks=$ID
    category Makanan 1
    food=$ID
    category Kebutuhan 2
    daily=$ID
    category Kopi 3
    coffee=$ID
    category Layanan 4
    services=$ID

    STOCK='[]'
    order=1
    while IFS='|' read -r name shelf price cost; do
        # Barcodes that start with 2 are for use inside a shop, so they name no real product.
        printf -v barcode '2000000000%03d' "$order"
        item "$name" "$shelf" "$price" "{\"barcode\":\"$barcode\",\"isStocked\":true}"
        stock "$ID" 48 "$cost"
        [ "$name" = "Mi Instan Goreng" ] && noodles=$ID
        order=$((order + 1))
    done <<LIST
Air Mineral 600 ml|$drinks|4000|2500
Teh Kemasan 350 ml|$drinks|6000|4000
Susu UHT Cokelat 250 ml|$drinks|7500|5500
Minuman Isotonik 500 ml|$drinks|8000|6000
Mi Instan Goreng|$food|3500|2800
Mi Instan Kuah Ayam|$food|3500|2700
Biskuit Kelapa|$food|10000|7500
Keripik Singkong|$food|12000|8000
Cokelat Batang|$food|15000|11000
Sabun Mandi|$daily|5000|3500
Pasta Gigi 120 g|$daily|14000|10500
Tisu Wajah|$daily|11000|8000
LIST

    item "Es Teh Manis" "$drinks" 5000 '{"costAmount":"1500"}'
    item "Roti Bakar Cokelat" "$food" 18000 '{"costAmount":"8000"}'
    item "Pisang Goreng" "$food" 12000 '{"costAmount":"5000"}'
    item "Nasi Goreng" "$food" 25000 '{"costAmount":"12000"}'
    item "Isi Pulsa" "$services" 2000 '{"saleKind":"pass_through"}'
    item "Tarik Tunai" "$services" 5000 '{"saleKind":"cash_withdrawal"}'
    item "Jasa Bungkus Kado" "$services" 5000 '{"saleKind":"open_price"}'

    item "Biji Kopi" "" null '{"unit":"g","isStocked":true,"isIngredient":true}'
    beans=$ID && stock "$ID" 2000 250
    item "Susu Segar" "" null '{"unit":"ml","isStocked":true,"isIngredient":true}'
    milk=$ID && stock "$ID" 10000 20
    item "Gula Aren Cair" "" null '{"unit":"ml","isStocked":true,"isIngredient":true}'
    sugar=$ID && stock "$ID" 2000 40
    item "Gelas Plastik" "" null '{"isStocked":true,"isIngredient":true}'
    cup=$ID && stock "$ID" 200 500

    create /modifier-groups '{name: "Ukuran", minChoices: 1, maxChoices: 1, isActive: true, options: [
        {name: "Reguler", priceDelta: 0, isActive: true, ingredientDeltas: []},
        {name: "Besar", priceDelta: 5000, isActive: true, ingredientDeltas: [{ingredientId: $milk, quantity: "60"}]}]}' \
        --arg milk "$milk"
    size=$ID
    create /modifier-groups '{name: "Tambahan", minChoices: 0, maxChoices: 2, isActive: true, options: [
        {name: "Extra Shot", priceDelta: 5000, isActive: true, ingredientDeltas: [{ingredientId: $beans, quantity: "9"}]},
        {name: "Extra Gula Aren", priceDelta: 2000, isActive: true, ingredientDeltas: [{ingredientId: $sugar, quantity: "10"}]}]}' \
        --arg beans "$beans" --arg sugar "$sugar"
    extras=$ID
    item "Es Kopi Susu Gula Aren" "$coffee" 18000 "{\"modifierGroupIds\":[\"$size\",\"$extras\"]}"
    create "/items/$ID/recipe-versions" '{lines: [{ingredientId: $beans, quantity: "18"},
        {ingredientId: $milk, quantity: "120"}, {ingredientId: $sugar, quantity: "20"},
        {ingredientId: $cup, quantity: "1"}]}' \
        --arg beans "$beans" --arg milk "$milk" --arg sugar "$sugar" --arg cup "$cup"

    create "/outlets/$outlet/stock-receipts" '{lines: $lines}' --argjson lines "$STOCK"

    create /discounts '{name: "Diskon Member 10%", kind: "percent", percent: "10", scope: "order"}'
    create /discounts '{name: "Mi Goreng Beli 2 Gratis 1", kind: "buy_get", scope: "line",
        buyQuantity: 2, getQuantity: 1, itemIds: [$item]}' --arg item "$noodles"

    echo "comment on database lumio is '$outlet'" | sql postgres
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
    if [ -n "$API_PID" ]; then
        kill "$API_PID" 2>/dev/null || true
        wait "$API_PID" 2>/dev/null || true
    fi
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
if [ -n "$shop" ]; then
    # The trial would end and leave the shop read only some weeks after it was made. It moves before
    # the API starts, whose first job writes the invoice of a trial that ends soon.
    echo "update subscription s set trial_ends_at = now() + interval '30 days'
        where tenant_id = (select tenant_id from account where email = '$EMAIL') and current_period_end is null
            and not exists (select 1 from invoice where tenant_id = s.tenant_id and status = 'open')" | sql lumio
fi

mkdir -p "$DIR"
# The build can take minutes, in which another program may have taken the port.
! busy "$PORT" || die "Port $PORT is in use. Set LUMIO_DEV_PORT to another one."
env -i PATH="$PATH" HOME="${HOME:-}" \
    LUMIO_ENV=development LUMIO_BIND_ADDR="127.0.0.1:$PORT" LUMIO_WEB_ORIGIN="$WEB_ORIGIN" \
    LUMIO_DATABASE_URL="postgres://lumio_app:$DB_PASSWORD@127.0.0.1:$DB_PORT/lumio" \
    LUMIO_PLAN_MONTHLY_PER_OUTLET=100000 LUMIO_PLAN_YEARLY_PER_OUTLET=1000000 \
    LUMIO_BANK_NAME="Bank Demo" LUMIO_BANK_ACCOUNT_NUMBER=0000000000 LUMIO_BANK_ACCOUNT_HOLDER="Lumio Demo" \
    "$API" >"$DIR/api.log" 2>&1 </dev/null &
API_PID=$!
tries=0
until ready && kill -0 "$API_PID" 2>/dev/null; do
    tries=$((tries + 1))
    if [ "$tries" -ge 60 ] || ! kill -0 "$API_PID" 2>/dev/null; then
        tail -n 20 "$DIR/api.log" >&2
        die "The API did not start."
    fi
    sleep 0.5
done

if [ -z "$shop" ]; then
    echo "Making the demo shop."
    make_shop
fi
print_shop

printf '\nThe log of the API follows. Ctrl-C stops it and keeps the data.\n'
tail -n +1 -f "$DIR/api.log" &
TAIL_PID=$!
# wait, unlike a command in the foreground, lets a signal through at once.
wait "$API_PID" || true
sleep 1
die "The API stopped."
