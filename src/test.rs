//! Test suite for the FundMyClause tuition installment contract.
//!
//! Test coverage:
//!   1.  Happy path: create plan → enroll → pay all installments → Completed
//!   2.  Unequal installments: correct amounts due at each step
//!   3.  Grace period: payment inside (no fee) and after (fee applied once)
//!   4.  Partial payment allocation order: fees, then oldest installment
//!   5.  pay_ahead and overpayment handling
//!   6.  Waiver by school; rejection of waivers by others
//!   7.  cancel_plan and unenroll with refund policy (none)
//!   8.  Unauthorized callers fail (mock_auths)
//!   9.  Invalid-input and overflow errors
//!  10.  Time travel across multiple due dates

#![cfg(test)]

use soroban_sdk::{
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    token::{Client as TokenClient, StellarAssetClient},
    Address, BytesN, Env, IntoVal, Vec,
};

use crate::{
    errors::Error,
    types::{EnrollmentStatus, PlanStatus},
    TuitionContract, TuitionContractClient,
};

// ─────────────────────────────────────────────────────────────────────────────
// Test helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Canonical test amounts: 3 equal installments of 1 000 each = 3 000 total.
const INSTALLMENT: i128 = 1_000_i128;
const LATE_FEE_BPS: u32 = 500; // 5 %

struct TestContext {
    env: Env,
    contract_id: Address,
    client: TuitionContractClient<'static>,
    token_id: Address,
    admin: Address,
    school: Address,
    payer: Address,
    student_id: BytesN<32>,
    /// Ledger timestamp set at construction (~1 hour from now).
    base_ts: u64,
}

impl TestContext {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths();

        let contract_id = env.register(TuitionContract, ());

        // Deploy a Stellar Asset Contract (SAC) as the token.
        let token_admin = Address::generate(&env);
        let token_id = env.register_stellar_asset_contract_v2(token_admin.clone()).address();
        let sac_admin_client = StellarAssetClient::new(&env, &token_id);

        let admin = Address::generate(&env);
        let school = Address::generate(&env);
        let payer = Address::generate(&env);

        // Fund the payer with enough tokens.
        sac_admin_client.mint(&payer, &1_000_000);

        // Student ID: a fixed 32-byte value.
        let student_id = BytesN::from_array(&env, &[1u8; 32]);

        // Start ledger at a sane timestamp.
        let base_ts: u64 = 1_700_000_000;
        env.ledger().with_mut(|li| {
            li.timestamp = base_ts;
            li.sequence_number = 100;
        });

        let client = TuitionContractClient::new(&env, &contract_id);
        client.initialize(&admin);

        TestContext {
            env,
            contract_id,
            client,
            token_id,
            admin,
            school,
            payer,
            student_id,
            base_ts,
        }
    }

    /// Create a plan with `n` equal installments, each due `spacing_secs` apart
    /// starting `spacing_secs` from now.
    fn create_equal_plan(&self, n: u32, spacing_secs: u64, grace_secs: u64) -> u64 {
        let mut amounts = Vec::new(&self.env);
        let mut dates = Vec::new(&self.env);
        for i in 1..=(n as u64) {
            amounts.push_back(INSTALLMENT);
            dates.push_back(self.base_ts + i * spacing_secs);
        }
        self.client.create_plan(
            &self.school,
            &self.token_id,
            &amounts,
            &dates,
            &grace_secs,
            &LATE_FEE_BPS,
        )
    }

    /// Advance ledger timestamp by `secs`.
    fn advance(&self, secs: u64) {
        let current = self.env.ledger().timestamp();
        self.env.ledger().with_mut(|li| {
            li.timestamp = current + secs;
            li.sequence_number += 1;
        });
    }

    /// Return the token balance of an address.
    fn balance(&self, addr: &Address) -> i128 {
        TokenClient::new(&self.env, &self.token_id).balance(addr)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. Happy path
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_happy_path_all_installments() {
    let ctx = TestContext::new();
    let spacing = 86_400u64; // 1 day

    // Use 0 late_fee_bps so paying 1 second after the due date incurs no fee.
    let mut amounts = Vec::new(&ctx.env);
    let mut dates = Vec::new(&ctx.env);
    for i in 1u64..=3 {
        amounts.push_back(INSTALLMENT);
        dates.push_back(ctx.base_ts + i * spacing);
    }
    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32, // no late fee
    );

    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    let school_initial = ctx.balance(&ctx.school);
    let payer_initial = ctx.balance(&ctx.payer);

    for i in 1u64..=3 {
        // Pay exactly at each due date.
        ctx.env.ledger().with_mut(|li| {
            li.timestamp = ctx.base_ts + i * spacing;
            li.sequence_number += 1;
        });
        ctx.client.pay_installment(&eid);
    }

    let enrollment = ctx.client.get_enrollment(&eid);
    assert_eq!(enrollment.status, EnrollmentStatus::Completed);
    assert_eq!(enrollment.installments_paid, 3);
    assert_eq!(enrollment.amount_paid, 3 * INSTALLMENT);
    assert_eq!(enrollment.late_fees_accrued, 0);

    let total = 3 * INSTALLMENT;
    assert_eq!(ctx.balance(&ctx.school), school_initial + total);
    assert_eq!(ctx.balance(&ctx.payer), payer_initial - total);
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. Unequal installments
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_unequal_installments() {
    let ctx = TestContext::new();
    let now = ctx.base_ts;

    // Deposit: 2 000; then 500; then 500 = 3 000 total.
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(2_000i128);
    amounts.push_back(500i128);
    amounts.push_back(500i128);

    let mut dates = Vec::new(&ctx.env);
    dates.push_back(now + 100);
    dates.push_back(now + 200);
    dates.push_back(now + 300);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32,
    );
    let plan = ctx.client.get_plan(&plan_id);
    assert_eq!(plan.total_amount, 3_000);

    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Pay first installment (2 000).
    ctx.env.ledger().with_mut(|li| li.timestamp = now + 101);
    ctx.client.pay_installment(&eid);
    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.amount_paid, 2_000);
    assert_eq!(e.installments_paid, 1);

    // Pay second (500).
    ctx.env.ledger().with_mut(|li| li.timestamp = now + 201);
    ctx.client.pay_installment(&eid);
    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.amount_paid, 2_500);

    // Pay third (500) → Completed.
    ctx.env.ledger().with_mut(|li| li.timestamp = now + 301);
    ctx.client.pay_installment(&eid);
    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.status, EnrollmentStatus::Completed);
    assert_eq!(e.amount_paid, 3_000);
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Grace period: no fee inside, fee after
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_grace_period_no_fee() {
    let ctx = TestContext::new();
    let due = ctx.base_ts + 1_000;
    let grace = 500u64;

    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(due);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &grace,
        &LATE_FEE_BPS,
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Pay at due + grace - 1 (still within grace window → no fee).
    ctx.env
        .ledger()
        .with_mut(|li| li.timestamp = due + grace - 1);
    ctx.client.pay_installment(&eid);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.late_fees_accrued, 0);
    assert_eq!(e.status, EnrollmentStatus::Completed);
}

#[test]
fn test_late_fee_applied_after_grace() {
    let ctx = TestContext::new();
    let due = ctx.base_ts + 1_000;
    let grace = 500u64;

    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(due);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &grace,
        &LATE_FEE_BPS,
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Pay at due + grace + 1 (overdue → fee accrued once).
    ctx.env
        .ledger()
        .with_mut(|li| li.timestamp = due + grace + 1);

    let payer_before = ctx.balance(&ctx.payer);
    let school_before = ctx.balance(&ctx.school);

    ctx.client.pay_installment(&eid);

    let expected_fee = INSTALLMENT * LATE_FEE_BPS as i128 / 10_000; // 50
    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.late_fees_accrued, expected_fee);
    assert_eq!(e.late_fees_paid, expected_fee);
    assert_eq!(e.status, EnrollmentStatus::Completed);

    // School received principal + fee.
    assert_eq!(
        ctx.balance(&ctx.school),
        school_before + INSTALLMENT + expected_fee
    );
    assert_eq!(
        ctx.balance(&ctx.payer),
        payer_before - INSTALLMENT - expected_fee
    );
}

#[test]
fn test_late_fee_charged_only_once() {
    // Call refresh_status multiple times after the deadline; fee should not compound.
    let ctx = TestContext::new();
    let due = ctx.base_ts + 1_000;
    let grace = 100u64;

    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(due);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &grace,
        &LATE_FEE_BPS,
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.env
        .ledger()
        .with_mut(|li| li.timestamp = due + grace + 1);
    ctx.client.refresh_status(&eid);

    ctx.env
        .ledger()
        .with_mut(|li| li.timestamp = due + grace + 10_000);
    ctx.client.refresh_status(&eid);

    let e = ctx.client.get_enrollment(&eid);
    let expected_fee = INSTALLMENT * LATE_FEE_BPS as i128 / 10_000;
    assert_eq!(e.late_fees_accrued, expected_fee); // still just one fee
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. Partial payment allocation
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_partial_payment_fees_first_then_principal() {
    let ctx = TestContext::new();
    let due = ctx.base_ts + 1_000;
    let grace = 0u64;

    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(1_000i128);
    amounts.push_back(1_000i128);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(due);
    dates.push_back(due + 1_000);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &grace,
        &LATE_FEE_BPS, // 5 % → fee = 50
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Both installments are overdue.
    ctx.env
        .ledger()
        .with_mut(|li| li.timestamp = due + 2_000);
    ctx.client.refresh_status(&eid);

    let e = ctx.client.get_enrollment(&eid);
    // Both installments are overdue → 2 × 50 = 100 in fees accrued across both.
    assert_eq!(e.late_fees_accrued, 100);

    // Pay exactly 150: should cover 100 fees + 50 of first principal.
    ctx.client.pay_amount(&eid, &150i128);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.late_fees_paid, 100);   // all fees paid
    assert_eq!(e.amount_paid, 50);       // 50 of first installment's principal
    assert_eq!(e.installments_paid, 0);  // first installment not fully settled yet

    // Pay the remaining 950 of first installment + 1 000 of second.
    ctx.client.pay_amount(&eid, &1_950i128);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.installments_paid, 2);
    assert_eq!(e.amount_paid, 2_000);
    assert_eq!(e.status, EnrollmentStatus::Completed);
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. pay_ahead and overpayment
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_pay_ahead() {
    let ctx = TestContext::new();
    let spacing = 86_400u64;
    let plan_id = ctx.create_equal_plan(3, spacing, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    let school_before = ctx.balance(&ctx.school);

    // Pay all 3 installments ahead before any are due.
    // (We're still at base_ts, before the first due date.)
    ctx.client.pay_ahead(&eid, &3u32);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.installments_paid, 3);
    assert_eq!(e.amount_paid, 3 * INSTALLMENT);
    assert_eq!(e.status, EnrollmentStatus::Completed);
    assert_eq!(ctx.balance(&ctx.school), school_before + 3 * INSTALLMENT);
}

#[test]
fn test_pay_ahead_exceeds_remaining_fails() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(2, 86_400, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    let result = ctx.client.try_pay_ahead(&eid, &5u32);
    assert_eq!(result, Err(Ok(Error::PrepayExceedsRemaining)));
}

#[test]
fn test_overpayment_rejected() {
    let ctx = TestContext::new();
    // Use 0 late fee so the only amount owed is the principal.
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(ctx.base_ts + 1_000);
    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32, // no late fee
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.advance(1_001);
    let result = ctx.client.try_pay_amount(&eid, &(INSTALLMENT + 1));
    assert_eq!(result, Err(Ok(Error::Overpayment)));
}

#[test]
fn test_zero_payment_rejected() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(1, 1_000, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.advance(1_001);
    let result = ctx.client.try_pay_amount(&eid, &0i128);
    assert_eq!(result, Err(Ok(Error::ZeroPayment)));
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. Waiver
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_school_can_waive_fee() {
    let ctx = TestContext::new();
    let due = ctx.base_ts + 500;
    let grace = 0u64;

    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(due);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &grace,
        &LATE_FEE_BPS,
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.env.ledger().with_mut(|li| li.timestamp = due + 1);
    ctx.client.refresh_status(&eid);

    let expected_fee = INSTALLMENT * LATE_FEE_BPS as i128 / 10_000; // 50
    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.late_fees_accrued, expected_fee);

    // School waives the full fee.
    ctx.client.waive_late_fee(&eid, &expected_fee);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.waived_fees, expected_fee);

    // Payer now only owes principal.
    let school_before = ctx.balance(&ctx.school);
    ctx.client.pay_installment(&eid);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.late_fees_paid, 0); // fee was waived, not paid
    assert_eq!(e.status, EnrollmentStatus::Completed);
    // School received only principal.
    assert_eq!(ctx.balance(&ctx.school), school_before + INSTALLMENT);
}

#[test]
fn test_waiver_exceeds_accrued_fails() {
    let ctx = TestContext::new();
    let due = ctx.base_ts + 500;

    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(due);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &LATE_FEE_BPS,
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.env.ledger().with_mut(|li| li.timestamp = due + 1);
    ctx.client.refresh_status(&eid);

    let result = ctx.client.try_waive_late_fee(&eid, &999_999i128);
    assert_eq!(result, Err(Ok(Error::WaiverExceedsAccrued)));
}

#[test]
fn test_non_school_cannot_waive() {
    // Disable mock_all_auths so real auth checks run.
    let env = Env::default();
    let contract_id = env.register(TuitionContract, ());
    let client = TuitionContractClient::new(&env, &contract_id);

    let token_admin = Address::generate(&env);
    let token_id = env.register_stellar_asset_contract_v2(token_admin.clone()).address();
    let sac = StellarAssetClient::new(&env, &token_id);

    let admin = Address::generate(&env);
    let school = Address::generate(&env);
    let payer = Address::generate(&env);
    let impostor = Address::generate(&env);

    sac.mock_all_auths().mint(&payer, &1_000_000);

    let base_ts = 1_700_000_000u64;
    env.ledger().with_mut(|li| {
        li.timestamp = base_ts;
        li.sequence_number = 100;
    });

    // Initialize
    env.mock_auths(&[MockAuth {
        address: &admin,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "initialize",
            args: (&admin,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.initialize(&admin);

    // Create plan with school auth.
    let due = base_ts + 1_000;
    let mut amounts = Vec::new(&env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&env);
    dates.push_back(due);

    env.mock_auths(&[MockAuth {
        address: &school,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "create_plan",
            args: (
                school.clone(),
                token_id.clone(),
                amounts.clone(),
                dates.clone(),
                0u64,
                LATE_FEE_BPS,
            )
                .into_val(&env),
            sub_invokes: &[],
        },
    }]);
    let plan_id = client.create_plan(&school, &token_id, &amounts, &dates, &0u64, &LATE_FEE_BPS);

    let student_id = BytesN::from_array(&env, &[2u8; 32]);
    env.mock_auths(&[MockAuth {
        address: &payer,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "enroll",
            args: (plan_id, student_id.clone(), payer.clone(), false).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    let eid = client.enroll(&plan_id, &student_id, &payer, &false);

    // Make the installment overdue.
    env.ledger().with_mut(|li| li.timestamp = due + 1);

    // refresh_status (no auth required).
    client.refresh_status(&eid);

    // Impostor tries to waive — should panic / fail auth.
    env.mock_auths(&[MockAuth {
        address: &impostor,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "waive_late_fee",
            args: (eid, 50i128).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    // This should panic because the contract calls `plan.school.require_auth()`
    // but only `impostor` auth was provided.
    let result = client.try_waive_late_fee(&eid, &50i128);
    assert!(result.is_err());
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. Cancel plan and unenroll
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_cancel_plan_defaults_enrollments() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(3, 86_400, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.client.cancel_plan(&plan_id);

    let plan = ctx.client.get_plan(&plan_id);
    assert_eq!(plan.status, PlanStatus::Cancelled);

    let enrollment = ctx.client.get_enrollment(&eid);
    assert_eq!(enrollment.status, EnrollmentStatus::Defaulted);
}

#[test]
fn test_enroll_on_cancelled_plan_fails() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(1, 86_400, 0);
    ctx.client.cancel_plan(&plan_id);

    let other_student = BytesN::from_array(&ctx.env, &[9u8; 32]);
    let result = ctx.client.try_enroll(&plan_id, &other_student, &ctx.payer, &false);
    assert_eq!(result, Err(Ok(Error::PlanCancelled)));
}

#[test]
fn test_unenroll_moves_to_defaulted() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(3, 86_400, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.client.unenroll(&eid);

    let enrollment = ctx.client.get_enrollment(&eid);
    assert_eq!(enrollment.status, EnrollmentStatus::Defaulted);
}

#[test]
fn test_unenroll_twice_fails() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(1, 86_400, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.client.unenroll(&eid);
    let result = ctx.client.try_unenroll(&eid);
    assert_eq!(result, Err(Ok(Error::EnrollmentTerminated)));
}

// ─────────────────────────────────────────────────────────────────────────────
// 8. Unauthorized callers
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_payer_cannot_cancel_plan() {
    let env = Env::default();
    let contract_id = env.register(TuitionContract, ());
    let client = TuitionContractClient::new(&env, &contract_id);

    let token_admin = Address::generate(&env);
    let token_id = env.register_stellar_asset_contract_v2(token_admin.clone()).address();

    let admin = Address::generate(&env);
    let school = Address::generate(&env);
    let payer = Address::generate(&env);

    let base_ts = 1_700_000_000u64;
    env.ledger().with_mut(|li| {
        li.timestamp = base_ts;
        li.sequence_number = 100;
    });

    env.mock_auths(&[MockAuth {
        address: &admin,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "initialize",
            args: (&admin,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.initialize(&admin);

    let due = base_ts + 1_000;
    let mut amounts = Vec::new(&env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&env);
    dates.push_back(due);

    env.mock_auths(&[MockAuth {
        address: &school,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "create_plan",
            args: (
                school.clone(),
                token_id.clone(),
                amounts.clone(),
                dates.clone(),
                0u64,
                0u32,
            )
                .into_val(&env),
            sub_invokes: &[],
        },
    }]);
    let plan_id =
        client.create_plan(&school, &token_id, &amounts, &dates, &0u64, &0u32);

    // Payer tries to cancel — should fail because plan.school.require_auth() is not satisfied.
    env.mock_auths(&[MockAuth {
        address: &payer,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "cancel_plan",
            args: (plan_id,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    let result = client.try_cancel_plan(&plan_id);
    assert!(result.is_err());
}

// ─────────────────────────────────────────────────────────────────────────────
// 9. Invalid input errors
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_invalid_due_dates_in_past() {
    let ctx = TestContext::new();
    let past = ctx.base_ts - 1;
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(past);

    let result = ctx.client.try_create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32,
    );
    assert_eq!(result, Err(Ok(Error::InvalidDueDates)));
}

#[test]
fn test_due_dates_not_strictly_increasing() {
    let ctx = TestContext::new();
    let future = ctx.base_ts + 1_000;
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(future + 100);
    dates.push_back(future + 100); // same, not strictly increasing

    let result = ctx.client.try_create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32,
    );
    assert_eq!(result, Err(Ok(Error::InvalidDueDates)));
}

#[test]
fn test_late_fee_bps_too_high() {
    let ctx = TestContext::new();
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(ctx.base_ts + 1_000);

    let result = ctx.client.try_create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &10_001u32,
    );
    assert_eq!(result, Err(Ok(Error::InvalidLateFee)));
}

#[test]
fn test_length_mismatch() {
    let ctx = TestContext::new();
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env); // only 1 date for 2 amounts
    dates.push_back(ctx.base_ts + 1_000);

    let result = ctx.client.try_create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32,
    );
    assert_eq!(result, Err(Ok(Error::LengthMismatch)));
}

#[test]
fn test_zero_installments_rejected() {
    let ctx = TestContext::new();
    let empty: Vec<i128> = Vec::new(&ctx.env);
    let empty_dates: Vec<u64> = Vec::new(&ctx.env);

    let result = ctx.client.try_create_plan(
        &ctx.school,
        &ctx.token_id,
        &empty,
        &empty_dates,
        &0u64,
        &0u32,
    );
    assert_eq!(result, Err(Ok(Error::ZeroInstallments)));
}

#[test]
fn test_double_enrollment_rejected() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(3, 86_400, 0);
    ctx.client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    let result = ctx
        .client
        .try_enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);
    assert_eq!(result, Err(Ok(Error::AlreadyEnrolled)));
}

#[test]
fn test_pay_not_yet_due_fails() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(1, 86_400, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // base_ts is before the due date (base_ts + 86_400).
    let result = ctx.client.try_pay_installment(&eid);
    assert_eq!(result, Err(Ok(Error::NotYetDue)));
}

#[test]
fn test_already_initialized() {
    let ctx = TestContext::new();
    let result = ctx.client.try_initialize(&ctx.admin);
    assert_eq!(result, Err(Ok(Error::AlreadyInitialized)));
}

#[test]
fn test_plan_not_found() {
    let ctx = TestContext::new();
    let result = ctx.client.try_get_plan(&999u64);
    assert_eq!(result, Err(Ok(Error::PlanNotFound)));
}

#[test]
fn test_enrollment_not_found() {
    let ctx = TestContext::new();
    let result = ctx.client.try_get_enrollment(&999u64);
    assert_eq!(result, Err(Ok(Error::EnrollmentNotFound)));
}

#[test]
fn test_negative_installment_amount_rejected() {
    let ctx = TestContext::new();
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(-500i128);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(ctx.base_ts + 1_000);

    let result = ctx.client.try_create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32,
    );
    assert_eq!(result, Err(Ok(Error::InvalidAmount)));
}

// ─────────────────────────────────────────────────────────────────────────────
// 10. Time travel across multiple due dates
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_time_travel_multiple_due_dates() {
    let ctx = TestContext::new();
    // 4 installments, 1 day apart, no grace.
    let spacing = 86_400u64;
    let plan_id = ctx.create_equal_plan(4, spacing, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Jump past ALL 4 due dates without paying anything.
    ctx.env.ledger().with_mut(|li| {
        li.timestamp = ctx.base_ts + 5 * spacing; // well past all due dates
    });

    // Refresh should mark as Overdue.
    let status = ctx.client.refresh_status(&eid);
    assert_eq!(status, EnrollmentStatus::Overdue);

    let e = ctx.client.get_enrollment(&eid);
    // All 4 installments overdue → 4 × 50 = 200 in fees.
    let expected_fees = 4 * (INSTALLMENT * LATE_FEE_BPS as i128 / 10_000);
    assert_eq!(e.late_fees_accrued, expected_fees);

    // Pay everything in one go.
    let total_due = 4 * INSTALLMENT + expected_fees;
    ctx.client.pay_amount(&eid, &total_due);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.status, EnrollmentStatus::Completed);
    assert_eq!(e.amount_paid, 4 * INSTALLMENT);
    assert_eq!(e.late_fees_paid, expected_fees);
}

#[test]
fn test_time_travel_partial_overdue_then_pay() {
    let ctx = TestContext::new();
    let spacing = 86_400u64;
    let plan_id = ctx.create_equal_plan(3, spacing, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Pay first installment on time.
    ctx.env.ledger().with_mut(|li| {
        li.timestamp = ctx.base_ts + spacing + 1;
    });
    ctx.client.pay_installment(&eid);

    // Jump past second due date.
    ctx.env.ledger().with_mut(|li| {
        li.timestamp = ctx.base_ts + 2 * spacing + 1;
    });
    ctx.client.refresh_status(&eid);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.status, EnrollmentStatus::Overdue);
    // Index 0 fee was charged during the first pay_installment call (1 sec late).
    // Index 1 fee is now also charged (second installment overdue).
    // Total cumulative accrued = 2 × 50 = 100.
    let fee_per = INSTALLMENT * LATE_FEE_BPS as i128 / 10_000; // 50
    assert_eq!(e.late_fees_accrued, 2 * fee_per);

    // Pay second installment + its late fee.
    // Note: index-0's fee was already paid in the first pay_installment call.
    // Now only the index-1 fee (50) remains unpaid.
    ctx.client.pay_installment(&eid);

    // Advance and pay third (on time — exactly at due date, no fee).
    ctx.env.ledger().with_mut(|li| {
        li.timestamp = ctx.base_ts + 3 * spacing;
    });
    ctx.client.pay_installment(&eid);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.status, EnrollmentStatus::Completed);
    // Cumulative fees: index-0 (50) + index-1 (50) = 100.
    assert_eq!(e.late_fees_accrued, 2 * fee_per);
    assert_eq!(e.late_fees_paid, 2 * fee_per);
}

// ─────────────────────────────────────────────────────────────────────────────
// 11. Query / pagination
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_enrollments_by_payer_paginated() {
    let ctx = TestContext::new();

    // Create 3 plans and enroll the same payer in each.
    for i in 0..3u32 {
        let mut amounts = Vec::new(&ctx.env);
        amounts.push_back(INSTALLMENT);
        let mut dates = Vec::new(&ctx.env);
        dates.push_back(ctx.base_ts + 1_000 + (i as u64) * 100);

        let plan_id = ctx.client.create_plan(
            &ctx.school,
            &ctx.token_id,
            &amounts,
            &dates,
            &0u64,
            &0u32,
        );
        let student = BytesN::from_array(&ctx.env, &[i as u8; 32]);
        ctx.client.enroll(&plan_id, &student, &ctx.payer, &false);
    }

    let page0 = ctx
        .client
        .enrollments_by_payer(&ctx.payer, &0u32, &2u32);
    assert_eq!(page0.len(), 2);

    let page1 = ctx
        .client
        .enrollments_by_payer(&ctx.payer, &1u32, &2u32);
    assert_eq!(page1.len(), 1);
}

#[test]
fn test_payment_history_paginated() {
    let ctx = TestContext::new();
    let spacing = 1_000u64;
    let plan_id = ctx.create_equal_plan(3, spacing, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Make 3 payments.
    for i in 1u64..=3 {
        ctx.env
            .ledger()
            .with_mut(|li| li.timestamp = ctx.base_ts + i * spacing + 1);
        ctx.client.pay_installment(&eid);
    }

    let page0 = ctx.client.get_payment_history(&eid, &0u32, &2u32);
    assert_eq!(page0.len(), 2);
    assert_eq!(page0.get(0).unwrap().principal_paid, INSTALLMENT);

    let page1 = ctx.client.get_payment_history(&eid, &1u32, &2u32);
    assert_eq!(page1.len(), 1);
}

// ─────────────────────────────────────────────────────────────────────────────
// 12. get_balance_due and get_arrears
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_get_balance_due() {
    let ctx = TestContext::new();
    let spacing = 1_000u64;
    // 2 installments.
    let plan_id = ctx.create_equal_plan(2, spacing, 0);
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    // Both due dates passed, no grace.
    ctx.env
        .ledger()
        .with_mut(|li| li.timestamp = ctx.base_ts + 2 * spacing + 1);

    let balance = ctx.client.get_balance_due(&eid);
    // Both installments past-due.
    assert_eq!(balance.principal_due, 2 * INSTALLMENT);
    // 2 × 50 = 100 in fees.
    let expected_fee = 2 * (INSTALLMENT * LATE_FEE_BPS as i128 / 10_000);
    assert_eq!(balance.late_fees_due, expected_fee);

    let arrears = ctx.client.get_arrears(&eid);
    assert_eq!(arrears, 2 * INSTALLMENT + expected_fee);
}

// ─────────────────────────────────────────────────────────────────────────────
// 13. pay_amount partial — does not mark full installment settled
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_partial_pay_does_not_settle_installment() {
    let ctx = TestContext::new();
    // Use 0 late fee so the payment goes entirely to principal.
    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(INSTALLMENT);
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(ctx.base_ts + 1_000);
    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &0u32,
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.advance(1_001);
    // Pay half of the installment.
    ctx.client.pay_amount(&eid, &(INSTALLMENT / 2));

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.installments_paid, 0); // not yet settled
    assert_eq!(e.amount_paid, INSTALLMENT / 2);

    // Pay the other half → now settled.
    ctx.client.pay_amount(&eid, &(INSTALLMENT / 2));
    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.installments_paid, 1);
    assert_eq!(e.status, EnrollmentStatus::Completed);
}

// ─────────────────────────────────────────────────────────────────────────────
// 14. plans_by_school and enrollments_by_school
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_plans_by_school() {
    let ctx = TestContext::new();
    let _ = ctx.create_equal_plan(1, 1_000, 0);
    let _ = ctx.create_equal_plan(1, 2_000, 0);

    let ids = ctx.client.plans_by_school(&ctx.school, &0u32, &10u32);
    assert_eq!(ids.len(), 2);
}

#[test]
fn test_enrollments_by_school() {
    let ctx = TestContext::new();
    let plan_id = ctx.create_equal_plan(2, 1_000, 0);
    let s1 = BytesN::from_array(&ctx.env, &[10u8; 32]);
    let s2 = BytesN::from_array(&ctx.env, &[11u8; 32]);
    ctx.client.enroll(&plan_id, &s1, &ctx.payer, &false);
    ctx.client.enroll(&plan_id, &s2, &ctx.payer, &false);

    let ids = ctx
        .client
        .enrollments_by_school(&ctx.school, &0u32, &10u32);
    assert_eq!(ids.len(), 2);
}

// ─────────────────────────────────────────────────────────────────────────────
// 15. Rounding: late fee floor division
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_late_fee_floor_rounding() {
    // principal = 1_001, bps = 1 → fee = 1_001 * 1 / 10_000 = 0 (floor)
    // principal = 10_000, bps = 1 → fee = 10_000 * 1 / 10_000 = 1
    let ctx = TestContext::new();
    let due = ctx.base_ts + 500;

    let mut amounts = Vec::new(&ctx.env);
    amounts.push_back(1_001i128); // fee = floor(1_001 * 1 / 10_000) = 0
    let mut dates = Vec::new(&ctx.env);
    dates.push_back(due);

    let plan_id = ctx.client.create_plan(
        &ctx.school,
        &ctx.token_id,
        &amounts,
        &dates,
        &0u64,
        &1u32, // 0.01 %
    );
    let eid = ctx
        .client
        .enroll(&plan_id, &ctx.student_id, &ctx.payer, &false);

    ctx.env.ledger().with_mut(|li| li.timestamp = due + 1);
    ctx.client.refresh_status(&eid);

    let e = ctx.client.get_enrollment(&eid);
    assert_eq!(e.late_fees_accrued, 0); // 1_001 * 1 / 10_000 = 0 (floor)
}
