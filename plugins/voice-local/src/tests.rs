use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::llm::AudioAttachment;
use nacho_contracts::voice::VoicePhase;

use super::*;

fn clip(bytes: &[u8]) -> AudioAttachment {
    AudioAttachment {
        id: "sample".into(),
        name: "Sample".into(),
        mime_type: "audio/wav".into(),
        data_base64: STANDARD.encode(bytes),
        size_bytes: bytes.len() as u64,
        duration_ms: (bytes.len() as u64).saturating_sub(44) / 32,
    }
}

fn wave() -> Vec<u8> {
    let mut wav = b"RIFF".to_vec();
    wav.extend(3236_u32.to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend([1, 0, 1, 0]);
    wav.extend(16000_u32.to_le_bytes());
    wav.extend(32000_u32.to_le_bytes());
    wav.extend([2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend(3200_u32.to_le_bytes());
    wav.resize(3244, 0);
    wav[45] = 64;
    wav
}

#[test]
fn accepts_renderer_pcm_but_rejects_bad_headers_and_silence() -> Result<(), String> {
    let mut bytes = wave();
    let pcm = recognize::decode(clip(&bytes))?;
    assert_eq!(pcm.len(), 1600);
    assert_eq!(pcm[0], 0.5);
    bytes[45] = 0;
    assert!(recognize::decode(clip(&bytes)).is_err());
    bytes[45] = 64;
    bytes[22] = 2;
    assert!(recognize::decode(clip(&bytes)).is_err());
    assert!(recognize::decode(clip(b"RIFF")).is_err());
    Ok(())
}

#[tokio::test]
async fn cancellation_invalidates_only_the_matching_recording() -> Result<(), String> {
    let jobs = jobs::Jobs::default();
    let id = jobs
        .handle(VoiceRequest::Start {
            clip: clip(&wave()),
        })?
        .id;
    assert!(
        jobs.handle(VoiceRequest::Cancel { id: "stale".into() })
            .is_err()
    );
    assert!(
        jobs.handle(VoiceRequest::Start {
            clip: clip(&wave())
        })
        .is_err()
    );
    jobs.handle(VoiceRequest::Cancel { id: id.clone() })?;
    assert!(jobs.handle(VoiceRequest::Poll { id }).is_err());
    Ok(())
}

#[test]
fn settings_are_generic_and_default_to_automatic() -> Result<(), serde_json::Error> {
    let view = ui::surface(VoiceMode::default(), Some("Local app"), true);
    let json = serde_json::to_string(&view)?;
    assert!(json.contains("Auto"));
    assert!(json.contains("Local transcription"));
    assert!(json.contains("Local app"));
    assert!(
        !serde_json::to_string(&ui::surface(VoiceMode::Local, None, true))?.contains("Local app")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires NACHO_VOICE_TEST_WAV and a cached model or first-use download"]
async fn real_recording() -> Result<(), Box<dyn std::error::Error>> {
    let audio = std::fs::read(std::env::var("NACHO_VOICE_TEST_WAV")?)?;
    let jobs = jobs::Jobs::default();
    let id = jobs.handle(VoiceRequest::Start { clip: clip(&audio) })?.id;
    let mut previous = String::new();
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let progress = jobs.handle(VoiceRequest::Poll { id: id.clone() })?;
        let current = format!("{:?}", progress.state);
        if current != previous {
            println!("{current}");
            previous = current;
        }
        match progress.state {
            VoicePhase::Complete { text } => {
                assert!(!text.is_empty());
                return Ok(());
            }
            VoicePhase::Failed { message } => return Err(message.into()),
            _ => {}
        }
    }
}
