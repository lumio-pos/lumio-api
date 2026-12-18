# Indonesian payments and tax

What the research says about payments and tax that touch the API: QRIS and other tenders,
why the vendor must not hold merchant funds, PPN and PKP status, PBJT on food and drink, service
charge, cash rounding, regional tapping boxes, and Google Play billing for the subscription.

The decisions already taken (owner answers of 10 December 2026): manual tenders only at launch
(cash, plus EDC, static QRIS and bank transfer with an optional reference number), no payment
gateway at launch, dynamic QRIS and ECR-linked EDC in phase 2 (Q8). The vendor is not PKP (Q7).
Billing for the subscription is web-only (Q6). The tenant enters its own PBJT rate and there is no
default cash rounding (Q21), a point the owner marked as not yet confirmed. Decided by the owner
on 17 December 2026: the PBJT rate is set per tenant and an outlet can override it, so only the
cash rounding answer is still to confirm. Decided by the owner
on 11 December 2026: the payment gateway stays in phase 2, Lumio customer service switches it on
for a tenant that asks, and GoFood is built before it as the first integration after release 1.
Nothing here is tax or legal advice.

How to read this file. Each bullet under "Findings" is a sourced fact: the link and the check
date at the end of the bullet cover every sentence in it. "Search summary" means only a
search-engine summary of the page was seen. A bullet that starts with "Assessment" is a
judgement, not a sourced fact.

## QRIS and other tenders

### Findings

- From 1 October 2026, QRIS merchant discount rate (MDR) is 0 % up to Rp500,000 per transaction for micro merchants and 0 % up to Rp100,000 for small, medium and large merchants. ([Bank Indonesia news release](https://www.bi.go.id/en/publikasi/ruang-media/news-release/Pages/sp_2815926.aspx), checked 2026-12-09)
- Above those thresholds the regular MDR is 0.3 % for micro merchants and 0.7 % for the others. The MDR is borne by the merchant and may not be charged to consumers. ([Bank Indonesia: MDR QRIS](https://www.bi.go.id/id/publikasi/ruang-media/cerita-bi/Pages/mdr-QRIS.aspx), checked 2026-12-09)
- A static QRIS is a permanent code per merchant where the customer types the amount. A dynamic QRIS is created per transaction with the amount embedded, and banks offer APIs that create it and send a payment notification. ([BCA: QRIS Bisnis](https://www.bca.co.id/id/bisnis/produk/penerimaan-bisnis/qris-bisnis), [BRI developers: QRIS MPM dinamis](https://developers.bri.co.id/en/docs/qris-merchant-presented-mode-mpm-dinamis-v11), checked 2026-12-09)
- BCA offers an ECR interface that links a cash register to BCA EDC terminals, so the sale amount is entered once, and the cashier app Kawn partnered with BCA for it. ([Gizmologi on Kawn and BCA](https://gizmologi.id/apps/aplikasi-kasir-kawn-interface-bca/?noamp=mobile), checked 2026-12-09)

### Assessment

- Assessment: with manual tenders, the API records the tender type, the amount and an optional reference number (for example the last digits of an EDC slip or a transfer reference). It never talks to a bank at launch.
- Assessment: each outlet has its own list of enabled tenders, so the client shows only what the outlet accepts.
- Assessment: a surcharge on QRIS payments must not be offered, because the MDR may not be passed to the consumer.

## Who may hold merchant funds

### Findings

- Bank Indonesia regulation PBI 10/2025 takes effect on 31 March 2026 and replaces the earlier payment-service rules. ([Bank Indonesia: PBI 10/2025](https://www.bi.go.id/id/publikasi/peraturan/pages/pbi_102025.aspx), [ABNR](https://www.abnrlaw.com/news/decoding-the-future-of-indonesian-payments-from-primary-psps-to-critical-supporters), checked 2026-12-09)
- Licensing is by activity bundle. Bundle 1b covers forwarding payment transactions and instructions and "may include facilitating receipt of proceeds through sub-accounts provided to goods and/or service providers". ([Chambers Fintech 2026 Indonesia](https://chambers.com/practice-guides/guides/fintech-2026/indonesia/law-and-practice), checked 2026-12-09)

### Assessment

- Assessment: a POS that shows a checkout from a licensed gateway and lets funds settle straight to the merchant's own account is a technology provider. A POS that collects money into its own account and pays merchants out looks like bundle 1b activity and needs a licence or a licensed partner. When the gateway comes in phase 2, the funds flow needs counsel first.

## PPN and PKP status

### Findings

- PMK 131/2024 sets PPN at 12 % on a base of 11/12 of the price for non-luxury goods and services, which is 11 % in effect. ([DJP: PMK 131/2024](https://www.pajak.go.id/id/node/113453), checked 2026-12-09)
- A business must register as PKP once its turnover exceeds Rp4.8 billion in a book year, and smaller businesses may opt in. ([DDTC: PKP registration deadline](https://news.ddtc.co.id/berita/nasional/1823581/ingat-ini-batas-waktu-pengusaha-wajib-dikukuhkan-jadi-jadi-pkp), [Online-Pajak: becoming PKP](https://www.online-pajak.com/tentang-efaktur-ppn/syarat-menjadi-pkp-2/), checked 2026-12-09)
- A PKP retailer's tax invoice may take the form of a cash-register receipt, which may omit the buyer's name and tax number. ([Pajakku: tax invoices for retailers](https://pajakku.com/artikel/implementasi-faktur-pajak-bagi-pedagang-eceran), checked 2026-12-09)
- PP 20/2026 keeps the 0.5 % final income tax for small businesses with turnover up to Rp4.8 billion (secondary report, the official page did not load). ([DJP: PP 20/2026](https://www.pajak.go.id/id/node/119950), checked 2026-12-09)

### Assessment

- Assessment: PKP status belongs to the legal entity, which is why the decided hierarchy has an optional legal entity between tenant and outlet. A PKP retail tenant needs receipts that show the PPN base and amount, and a non-PKP tenant shows no PPN.
- Assessment: the vendor's own non-PKP status (Q7) concerns the subscription invoice, not the tenant's receipts.

## PBJT on food and drink, and service charge

### Findings

- UU HKPD Pasal 51 makes restaurant food and drink a regional tax (PBJT) with a maximum rate of 10 %, which regions may set lower. Businesses below a regional turnover threshold are excluded, and the base is the payment received after discounts. ([Ortax: PBJT makanan dan minuman](https://ortax.org/pbjt-makanan-minuman), checked 2026-12-09)
- Eating at a restaurant is not subject to PPN. ([DJP: makan di restoran tidak kena PPN](https://www.pajak.go.id/id/artikel/makan-di-restoran-tidak-kena-ppn), checked 2026-12-09)
- The turnover threshold differs by region, for example Rp42 million a month in DKI Jakarta and Rp120 million in Bogor. ([DDTCNews: apa itu PBJT, 19 Apr 2024](https://news.ddtc.co.id/apa-itu-pbjt-atas-makanan-dan-minuman-1802052), checked 2026-12-09)
- Bapenda Jakarta's guide subtracts the discount first, then adds the service charge, then applies PBJT to that total (search summary). ([Bapenda Jakarta: buku saku PBJT](https://bapenda.jakarta.go.id/peraturan-perpajakan/unduh/buku-saku-pbjt-makanan-dan-minuman), checked 2026-12-09)
- Explainers treat the service charge as part of the PBJT base, but they disagree on whether the discount comes off before the service charge is computed. ([Klikpajak](https://klikpajak.id/blog/10-persen-pajak-restoran), [Detik](https://news.detik.com/berita/d-7529399/bagaimana-menghitung-pbjt-makanan-dan-minuman-begini-caranya), checked 2026-12-09)

### Assessment

- Assessment: the bill calculation order is discount, then service charge, then PBJT on the total, with each shown as its own line and rounded per bill. The order should be a setting per tenant or outlet until a Perda text settles it.
- The PBJT rate is a setting the tenant enters, and an outlet can override it (decided by the owner on 17 December 2026). Outlets in different regions can have different rates.

## Cash rounding

### Findings

- Permendag 35/2013 Pasal 6 lets a business round a price with regard to the rupiah denominations in circulation, and requires the rounding to be told to the consumer at payment. It does not say whether to round up or down. The source is a 2016 article, and the regulation's current status was not checked. ([Hukumonline: pembulatan harga](https://www.hukumonline.com/klinik/a/aturan-tentang-pembulatan-harga-barang-di-supermarket-lt56c7f9f603c79), checked 2026-12-09)

### Assessment

- Assessment: with no default rounding (Q21), the API stores any rounding a tenant switches on as a separate amount on the sale, so reports and tax bases stay exact.

## Regional tapping boxes

### Findings

- Regions are installing transaction recorders (tapping boxes) at restaurants in 2026, refusal can bring sanctions, and vendor sources say the box connects to the cashier system so data reaches the regional tax server. ([DDTC: sanctions for refusing a tapping box](https://news.ddtc.co.id/berita/daerah/1817889/tolak-pasang-tapping-box-di-tempat-usaha-wp-bisa-kena-3-sanksi-ini), [DDTC: Cirebon](https://news.ddtc.co.id/berita/internasional/1816976/optimalkan-pbjt-cirebon-akan-tambah-tapping-box), [Klikpajak: tapping box](https://klikpajak.id/blog/tapping-box-pajak), checked 2026-12-09)

### Assessment

- Assessment: there is no national API. An export of each outlet's transactions (complete, tamper-evident, near real time) is the general answer, and each region is its own integration project. Not in release 1.

## Subscription billing and Google Play

### Findings

- Google Play's payments policy requires Play billing for in-app digital purchases, lists cloud software and business software as covered, and forbids leading users to other payment methods inside the app unless an alternative-billing or external-link programme applies. ([Google Play payments policy](https://support.google.com/googleplay/android-developer/answer/9858738?hl=en), checked 2026-12-09)

### Assessment

- Assessment: with web-only billing (Q6), the Android apps must not show prices, plan pages or payment links. The API should send the apps only the subscription state (trial, active, grace, read-only) and when it changes.
