# Writes what one till of the demo shop did in the last days, as the bodies of POST /sync/push, one a
# line. The same arguments give the same sales, so two shops differ only in their dates.
# Input: the items, groups, tenders and discounts of the shop. Arguments: now (seconds since 1970),
# count (sales of a quiet day) and till (number, letter, prefix, epoch, cashier, manager).

. as $shop
# The outlets of the demo are in Jakarta, which has no summer time.
| 25200 as $zone
| 28 as $days
| ($shop.items | map({key: .name, value: .}) | from_entries) as $items
| ([$shop.groups[] as $group | $group.options[] | {key: .name, value: (. + {group: $group.id})}] | from_entries) as $options
| ($shop.tenders | map({key: .kind, value: .}) | from_entries) as $tenders
| ($shop.discounts | map({key: .kind, value: .}) | from_entries) as $discounts

| def digits($width): "000000000000\(.)"[-$width:];
  # The kinds: 1 operation, 2 shift, 3 sale, 4 line, 5 payment, 6 discount, 7 cash record, 8 refund.
  def id($kind; $n): "\($till.number | digits(8))-000\($kind)-4000-8000-\($n | digits(12))";
  def half_up($a; $b): (2 * $a + $b) / (2 * $b) | floor;
  # Splits the total by the largest remainder, as a till does (docs/contract/sync.md, "SaleLine").
  def split($total; $weights):
      ($weights | add // 0) as $sum
      | if $sum == 0 then $weights | map(0) else
          ($weights | to_entries | map({key, share: ($total * .value / $sum | floor), rest: ($total * .value % $sum)})) as $shares
          | ($total - ($shares | map(.share) | add)) as $left
          | $shares | sort_by(-.rest, .key) | to_entries
          | map(.value + {share: (.value.share + (if .key < $left then 1 else 0 end))})
          | sort_by(.key) | map(.share)
        end;

  # What customers buy, in turn. A price is typed for the items that have none of their own. The
  # manager rings up what a cashier may not.
  def baskets: [
      {lines: [{item: "Es Kopi Susu Gula Aren", options: ["Reguler"]}]},
      {lines: [{item: "Nasi Goreng"}, {item: "Es Teh Manis"}]},
      {lines: [{item: "Es Kopi Susu Gula Aren", quantity: 2, options: ["Besar", "Extra Shot"]}, {item: "Roti Bakar Cokelat"}]},
      {lines: [{item: "Mi Instan Goreng", quantity: 3, gift: true}, {item: "Air Mineral 600 ml", quantity: 2}]},
      {lines: [{item: "Sabun Mandi", quantity: 2}, {item: "Pasta Gigi 120 g"}, {item: "Tisu Wajah"}], member: true},
      {lines: [{item: "Isi Pulsa", price: 50000}], pay: "cash"},
      {lines: [{item: "Pisang Goreng", quantity: 2}, {item: "Teh Kemasan 350 ml", quantity: 2}]},
      {lines: [{item: "Es Kopi Susu Gula Aren", options: ["Reguler", "Extra Gula Aren"], note: "Sedikit es"}, {item: "Pisang Goreng"}], member: true},
      {lines: [{item: "Tarik Tunai", price: 100000}], pay: "static_qris"},
      {lines: [{item: "Biskuit Kelapa"}, {item: "Susu UHT Cokelat 250 ml", quantity: 2}, {item: "Cokelat Batang"}]},
      {lines: [{item: "Nasi Goreng", quantity: 3}, {item: "Minuman Isotonik 500 ml", quantity: 3}], off: 5000, by: "manager"},
      {lines: [{item: "Mi Instan Kuah Ayam", quantity: 2}, {item: "Keripik Singkong"}]},
      {lines: [{item: "Cokelat Batang", quantity: 2}, {item: "Jasa Bungkus Kado", price: 10000}], by: "manager"}
  ];
  def payments: ["cash", "static_qris", "cash", "edc_card", "cash", "edc_qris", "split", "cash", "bank_transfer"];

  def lines($basket; $n):
      [$basket.lines[]
       | $items[.item] as $item
       | (.options // [] | map($options[.])) as $chosen
       | (.quantity // 1) as $quantity
       | (.price // $item.price) as $price
       | {itemId: $item.id, itemName: $item.name, barcode: $item.barcode, recipeVersionId: $item.currentRecipeVersionId,
          quantity: $quantity, listUnitPrice: $price, note, discounts: [],
          modifiers: ($chosen | map({modifierId: .id, modifierGroupId: .group, name, priceDelta,
              ingredientDeltas: (.ingredientDeltas | map({ingredientId, quantity}))})),
          taxRatePercent: (if $item.isTaxed then "10" else null end),
          lineAmount: (($price + ($chosen | map(.priceDelta) | add // 0)) * $quantity), gift}
       # A service is the money that is handed on, and then the fee.
       | if $item.saleKind == "pass_through" or $item.saleKind == "cash_withdrawal"
         then (. + {isPassThrough: true}), (. + {listUnitPrice: $item.price, lineAmount: $item.price})
         else . end]
      | to_entries | map(.value + {id: id(4; $n * 10 + .key), position: (.key + 1), netAmount: .value.lineAmount});

  def discount($id; $values; $amount):
      .netAmount -= $amount
      | .discounts += [{applicationId: $id, discountId: null, name: "Diskon Manual", kind: "amount", scope: "order", origin: "manual",
                        percent: null, amount: $amount, reason: null, beneficiaryStaffId: null} + $values];

  # One discount of the whole order, on what the lines still cost and never on money that is handed on.
  def order_discount($n; $values; f):
      map(if .isPassThrough then 0 else .netAmount end) as $weights
      | split(($weights | add | f); $weights) as $shares
      | to_entries | map($shares[.key] as $share | .value | if $share > 0 then discount(id(6; $n * 10); $values; $share) else . end);

  def discounted($basket; $n):
      ($discounts.buy_get) as $offer
      | map(if .gift then discount(id(6; $n * 10 + .position); {discountId: $offer.id, name: $offer.name, scope: "line", origin: "preset"};
              (.quantity / ($offer.buyQuantity + $offer.getQuantity) | floor) * $offer.getQuantity * .listUnitPrice) else . end)
      | if $basket.member then
            order_discount($n; {discountId: $discounts.percent.id, name: $discounts.percent.name, kind: "percent", origin: "preset",
                percent: $discounts.percent.percent}; half_up(. * ($discounts.percent.percent | tonumber); 100))
        elif $basket.off then order_discount($n; {reason: "Pelanggan tetap"}; $basket.off)
        else . end;

  # The payments of a total. A cash payment is handed over in notes of 10,000, or as it is.
  def paid($way; $total; $n):
      def payment($kind; $amount; $nth):
          {id: id(5; $n * 10 + $nth), tenderId: $tenders[$kind].id, kind: $kind, name: $tenders[$kind].name, amount: $amount,
           tenderedAmount: (if $kind != "cash" then null elif $n % 3 == 0 then $amount else ($amount / 10000 | ceil) * 10000 end),
           referenceNumber: (if $kind == "cash" or $n % 5 == 0 then null else "REF\($till.number)\($n | digits(7))" end)};
      if $way == "split" and $total >= 20000
      then ($total / 2000 | floor | . * 1000) as $cash | [payment("cash"; $cash; 1), payment("edc_card"; $total - $cash; 2)]
      else [payment(if $way == "split" then "cash" else $way end; $total; 1)] end;

  def sale($basket; $way; $slot; $shift):
      $slot.n as $n
      | (lines($basket; $n) | discounted($basket; $n)) as $lines
      | ($lines | map(if .taxRatePercent then .netAmount else 0 end)) as $taxed
      | ($taxed | add) as $base
      | half_up($base; 10) as $tax
      | split($tax; $taxed) as $taxes
      | ($lines | to_entries | map(.value + {totalAmount: (.value.netAmount + $taxes[.key])} | del(.gift))) as $lines
      | ($lines | map(.totalAmount) | add) as $total
      | paid($way; $total; $n) as $tendered
      | {id: id(3; $n), shiftId: $shift, staffId: $till[$basket.by // "cashier"], soldAt: ($slot.at | todate),
         orderNumber: "\($till.letter)-\($slot.nth | digits(3))", receiptNumber: "\($till.prefix)-\($till.letter)-\($n | digits(6))",
         orderNote: (if $n % 17 == 0 then "Dibawa pulang" else null end), lines: $lines, isTaxInclusive: false,
         taxes: (if $base > 0 then [{taxType: "pbjt", ratePercent: "10", baseAmount: $base, amount: $tax}] else [] end),
         itemsAmount: ($lines | map(.lineAmount) | add), discountAmount: ($lines | map(.discounts[].amount) | add // 0),
         taxAmount: $tax, totalAmount: $total, tenders: $tendered,
         changeAmount: ($tendered | map(if .tenderedAmount then .tenderedAmount - .amount else 0 end) | add)};

  # One unit of the first line on most days and the whole sale on the others.
  def refund($sale; $slot; $day):
      {id: id(8; $slot.n), saleId: $sale.id, shiftId: $sale.shiftId, staffId: $till.cashier, refundedAt: ($slot.at + 240 | todate),
       reason: ["customer_returned", "wrong_item", "quality_issue", "cashier_error", "other"][$day % 5],
       note: (if $day % 5 == 4 then "Pelanggan batal membeli" else null end),
       tenderId: $sale.tenders[0].tenderId, kind: $sale.tenders[0].kind, referenceNumber: null,
       lines: (if $day % 2 == 0 then [$sale.lines[0] | .refunded = 1] else $sale.lines | map(.refunded = .quantity) end
           | map({saleLineId: .id, quantity: .refunded, amount: half_up(.totalAmount * .refunded; .quantity),
                  stockAction: (if $day % 2 == 0 then "return_to_stock" else "waste" end)}))};

  # The cash records of a day: after which sale, and what.
  def cash_records($day): [
      (select($day % 7 == 3) | [1, "pay_in", 100000, "float_added", "Tambah uang kecil"]),
      (select($day % 3 == 0) | [2, "pay_out", 25000, "expense", "Beli es batu"]),
      (select($day % 5 == 1) | [2, "pay_out", 60000, "stock_purchase", "Pasar pagi, pisang dan roti"]),
      (select($day % 14 == 6) | [3, "pay_out", 150000, "owner_withdrawal", "Diambil pemilik"]),
      (select($day % 9 == 8) | [3, "pay_out", 15000, "other", "Uang parkir"]),
      (select($day % 4 == 2) | [4, "pay_out", 200000, "bank_deposit", "Setor ke bank"])
  ];
  def cash_record($shift; $at; $number; $kind; $amount; $reason; $note):
      {at: $at, type: "cash_movement.create", field: "cashMovementCreate",
       cash: (if $kind == "pay_in" then $amount else -$amount end),
       body: {movementId: id(7; $number), shiftId: $shift, $kind, $amount, $note, $reason, createdAt: ($at | todate),
              createdByStaffId: $till.cashier}};

  # The shift of a day and all that happened in it, in the order of time. The shift of today is
  # open. When the shop is made early in the morning it began 2 hours ago, but not before midnight,
  # and it has only the sales that there was time for.
  def shift($day; $count; $before):
      (((($now + $zone) / 86400 | floor) - ($days - 1 - $day)) * 86400 - $zone) as $midnight
      | ($day == $days - 1) as $today
      | (if $today then [$midnight + 28800, ([$midnight, $now - 7200] | max)] | min else $midnight + 28800 end) as $opened
      | (if $today then [$opened, $now - 60] | max else $midnight + 75600 end) as $closed
      | ([$count, (($closed - $opened) / 300 | floor)] | min) as $count
      | id(2; $day + 1) as $shift
      | (($closed - $opened) / ($count + 1) | floor) as $step
      | [range(1; $count + 1) | {nth: ., n: ($before + .), at: ($opened + $step * .)}
         | . as $slot
         | baskets[($slot.n * 5) % (baskets | length)] as $basket
         | sale($basket; $basket.pay // payments[($slot.n * 4 + $day) % (payments | length)]; $slot; $shift) as $sale
         | {at: .at, type: "sale.create", field: "saleCreate", body: $sale,
            cash: ($sale.tenders | map(select(.kind == "cash").amount) | add // 0), $slot, $sale}] as $sales
      | [$sales[],
         # The cash that a customer paid for by QRIS leaves the drawer.
         ($sales[] | select($items[.sale.lines[0].itemName].saleKind == "cash_withdrawal")
          | cash_record($shift; .at; .slot.n * 10; "pay_out"; .sale.lines[0].totalAmount; "cash_withdrawal"; "Tarik tunai \(.sale.receiptNumber)")),
         ([$sales[] | select(.sale.lines[0].isPassThrough or (.sale.tenders | length) > 1 | not)][1] | select(. and $day % 3 == 1)
          | refund(.sale; .slot; $day) as $refund
          | {at: (.at + 240), type: "refund.create", field: "refundCreate", body: $refund,
             cash: (if $refund.kind == "cash" then -($refund.lines | map(.amount) | add) else 0 end)}),
         (cash_records($day) | map(select(.[0] <= $count)) | to_entries[]
          | cash_record($shift; $opened + $step * .value[0] + 120; ($before + .key + 1) * 10 + 1; .value[1]; .value[2]; .value[3]; .value[4]))]
      | sort_by(.at)
      | (500000 + (map(.cash) | add)) as $expected
      | [{type: "shift.open", field: "shiftOpen", at: $opened,
          body: {shiftId: $shift, openedAt: ($opened | todate), openedByStaffId: $till.cashier, openingFloat: 500000}}]
        + . + (if $today then [] else
        [{type: "shift.close", field: "shiftClose", at: $closed,
          body: {shiftId: $shift, closedAt: ($closed | todate), closedByStaffId: $till.cashier,
                 countedCash: ($expected + [0, 0, -2000, 0, 500, 0, -5000, 0][$day % 8])}}] end);

  [foreach range($days) as $day ({count: 0, before: 0};
      {before: (.before + .count), count: ($count + [0, 1, 3, 2, 0, 4, 1][$day % 7])};
      shift($day; .count; .before)[])]
  | to_entries
  | map(.key as $key | .value | {id: id(1; $key + 1), createdEpoch: $till.epoch, sequence: ($key + 1), type, version: 1,
        createdAt: (.at | todate), (.field): .body})
  | range(0; length; 50) as $from
  | {deviceEpoch: $till.epoch, clientVersion: "1.0.0", operations: .[$from:$from + 50],
     pendingOperationCount: ([length - $from - 50, 0] | max)}
