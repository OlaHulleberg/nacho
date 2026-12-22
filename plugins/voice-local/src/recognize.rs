use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::llm::AudioAttachment;
use std::path::Path;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext};

pub fn decode(clip: AudioAttachment) -> Result<Vec<f32>, String> {
    if clip.mime_type != "audio/wav" || clip.data_base64.len() > 2_560_060 {
        return Err("Expected a voice recording of up to one minute.".into());
    }
    let bytes = STANDARD
        .decode(clip.data_base64)
        .map_err(|_| "Invalid audio data.")?;
    if bytes.len() as u64 != clip.size_bytes || !valid_header(&bytes) {
        return Err("Expected 16 kHz, mono PCM audio.".into());
    }
    let samples: Vec<_> = bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32768.)
        .collect();
    if samples.len() < 1600 || samples.iter().all(|v| v.abs() < 0.0005) {
        return Err("No speech detected. Check your microphone.".into());
    }
    Ok(samples)
}

fn valid_header(bytes: &[u8]) -> bool {
    (46..=1_920_044).contains(&bytes.len())
        && bytes.len().is_multiple_of(2)
        && &bytes[..4] == b"RIFF"
        && bytes[4..8] == (bytes.len() as u32 - 8).to_le_bytes()
        && &bytes[8..16] == b"WAVEfmt "
        && bytes[16..20] == 16_u32.to_le_bytes()
        && bytes[20..24] == [1, 0, 1, 0]
        && bytes[24..28] == 16000_u32.to_le_bytes()
        && bytes[32..36] == [2, 0, 16, 0]
        && &bytes[36..40] == b"data"
        && bytes[40..44] == (bytes.len() as u32 - 44).to_le_bytes()
}

pub fn transcribe(path: &Path, samples: &[f32]) -> Result<String, String> {
    whisper_rs::install_logging_hooks();
    let context = WhisperContext::new_with_params(path, Default::default())
        .map_err(|_| "Couldn't load the speech model.")?;
    let mut state = context.create_state().map_err(|e| e.to_string())?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
    params.set_n_threads(cores as i32);
    params.set_language(None);
    params.set_translate(false);
    params.set_no_context(true);
    params.set_no_timestamps(true);
    params.set_suppress_nst(true);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    state.full(params, samples).map_err(|e| e.to_string())?;
    let mut transcript = String::new();
    for segment in state.as_iter() {
        transcript.push_str(&segment.to_str_lossy().map_err(|e| e.to_string())?);
    }
    if transcript.trim().is_empty() {
        return Err("No speech detected.".into());
    }
    Ok(transcript.trim().to_owned())
}
