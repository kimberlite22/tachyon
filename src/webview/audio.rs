//! Per-view capture only. No desktop loopback, microphone, disk recording or
//! audio history. CEF suppresses speaker output while a loopback is attached.
use super::*;

const RATE: usize = 16000;
const MAX_CAPTURE_SECONDS: u64 = 300;

#[derive(Default)]
pub(super) struct Tap {
    muted: bool,
    streaming: bool,
    max_samples: usize,
    dropped_samples: usize,
    samples: Option<Vec<i16>>,
    owner: Option<String>,
    error: Option<String>,
}

impl Tap {
    pub(super) fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn append(&mut self, block: &[f32]) {
        if let Some(samples) = self.samples.as_mut() {
            let room = self.max_samples.saturating_sub(samples.len());
            let take = block.len().min(room);
            self.dropped_samples += block.len().saturating_sub(take);
            samples.extend(
                block[..take]
                    .iter()
                    .map(|x| (x.clamp(-1., 1.) * 32767.) as i16),
            );
        }
    }

    pub(super) fn start(&mut self, token: &str, max_seconds: u64) -> Result<bool, String> {
        if self.samples.is_some() {
            return Err("Audio capture already running on this tab".into());
        }
        if !self.streaming {
            return Ok(false);
        }
        let secs = max_seconds.clamp(1, MAX_CAPTURE_SECONDS) as usize;
        self.max_samples = (secs + 1) * RATE;
        self.dropped_samples = 0;
        // Allocate on demand rather than reserving the full multi-minute cap upfront.
        self.samples = Some(Vec::with_capacity(self.max_samples.min(10 * RATE)));
        self.owner = Some(token.into());
        self.error = None;
        Ok(true)
    }

    pub(super) fn cancel_owned(&mut self, token: &str) {
        if self.owner.as_deref() == Some(token) {
            self.cancel();
        }
    }

    pub(super) fn cancel(&mut self) {
        self.owner = None;
        self.samples = None;
        self.max_samples = 0;
        self.dropped_samples = 0;
    }

    pub(super) fn finish(&mut self, token: &str) -> Result<(Vec<i16>, usize), String> {
        if self.owner.as_deref() != Some(token) {
            return Err("Audio capture changed".into());
        }
        self.owner = None;
        let samples = self
            .samples
            .take()
            .ok_or("Capture ended with the old page")?;
        let dropped = std::mem::take(&mut self.dropped_samples);
        self.max_samples = 0;
        if let Some(err) = self.error.take() {
            return Err(err);
        }
        if samples.is_empty() {
            return Err("No audio arrived during capture".into());
        }
        Ok((samples, dropped))
    }
}

wrap_audio_handler! {
    pub(super) struct TabAudio { shared: Arc<SharedView> }
    impl AudioHandler {
        fn audio_parameters(&self, _browser:Option<&mut Browser>, params:Option<&mut AudioParameters>)->i32{
            let Some(params)=params else {return 0};
            // CEF asks when playback starts. Never redirect audible user tabs.
            if !self.shared.audio.lock().is_ok_and(|tap|tap.muted){return 0}
            params.channel_layout=ChannelLayout::LAYOUT_MONO;
            params.sample_rate=RATE as i32;
            params.frames_per_buffer=512;
            1
        }
        fn on_audio_stream_started(&self, _browser:Option<&mut Browser>, params:Option<&AudioParameters>, channels:i32){
            if let Ok(mut tap)=self.shared.audio.lock(){
                tap.streaming=channels==1 && params.is_some_and(|p|p.sample_rate==RATE as i32);
            }
        }
        fn on_audio_stream_packet(&self, _browser:Option<&mut Browser>, data:*mut *const f32, frames:i32, _pts:i64){
            if data.is_null() || !(1..=65536).contains(&frames){return}
            let Ok(mut tap)=self.shared.audio.lock() else {return};
            if !tap.streaming || tap.samples.is_none(){return}
            // SAFETY: CEF supplies one plane per channel, valid for this callback
            // only. We negotiated mono and verified it on stream start.
            let plane=unsafe{*data};
            if !plane.is_null(){
                tap.append(unsafe{std::slice::from_raw_parts(plane,frames as usize)});
            }
        }
        fn on_audio_stream_stopped(&self, _browser:Option<&mut Browser>){
            if let Ok(mut tap)=self.shared.audio.lock(){tap.streaming=false;}
        }
        fn on_audio_stream_error(&self, _browser:Option<&mut Browser>, message:Option<&CefString>){
            if let Ok(mut tap)=self.shared.audio.lock(){
                tap.streaming=false;
                tap.error=Some(message.map(|s|s.to_string()).unwrap_or_else(||"CEF audio failure".into()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_audio_can_restart_and_late_cleanup_cannot_touch_the_retry() {
        let mut tap = Tap {
            streaming: true,
            ..Tap::default()
        };
        assert!(tap.start("old", 1).unwrap());
        tap.append(&[0.5]);
        tap.cancel_owned("old");
        assert!(tap.start("retry", 1).unwrap());
        tap.append(&[1.0]);
        tap.cancel_owned("old");
        assert!(tap.finish("old").is_err());
        assert_eq!(tap.finish("retry").unwrap(), (vec![32767], 0));
    }

    #[test]
    fn tap_is_per_view_on_demand_and_bounded() {
        let mut tap = Tap::default();
        assert!(!tap.start("test", 5).unwrap());
        tap.streaming = true;
        tap.append(&[0.5]);
        assert!(tap.start("test", 5).unwrap());
        assert!(tap.start("test", 5).is_err());
        tap.append(&[-2., 0., 2.]);
        assert_eq!(tap.finish("test").unwrap(), (vec![-32767, 0, 32767], 0));
        // Scales to longer durations (e.g. 60 s) and reports any overflow as dropped samples.
        assert!(tap.start("test", 60).unwrap());
        let cap = 61 * RATE;
        tap.append(&vec![0.; cap + 7]);
        let (samples, dropped) = tap.finish("test").unwrap();
        assert_eq!(samples.len(), cap);
        assert_eq!(dropped, 7);
        assert!(tap.samples.is_none());
    }
}
