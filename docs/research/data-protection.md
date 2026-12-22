# Data protection and data residency

What Indonesian data-protection law means for the API: who is controller and who is processor,
which duties need features (records of processing, breach notice, data-subject requests,
deletion), whether data may leave Indonesia, and the electronic system operator (PSE)
registration. The owner handles legal matters and engages counsel (owner decision Q9). Nothing
here is legal advice.

How to read this file. Each bullet under "Findings" is a sourced fact: the link and the check
date at the end of the bullet cover every sentence in it. "Secondary source" means a law-firm or
news summary, not the official text. "Search snippet" means only a search-engine summary was
seen. A bullet that starts with "Assessment" is a judgement, not a sourced fact.

## The law and its implementing regulation

### Findings

- UU 27/2022 (UU PDP) is in force and its two-year adjustment period has ended. PP 33/2026, its implementing regulation, was enacted on 16 July 2026, has 225 articles and takes effect on 16 January 2027 (Article 225). Secondary source. ([RSM Indonesia client alert on PP 33/2026](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), [SIP Law: PP 33/2026](https://siplawfirm.id/resources/pp-33-2026-pelindungan-data-pribadi), checked 2026-12-09)
- Consent must be explicit, freely given, informed, specific and unambiguous, with a way to withdraw it and evidence that it was given, and controllers keep a record of processing activities (Article 74). Secondary source. ([RSM Indonesia client alert](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), checked 2026-12-09)
- Hiring a processor needs a written agreement with minimum terms (Article 14), and sub-processors need the controller's prior written approval with equivalent protection (Article 15). Secondary source. ([RSM Indonesia client alert](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), checked 2026-12-09)
- A breach is notified in writing to data subjects and the supervisory agency within 3 × 24 hours (Article 114), and a processor reports a breach to the controller "at the first opportunity" (Article 118). Secondary source. ([RSM Indonesia client alert](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), checked 2026-12-09)
- A data protection impact assessment is required for high-risk processing, which includes sensitive data and large-scale processing (Article 120(2)), before processing starts (Article 121). Secondary source. ([RSM Indonesia client alert](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), checked 2026-12-09)
- A data protection officer is required for public services, regular and systematic large-scale monitoring as a core activity, or large-scale processing of specific or criminal data (Article 142). Secondary source. ([RSM Indonesia client alert](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), checked 2026-12-09)
- Sanctions include a written warning, suspension of processing, a deletion order and an administrative fine of up to 2 % of annual revenue (Articles 184 and 185). Secondary source. ([RSM Indonesia client alert](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), checked 2026-12-09)
- The supervisory agency had not been formed as of October 2026. Bisnis reported on 28 October 2026 that its presidential regulation was harmonised and awaited the President's approval. ([Bisnis, 28 Oct 2026](https://teknologi.bisnis.com/read/20261028/101/2016478/lembaga-pdp-sudah-harmonisasi-tinggal-tunggu-restu-prabowo), checked 2026-12-09)
- Hukumonline's summary of controller duties includes a lawful basis, notice of purposes and retention, processing records, security proportional to risk, stopping processing when consent is withdrawn, and deleting data when it is no longer needed or on request. Processors act only on the controller's instructions. ([Hukumonline: UU PDP duties](https://www.hukumonline.com/berita/a/menilik-sejumlah-kewajiban-penting-dalam-uu-pdp-lt633ac85d0cba8/?page=all), checked 2026-12-09)
- UU 27/2022 Article 4 classes biometric data as specific personal data. ([pasal.id: UU 27/2022 Art. 4](https://pasal.id/peraturan/uu/uu-no-27-tahun-2022/pasal-4), checked 2026-12-10)

### Assessment

- Assessment: the vendor is controller for owner, manager and staff account data, and processor for the data each tenant enters about its own customers (names, phone numbers, debts). The merchant terms then need a processor agreement with the Article 14 terms and a sub-processor list. This split is a reading of the concepts, not a confirmed legal view.
- Assessment: features the API needs before customer records exist: export and deletion of a tenant's data, a data-subject request flow that can finish within 3 × 24 hours, an incident log, and a retention purge job.
- Assessment: audit-log immutability and deletion requests can conflict. Pseudonymising actor identifiers in old audit rows is one answer, and it needs a legal view.
- Assessment: kasbon (customer debt) and loyalty bring customer records into scope. Neither is in release 1: the owner decided on 11 December 2026 that retail in release 1 has no kasbon (Q22) and that customers and loyalty are phase 2. Digital receipts by WhatsApp and email, also phase 2, would bring customer phone numbers and email addresses.

## Data residency and transfers abroad

### Findings

- Under PP 71/2019 (GR 71), localisation duties apply to public electronic system operators, a private operator may host and process data offshore, and sector rules such as financial services can still require local storage. ([HSF Kramer: cross-border data transfers](https://www.hsfkramer.com/notes/indonesia/2021-05/cross-border-data-transfers-an-indonesian-law-update), checked 2026-12-09)
- Google Cloud lists Jakarta among its data-residency locations for GR 71 customers. ([Google Cloud: Indonesia GR71](https://cloud.google.com/security/compliance/indonesia-gr71), checked 2026-12-09)
- PP 33/2026 orders the bases for a transfer abroad: a destination with equal or better protection first, then binding safeguards, and only then the data subject's consent (Article 165). Destination equivalence and standard contractual clauses depend on the supervisory agency, so none may exist yet. Secondary source. ([RSM Indonesia client alert](https://www.rsm.global/indonesia/sites/default/files/media/publications/Client%20Alert/2026/RSM%20Indonesia%20Client%20Alert%20-%20PP%20332026%20Six%20Implementation%20Priorities%20before%2016%20January%202027.pdf), checked 2026-12-09)
- Azure lists an Indonesia Central region (Jakarta) with 3 availability zones. ([Azure regions list](https://learn.microsoft.com/en-us/azure/reliability/regions-list), checked 2026-12-10)

### Assessment

- Assessment: hosting the VM and backups in Azure Indonesia Central keeps the stored sales and account data in Indonesia. It does not avoid the transfer question for data in transit: Cloudflare sits in front of the API and may process every request outside Indonesia (see "Cloudflare as a processor"). No source requires it. The region is Indonesia Central, settled by the session on 19 December 2026 (`../stack.md`, layer 15).
- Assessment: every outside service that receives personal data (email sending, error reporting, a sync service in another country, later WhatsApp or a payment gateway) is a sub-processor and possibly a transfer abroad. That is why a hosted error tracker (`../stack.md`, layer 13) needs a residency check. PowerSync Cloud would have needed one too, but the owner decided on 11 December 2026 that sync is a custom op log in the API (Q15).

## Cloudflare as a processor

### Findings

- Cloudflare ends the TLS connection of the clients at its edge and opens a new one to the origin, so the request and response bodies of all API traffic pass through it in plain text (assessment: the page says Cloudflare encrypts both connections, and a proxy that ends one connection and opens the next must read the content). ([Cloudflare SSL/TLS encryption modes, Full (strict)](https://developers.cloudflare.com/ssl/origin-configuration/ssl-modes/full-strict/), checked 2026-12-22)
- Visitors who look up a proxied name get a Cloudflare address, and Cloudflare forwards the client address to the origin in `CF-Connecting-IP`, so Cloudflare handles the IP address of every client. ([Cloudflare IP addresses](https://developers.cloudflare.com/fundamentals/concepts/cloudflare-ip-addresses/) and [HTTP headers](https://developers.cloudflare.com/fundamentals/reference/http-headers/), checked 2026-12-22)
- Every API answer has `Cache-Control: no-store`, which Cloudflare does not cache. ([Default cache behavior](https://developers.cloudflare.com/cache/concepts/default-cache-behavior/), checked 2026-12-22)
- The API gives clients photo URLs that point at the Azure blob container (`PhotoUrls` in `src/photos/storage.rs`), so a photo is downloaded without Cloudflare. An upload goes through the API and so through Cloudflare. (Read in the code, 2026-12-22)
- Where Cloudflare processes and logs requests, how long it keeps them, whether it signs a data processing agreement with Article 14 terms, and whether its terms offer a sub-processor list: not checked.

### Assessment

- Assessment: Cloudflare is a sub-processor of the same kind as Resend and Azure. It receives sign-in credentials, access tokens, sales and staff data in every request, and it is possibly a transfer abroad, because its edge that serves an Indonesian client may sit in another country (not checked). The merchant terms must list it as a sub-processor, and the residency check above applies to it.
- Assessment: because Cloudflare sees all traffic in plain text, a Cloudflare account takeover exposes every tenant's data and could change the DNS record. The owner's Cloudflare account needs two-factor sign-in and as few users as possible.
- Assessment: the Cloudflare plan and its data processing terms are an owner input before launch.

## PSE registration

### Findings

- Private-scope electronic system operators must register with Komdigi, and Komdigi enforced this in 2026 by giving 25 unregistered operators a deadline of 22 September 2026. ([InfoPublik](https://infopublik.id/kategori/nasional-ekonomi-bisnis/989611/kemkomdigi-beri-tenggat-22-september-bagi-25-pse-untuk-penuhi-kewajiban-pendaftaran), checked 2026-12-09)

### Assessment

- Assessment: registration is an owner task before launch and needs no API work. Whether a merchant-facing POS SaaS counts as a private PSE that must register was not confirmed for SaaS specifically.
