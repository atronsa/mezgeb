//! Merchant settlement (step 3.07, ADR-0027,
//! `docs/accounting/entries/settlement.md`).
//!
//! ```text
//! merchant balance (2030) ──hold──► pending settlement (2040) ──sent──► paid (1010)
//!                              ▲                   │
//!                              └──────failed───────┘   returned: 1010 ──► 2030
//! ```
//!
//! | Template | Lines | Worked entry |
//! |---|---|---|
//! | `settlement_hold.v1` | Dr `merchant_balance` (2030) / Cr `pending_settlement` (2040, new) | E15 (a) |
//! | `settlement_sent.v1` | Dr `pending_settlement` (2040) / Cr `customer_funds` (1010), the whole balance | E15 (b) |
//! | `settlement_failed.v1` | Dr `pending_settlement` (2040) / Cr `merchant_balance` (2030), the whole balance | E04 |
//! | `settlement_returned.v1` | Dr `customer_funds` (1010) / Cr `merchant_balance` (2030) | E05 |
//!
//! Settlement is the withdrawal lifecycle (step 2.02) against the merchant
//! accounts. Each batch holds in its own `2040:stl-…` sub-account, which may
//! not go below zero, so — as for a withdrawal — a batch has exactly one
//! outcome: the hold is placed once (2040 is new, 2015), sent whole (2014) or
//! returned whole (2014), and a second outcome is refused by this crate and
//! again by the posting rules (INV-8). `settlement_hold.v1` is booked only by
//! the batch builder, which ties it to a `settlement_batches` row; the three
//! outcomes are posted by the operator on the bank's answer. There is no
//! settlement fee (ADR-0014): the payout is exactly the net the ledger owes.

use mezgeb_core::PositiveAmount;

use crate::deposits::{AmountRequest, amount_request};
use crate::error::TemplateError;
use crate::template::{Accounts, Input, Leg, Role, Template};

/// 1010 Bank: customer funds account.
const CUSTOMER_FUNDS: &[u16] = &[1010];
/// 2030 Merchant balances.
const MERCHANT_BALANCES: &[u16] = &[2030];
/// 2040 Pending merchant settlements.
const PENDING_SETTLEMENTS: &[u16] = &[2040];

/// Moves a whole item from `from` to `to`.
fn move_whole(
    from: &'static str,
    to: &'static str,
    amount: PositiveAmount,
    accounts: &Accounts<'_>,
) -> Result<Vec<Leg>, TemplateError> {
    accounts.require_whole_balance(from, amount)?;
    Ok(vec![Leg::debit(from, amount), Leg::credit(to, amount)])
}

/// A batch commits the merchant's payable to a payout: the amount leaves the
/// merchant balance and opens a new pending settlement (E15 a).
#[derive(Debug, Clone, Copy)]
pub struct SettlementHoldV1;

impl Template for SettlementHoldV1 {
    const NAME: &'static str = "settlement_hold";
    const VERSION: u16 = 1;
    const ROLES: &'static [Role] = &[
        Role::new("merchant_balance", MERCHANT_BALANCES),
        Role::new("pending_settlement", PENDING_SETTLEMENTS),
    ];
    const AMOUNTS: &'static [&'static str] = &["amount"];
    type Request = AmountRequest;

    fn request(input: &Input<'_>) -> Result<AmountRequest, TemplateError> {
        amount_request(input)
    }

    fn book(request: &AmountRequest, accounts: &Accounts<'_>) -> Result<Vec<Leg>, TemplateError> {
        accounts.require_new("pending_settlement")?;
        Ok(vec![
            Leg::debit("merchant_balance", request.amount),
            Leg::credit("pending_settlement", request.amount),
        ])
    }
}

/// The partner bank confirms the payout: the whole pending settlement is paid
/// out of the bank account (E15 b).
#[derive(Debug, Clone, Copy)]
pub struct SettlementSentV1;

impl Template for SettlementSentV1 {
    const NAME: &'static str = "settlement_sent";
    const VERSION: u16 = 1;
    const ROLES: &'static [Role] = &[
        Role::new("pending_settlement", PENDING_SETTLEMENTS),
        Role::new("customer_funds", CUSTOMER_FUNDS),
    ];
    const AMOUNTS: &'static [&'static str] = &["amount"];
    type Request = AmountRequest;

    fn request(input: &Input<'_>) -> Result<AmountRequest, TemplateError> {
        amount_request(input)
    }

    fn book(request: &AmountRequest, accounts: &Accounts<'_>) -> Result<Vec<Leg>, TemplateError> {
        move_whole(
            "pending_settlement",
            "customer_funds",
            request.amount,
            accounts,
        )
    }
}

/// The payout is rejected before it is sent: the whole pending settlement goes
/// back to the merchant balance (E04).
#[derive(Debug, Clone, Copy)]
pub struct SettlementFailedV1;

impl Template for SettlementFailedV1 {
    const NAME: &'static str = "settlement_failed";
    const VERSION: u16 = 1;
    const ROLES: &'static [Role] = &[
        Role::new("pending_settlement", PENDING_SETTLEMENTS),
        Role::new("merchant_balance", MERCHANT_BALANCES),
    ];
    const AMOUNTS: &'static [&'static str] = &["amount"];
    type Request = AmountRequest;

    fn request(input: &Input<'_>) -> Result<AmountRequest, TemplateError> {
        amount_request(input)
    }

    fn book(request: &AmountRequest, accounts: &Accounts<'_>) -> Result<Vec<Leg>, TemplateError> {
        move_whole(
            "pending_settlement",
            "merchant_balance",
            request.amount,
            accounts,
        )
    }
}

/// A payout already sent is returned by the bank: the cash comes back and the
/// platform owes the merchant again (E05).
#[derive(Debug, Clone, Copy)]
pub struct SettlementReturnedV1;

impl Template for SettlementReturnedV1 {
    const NAME: &'static str = "settlement_returned";
    const VERSION: u16 = 1;
    const ROLES: &'static [Role] = &[
        Role::new("customer_funds", CUSTOMER_FUNDS),
        Role::new("merchant_balance", MERCHANT_BALANCES),
    ];
    const AMOUNTS: &'static [&'static str] = &["amount"];
    type Request = AmountRequest;

    fn request(input: &Input<'_>) -> Result<AmountRequest, TemplateError> {
        amount_request(input)
    }

    fn book(request: &AmountRequest, _accounts: &Accounts<'_>) -> Result<Vec<Leg>, TemplateError> {
        Ok(vec![
            Leg::debit("customer_funds", request.amount),
            Leg::credit("merchant_balance", request.amount),
        ])
    }
}
