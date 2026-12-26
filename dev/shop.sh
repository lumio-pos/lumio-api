# shellcheck shell=bash
# The demo shop of dev/api.sh, which reads this file and has the functions that call the API. The data
# goes through the API, so it keeps every rule. Every name and number is made up.
# The single quoted texts with $ are jq programs.
# shellcheck disable=SC2016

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

# staff <name> <role> <outlet id> <PIN>
staff() {
    local role
    role=$(jq -r --arg name "$2" '.[] | select(.name == $name) | .id' <<<"$ROLES")
    create /staff '{name: $name, roleId: $role, hasAllOutlets: false, outletIds: [$outlet]}' \
        --arg name "$1" --arg role "$role" --arg outlet "$3"
    api PUT "/staff/$ID/pin" "{\"pin\":\"$4\"}"
}

# expense <days ago> <kind> <amount> <outlet id or ""> <note>
expense() {
    create /expenses '{businessDate: ($now + 25200 - $days * 86400 | todate[:10]), kind: $kind, amount: $amount,
        outletId: (if $outlet == "" then null else $outlet end), note: $note}' \
        --argjson now "$NOW" --argjson days "$1" --arg kind "$2" --argjson amount "$3" --arg outlet "$4" --arg note "$5"
}

# till <method> <path> [body]: a call of the till that was enrolled last, for the staff member of
# STAFF_PROOF when there is one.
till() {
    local COOKIE='' CSRF='' TOKEN=$ACCESS
    api "$@"
}

# proof <JSON object>: the object signed with the key of the till (docs/contract/devices.md, "The
# device proof"). The container of the database has the tools, so the computer needs no openssl.
proof() {
    docker exec "$CONTAINER" bash -c '
        encode() { base64 -w 0 | tr +/ -_ | tr -d =; }
        input=$(printf %s "{\"alg\":\"ES256\",\"typ\":\"JWT\"}" | encode).$(printf %s "$1" | encode)
        # openssl writes the two numbers of the signature as DER, and a proof holds 32 bytes of each.
        numbers=$(printf %s "$input" | openssl dgst -sha256 -sign /tmp/till.key | openssl asn1parse -inform DER |
            sed -n "s/.*INTEGER *://p" | while read -r number; do printf "%64s" "$number"; done | tr " " 0)
        printf "%s.%s" "$input" "$(printf "$(sed "s/../\\\\x&/g" <<<"$numbers")" | encode)"' _ "$1"
}

# enrol <outlet id> <name>: a new till with a new key. Sets TILL to the answer, DEVICE to its id and
# ACCESS to its token.
enrol() {
    local code key signed body
    key=$(docker exec "$CONTAINER" bash -c 'openssl ecparam -name prime256v1 -genkey -noout -out /tmp/till.key &&
        openssl pkey -in /tmp/till.key -pubout' | grep -v '^-' | tr -d '\n')
    api POST "/outlets/$1/enrolment-codes" '{}'
    code=$(result .code)
    signed=$(proof "{\"code\":\"$code\",\"iat\":$NOW}")
    body=$(jq -nc --arg code "$code" --arg key "$key" --arg proof "$signed" '{code: $code, publicKey: $key, proof: $proof}')
    api POST /devices/enrol "$body"
    TILL=$(jq -c .result <<<"$BODY")
    ACCESS=$(jq -r .tokens.accessToken <<<"$TILL")
    DEVICE=$(jq -r .device.id <<<"$TILL")
    api PATCH "/devices/$DEVICE" "{\"name\":\"$2\"}"
}

# sell <number of the till> <front part of the receipt number> <sales of a quiet day> <cashier id>
# <manager id>: pushes the last 28 days of the till.
sell() {
    local body who
    who=$(jq -c --argjson number "$1" --arg prefix "$2" --arg cashier "$4" --arg manager "$5" '{number: $number,
        prefix: $prefix, letter: .device.deviceLetter, epoch: .deviceEpoch, cashier: $cashier, manager: $manager}' <<<"$TILL")
    jq -c -f "$ROOT/dev/till.jq" --argjson now "$NOW" --argjson count "$3" --argjson till "$who" \
        <<<"$CATALOGUE" >"$DIR/push"
    while IFS= read -r body; do
        till POST /sync/push "$body"
        jq -e '.result.results | all(.status == "applied")' <<<"$BODY" >/dev/null || die "A sale was not taken: $BODY"
    done <"$DIR/push"
    rm "$DIR/push"
}

# stock_record <kind of record> <days ago> <jq object>: a stock record that the staff member of
# STAFF_PROOF made on the till. item(<name>) in the object is the id of an item.
stock_record() {
    local body program
    new_id
    program='def item($name): .items[] | select(.name == $name) | .id;
        {id: $id, occurredAt: ($now - $days * 86400 | todate)} + '$3
    body=$(jq -c --arg id "$ID" --argjson now "$NOW" --argjson days "$2" "$program" <<<"$CATALOGUE")
    till POST "/outlets/$(jq -r .device.outletId <<<"$TILL")/$1" "$body"
}

make_shop() {
    local outlet branch tenders name kind shelf price cost barcode order
    local drinks food daily coffee services beans milk sugar cup size extras noodles
    local cashier manager branch_cashier branch_manager items groups threshold id hash lines sale STAFF_PROOF=''
    NOW=$(date +%s)

    api POST /auth/sign-up/email "{\"email\":\"$EMAIL\"}"
    # Nothing sends the code and only its hash is stored, so a known one is planted.
    echo "update pending_registration set code_hash = identity_code_hash(email, '000000') where email = '$EMAIL'" | sql lumio
    api POST /auth/verify-email "{\"email\":\"$EMAIL\",\"code\":\"000000\",\"password\":\"$PASSWORD\",\"businessName\":\"Toko Demo\"}"
    sign_in

    create /legal-entities '{name: "PT Toko Demo"}'
    create /outlets '{name: "Outlet Pusat", timeZone: "Asia/Jakarta", address: "Jalan Contoh 1, Jakarta", phone: "021 0000000",
        legalEntityId: $entity}' --arg entity "$ID"
    outlet=$ID
    api PATCH "/outlets/$outlet" '{"receiptPrefix":"PUSAT"}'
    api PUT "/outlets/$outlet/receipt-settings" \
        '{"headerText":"Toko Demo","footerText":"Terima kasih","paperWidth":"mm58","orderTicketEnabled":true}'
    create /outlets '{name: "Outlet Cabang", timeZone: "Asia/Jakarta"}'
    branch=$ID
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
QRIS EDC|edc_qris
Transfer|bank_transfer
LIST
    for id in "$outlet" "$branch"; do
        api PUT "/outlets/$id/tenders" "{\"tenderIds\":$tenders}"
    done

    api GET /roles
    ROLES=$(jq -c .result <<<"$BODY")
    staff "$MANAGER" Manager "$outlet" "$MANAGER_PIN"
    manager=$ID
    staff "$CASHIER" Cashier "$outlet" "$CASHIER_PIN"
    cashier=$ID
    staff "Manajer Cabang" Manager "$branch" 418205
    branch_manager=$ID
    staff "Kasir Cabang" Cashier "$branch" 936471
    branch_cashier=$ID
    create /invitations '{staffId: $staff, email: "manajer@example.com"}' --arg staff "$branch_manager"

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
        item "$name" "$shelf" "$price" "{\"barcode\":\"$barcode\",\"isStocked\":true,\"isTaxed\":false}"
        stock "$ID" 100 "$cost"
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
    beans=$ID && stock "$ID" 4000 250
    item "Susu Segar" "" null '{"unit":"ml","isStocked":true,"isIngredient":true}'
    milk=$ID && stock "$ID" 20000 20
    item "Gula Aren Cair" "" null '{"unit":"ml","isStocked":true,"isIngredient":true}'
    sugar=$ID && stock "$ID" 4000 40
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

    for id in "$outlet" "$branch"; do
        create "/outlets/$id/stock-receipts" '{reference: "STOK-AWAL", lines: $lines}' --argjson lines "$STOCK"
    done

    create /discounts '{name: "Diskon Member 10%", kind: "percent", percent: "10", scope: "order"}'
    create /discounts '{name: "Mi Goreng Beli 2 Gratis 1", kind: "buy_get", scope: "line",
        buyQuantity: 2, getQuantity: 1, itemIds: [$item]}' --arg item "$noodles"

    api GET '/items?pageSize=200'
    items=$BODY
    api GET /modifier-groups
    groups=$BODY
    api GET /tenders
    tenders=$BODY
    api GET /discounts
    CATALOGUE=$(printf '%s\n' "$items" "$groups" "$tenders" "$BODY" |
        jq -sc '{items: .[0].result, groups: .[1].result, tenders: .[2].result, discounts: .[3].result}')

    enrol "$outlet" "Tablet Lama"
    api POST "/devices/$DEVICE/revoke"
    enrol "$branch" "Kasir Cabang"
    sell 2 CABANG 5 "$branch_cashier" "$branch_manager"
    enrol "$outlet" "Kasir Depan"
    create "/devices/$DEVICE/printers" '{name: "Printer Struk", connection: "bluetooth", address: "00:00:00:00:00:01"}'
    create "/devices/$DEVICE/printers" '{name: "Printer Dapur", connection: "network", address: "192.0.2.10", paperWidth: "mm80"}'
    # The delivery goes before the sales, as in the queue of a till.
    hash=$(printf %s "$ACCESS" | docker exec -i "$CONTAINER" openssl dgst -sha256 -binary | base64 | tr +/ -_ | tr -d =)
    STAFF_PROOF=$(proof "{\"deviceId\":\"$DEVICE\",\"staffId\":\"$manager\",\"tokenHash\":\"$hash\",\"iat\":$NOW}")
    stock_record stock-receipts 10 '{reference: "SJ-0012", note: "Kiriman mingguan", lines: [
        {itemId: item("Mi Instan Goreng"), quantity: "40", unitCostAmount: "2900"},
        {itemId: item("Cokelat Batang"), quantity: "24", unitCostAmount: "11500"},
        {itemId: item("Susu Segar"), quantity: "5000", unitCostAmount: "21"}]}'
    sell 1 PUSAT 12 "$cashier" "$manager"
    stock_record waste-entries 8 '{itemId: item("Susu Segar"), quantity: "750", reason: "spoiled"}'
    stock_record waste-entries 5 '{itemId: item("Gelas Plastik"), quantity: "4", reason: "damaged"}'
    stock_record waste-entries 2 '{itemId: item("Susu UHT Cokelat 250 ml"), quantity: "3", reason: "expired"}'
    stock_record stock-adjustments 4 '{itemId: item("Biskuit Kelapa"), quantityDelta: "-2", reason: "correction", note: "Salah catat"}'

    while IFS='|' read -r name threshold; do
        id=$(jq -r --arg name "$name" '.items[] | select(.name == $name) | .id' <<<"$CATALOGUE")
        api PUT "/outlets/$outlet/stock-levels/$id/low-stock-threshold" "{\"lowStockThreshold\":\"$threshold\"}"
    done <<LIST
Minuman Isotonik 500 ml|20
Mi Instan Goreng|30
Tisu Wajah|20
Gelas Plastik|100
Biji Kopi|1500
LIST
    # Most shelves hold what they should.
    api GET "/outlets/$outlet/stock-levels?pageSize=200"
    lines=$(jq -c '[.result[] | select(.unit == "pcs")] | to_entries | map({itemId: .value.itemId,
        countedQuantity: ([(.value.onHand | tonumber) - [0, 0, 1, 0, 2][.key % 5], 0] | max | tostring)})' <<<"$BODY")
    create "/outlets/$outlet/stock-counts" '{name: "Hitung mingguan", lines: $lines}' --argjson lines "$lines"

    # A refund of the back office, besides those of the tills.
    id=$(jq -r '.tenders[] | select(.kind == "bank_transfer") | .id' <<<"$CATALOGUE")
    api GET "/sales?outletId=$outlet&status=paid&limit=1&tenderId=$id"
    api GET "/sales/$(result '[0].id')"
    sale=$(result '')
    create "/sales/$(result .id)/refunds" '{reason: "quality_issue", tenderId: $sale.tenders[0].tenderId,
        lines: [{saleLineId: $sale.lines[0].id, quantity: 1, stockAction: "waste"}]}' --argjson sale "$sale"

    expense 24 rent 2500000 "$outlet" "Sewa bulanan"
    expense 24 rent 1500000 "$branch" "Sewa bulanan"
    expense 12 utilities 450000 "$outlet" "Listrik dan air"
    expense 3 wages 1800000 "" "Gaji paruh waktu"
    expense 1 other 120000 "" "Cetak spanduk"

    # Two things the API cannot do, because it takes the time of a record from its own clock. A push
    # that is more than 7 days late flags what it holds, and these tills pushed each day in time. And no
    # record of stock goes back more than 14 days, but the first goods came before the first sale.
    sql lumio <<'SQL'
update sale set flags = array_remove(flags, 'clock_out_of_range'), received_at = sold_at
    where 'clock_out_of_range' = any (flags);
update refund set flags = array_remove(flags, 'clock_out_of_range') where 'clock_out_of_range' = any (flags);
update shift set flags = array_remove(flags, 'clock_out_of_range'), open_received_at = opened_at, close_received_at = closed_at
    where 'clock_out_of_range' = any (flags);
update stock_movement m set occurred_at = first.at, business_date = business_date(first.at, m.outlet_id)
    from (select outlet_id, min(opened_at) - interval '1 hour' as at from shift group by outlet_id) first
    where first.outlet_id = m.outlet_id and m.reference = 'STOK-AWAL';
SQL

    echo "comment on database lumio is '$outlet'" | sql postgres
}
