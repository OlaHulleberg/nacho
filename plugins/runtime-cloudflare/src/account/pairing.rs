use super::*;
use crate::{identity, release};
use base64::{Engine, engine::general_purpose::STANDARD};
use enrollment::Challenge;
use qrcodegen::{QrCode, QrCodeEcc};
use serde::Serialize;

fn upgrade() -> HostError {
    HostError::new(
        "worker_upgrade",
        "This Worker does not support device pairing. Update Nacho Cloud and try again.",
    )
}

fn mismatch() -> HostError {
    HostError::new(
        "cloudflare_account",
        "The Cloudflare account or Worker does not match this desktop. Check your cf profile and reconnect.",
    )
}

async fn verify_owner(host: &impl Host, c: &CloudflareConfig) -> Result<(), HostError> {
    let id = account_id(c).map_err(|_| mismatch())?;
    if c.deployment_id
        .as_deref()
        .is_some_and(|deployment| deployment != id)
    {
        return Err(mismatch());
    }
    cli::run(host, id, Command::Version).await?;
    identity::resolve(host, Some(c), false).await.map_err(|err| match err.code.as_str() {
        "cloudflare_account" => mismatch(),
        _ => HostError::new(
            "cloudflare_auth",
            "Check cf auth whoami. Sign in to the desktop's Cloudflare account with Worker write access.",
        ),
    })?;
    let (origin, r2) = discovery::verified_worker(host, id)
        .await
        .map_err(|err| match err.code.as_str() {
            "permission" | "auth" => HostError::new(
                "permission",
                "Could not verify the Worker. Check Cloudflare CLI access to Worker settings.",
            ),
            _ => err,
        })?
        .ok_or_else(mismatch)?;
    if origin != c.worker_url {
        return Err(mismatch());
    }
    if !r2 {
        return Err(no_r2());
    }
    Ok(())
}

fn no_r2() -> HostError {
    HostError::new(
        "no_r2",
        "Pairing requires the Worker's NACHO_STORAGE R2 binding to nacho-storage.",
    )
}

fn device_auth() -> HostError {
    HostError::new(
        "device_auth",
        "Could not verify this desktop as an active device. Refresh Devices or reconnect.",
    )
}

async fn pairing_health(
    host: &impl Host,
    c: &CloudflareConfig,
) -> Result<release::Observation, HostError> {
    let health = discovery::authenticated_health(host, c)
        .await
        .map_err(|err| {
            if err.code == "foreign_worker" {
                upgrade()
            } else {
                err
            }
        })?;
    if !health.compatible()
        || !health
            .capabilities
            .iter()
            .any(|cap| cap == "account_sync_v1")
    {
        return Err(upgrade());
    }
    Ok(health)
}

async fn verify_device(host: &impl Host, c: &CloudflareConfig) -> Result<(), HostError> {
    pairing_health(host, c).await?;
    devices::verified_devices(host, c)
        .await
        .map_err(|_| device_auth())?;
    Ok(())
}

async fn refresh_capabilities(host: &impl Host, c: &mut CloudflareConfig) -> Result<(), HostError> {
    use crate::manifest::{CONFIG_KEY, NAMESPACE};
    let health = pairing_health(host, c).await?;
    c.observe(health);
    let saved = crate::store::get::<Value, _>(host, NAMESPACE, CONFIG_KEY)
        .await?
        .filter(|v| {
            v["device_id"].as_str() == c.device_id.as_deref()
                && v["worker_url"] == c.worker_url
                && v["api_token"].as_str() == c.api_token.as_deref()
        })
        .ok_or_else(|| {
            HostError::new(
                "device_changed",
                "This desktop's enrollment changed. Reopen Devices and try again.",
            )
        })?;
    if saved["observed"].is_null() {
        let mut updated = saved.clone();
        updated["observed"] = json!(c.observed);
        updated["worker_api"] = json!(c.worker_api);
        updated["available"] = json!(c.available);
        let req = json!({"namespace":NAMESPACE,"key":CONFIG_KEY,"expected":saved,"value":updated});
        let _ = host.call(services::STORAGE, "kv_compare_put", req).await;
    }
    Ok(())
}

async fn issue_via_worker(
    host: &impl Host,
    c: &CloudflareConfig,
    challenge: &mut Challenge,
) -> Result<bool, HostError> {
    let response = send(
        host,
        c,
        "/sync/enroll/challenge",
        Some(challenge.proof_body()),
    )
    .await?;
    let failure = || {
        HostError::new(
            "cloudflare_sync",
            "Could not create a pairing code. Try again.",
        )
    };
    let body = serde_json::from_str::<Value>(&response.body).unwrap_or_default();
    match response.status {
        200 => {
            let now = release::now_ms();
            challenge.expires_at_ms = body["expires_at_ms"]
                .as_i64()
                .filter(|&expiry| expiry > now && expiry <= now + 360_000)
                .ok_or_else(failure)?;
            Ok(true)
        }
        404 => Ok(false),
        409 if body["error"] == "no_r2" => Err(no_r2()),
        401 => Err(device_auth()),
        _ => Err(failure()),
    }
}

pub(crate) async fn show_pairing_qr(host: &impl Host, input: &Value) -> Result<Value, HostError> {
    if !input
        .as_object()
        .is_some_and(|fields| fields.len() == 1 && input["current_device_id"].is_string())
    {
        return Err(HostError::new(
            "invalid_device",
            "Reopen Devices before requesting a pairing code.",
        ));
    }
    let mut c = devices::desktop(host, input).await?;
    if c.observed.is_none() {
        refresh_capabilities(host, &mut c).await?;
    }
    if c.pairing_challenge() {
        let mut challenge = Challenge::new()?;
        if issue_via_worker(host, &c, &mut challenge).await? {
            let image = render(&c.worker_url, &challenge)?;
            return encode_response(image, challenge.expires_at_ms);
        }
    }
    verify_owner(host, &c).await?;
    verify_device(host, &c).await?;
    let challenge = Challenge::new()?;
    let image = render(&c.worker_url, &challenge)?;
    challenge.upload(host, &c).await?;
    encode_response(image, challenge.expires_at_ms)
}

fn encode_response(image: Vec<u8>, expires_at_ms: i64) -> Result<Value, HostError> {
    if release::now_ms() >= expires_at_ms {
        return Err(HostError::new(
            "expired",
            "This pairing code expired. Generate a new code.",
        ));
    }
    Ok(json!({"ephemeral_image": {
        "mime_type": "image/png",
        "data_base64": STANDARD.encode(image),
        "expires_at_ms": expires_at_ms,
    }}))
}

#[derive(Serialize)]
struct Code<'a> {
    origin: &'a str,
    challenge_id: &'a str,
    nonce: &'a str,
}

fn render(origin: &str, challenge: &Challenge) -> Result<Vec<u8>, HostError> {
    let failure = || HostError::new("qr", "Could not generate the pairing image.");
    let code = Code {
        origin,
        challenge_id: &challenge.id,
        nonce: &challenge.nonce,
    };
    let bytes = serde_json::to_vec(&code).map_err(|_| failure())?;
    let qr = QrCode::encode_binary(&bytes, QrCodeEcc::Medium).map_err(|_| failure())?;
    const SIDE: usize = 300;
    const QUIET_ZONE: usize = 4;
    let size = qr.size() as usize;
    let scale = SIDE / (size + 2 * QUIET_ZONE);
    let margin = (SIDE - size * scale) / 2;
    let mut pixels = vec![255; SIDE * SIDE];
    for y in 0..size {
        for x in 0..size {
            if qr.get_module(x as i32, y as i32) {
                for dy in 0..scale {
                    let start = (margin + y * scale + dy) * SIDE + margin + x * scale;
                    pixels[start..start + scale].fill(0);
                }
            }
        }
    }
    let mut image = Vec::new();
    let mut encoder = png::Encoder::new(&mut image, SIDE as u32, SIDE as u32);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|_| failure())?;
    writer.write_image_data(&pixels).map_err(|_| failure())?;
    writer.finish().map_err(|_| failure())?;
    Ok(image)
}
