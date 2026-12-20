# 0028. Multi-currency is structurally supported but only ETB is enabled; FX and revaluation are deferred

[All ADRs](README.md)

| | |
|---|---|
| Status | Proposed |
| Date | 2026-12-20 |
| Answers | Roadmap [3.08](../roadmap/phase-3-scale-and-integration/08-multi-currency-and-multi-tenant.md); [ADR-0005](0005-money-as-i64-minor-units.md) (money carries its currency); [1.04](../roadmap/phase-1-core-engine/04-money-and-identifier-types.md), [1.06](../roadmap/phase-1-core-engine/06-journal-entries-and-posting-rules.md); INV-1, INV-3, INV-24 |
| Implemented in | 3.08 (guard tests); no production code — the capability already exists and stays disabled |

## Context

Over-building multi-currency adds real complexity — a rate source, foreign-balance
revaluation at period close, FX gain/loss accounts — for a product that today
moves only Ethiopian birr. Under-designing is worse: if money did not carry its
currency, or the journal balanced only one currency, enabling a second would mean
migrating historical data and reworking the posting rules. The decision is to
keep the structure that makes a second currency a configuration change, and to
enable only ETB until a requirement justifies the rest.

Most of the structure is already present:

- **Money carries its currency** ([ADR-0005](0005-money-as-i64-minor-units.md)): a
  `Money` is an `i64` of minor units *and* a `Currency`, with the minor-unit
  exponent per ISO 4217.
- **The `currencies` table lists eleven** (ETB, USD, EUR, GBP, KES, TZS, UGX, NGN,
  ZAR, JPY, KWD), each with its numeric code and exponent, so a currency is valid
  reference data, not a new migration.
- **Accounts and lines are currency-typed**: `accounts.currency`, and a journal
  line's currency is tied to its account by a composite foreign key
  `(account_id, currency) → accounts (id, currency)` (INV-3), so a line can only
  be booked in its account's currency.
- **Balancing is per currency, not overall** (INV-24): the core checks debits
  equal credits *in every currency* (`EntryDraft::totals` is keyed by currency),
  and the database balance trigger does the same, `GROUP BY currency`.

What is **not** present, and is deferred, is FX: converting between currencies,
a rate source and the rate recorded on a cross-currency entry, liquidity/position
accounts, and revaluation of open foreign-currency balances at period close.

## Decision

### 1. Multi-currency is supported structurally; enabling a second currency needs no historical migration

The money type, the `currencies` table, currency-typed accounts and lines, and
per-currency balancing are kept. Adding a second currency is adding currency
reference data (already there) and opening accounts in it — it does not touch the
shape of `journal_entries`, `journal_lines` or `accounts`, and it does not migrate
any history.

### 2. Only ETB is enabled, at the chart boundary

A **chart carries a single currency**, and every account it opens takes that
currency. The shipped chart `charts/wallet-provider.toml` is `currency = "ETB"`,
so the deployment is single-currency: there is no non-ETB account to post to, and
a non-ETB line is rejected (there is no account to hold it). "Enabled" therefore
means "named by the operating chart", and the enablement boundary is one reviewed
file, not scattered code.

Two guard tests pin this (step 3.08, roadmap §5):

- `core/tests/wallet_provider_chart.rs::the_chart_enables_only_etb` — the shipped
  chart enables exactly ETB. It fails if a second currency is added unreviewed.
- `engine/tests/multi_currency.rs` — a USD entry over ETB accounts is rejected
  while only ETB is enabled; and the moment a USD chart opens USD accounts in the
  same database, a pure-USD entry posts and a mixed ETB+USD entry balances **per
  currency** (an entry balanced in ETB but not in USD is still rejected). This is
  the proof the schema already carries a second currency with no migration.

### 3. FX and revaluation are deferred

No cross-currency conversion is built. A cross-currency entry is *structurally*
postable (each currency balances on its own), but there is no FX booking, no rate
handling and no period-close revaluation of open foreign balances, so enabling a
second currency without that work would allow positions that are never valued.
The single-currency chart is what prevents this until FX is built.

### Build when

- **Enable a currency** when a product corridor must hold or settle in it — for
  example a USD settlement corridor, a multi-currency merchant balance, or a
  partner that pays out in a non-ETB currency. Then: name it in the chart, and
  add the FX pieces below before any *cross-currency* flow.
- **Build FX** (rate source, rate recorded on the entry, FX gain/loss and
  liquidity/position accounts, period-close revaluation of open foreign balances)
  when money must move *between* currencies, not merely be held in more than one.
  Holding several currencies side by side needs only step 2; converting between
  them needs FX.

## Alternatives considered

| Option | For | Against |
|---|---|---|
| **Support structurally, enable only ETB, defer FX** | No migration to enable later; no premature FX complexity; the boundary is one reviewed chart | A cross-currency entry is structurally postable before FX exists, so the chart guard must hold the line |
| Build multi-currency and FX now | Done once | Over-build against no requirement; FX, rates and revaluation are substantial and would sit unused and unproven |
| Strip currency from money, add it later | Simplest possible today | Rejected long ago (ADR-0005); re-adding currency to money and to history would be exactly the migration this ADR avoids |

## Consequences

**Positive:** a second currency is a configuration change (a chart), not a
migration — the schema, the money type and per-currency balancing already carry
it, and the guard tests prove it. Only ETB is live, so no unused, unproven FX code
ships.

**Negative:** because per-currency balancing already accepts a cross-currency
entry, nothing in the engine prevents booking two currencies in one entry before
FX exists; the single-currency chart is the only thing that does. Enabling a
currency for anything beyond side-by-side holding pulls in the deferred FX work.

**Makes out of date:** nothing yet. When a currency is enabled, the chart gains
accounts in it and this ADR is superseded by an FX ADR covering rates and
revaluation.
