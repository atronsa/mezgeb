//! Step 3.13 acceptance scan: the legacy→Mezgeb mapping covers every distinct
//! transaction type and account kind in the anonymised production extract, with
//! **zero unmapped types or accounts** (roadmap 3.13 §5, §7).
//!
//! Three data files drive this, all under `migration/`:
//!   * `production-types.toml` — the anonymised extract: the distinct legacy
//!     transaction types and account kinds, with row counts (no PII).
//!   * `transaction-map.toml`  — legacy transaction type → resolution.
//!   * `account-map.toml`      — legacy account kind → chart account.
//!
//! The scan is bidirectional, like the chart test (step 1.05): every legacy
//! type/account in the extract has exactly one mapping, and no mapping names a
//! type/account absent from the extract. So the mapping and the extract cannot
//! drift apart, and a newly-appearing legacy type in a later extract fails the
//! build until it is mapped. Template targets are checked against the live
//! registry (`mezgeb_ops`), and account targets against the shipped chart
//! (`charts/wallet-provider.toml`), so a mapping can never point at a template
//! or a code that does not exist.

use std::collections::{BTreeMap, BTreeSet};

use mezgeb_core::{AccountCode, Chart, ChartStatus};
use mezgeb_ops::{ENGINE_ONLY, RELEASED, client_postable};
use serde::Deserialize;

const CHART: &str = include_str!("../../../charts/wallet-provider.toml");
const PRODUCTION: &str = include_str!("../../../migration/production-types.toml");
const TRANSACTION_MAP: &str = include_str!("../../../migration/transaction-map.toml");
const ACCOUNT_MAP: &str = include_str!("../../../migration/account-map.toml");

// -- The data files -------------------------------------------------------

#[derive(Deserialize)]
struct Production {
    transaction_type: Vec<Named>,
    account_kind: Vec<Named>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
    #[allow(dead_code)]
    count: u64,
}

#[derive(Deserialize)]
struct TransactionMap {
    map: Vec<TxnEntry>,
}

#[derive(Deserialize)]
struct TxnEntry {
    legacy: String,
    resolution: String,
    template: Option<String>,
    subsystem: Option<String>,
    #[serde(default)]
    gap: bool,
    notes: String,
}

#[derive(Deserialize)]
struct AccountMap {
    map: Vec<AcctEntry>,
}

#[derive(Deserialize)]
struct AcctEntry {
    legacy: String,
    resolution: String,
    code: Option<u16>,
    #[serde(default)]
    gap: bool,
    notes: String,
}

fn production() -> Production {
    toml::from_str(PRODUCTION).expect("production-types.toml parses")
}

// -- Transaction mapping --------------------------------------------------

const TXN_RESOLUTIONS: &[&str] = &["template", "engine", "opening", "reversal", "operator"];

/// Every distinct legacy transaction type is mapped exactly once, and every
/// mapping names a type that actually appears in production. This is the §7
/// acceptance criterion for transaction types: zero unmapped.
#[test]
fn every_legacy_transaction_type_is_mapped_exactly_once() {
    let prod = production();
    let txn: TransactionMap = toml::from_str(TRANSACTION_MAP).expect("transaction-map.toml parses");

    let produced: BTreeSet<&str> = prod
        .transaction_type
        .iter()
        .map(|t| t.name.as_str())
        .collect();

    // No duplicate mapping entries.
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for e in &txn.map {
        *seen.entry(e.legacy.as_str()).or_default() += 1;
    }
    let dups: Vec<&&str> = seen
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(k, _)| k)
        .collect();
    assert!(
        dups.is_empty(),
        "transaction types mapped more than once: {dups:?}"
    );

    let mapped: BTreeSet<&str> = seen.keys().copied().collect();

    let unmapped: Vec<&&str> = produced.difference(&mapped).collect();
    assert!(
        unmapped.is_empty(),
        "UNMAPPED legacy transaction types (3.13 acceptance is zero): {unmapped:?}"
    );

    let dangling: Vec<&&str> = mapped.difference(&produced).collect();
    assert!(
        dangling.is_empty(),
        "transaction-map entries for types not in the production extract: {dangling:?}"
    );
}

/// Each transaction mapping is well formed: a known resolution, a template only
/// where a resolution uses one, and a template that actually exists in the
/// registry (client-postable for `template`, any RELEASED one for `engine`).
#[test]
fn transaction_resolutions_are_well_formed_and_reference_real_templates() {
    let txn: TransactionMap = toml::from_str(TRANSACTION_MAP).expect("transaction-map.toml parses");
    let postable: BTreeSet<&str> = client_postable().into_iter().collect();
    let released: BTreeSet<&str> = RELEASED.iter().copied().collect();

    for e in &txn.map {
        assert!(
            TXN_RESOLUTIONS.contains(&e.resolution.as_str()),
            "{}: unknown resolution {:?}",
            e.legacy,
            e.resolution
        );

        match e.resolution.as_str() {
            "template" => {
                let t = e.template.as_deref().unwrap_or_else(|| {
                    panic!("{}: resolution=template needs a template", e.legacy)
                });
                assert!(
                    postable.contains(t),
                    "{}: template {t:?} is not client-postable (a client cannot post it)",
                    e.legacy
                );
            }
            "engine" => {
                assert!(
                    e.subsystem.is_some(),
                    "{}: resolution=engine needs a subsystem",
                    e.legacy
                );
                if let Some(t) = e.template.as_deref() {
                    assert!(
                        released.contains(t),
                        "{}: engine template {t:?} is not a released template",
                        e.legacy
                    );
                }
            }
            // opening / reversal / operator never name a template.
            _ => assert!(
                e.template.is_none(),
                "{}: resolution={} must not name a template",
                e.legacy,
                e.resolution
            ),
        }

        if e.gap {
            assert!(
                !e.notes.trim().is_empty(),
                "{}: a gap must be explained in notes",
                e.legacy
            );
        }
    }
}

// -- Account mapping ------------------------------------------------------

const ACCT_RESOLUTIONS: &[&str] = &["account", "derived", "dropped"];

/// Every distinct legacy account kind is mapped exactly once, and every mapping
/// names a kind that appears in production: the §7 acceptance criterion for
/// accounts, zero unmapped.
#[test]
fn every_legacy_account_kind_is_mapped_exactly_once() {
    let prod = production();
    let acct: AccountMap = toml::from_str(ACCOUNT_MAP).expect("account-map.toml parses");

    let produced: BTreeSet<&str> = prod.account_kind.iter().map(|a| a.name.as_str()).collect();

    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for e in &acct.map {
        *seen.entry(e.legacy.as_str()).or_default() += 1;
    }
    let dups: Vec<&&str> = seen
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(k, _)| k)
        .collect();
    assert!(
        dups.is_empty(),
        "account kinds mapped more than once: {dups:?}"
    );

    let mapped: BTreeSet<&str> = seen.keys().copied().collect();

    let unmapped: Vec<&&str> = produced.difference(&mapped).collect();
    assert!(
        unmapped.is_empty(),
        "UNMAPPED legacy account kinds (3.13 acceptance is zero): {unmapped:?}"
    );

    let dangling: Vec<&&str> = mapped.difference(&produced).collect();
    assert!(
        dangling.is_empty(),
        "account-map entries for kinds not in the production extract: {dangling:?}"
    );
}

/// Each account mapping is well formed, and every `account` resolution points
/// at a code that exists in the shipped chart. An active code is required
/// unless the entry is flagged `gap` (a reserved target, e.g. 4020).
#[test]
fn account_resolutions_are_well_formed_and_reference_real_chart_codes() {
    let chart = Chart::from_toml(CHART).expect("chart loads");
    let acct: AccountMap = toml::from_str(ACCOUNT_MAP).expect("account-map.toml parses");

    for e in &acct.map {
        assert!(
            ACCT_RESOLUTIONS.contains(&e.resolution.as_str()),
            "{}: unknown resolution {:?}",
            e.legacy,
            e.resolution
        );

        match e.resolution.as_str() {
            "account" => {
                let raw = e
                    .code
                    .unwrap_or_else(|| panic!("{}: resolution=account needs a code", e.legacy));
                let code = AccountCode::new(raw)
                    .unwrap_or_else(|_| panic!("{}: {raw} is not a valid code", e.legacy));
                let acc = chart
                    .account(code)
                    .unwrap_or_else(|| panic!("{}: code {raw} is not in the chart", e.legacy));
                if e.gap {
                    assert_eq!(
                        acc.status(),
                        ChartStatus::Reserved,
                        "{}: a gap mapping is only for a reserved code; {raw} is active",
                        e.legacy
                    );
                    assert!(
                        !e.notes.trim().is_empty(),
                        "{}: a gap must be explained in notes",
                        e.legacy
                    );
                } else {
                    assert_eq!(
                        acc.status(),
                        ChartStatus::Active,
                        "{}: code {raw} is reserved; flag the mapping gap=true and explain it",
                        e.legacy
                    );
                }
            }
            _ => assert!(
                e.code.is_none(),
                "{}: resolution={} must not name a code",
                e.legacy,
                e.resolution
            ),
        }
    }
}

// -- A guard on the registry assumptions ----------------------------------

/// The scan assumes `client_postable` is `RELEASED` minus `ENGINE_ONLY`. If the
/// registry's layering ever changed, the mapping checks above could pass for the
/// wrong reason, so pin the relationship here.
#[test]
fn client_postable_is_released_without_engine_only() {
    let postable: BTreeSet<&str> = client_postable().into_iter().collect();
    for t in RELEASED {
        let engine_only = ENGINE_ONLY.contains(t);
        assert_eq!(
            postable.contains(t),
            !engine_only,
            "{t}: client-postable should be exactly RELEASED minus ENGINE_ONLY"
        );
    }
}
