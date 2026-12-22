# Client migration

How the first client application moves its ledger of record onto Mezgeb. These
are the deliverables of step [3.13](../roadmap/phase-3-scale-and-integration/13-client-integration-design.md);
they are exercised by the historical replay ([3.14](../roadmap/phase-3-scale-and-integration/14-historical-replay.md))
and the live shadow run ([3.15](../roadmap/phase-3-scale-and-integration/15-shadow-mode.md)).

The decisions behind all of this are [ADR-0036](../adr/0036-client-integration-and-account-mapping.md).

| Document | What it is |
|---|---|
| [Account and transaction mapping](account-mapping.md) | Each legacy account kind → a chart account code, and each legacy transaction type → a Mezgeb resolution (template, engine-produced, opening, reversal, operator). Gaps and mismatches, listed and resolved. |
| [Client integration spec](client-integration.md) | What the client builds: the intent table, the ledger client, idempotency keys from legacy transaction ids, the event consumer, and the cutover plan with rollback. |
| [Historical replay and verification](historical-replay.md) | `mezgeb-cli import`: replay a legacy snapshot through the mapped templates, keyed on the legacy ids, and prove every balance matches or is an explained exception (step 3.14, [ADR-0037](../adr/0037-historical-replay-and-verification.md)). |
| [Shadow mode](shadow-mode.md) | Run Mezgeb beside the old ledger on live traffic with no user impact, and compare the two nightly as of a settled cutoff (`mezgeb-cli shadow-compare`), classifying every divergence (step 3.15, [ADR-0038](../adr/0038-shadow-mode.md)). |

## The mapping is data, and it is scanned

The mapping is held as machine-readable data beside this prose, under
[`migration/`](../../migration/) at the repository root:

| File | Contents |
|---|---|
| `migration/account-map.toml` | legacy account kind → chart code |
| `migration/transaction-map.toml` | legacy transaction type → resolution |
| `migration/production-types.toml` | the anonymised production extract: the distinct legacy transaction types and account kinds seen in one month, with row counts and no PII |

The scan `crates/ops/tests/migration_map.rs` (run by `cargo test --workspace` in
CI) fails the build unless every distinct legacy type and account in the extract
is mapped, no mapping is dangling, every template target exists and is
client-postable, and every account target is a real chart code. That is the
step's acceptance criterion — **zero unmapped types or accounts** — enforced on
every change rather than checked once.

The subject throughout is a generic *wallet provider*, the same domain Mezgeb's
own [chart of accounts](../accounting/chart-of-accounts.md) is modelled on. The
production extract is anonymised to a catalogue of distinct types; it carries no
customer, merchant, amount or free-text data.
