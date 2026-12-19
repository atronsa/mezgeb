//! Merchant settlement (step 3.07, ADR-0027, E15). Settlement is the
//! withdrawal lifecycle against the merchant accounts, so these tests mirror
//! the withdrawal tests: the happy path balances at every step, a failed
//! payout returns exactly the held amount, and a batch has exactly one
//! outcome.

use std::collections::BTreeMap;

use mezgeb_core::{
    AccountId, Chart, Currency, EntryDraft, EntryId, LedgerError, MemLedger, Money, PostingError,
};
use mezgeb_ops::{OperationRequest, TemplateError, TemplateRegistry};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A chart with the three accounts settlement touches.
const CHART: &str = r#"
name = "Settlement chart"
currency = "ETB"

[[accounts]]
code = 1010
name = "Bank: customer funds"
type = "asset"
kind = "system"
status = "active"

[[accounts]]
code = 2030
name = "Merchant balances"
type = "liability"
kind = "control"
prefix = "merch"
status = "active"

[[accounts]]
code = 2040
name = "Pending merchant settlements"
type = "liability"
kind = "control"
prefix = "stl"
status = "active"
"#;

fn uuid7(n: u64) -> String {
    format!("00000000-0000-7000-8000-{n:012x}")
}

fn id(n: u64) -> Result<AccountId, mezgeb_core::IdError> {
    uuid7(n).parse()
}

fn etb(amount: i64) -> Money {
    Money::from_minor(amount, Currency::ETB)
}

fn request(template: &str, roles: &[(&str, AccountId)], amount: Money) -> OperationRequest {
    OperationRequest {
        template: template.into(),
        accounts: roles.iter().map(|(r, a)| ((*r).to_owned(), *a)).collect(),
        amounts: BTreeMap::from([("amount".into(), amount)]),
        ..OperationRequest::default()
    }
}

/// The three accounts, and a merchant funded to 107.80 ETB (E15).
struct Setup {
    ledger: MemLedger,
    registry: TemplateRegistry,
    chart: Chart,
    bank: AccountId,
    merchant: AccountId,
    next: u64,
}

/// 107.80 ETB, the E15 merchant balance, in santim.
const OWED: i64 = 10_780;

impl Setup {
    fn new() -> Result<Setup, Box<dyn std::error::Error>> {
        let chart = Chart::from_toml(CHART)?;
        let mut ledger = MemLedger::new();
        let bank = id(1)?;
        let merchant = id(2)?;
        ledger.open_account(bank, &chart, "1010")?;
        ledger.open_account(merchant, &chart, "2030:merch-coffee")?;
        // Fund the merchant: a payment put 107.80 into the bank and owed it to
        // the merchant (Dr 1010 / Cr 2030), as E07–E12 leave things.
        ledger.post(
            EntryId::from_uuid(id(100)?.as_uuid())?,
            EntryDraft::default()
                .debit(bank, etb(OWED))
                .credit(merchant, etb(OWED)),
        )?;
        Ok(Setup {
            ledger,
            registry: TemplateRegistry::standard(),
            chart,
            bank,
            merchant,
            next: 1_000,
        })
    }

    fn balance(&self, account: AccountId) -> i64 {
        self.ledger
            .account(account)
            .map_or(0, |a| a.balance().amount())
    }

    /// Opens a fresh `2040:stl-…` item.
    fn stl(&mut self, n: u32) -> Result<AccountId, Box<dyn std::error::Error>> {
        let account = id(self.next)?;
        self.next += 1;
        self.ledger
            .open_account(account, &self.chart, &format!("2040:stl-{n:04}"))?;
        Ok(account)
    }

    /// Drafts with the standard registry and posts.
    fn book(
        &mut self,
        template: &str,
        roles: &[(&str, AccountId)],
        amount: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let draft = self
            .registry
            .draft(&request(template, roles, etb(amount)), &self.ledger)?;
        self.next += 1;
        self.ledger
            .post(EntryId::from_uuid(id(self.next)?.as_uuid())?, draft)?;
        Ok(())
    }
}

#[test]
fn the_payout_balances_at_every_step() -> TestResult {
    let mut s = Setup::new()?;
    assert_eq!((s.balance(s.bank), s.balance(s.merchant)), (OWED, OWED));
    let stl = s.stl(1)?;

    // (a) The batch commits the whole balance to a payout.
    s.book(
        "settlement_hold.v1",
        &[
            ("merchant_balance", s.merchant),
            ("pending_settlement", stl),
        ],
        OWED,
    )?;
    assert_eq!(
        s.balance(s.merchant),
        0,
        "the merchant balance is committed"
    );
    assert_eq!(s.balance(stl), OWED);
    assert_eq!(s.balance(s.bank), OWED, "no cash has moved yet");

    // (b) The bank confirms: the cash leaves and the hold clears.
    s.book(
        "settlement_sent.v1",
        &[("pending_settlement", stl), ("customer_funds", s.bank)],
        OWED,
    )?;
    assert_eq!(s.balance(stl), 0, "the hold nets to zero");
    assert_eq!(s.balance(s.bank), 0, "the cash is paid out");
    assert_eq!(s.balance(s.merchant), 0);
    Ok(())
}

#[test]
fn a_failed_payout_returns_exactly_the_held_amount() -> TestResult {
    let mut s = Setup::new()?;
    let stl = s.stl(1)?;
    s.book(
        "settlement_hold.v1",
        &[
            ("merchant_balance", s.merchant),
            ("pending_settlement", stl),
        ],
        OWED,
    )?;

    // Not one santim more or less than what is held.
    for wrong in [OWED - 1, OWED + 1, 1] {
        assert_eq!(
            s.registry.draft(
                &request(
                    "settlement_failed.v1",
                    &[
                        ("pending_settlement", stl),
                        ("merchant_balance", s.merchant)
                    ],
                    etb(wrong),
                ),
                &s.ledger,
            ),
            Err(TemplateError::AmountNotBalance("pending_settlement".into()))
        );
    }

    s.book(
        "settlement_failed.v1",
        &[
            ("pending_settlement", stl),
            ("merchant_balance", s.merchant),
        ],
        OWED,
    )?;
    assert_eq!(s.balance(s.merchant), OWED, "the merchant is whole again");
    assert_eq!(s.balance(stl), 0, "the hold nets to zero");
    assert_eq!(s.balance(s.bank), OWED, "the cash never left");
    Ok(())
}

#[test]
fn a_returned_payout_owes_the_merchant_again() -> TestResult {
    let mut s = Setup::new()?;
    let stl = s.stl(1)?;
    s.book(
        "settlement_hold.v1",
        &[
            ("merchant_balance", s.merchant),
            ("pending_settlement", stl),
        ],
        OWED,
    )?;
    s.book(
        "settlement_sent.v1",
        &[("pending_settlement", stl), ("customer_funds", s.bank)],
        OWED,
    )?;
    assert_eq!((s.balance(s.bank), s.balance(s.merchant)), (0, 0));

    // The bank returns the payout: the cash comes back and we owe the merchant.
    s.book(
        "settlement_returned.v1",
        &[("customer_funds", s.bank), ("merchant_balance", s.merchant)],
        OWED,
    )?;
    assert_eq!(s.balance(s.bank), OWED, "the cash is back");
    assert_eq!(s.balance(s.merchant), OWED, "we owe the merchant again");
    assert_eq!(s.balance(stl), 0);
    Ok(())
}

#[test]
fn a_batch_has_exactly_one_outcome() -> TestResult {
    // Send then fail, and fail then send: the second outcome is refused by the
    // template (the item is no longer whole) and by the posting rules.
    for send_first in [true, false] {
        let mut s = Setup::new()?;
        let stl = s.stl(1)?;
        s.book(
            "settlement_hold.v1",
            &[
                ("merchant_balance", s.merchant),
                ("pending_settlement", stl),
            ],
            OWED,
        )?;
        let sent = request(
            "settlement_sent.v1",
            &[("pending_settlement", stl), ("customer_funds", s.bank)],
            etb(OWED),
        );
        let failed = request(
            "settlement_failed.v1",
            &[
                ("pending_settlement", stl),
                ("merchant_balance", s.merchant),
            ],
            etb(OWED),
        );
        let (first, second) = if send_first {
            (&sent, &failed)
        } else {
            (&failed, &sent)
        };
        // Both drafted while the hold is open, as two racing bank notices.
        let stale = s.registry.draft(second, &s.ledger)?;
        let first_draft = s.registry.draft(first, &s.ledger)?;
        s.ledger
            .post(EntryId::from_uuid(id(9_001)?.as_uuid())?, first_draft)?;

        // The template refuses the second outcome: the item is spent.
        assert_eq!(
            s.registry.draft(second, &s.ledger),
            Err(TemplateError::AmountNotBalance("pending_settlement".into())),
            "send_first = {send_first}"
        );
        // And the posting rules refuse the stale draft made before the first.
        assert_eq!(
            s.ledger
                .post(EntryId::from_uuid(id(9_002)?.as_uuid())?, stale)
                .map(|_| ())
                .map_err(outcome_posting_error),
            Err(PostingError::InsufficientFunds { line: 0 }),
            "send_first = {send_first}"
        );
    }
    Ok(())
}

/// The posting error inside a [`LedgerError`], for the stale-draft assertion.
fn outcome_posting_error(error: LedgerError) -> PostingError {
    match error {
        LedgerError::Posting(e) => e,
        other => panic!("expected a posting error, got {other}"),
    }
}
