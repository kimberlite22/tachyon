//! Accept only uncompressed session output. No host audio device or microphone is opened.
use ironrdp_rdpsnd::{
    client::RdpsndClientHandler,
    pdu::{AudioFormat, PitchPdu, VolumePdu, WaveFormat},
};
use std::borrow::Cow;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
pub struct Clip {
    format: Option<AudioFormat>,
    samples: Vec<u8>,
    ms: u32,
}

impl Clip {
    pub fn start(&mut self, ms: u32) {
        *self = Self {
            ms,
            ..Self::default()
        };
    }

    fn append(&mut self, format: &AudioFormat, data: &[u8]) {
        if self.ms == 0 || !supported(format) {
            return;
        }
        let current = self.format.get_or_insert_with(|| format.clone());
        if format != current {
            return;
        }
        let step = usize::from(format.n_channels) * 2;
        let capacity =
            (u64::from(format.n_samples_per_sec) * u64::from(self.ms) / 1000) as usize * step;
        let remaining = capacity.saturating_sub(self.samples.len());
        let n = remaining.min(data.len());
        self.samples.extend_from_slice(&data[..n - n % step]);
    }

    pub fn finish(&mut self) -> Option<Vec<u8>> {
        let clip = std::mem::take(self);
        let format = clip.format?;
        if clip.samples.is_empty() {
            return None;
        }
        let mut wav = Vec::with_capacity(44 + clip.samples.len());
        let bytes = clip.samples.len() as u32;
        wav.extend(b"RIFF");
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(format.n_channels.to_le_bytes());
        wav.extend(format.n_samples_per_sec.to_le_bytes());
        wav.extend((format.n_samples_per_sec * u32::from(format.n_channels) * 2).to_le_bytes());
        wav.extend((format.n_channels * 2).to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        wav.extend(clip.samples);
        Some(wav)
    }
}

fn supported(f: &AudioFormat) -> bool {
    f.format == WaveFormat::PCM
        && f.bits_per_sample == 16
        && matches!(f.n_channels, 1 | 2)
        && (8000..=48000).contains(&f.n_samples_per_sec)
}

#[derive(Debug, Default, Clone)]
pub struct Sound(pub Arc<Mutex<Clip>>, Arc<AtomicU8>);
impl Sound {
    pub fn no_samples(&self, playback_open: bool) -> &'static str {
        // Windows can open the dynamic channel at logon but wait for the first
        // application to play sound before sending its audio formats.
        match self.1.load(Ordering::Relaxed) {
            0 if !playback_open => "unavailable",
            1 => "unsupported",
            _ => "silent",
        }
    }
}

impl RdpsndClientHandler for Sound {
    fn get_formats(&self) -> &[AudioFormat] {
        &[]
    }
    fn choose_formats(&self, offered: &[AudioFormat]) -> Vec<AudioFormat> {
        let formats: Vec<_> = offered.iter().filter(|f| supported(f)).cloned().collect();
        let state = if formats.is_empty() { 1 } else { 2 };
        self.1.fetch_max(state, Ordering::Relaxed);
        formats
    }
    fn wave(&mut self, format: &AudioFormat, _: u32, data: Cow<'_, [u8]>) {
        if let Ok(mut clip) = self.0.lock() {
            clip.append(format, &data);
        }
    }
    fn set_volume(&mut self, _: VolumePdu) {}
    fn set_pitch(&mut self, _: PitchPdu) {}
    fn close(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_channel_is_silent_before_the_first_format_offer() {
        let sound = Sound::default();
        assert_eq!(sound.no_samples(false), "unavailable");
        assert_eq!(sound.no_samples(true), "silent");
        assert!(sound.choose_formats(&[]).is_empty());
        assert_eq!(sound.no_samples(true), "unsupported");
    }

    #[test]
    fn only_a_requested_interval_is_retained() {
        let mut clip = Clip::default();
        let fmt = AudioFormat {
            format: WaveFormat::PCM,
            n_channels: 1,
            n_samples_per_sec: 16000,
            bits_per_sample: 16,
            n_block_align: 2,
            n_avg_bytes_per_sec: 32000,
            data: None,
        };
        clip.append(&fmt, &[2; 32]);
        assert!(clip.finish().is_none());
        clip.start(100);
        clip.append(&fmt, &[4; 5000]);
        let wav = clip.finish().unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(wav.len(), 3244);
        assert!(wav[44..].iter().all(|&b| b == 4));
        assert!(clip.finish().is_none());
    }
}
