//! Typed contract events using the `#[contractevent]` macro (soroban-sdk v30+).
//!
//! Each event struct maps to one on-chain event topic.  Off-chain indexers can
//! subscribe by contract address + event name.

use soroban_sdk::{contractevent, Address, BytesN, Env};

use crate::types::EnrollmentStatus;

// ─────────────────────────────────────────────────────────────────────────────
// Event types
// ─────────────────────────────────────────────────────────────────────────────

#[contractevent]
pub struct PlanCreated {
    pub plan_id: u64,
    pub school: Address,
    pub total_amount: i128,
}

#[contractevent]
pub struct Enrolled {
    pub enrollment_id: u64,
    pub plan_id: u64,
    pub student_id: BytesN<32>,
    pub payer: Address,
}

#[contractevent]
pub struct PaymentMade {
    pub enrollment_id: u64,
    pub payer: Address,
    pub principal_paid: i128,
    pub fees_paid: i128,
    pub installments_now_paid: u32,
}

#[contractevent]
pub struct LateFeeAccrued {
    pub enrollment_id: u64,
    pub installment_index: u32,
    pub fee_amount: i128,
}

#[contractevent]
pub struct FeeWaived {
    pub enrollment_id: u64,
    pub amount: i128,
    pub by: Address,
}

#[contractevent]
pub struct StatusChanged {
    pub enrollment_id: u64,
    pub old_status: EnrollmentStatus,
    pub new_status: EnrollmentStatus,
}

#[contractevent]
pub struct PlanCancelled {
    pub plan_id: u64,
    pub by: Address,
}

#[contractevent]
pub struct Unenrolled {
    pub enrollment_id: u64,
    pub by: Address,
}

// ─────────────────────────────────────────────────────────────────────────────
// Emitters
// ─────────────────────────────────────────────────────────────────────────────

pub fn emit_plan_created(env: &Env, plan_id: u64, school: &Address, total_amount: i128) {
    PlanCreated {
        plan_id,
        school: school.clone(),
        total_amount,
    }
    .publish(env);
}

pub fn emit_enrolled(
    env: &Env,
    enrollment_id: u64,
    plan_id: u64,
    student_id: &BytesN<32>,
    payer: &Address,
) {
    Enrolled {
        enrollment_id,
        plan_id,
        student_id: student_id.clone(),
        payer: payer.clone(),
    }
    .publish(env);
}

pub fn emit_payment_made(
    env: &Env,
    enrollment_id: u64,
    payer: &Address,
    principal_paid: i128,
    fees_paid: i128,
    installments_now_paid: u32,
) {
    PaymentMade {
        enrollment_id,
        payer: payer.clone(),
        principal_paid,
        fees_paid,
        installments_now_paid,
    }
    .publish(env);
}

pub fn emit_late_fee_accrued(env: &Env, enrollment_id: u64, installment_index: u32, fee_amount: i128) {
    LateFeeAccrued {
        enrollment_id,
        installment_index,
        fee_amount,
    }
    .publish(env);
}

pub fn emit_fee_waived(env: &Env, enrollment_id: u64, amount: i128, by: &Address) {
    FeeWaived {
        enrollment_id,
        amount,
        by: by.clone(),
    }
    .publish(env);
}

pub fn emit_status_changed(
    env: &Env,
    enrollment_id: u64,
    old_status: &EnrollmentStatus,
    new_status: &EnrollmentStatus,
) {
    StatusChanged {
        enrollment_id,
        old_status: old_status.clone(),
        new_status: new_status.clone(),
    }
    .publish(env);
}

pub fn emit_plan_cancelled(env: &Env, plan_id: u64, by: &Address) {
    PlanCancelled {
        plan_id,
        by: by.clone(),
    }
    .publish(env);
}

pub fn emit_unenrolled(env: &Env, enrollment_id: u64, by: &Address) {
    Unenrolled {
        enrollment_id,
        by: by.clone(),
    }
    .publish(env);
}
