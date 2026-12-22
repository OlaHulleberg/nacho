use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use nacho_contracts::llm::AudioAttachment;

const RATE: u32 = 16000;
const MAX_FRAMES: usize = RATE as usize * 60;

#[derive(Default)]
pub struct Meter {
    level: AtomicU32,
    frames: AtomicU32,
}

impl Meter {
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    pub fn seconds(&self) -> u32 {
        self.frames.load(Ordering::Relaxed) / RATE
    }
}

pub struct Capture {
    pub meter: Arc<Meter>,
    pub result: mpsc::Receiver<Result<AudioAttachment, String>>,
    stop: mpsc::Sender<()>,
}

impl Capture {
    pub fn start() -> Result<Self, String> {
        let meter = Arc::new(Meter::default());
        let levels = meter.clone();
        let (stop, control) = mpsc::channel();
        let (tx, result) = mpsc::channel();
        std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || {
                let _ = tx.send(record(control, levels));
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            meter,
            result,
            stop,
        })
    }

    pub fn finish(&self) {
        let _ = self.stop.send(());
    }
}

fn record(control: mpsc::Receiver<()>, meter: Arc<Meter>) -> Result<AudioAttachment, String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("No microphone found")?;
    let format = device.default_input_config().map_err(|e| e.to_string())?;
    let config = format.config();
    let buffer = Arc::new(Mutex::new(Samples::new(&config, meter)));
    let stream = match format.sample_format() {
        SampleFormat::F32 => input::<f32>(&device, &config, buffer.clone()),
        SampleFormat::I16 => input::<i16>(&device, &config, buffer.clone()),
        SampleFormat::U16 => input::<u16>(&device, &config, buffer.clone()),
        SampleFormat::I32 => input::<i32>(&device, &config, buffer.clone()),
        _ => return Err("Unsupported microphone format".into()),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    loop {
        match control.recv_timeout(Duration::from_millis(100)) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("Cancelled".into()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let samples = buffer.lock().map_err(|e| e.to_string())?;
        if samples.error.is_some() || samples.pcm.len() >= MAX_FRAMES {
            break;
        }
    }
    drop(stream);
    let mut samples = buffer.lock().map_err(|e| e.to_string())?;
    if let Some(error) = samples.error.take() {
        return Err(error);
    }
    wav(&samples.pcm)
}

fn input<T: SizedSample>(
    device: &Device,
    config: &StreamConfig,
    buffer: Arc<Mutex<Samples>>,
) -> Result<Stream, String>
where
    f32: FromSample<T>,
{
    let errors = buffer.clone();
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                if let Ok(mut samples) = buffer.lock() {
                    samples.push(data);
                }
            },
            move |err| {
                if let Ok(mut samples) = errors.lock() {
                    samples.error = Some(err.to_string());
                }
            },
            None,
        )
        .map_err(|e| e.to_string())
}

struct Samples {
    channels: usize,
    rate: u32,
    phase: u32,
    sum: f32,
    count: u32,
    pcm: Vec<i16>,
    meter: Arc<Meter>,
    error: Option<String>,
}

impl Samples {
    fn new(config: &StreamConfig, meter: Arc<Meter>) -> Self {
        Self {
            channels: usize::from(config.channels.max(1)),
            rate: config.sample_rate.0.max(1),
            phase: 0,
            sum: 0.,
            count: 0,
            pcm: Vec::with_capacity(MAX_FRAMES),
            meter,
            error: None,
        }
    }

    fn push<T: SizedSample>(&mut self, data: &[T])
    where
        f32: FromSample<T>,
    {
        let mut energy = 0.;
        for frame in data.chunks_exact(self.channels) {
            let mono =
                frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / self.channels as f32;
            energy += mono * mono;
            self.phase += RATE;
            self.sum += mono;
            self.count += 1;
            if self.phase < self.rate {
                continue;
            }
            let value = (self.sum / self.count as f32 * 32768.).round() as i16;
            while self.phase >= self.rate && self.pcm.len() < MAX_FRAMES {
                self.pcm.push(value);
                self.phase -= self.rate;
            }
            self.sum = 0.;
            self.count = 0;
            if self.pcm.len() == MAX_FRAMES {
                break;
            }
        }
        let rms = (energy / (data.len() / self.channels).max(1) as f32).sqrt();
        self.meter
            .level
            .store((rms * 5.).min(1.).powf(0.75).to_bits(), Ordering::Relaxed);
        self.meter
            .frames
            .store(self.pcm.len() as u32, Ordering::Relaxed);
    }
}

fn wav(pcm: &[i16]) -> Result<AudioAttachment, String> {
    if pcm.is_empty() {
        return Err("No audio recorded. Check microphone access.".into());
    }
    let size = (pcm.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + size as usize);
    bytes.extend(b"RIFF");
    bytes.extend((size + 36).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(RATE.to_le_bytes());
    bytes.extend((RATE * 2).to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    bytes.extend(pcm.iter().flat_map(|sample| sample.to_le_bytes()));
    let seconds = pcm.len() / RATE as usize;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    Ok(AudioAttachment {
        id: format!("voice_{}", stamp.as_nanos()),
        name: format!("Voice message · {}:{:02}", seconds / 60, seconds % 60),
        mime_type: "audio/wav".into(),
        duration_ms: pcm.len() as u64 * 1000 / u64::from(RATE),
        size_bytes: bytes.len() as u64,
        data_base64: STANDARD.encode(bytes),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_downmix_resamples_across_callbacks_and_writes_pcm_wav() -> Result<(), String> {
        let config = StreamConfig {
            channels: 2,
            sample_rate: cpal::SampleRate(48000),
            buffer_size: cpal::BufferSize::Default,
        };
        let mut samples = Samples::new(&config, Arc::default());
        samples.push(&[1f32, 0.]);
        samples.push(&[1f32, 0., 1., 0.]);
        assert_eq!(samples.pcm, [16384]);
        let audio = wav(&samples.pcm)?;
        let bytes = STANDARD
            .decode(audio.data_base64)
            .map_err(|e| e.to_string())?;
        assert_eq!(audio.size_bytes, 46);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[24..28], &RATE.to_le_bytes());
        assert_eq!(&bytes[44..], &[0, 64]);
        assert!(wav(&[]).is_err());
        Ok(())
    }
}
