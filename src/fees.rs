//! Late-fee computation helpers.
//!
//! # Rounding rule
//! All fee arithmetic uses **integer (floor) division**:
//!
//! ```text
//! fee = installment_amount * late_fee_bps / 10_000
//! ```
//!
//! The fractional portion (the remainder of the division) is discarded and
//! never collected.  This benefits the payer and keeps arithmetic exact.
//!
//! # Accrual semantics
//! A fee is charged **at most once** per installment.  `Enrollment::late_fee_charged[i]`
//! is set to `true` the first time accrual is computed for installment `i`.
//! Subsequent calls to `accrue_late_fees` for the same enrollment are
//! idempotent for already-charged installments.

use soroban_sdk::Env;

use crate::{
    errors::Error,
    events,
    types::{Enrollment, TuitionPlan},
};

/// Inspect every **unpaid** installment and accrue a late fee for each one
/// whose deadline has passed (due_date + grace_period_secs < current time).
///
/// Returns the total newly-accrued fee amount (may be 0 if nothing changed).
///
/// # Errors
/// Returns `Error::Overflow` if any arithmetic overflows.
pub fn accrue_late_fees(env: &Env, plan: &TuitionPlan, enrollment: &mut Enrollment) -> Result<i128, Error> {
    let now = env.ledger().timestamp();
    let mut newly_accrued: i128 = 0;

    for i in enrollment.installments_paid..plan.installment_count {
        // Skip if already charged.
        let already = enrollment
            .late_fee_charged
            .get(i)
            .unwrap_or(false);
        if already {
            continue;
        }

        let due_date = plan.due_dates.get(i).ok_or(Error::Overflow)?;
        let deadline = due_date
            .checked_add(plan.grace_period_secs)
            .ok_or(Error::Overflow)?;

        if now > deadline {
            let principal = plan
                .installment_amounts
                .get(i)
                .ok_or(Error::Overflow)?;
            // fee = principal * bps / 10_000  (floor division)
            let fee: i128 = principal
                .checked_mul(plan.late_fee_bps as i128)
                .ok_or(Error::Overflow)?
                / 10_000i128;

            enrollment.late_fees_accrued = enrollment
                .late_fees_accrued
                .checked_add(fee)
                .ok_or(Error::Overflow)?;
            newly_accrued = newly_accrued.checked_add(fee).ok_or(Error::Overflow)?;

            // Mark charged.
            enrollment.late_fee_charged.set(i, true);

            if fee > 0 {
                events::emit_late_fee_accrued(env, enrollment.id, i, fee);
            }
        }
    }
    Ok(newly_accrued)
}

/// How much in late fees remains unpaid (after waivers)?
///
/// `unpaid = accrued - paid - waived`
///
/// Returns 0 if accrued < paid + waived (should not happen in correct state,
/// but we clamp rather than panic).
pub fn unpaid_late_fees(enrollment: &Enrollment) -> i128 {
    let paid_and_waived = enrollment
        .late_fees_paid
        .saturating_add(enrollment.waived_fees);
    enrollment
        .late_fees_accrued
        .saturating_sub(paid_and_waived)
        .max(0)
}
