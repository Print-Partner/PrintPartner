//! Rust-serialized fixtures for the account routes in the client contract.
//! Responses come from the same structs the handlers send; request cases record
//! whether the contract's request type accepts the body.

use super::pairing::{DeviceList, DeviceRevoked, PairedDevice, PairingCode, RedeemPairingCode};
use super::wire::{
    AuthStatus, CurrentUser, PublicUser, RedeemPasswordReset, RegisterRequest,
    RequestPasswordReset, ResetRequested, SignInRequest, SignedIn, SignedOut,
};
use crate::client_contract::codegen::{request, served};
use pp_storage::auth::{Provider, pairing::Device};
use serde_json::{Value, json};

fn device(current: bool, filled: bool) -> Device {
    let text = |value: &str| filled.then(|| value.to_owned());
    Device {
        id: "0123456789abcdef0123456789abcdef".into(),
        device_name: text("Shop tablet 🧵"),
        user_agent: text("Mozilla/5.0 (fixture)"),
        provider: "email".into(),
        created_at: text("2026-12-01T12:00:00.000Z"),
        last_seen_at: text("2026-12-01T12:05:00.000Z"),
        paired_at: text("2026-12-01T12:00:00.000Z"),
        expires_at: "2026-12-15T12:00:00.000Z".into(),
        current,
    }
}

fn pairing_fixtures() -> Result<Vec<Value>, serde_json::Error> {
    let mut cases = vec![
        served(
            "PairingCode",
            "issued",
            PairingCode {
                code: "012345".into(),
                qr_url: "http://127.0.0.1:3001/login#pairing-code=012345".into(),
                expires_at: "2026-12-01T12:05:00.000Z".into(),
                ttl_seconds: 300,
            },
        )?,
        served(
            "PairedDevice",
            "paired",
            PairedDevice {
                user: owner(Some("owner@example.com")),
                device: device(true, true),
            },
        )?,
        served(
            "DeviceList",
            "two",
            DeviceList {
                total: 2,
                devices: vec![device(true, true), device(false, false)],
            },
        )?,
        served("DeviceRevoked", "ok", DeviceRevoked { success: true })?,
    ];
    for (name, value) in [
        ("code", json!({"code": "012345"})),
        (
            "named",
            json!({"code": "012345", "device_name": "Shop tablet"}),
        ),
        ("missing-code", json!({"device_name": "Shop tablet"})),
    ] {
        cases.push(request::<RedeemPairingCode>(
            "RedeemPairingCode",
            name,
            value,
        ));
    }
    Ok(cases)
}

fn owner(email: Option<&str>) -> PublicUser {
    PublicUser {
        user_id: "user-1".into(),
        login: "owner".into(),
        display_name: "Ünïcødé 🧵 owner".into(),
        email: email.map(str::to_owned),
        provider: Provider::Email,
        is_admin: true,
        has_password: true,
    }
}

pub(crate) fn fixtures() -> Result<Vec<Value>, serde_json::Error> {
    let mut cases = vec![
        served(
            "AuthStatus",
            "first-run",
            AuthStatus {
                setup_required: true,
                recovery_email_available: None,
            },
        )?,
        served(
            "AuthStatus",
            "owner-exists",
            AuthStatus {
                setup_required: false,
                recovery_email_available: None,
            },
        )?,
        served(
            "AuthStatus",
            "mail-configured",
            AuthStatus {
                setup_required: false,
                recovery_email_available: Some(true),
            },
        )?,
        served(
            "CurrentUser",
            "owner",
            CurrentUser {
                user: owner(Some("owner@example.com")),
                multi_user: false,
            },
        )?,
        served(
            "SignedIn",
            "owner",
            SignedIn {
                user: owner(Some("owner@example.com")),
            },
        )?,
        served("SignedIn", "no-email", SignedIn { user: owner(None) })?,
        served("SignedOut", "ok", SignedOut { ok: true })?,
        served("ResetRequested", "generic", ResetRequested::GENERIC)?,
    ];
    for (name, value) in [
        ("email", json!({"email":"owner@example.test"})),
        ("missing-email", json!({})),
    ] {
        cases.push(request::<RequestPasswordReset>(
            "RequestPasswordReset",
            name,
            value,
        ));
    }
    for (name, value) in [
        (
            "redemption",
            json!({"token":"synthetic", "password":"fixture-password"}),
        ),
        ("missing-token", json!({"password":"fixture-password"})),
    ] {
        cases.push(request::<RedeemPasswordReset>(
            "RedeemPasswordReset",
            name,
            value,
        ));
    }
    for (name, value) in [
        (
            "filled",
            json!({"email": "owner@example.com", "password": "password-1234"}),
        ),
        ("missing-password", json!({"email": "owner@example.com"})),
        (
            "extra-key",
            json!({"email": "a@b.c", "password": "x", "remember": true}),
        ),
    ] {
        cases.push(request::<SignInRequest>("SignInRequest", name, value));
    }
    for (name, value) in [
        (
            "filled",
            json!({"email": "owner@example.com", "password": "password-1234"}),
        ),
        (
            "display-name",
            json!({"email": "owner@example.com", "password": "password-1234", "display_name": "Owner"}),
        ),
        ("missing-email", json!({"password": "password-1234"})),
        (
            "extra-key",
            json!({"email": "a@b.c", "password": "x", "admin": true}),
        ),
    ] {
        cases.push(request::<RegisterRequest>("RegisterRequest", name, value));
    }
    cases.extend(pairing_fixtures()?);
    Ok(cases)
}
